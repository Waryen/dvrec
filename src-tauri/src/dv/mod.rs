//! DV capture pipeline: the `DvSource` port and the pieces that sit above it
//! (decode, preview transport). See `docs/adr/0002-*` and `docs/adr/0003-*`.

pub mod audio;
pub mod decoder;
pub mod dif_audio;
pub mod dif_video;
#[cfg(all(target_os = "windows", feature = "firewire-source"))]
pub mod firewire;
pub mod metadata;
pub mod mock_source;
pub mod pacing;
pub mod preview;
pub mod provider;
pub mod recording;
pub mod sources;
pub mod synth;

/// Helpers shared by the dv test modules: solid-color mock sources and
/// pixel-level assertions on preview JPEGs.
#[cfg(test)]
pub(crate) mod test_support {
    use super::mock_source::MockDvSource;
    use super::{synth, VideoStandard};

    /// A mock source replaying a single solid-color synthetic PAL frame.
    pub fn source_of(color: [u8; 3]) -> Box<MockDvSource> {
        Box::new(MockDvSource::from_bytes(
            synth::encode_frame(VideoStandard::Pal, color).as_bytes().to_vec(),
        ))
    }

    /// Decodes a preview JPEG and returns its top-left pixel (JPEG is lossy,
    /// so callers compare with tolerance).
    pub fn top_left_pixel(jpeg: &[u8]) -> [u8; 3] {
        let decoded = image::load_from_memory(jpeg).expect("valid JPEG").to_rgb8();
        decoded.get_pixel(0, 0).0
    }

    pub fn assert_close(actual: [u8; 3], expected: [u8; 3]) {
        for (a, e) in actual.iter().zip(expected.iter()) {
            assert!(
                a.abs_diff(*e) <= 12,
                "pixel {actual:?} should be within JPEG tolerance of {expected:?}",
            );
        }
    }
}

/// Bytes in one PAL DV frame (25 Mbps, 25 fps): 12 DIF sequences of 150 blocks
/// of 80 bytes each.
pub const PAL_FRAME_BYTES: usize = 144_000;

/// Bytes in one NTSC DV frame: 10 DIF sequences of 150 blocks of 80 bytes.
pub const NTSC_FRAME_BYTES: usize = 120_000;

/// The two DV video standards a source can emit. Each fixes the frame
/// geometry, the byte size of a raw DV frame, and the frame rate the preview
/// must pace at (PAL 25 fps, NTSC 30000/1001 fps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoStandard {
    Pal,
    Ntsc,
}

impl VideoStandard {
    pub fn frame_bytes(self) -> usize {
        match self {
            VideoStandard::Pal => PAL_FRAME_BYTES,
            VideoStandard::Ntsc => NTSC_FRAME_BYTES,
        }
    }

    pub fn width(self) -> usize {
        720
    }

    pub fn height(self) -> usize {
        match self {
            VideoStandard::Pal => 576,
            VideoStandard::Ntsc => 480,
        }
    }

    pub fn dif_sequences(self) -> usize {
        match self {
            VideoStandard::Pal => 12,
            VideoStandard::Ntsc => 10,
        }
    }

    /// Time between frames at the standard's rate. NTSC's 30000/1001 fps does
    /// not divide evenly into nanoseconds; the sub-nanosecond rounding error
    /// is far below what deadline-anchored pacing can accumulate visibly.
    pub fn frame_interval(self) -> std::time::Duration {
        match self {
            VideoStandard::Pal => std::time::Duration::from_millis(40),
            VideoStandard::Ntsc => std::time::Duration::from_nanos(33_366_667),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoStandard::Pal => "PAL",
            VideoStandard::Ntsc => "NTSC",
        }
    }

    /// PCM sample-frames (L+R pairs) of audio in one video frame at
    /// [`audio::AUDIO_SAMPLE_RATE`]. PAL divides evenly (48000/25 = 1920); NTSC's
    /// 30000/1001 fps averages 1601.6 samples/frame, which real DV spreads over
    /// a 5-frame cadence — the synthetic path approximates it as a constant
    /// 1602, exactness being a real audio decoder's job.
    pub fn audio_samples_per_frame(self) -> usize {
        match self {
            VideoStandard::Pal => 1920,
            VideoStandard::Ntsc => 1602,
        }
    }

    /// Classifies a raw DV frame by its byte length, the property that
    /// distinguishes the standards on the wire (12 vs 10 DIF sequences).
    pub fn of_frame(frame: &DvFrame) -> Option<VideoStandard> {
        match frame.len() {
            PAL_FRAME_BYTES => Some(VideoStandard::Pal),
            NTSC_FRAME_BYTES => Some(VideoStandard::Ntsc),
            _ => None,
        }
    }

