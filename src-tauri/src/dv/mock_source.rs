//! A hardware-free `DvSource` that replays a bundled `.dv` byte stream, so the
//! whole capture pipeline runs in dev/CI with no Firewire card (ADR-0002).

use super::synth::{GAP_MAGIC, HEADER_SECTION_ID, PAYLOAD_MAGIC_RANGE};
use super::{DvFrame, DvSignal, DvSource, VideoStandard, PAL_FRAME_BYTES};

/// Replays a `.dv` byte clip as a `DvSource`, slicing it into frames of the
/// standard the clip's first header block declares (PAL or NTSC).
pub struct MockDvSource {
    clip: Vec<u8>,
    cursor: usize,
    standard: VideoStandard,
}

impl MockDvSource {
    /// Builds a mock source over an in-memory `.dv` clip. The clip declares
    /// its standard in its DIF-sequence-flag, as real DV does; a clip too
    /// short to say defaults to PAL (it can only ever report signal loss).
    pub fn from_bytes(clip: Vec<u8>) -> Self {
        let standard = VideoStandard::from_dsf(&clip).unwrap_or(VideoStandard::Pal);
        MockDvSource {
            clip,
            cursor: 0,
            standard,
        }
    }
}

impl DvSource for MockDvSource {
    fn next_signal(&mut self) -> DvSignal {
        let frame_bytes = self.standard.frame_bytes();
        // A clip without one complete frame models a source with no tape:
        // signal stays lost on every poll.
        if self.clip.len() < frame_bytes {
            return DvSignal::NoSignal;
        }
        // Replay: wrap to the start once the last complete frame is consumed,
        // dropping any trailing partial frame.
        if self.cursor + frame_bytes > self.clip.len() {
            self.cursor = 0;
        }
        let end = self.cursor + frame_bytes;
        let bytes = &self.clip[self.cursor..end];
        self.cursor = end;
        // A GAP-tagged slot is a scripted dropout: that stretch of tape
        // carries no usable signal.
        if bytes[0] == HEADER_SECTION_ID && bytes[PAYLOAD_MAGIC_RANGE] == GAP_MAGIC {
            return DvSignal::NoSignal;
        }
        DvSignal::Frame(DvFrame::new(bytes.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::synth::{self, PAYLOAD_COLOR_RANGE};
    use crate::dv::{NTSC_FRAME_BYTES, VideoStandard};

    /// Unwraps a signal expected to carry a frame and returns its payload color.
    fn frame_color(signal: DvSignal) -> [u8; 3] {
        match signal {
            DvSignal::Frame(frame) => {
                let bytes = &frame.as_bytes()[PAYLOAD_COLOR_RANGE];
                [bytes[0], bytes[1], bytes[2]]
            }
            DvSignal::NoSignal => panic!("expected a frame, got signal loss"),
        }
    }

    #[test]
    fn streams_pal_frames_in_clip_order() {
        let clip = synth::clip(VideoStandard::Pal, &[[1, 1, 1], [2, 2, 2], [3, 3, 3]]);
        let mut source = MockDvSource::from_bytes(clip);

        match source.next_signal() {
            DvSignal::Frame(frame) => assert_eq!(frame.len(), PAL_FRAME_BYTES),
            DvSignal::NoSignal => panic!("a complete clip must yield frames"),
        }
        assert_eq!(frame_color(source.next_signal()), [2, 2, 2]);
        assert_eq!(frame_color(source.next_signal()), [3, 3, 3]);
    }

    #[test]
    fn slices_an_ntsc_clip_at_ntsc_frame_size() {
        let clip = synth::clip(VideoStandard::Ntsc, &[[4, 4, 4], [5, 5, 5]]);
        let mut source = MockDvSource::from_bytes(clip);

        match source.next_signal() {
            DvSignal::Frame(frame) => assert_eq!(
                frame.len(),
                NTSC_FRAME_BYTES,
                "an NTSC clip must be sliced at NTSC frame size, not PAL's",
            ),
            DvSignal::NoSignal => panic!("a complete clip must yield frames"),
        }
        assert_eq!(frame_color(source.next_signal()), [5, 5, 5]);
    }

    #[test]
    fn replays_from_the_start_after_the_last_frame() {
        let clip = synth::clip(VideoStandard::Pal, &[[7, 7, 7], [9, 9, 9]]);
        let mut source = MockDvSource::from_bytes(clip);

        source.next_signal();
        source.next_signal();

        assert_eq!(
            frame_color(source.next_signal()),
            [7, 7, 7],
            "the clip loops back to its first frame",
        );
    }

    #[test]
    fn reports_signal_loss_for_dropout_frames_and_recovers() {
        let mut clip = synth::encode_frame(VideoStandard::Pal, [1, 1, 1]).as_bytes().to_vec();
        clip.extend_from_slice(synth::encode_dropout(VideoStandard::Pal).as_bytes());
        clip.extend_from_slice(synth::encode_frame(VideoStandard::Pal, [2, 2, 2]).as_bytes());
        let mut source = MockDvSource::from_bytes(clip);

        assert_eq!(frame_color(source.next_signal()), [1, 1, 1]);
        assert_eq!(
            source.next_signal(),
            DvSignal::NoSignal,
            "a dropout slot is signal loss, not a frame and not end-of-stream",
        );
        assert_eq!(
            frame_color(source.next_signal()),
            [2, 2, 2],
            "the stream recovers after the dropout",
        );
    }

    #[test]
    fn reports_no_signal_when_the_clip_has_no_complete_frame() {
        // A PAL-declared clip truncated below one PAL frame: "no tape".
        let mut truncated = synth::encode_frame(VideoStandard::Pal, [1, 1, 1])
            .as_bytes()
            .to_vec();
        truncated.truncate(PAL_FRAME_BYTES - 1);

        for clip in [truncated, Vec::new()] {
            let mut source = MockDvSource::from_bytes(clip);

            // Every poll reports signal loss; the source never ends.
            assert_eq!(source.next_signal(), DvSignal::NoSignal);
            assert_eq!(source.next_signal(), DvSignal::NoSignal);
        }
    }
}
