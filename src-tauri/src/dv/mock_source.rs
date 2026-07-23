//! A hardware-free `DvSource` that replays a bundled `.dv` byte stream, so the
//! whole capture pipeline runs in dev/CI with no Firewire card (ADR-0002).

use super::synth::{GAP_MAGIC, HEADER_SECTION_ID, PAYLOAD_MAGIC_RANGE};
use super::{DvFrame, DvSignal, DvSource, TransportCommand, TransportError, TransportState, VideoStandard};

/// Frames the tape jumps per poll while fast-forwarding / rewinding — faster
/// than play's one-frame step, so the picture visibly races (best-effort
/// read-position jumps, the file mock's documented stand-in for a spinning
/// reel; ADR-0002).
const SHUTTLE_FRAMES_PER_POLL: usize = 3;

/// Replays a `.dv` byte clip as a `DvSource`, slicing it into frames of the
/// standard the clip's first header block declares (PAL or NTSC). It also
/// simulates the tape transport (issue #7) so the AV/C controls are testable
/// with no deck: play advances, pause freezes the current frame, stop parks
/// the deck (no signal), and fast-forward / rewind shuttle the read position.
pub struct MockDvSource {
    clip: Vec<u8>,
    /// Index of the next frame `play` will yield.
    next: usize,
    /// Index of the frame most recently shown — what `pause` freezes on.
    showing: usize,
    standard: VideoStandard,
    transport: TransportState,
    /// When `true`, playing past the last frame loops back to the start
    /// (`looping`); when `false` (the default), the deck stops itself, as a
    /// real deck does at the end of the tape (issue #36).
    loop_at_end: bool,
}

impl MockDvSource {
    /// Builds a mock source over an in-memory `.dv` clip. The clip declares
    /// its standard in its DIF-sequence-flag, as real DV does; a clip too
    /// short to say defaults to PAL (it can only ever report signal loss). The
    /// deck starts *playing*, so a selected source previews its footage
    /// immediately, as it did before transport control existed. Playing past
    /// the last frame stops the deck, as a real deck does at the end of the
    /// tape (issue #36) — use [`MockDvSource::looping`] for a source that must
    /// feed an endless stream.
    pub fn from_bytes(clip: Vec<u8>) -> Self {
        Self::build(clip, false)
    }

    /// Like [`MockDvSource::from_bytes`], but the clip loops back to its first
    /// frame past the last one instead of stopping — an endless stream, for
    /// tests that pace or record more frames than a short clip holds (they care
    /// about a continuous source, not about end-of-tape behavior).
    pub fn looping(clip: Vec<u8>) -> Self {
        Self::build(clip, true)
    }

    fn build(clip: Vec<u8>, loop_at_end: bool) -> Self {
        let standard = VideoStandard::from_dsf(&clip).unwrap_or(VideoStandard::Pal);
        MockDvSource {
            clip,
            next: 0,
            showing: 0,
            standard,
            transport: TransportState::Playing,
            loop_at_end,
        }
    }

    /// Number of whole frames the clip holds (a trailing partial frame is
    /// dropped, as it was before).
    fn frame_count(&self) -> usize {
        self.clip.len() / self.standard.frame_bytes()
    }

    /// The signal at frame `index`: its bytes, unless the slot is a GAP-tagged
    /// dropout, which reads as signal loss.
    fn frame_at(&self, index: usize) -> DvSignal {
        let frame_bytes = self.standard.frame_bytes();
        let bytes = &self.clip[index * frame_bytes..][..frame_bytes];
        if bytes[0] == HEADER_SECTION_ID && bytes[PAYLOAD_MAGIC_RANGE] == GAP_MAGIC {
            return DvSignal::NoSignal;
        }
        DvSignal::Frame(DvFrame::new(bytes.to_vec()))
    }