    /// Classifies a *decoded* image by its line count (576 → PAL, 480 →
    /// NTSC): the direct source of truth for what a decoder actually painted,
    /// independent of whether the raw frame's byte length was itself
    /// recognized by [`Self::of_frame`]. `preview.rs` prefers this over the
    /// raw frame's length so pacing and the UI's standard label always match
    /// what's on screen.
    pub fn of_image(image: &decoder::RgbImage) -> Option<VideoStandard> {
        match image.height {
            576 => Some(VideoStandard::Pal),
            480 => Some(VideoStandard::Ntsc),
            _ => None,
        }
    }

    /// Reads the DIF-sequence-flag out of a stream's first header block, as
    /// real DV declares its standard: bit 7 of byte 3 is set for 625/50 (PAL)
    /// and clear for 525/60 (NTSC). `None` when the stream is too short to
    /// carry the flag.
    pub fn from_dsf(stream: &[u8]) -> Option<VideoStandard> {
        let flag = stream.get(DSF_BYTE_OFFSET)?;
        if flag & DSF_PAL_BIT != 0 {
            Some(VideoStandard::Pal)
        } else {
            Some(VideoStandard::Ntsc)
        }
    }
}

/// Byte of the DIF header block carrying the DIF-sequence-flag (DSF).
pub const DSF_BYTE_OFFSET: usize = 3;
/// Bit of the DSF byte that is set for 625/50 (PAL) streams.
pub const DSF_PAL_BIT: u8 = 0x80;

/// One DV-encoded video frame as raw DIF blocks, as emitted by a `DvSource`
/// before decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DvFrame(Vec<u8>);

impl DvFrame {
    pub fn new(bytes: Vec<u8>) -> Self {
        DvFrame(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One poll of a [`DvSource`]: the next raw DV frame, or an explicit report
/// that no usable signal is available right now (no tape, stopped deck,
/// dropout). Signal loss is a state to render, not the end of the stream —
/// the pipeline keeps polling and recovers when frames flow again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DvSignal {
    Frame(DvFrame),
    NoSignal,
}

/// A tape-transport command a DV deck accepts over AV/C (issue #7): the five
/// buttons that drive the cassette mechanism. Deserializes from the UI as
/// `"play"` / `"pause"` / `"stop"` / `"fastForward"` / `"rewind"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransportCommand {
    Play,
    Pause,
    Stop,
    FastForward,
    Rewind,
}

/// The transport state a source reports, so the UI can reflect what the tape
/// is doing and disable nonsensical actions. Serializes as `"playing"` /
/// `"paused"` / `"stopped"` / `"fastForwarding"` / `"rewinding"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TransportState {
    Playing,
    Paused,
    Stopped,
    FastForwarding,
    Rewinding,
}

/// Why a transport command did not take effect (issue #32): the source has no
/// controllable transport at all, or the deck (or its driver) refused the
/// command. Serialized to the UI as the IPC error string, so a press that
/// never reached the mechanism reads as a failure — not as "Playing".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The source has no controllable tape transport.
    Unsupported,
    /// The deck (or its driver) rejected the command.
    Rejected(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Unsupported => {
                write!(f, "this source's tape transport cannot be controlled")
            }
            TransportError::Rejected(cause) => {
                write!(f, "the deck rejected the transport command: {cause}")
            }
        }
    }
}

/// The backend abstraction over a connected DV device: it emits raw DV frames
/// and accepts AV/C transport commands (ADR-0002 — streaming and transport
/// share one port because they are the same physical deck sharing one
/// lifetime). Cassette metadata (issue #11) is read from those same raw
/// frames by [`metadata::extract_recorded_datetime`], a stage above this
/// port rather than part of it — one DV parse covers both preview and
/// metadata.
pub trait DvSource {
    /// Polls the source for its next frame; a source never "ends" — it either
    /// yields a frame or reports that the signal is currently lost. A source
    /// that disappears entirely is handled above, by the registry's rescan.
    fn next_signal(&mut self) -> DvSignal;

    /// Drives the tape transport (issue #7). The default *rejects* the
    /// command: a source that does not deliver transport commands to a real
    /// mechanism must say so rather than swallow them — silently accepting a
    /// command the tape never sees is how issue #32 stayed invisible.
    fn transport(&mut self, _command: TransportCommand) -> Result<(), TransportError> {
        Err(TransportError::Unsupported)
    }

