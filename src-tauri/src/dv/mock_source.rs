//! A hardware-free `DvSource` that replays a bundled `.dv` byte stream, so the
//! whole capture pipeline runs in dev/CI with no Firewire card (ADR-0002).

use super::{DvFrame, DvSource, PAL_FRAME_BYTES};

/// Replays a `.dv` byte clip as a `DvSource`, slicing it into PAL frames.
pub struct MockDvSource {
    clip: Vec<u8>,
    cursor: usize,
}

impl MockDvSource {
    /// Builds a mock source over an in-memory `.dv` clip.
    pub fn from_bytes(clip: Vec<u8>) -> Self {
        MockDvSource { clip, cursor: 0 }
    }
}

impl DvSource for MockDvSource {
    fn next_frame(&mut self) -> Option<DvFrame> {
        // A clip shorter than one frame can never yield a frame.
        if self.clip.len() < PAL_FRAME_BYTES {
            return None;
        }
        // Replay: wrap to the start once the last complete frame is consumed,
        // dropping any trailing partial frame.
        if self.cursor + PAL_FRAME_BYTES > self.clip.len() {
            self.cursor = 0;
        }
        let end = self.cursor + PAL_FRAME_BYTES;
        let frame = self.clip[self.cursor..end].to_vec();
        self.cursor = end;
        Some(DvFrame::new(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a clip of `n` PAL-sized frames, each filled with a distinct byte
    /// so we can assert order independently of any framing logic.
    fn clip_of(frame_fills: &[u8]) -> Vec<u8> {
        let mut clip = Vec::new();
        for &fill in frame_fills {
            clip.extend(std::iter::repeat(fill).take(PAL_FRAME_BYTES));
        }
        clip
    }

    #[test]
    fn streams_pal_sized_frames_in_order() {
        let mut source = MockDvSource::from_bytes(clip_of(&[0, 1, 2]));

        let first = source.next_frame().expect("first frame");
        let second = source.next_frame().expect("second frame");
        let third = source.next_frame().expect("third frame");

        assert_eq!(first.len(), PAL_FRAME_BYTES);
        assert_eq!(first.as_bytes(), &[0u8; PAL_FRAME_BYTES]);
        assert_eq!(second.as_bytes(), &[1u8; PAL_FRAME_BYTES]);
        assert_eq!(third.as_bytes(), &[2u8; PAL_FRAME_BYTES]);
    }

    #[test]
    fn replays_from_the_start_after_the_last_frame() {
        let mut source = MockDvSource::from_bytes(clip_of(&[7, 9]));

        source.next_frame().expect("first frame");
        source.next_frame().expect("second frame");
        let wrapped = source.next_frame().expect("loops back to the first frame");

        assert_eq!(wrapped.as_bytes(), &[7u8; PAL_FRAME_BYTES]);
    }

    #[test]
    fn yields_nothing_when_the_clip_has_no_complete_frame() {
        let mut source = MockDvSource::from_bytes(vec![0u8; PAL_FRAME_BYTES - 1]);

        assert!(source.next_frame().is_none());
    }
}