    /// Parks the read head on `index`: it is the frame now showing, and the
    /// one `play` resumes from. `next` advances past `index` without wrapping —
    /// a real deck runs off the end of the tape and stops rather than looping
    /// back to the start (issue #36); the [`TransportState::Playing`] arm treats
    /// `next` past the last frame as end of tape.
    fn park_on(&mut self, index: usize) -> DvSignal {
        self.showing = index;
        self.next = index + 1;
        self.frame_at(index)
    }
}

impl DvSource for MockDvSource {
    fn next_signal(&mut self) -> DvSignal {
        // A clip without one complete frame models a source with no tape:
        // signal stays lost on every poll, whatever the transport is doing.
        if self.frame_count() == 0 {
            return DvSignal::NoSignal;
        }
        let count = self.frame_count();
        match self.transport {
            // A parked deck offers no picture, like a stopped tape.
            TransportState::Stopped => DvSignal::NoSignal,
            // Freeze: re-show the current frame without advancing.
            TransportState::Paused => self.frame_at(self.showing),
            // Play one frame. Past the last frame a `looping` source wraps back
            // to the start for an endless stream; a default source stops itself,
            // as a real deck does at the end of the tape (issue #36). Stopping
            // parks the read head at the end, so `play` after it resumes from
            // there (nothing more to show), matching a deck sitting at end of
            // tape.
            TransportState::Playing => {
                if self.next >= count {
                    if self.loop_at_end {
                        self.park_on(0)
                    } else {
                        self.transport = TransportState::Stopped;
                        DvSignal::NoSignal
                    }
                } else {
                    self.park_on(self.next)
                }
            }
            // Shuttle forward, clamped at the last frame (end of tape).
            TransportState::FastForwarding => {
                self.park_on((self.showing + SHUTTLE_FRAMES_PER_POLL).min(count - 1))
            }
            // Shuttle back, clamped at the first frame (start of tape).
            TransportState::Rewinding => {
                self.park_on(self.showing.saturating_sub(SHUTTLE_FRAMES_PER_POLL))
            }
        }
    }

    fn transport(&mut self, command: TransportCommand) -> Result<(), TransportError> {
        self.transport = match command {
            TransportCommand::Play => TransportState::Playing,
            TransportCommand::Pause => TransportState::Paused,
            TransportCommand::Stop => TransportState::Stopped,
            TransportCommand::FastForward => TransportState::FastForwarding,
            TransportCommand::Rewind => TransportState::Rewinding,
        };
        Ok(())
    }