    /// The source's current transport state, reflected in the UI. Defaults to
    /// [`TransportState::Stopped`] for sources that do not model transport.
    fn transport_state(&self) -> TransportState {
        TransportState::Stopped
    }
}

/// Identity of an enumerable DV source, as shown in the UI's source list.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct DvSourceInfo {
    /// Stable handle used to open/select the source.
    pub id: String,
    /// Primary label (e.g. the device name).
    pub name: String,
    /// Secondary label (e.g. bus / adapter kind).
    pub detail: String,
}

/// The enumeration side of the port (ADR-0002): lists the DV sources currently
/// available and opens one by id. Enumeration precedes having a source, so it
/// lives in a factory rather than on [`DvSource`] itself.
pub trait DvSourceCatalog: Send {
    /// Enumerates the DV sources available right now.
    fn scan(&self) -> Vec<DvSourceInfo>;

    /// Opens the source with the given id, or `None` when it is not
    /// (or no longer) available.
    fn open(&self, id: &str) -> Option<Box<dyn DvSource + Send>>;
}

/// Turns a raw [`DvFrame`] into displayable pixels. Decoding is a stage *above*
/// the [`DvSource`] port (ADR-0002); this seam lets a full DV decoder replace
/// the minimal one without changing the pipeline.
pub trait DvDecoder {
    fn decode(&self, frame: &DvFrame) -> decoder::RgbImage;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn pal_standard_has_625_50_geometry_and_rate() {
        let pal = VideoStandard::Pal;

        assert_eq!(pal.width(), 720);
        assert_eq!(pal.height(), 576);
        assert_eq!(pal.frame_bytes(), 144_000);
        assert_eq!(pal.dif_sequences(), 12);
        assert_eq!(
            pal.frame_interval() * 25,
            Duration::from_secs(1),
            "25 PAL frames must span exactly one second",
        );
    }

    #[test]
    fn ntsc_standard_has_525_60_geometry_and_rate() {
        let ntsc = VideoStandard::Ntsc;

        assert_eq!(ntsc.width(), 720);
        assert_eq!(ntsc.height(), 480);
        assert_eq!(ntsc.frame_bytes(), 120_000);
        assert_eq!(ntsc.dif_sequences(), 10);
        // 30000 frames at 30000/1001 fps take 1001 s; allow sub-millisecond
        // rounding from expressing the interval in whole nanoseconds.
        let elapsed = ntsc.frame_interval() * 30_000;
        let ideal = Duration::from_secs(1001);
        let error = elapsed.abs_diff(ideal);
        assert!(
            error < Duration::from_millis(1),
            "NTSC interval drifts {error:?} over 1001s of frames",
        );
    }

    #[test]
    fn classifies_a_frame_by_its_byte_length() {
        let pal = DvFrame::new(vec![0; PAL_FRAME_BYTES]);
        let ntsc = DvFrame::new(vec![0; NTSC_FRAME_BYTES]);
        let torn = DvFrame::new(vec![0; 1000]);

        assert_eq!(VideoStandard::of_frame(&pal), Some(VideoStandard::Pal));
        assert_eq!(VideoStandard::of_frame(&ntsc), Some(VideoStandard::Ntsc));
        assert_eq!(VideoStandard::of_frame(&torn), None, "a torn frame is neither");
    }

    #[test]
    fn a_source_without_transport_rejects_commands_instead_of_swallowing_them() {
        // A source that implements only the streaming half of the port.
        struct SignalOnly;
        impl DvSource for SignalOnly {
            fn next_signal(&mut self) -> DvSignal {
                DvSignal::NoSignal
            }
        }
        let mut source = SignalOnly;

        assert_eq!(
            source.transport(TransportCommand::Play),
            Err(TransportError::Unsupported),
            "issue #32: a command the mechanism never sees must fail, not no-op",
        );
        assert_eq!(source.transport_state(), TransportState::Stopped);
    }

    #[test]
    fn reads_the_standard_from_the_dsf_flag() {
        let mut header = [0u8; 80];
        header[DSF_BYTE_OFFSET] = DSF_PAL_BIT;
        assert_eq!(VideoStandard::from_dsf(&header), Some(VideoStandard::Pal));

        header[DSF_BYTE_OFFSET] = 0;
        assert_eq!(VideoStandard::from_dsf(&header), Some(VideoStandard::Ntsc));

        assert_eq!(
            VideoStandard::from_dsf(&[0u8; 2]),
            None,
            "a stream shorter than the flag byte declares nothing",
        );
    }
}