    fn transport_state(&self) -> TransportState {
        self.transport
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::synth::{self, PAYLOAD_COLOR_RANGE};
    use crate::dv::{NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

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
    fn stops_the_deck_at_the_end_of_the_tape() {
        // Issue #36: a real deck runs off the end of the tape and stops itself,
        // rather than looping back to the first frame. The last frame stays
        // showing; the next poll parks the deck as Stopped.
        let clip = synth::clip(VideoStandard::Pal, &[[7, 7, 7], [9, 9, 9]]);
        let mut source = MockDvSource::from_bytes(clip);

        assert_eq!(frame_color(source.next_signal()), [7, 7, 7]);
        assert_eq!(frame_color(source.next_signal()), [9, 9, 9]);

        assert_eq!(
            source.next_signal(),
            DvSignal::NoSignal,
            "past the last frame the deck stops itself, it does not loop",
        );
        assert_eq!(
            source.transport_state(),
            TransportState::Stopped,
            "reaching the end of the tape parks the deck as stopped",
        );
        assert_eq!(
            source.next_signal(),
            DvSignal::NoSignal,
            "a deck stopped at end of tape stays stopped",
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

    /// A five-frame PAL clip with a distinct color per frame, for exercising
    /// where the transport parks the read head.
    fn five_frame_source() -> MockDvSource {
        let clip = synth::clip(
            VideoStandard::Pal,
            &[[0, 0, 0], [1, 1, 1], [2, 2, 2], [3, 3, 3], [4, 4, 4]],
        );
        MockDvSource::from_bytes(clip)
    }

    #[test]
    fn a_fresh_source_starts_playing() {
        let source = five_frame_source();

        assert_eq!(
            source.transport_state(),
            TransportState::Playing,
            "a selected source previews immediately, so it starts playing",
        );
    }

    #[test]
    fn stop_parks_the_deck_and_reports_no_signal() {
        let mut source = five_frame_source();

        source
            .transport(TransportCommand::Stop)
            .expect("the mock accepts every transport command");

        assert_eq!(source.transport_state(), TransportState::Stopped);
        assert_eq!(
            source.next_signal(),
            DvSignal::NoSignal,
            "a stopped deck offers no picture",
        );
    }

    #[test]
    fn pause_freezes_the_current_frame_then_play_resumes() {
        let mut source = five_frame_source();

        assert_eq!(frame_color(source.next_signal()), [0, 0, 0]);
        assert_eq!(frame_color(source.next_signal()), [1, 1, 1]);

        source
            .transport(TransportCommand::Pause)
            .expect("the mock accepts every transport command");
        assert_eq!(source.transport_state(), TransportState::Paused);
        assert_eq!(
            frame_color(source.next_signal()),
            [1, 1, 1],
            "pause freezes the frame it was showing",
        );
        assert_eq!(
            frame_color(source.next_signal()),
            [1, 1, 1],
            "a held pause keeps showing the same still",
        );

        source
            .transport(TransportCommand::Play)
            .expect("the mock accepts every transport command");
        assert_eq!(
            frame_color(source.next_signal()),
            [2, 2, 2],
            "play resumes from where the tape was paused",
        );
    }

    #[test]
    fn fast_forward_shuttles_the_read_position_forward() {
        let mut source = five_frame_source();
        assert_eq!(frame_color(source.next_signal()), [0, 0, 0]);

        source
            .transport(TransportCommand::FastForward)
            .expect("the mock accepts every transport command");

        assert_eq!(source.transport_state(), TransportState::FastForwarding);
        assert_eq!(
            frame_color(source.next_signal()),
            [3, 3, 3],
            "fast-forward jumps ahead by more than one frame",
        );
        assert_eq!(
            frame_color(source.next_signal()),
            [4, 4, 4],
            "fast-forward clamps at the last frame (end of tape)",
        );
    }

    #[test]
    fn rewind_shuttles_the_read_position_back() {
        let mut source = five_frame_source();
        // Fast-forward toward the end so there is tape to wind back through
        // (playing to the end would stop the deck — issue #36).
        source
            .transport(TransportCommand::FastForward)
            .expect("the mock accepts every transport command");
        assert_eq!(frame_color(source.next_signal()), [3, 3, 3]);
        assert_eq!(
            frame_color(source.next_signal()),
            [4, 4, 4],
            "fast-forward clamps at the last frame",
        );

        source
            .transport(TransportCommand::Rewind)
            .expect("the mock accepts every transport command");

        assert_eq!(source.transport_state(), TransportState::Rewinding);
        assert_eq!(
            frame_color(source.next_signal()),
            [1, 1, 1],
            "rewind jumps back toward the start (from the last frame, by the shuttle step)",
        );
    }

    #[test]
    fn play_after_stop_resumes_from_the_parked_position() {
        let mut source = five_frame_source();
        assert_eq!(frame_color(source.next_signal()), [0, 0, 0]);
        assert_eq!(frame_color(source.next_signal()), [1, 1, 1]);

        source
            .transport(TransportCommand::Stop)
            .expect("the mock accepts every transport command");
        assert_eq!(source.next_signal(), DvSignal::NoSignal);

        source
            .transport(TransportCommand::Play)
            .expect("the mock accepts every transport command");
        assert_eq!(
            frame_color(source.next_signal()),
            [2, 2, 2],
            "stop parks the tape; play continues from there, it does not rewind",
        );
    }
}
