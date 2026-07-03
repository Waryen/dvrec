//! Generator for **synthetic** DV fixtures: valid PAL/NTSC geometry (correct
//! frame size and DIF-sequence count per standard) carrying a simplified,
//! self-describing payload. It lets the whole pipeline run in CI without a
//! real WinDV capture; a real `pal-sample.dv` is a separate follow-up
//! (ADR-0002, issue #3 brief).
//!
//! ## Layout (a documented synthetic subset of DV, not full DCT video)
//!
//! A frame is `standard.dif_sequences()` sequences of
//! `DIF_BLOCKS_PER_SEQUENCE` DIF blocks of `DIF_BLOCK_BYTES` bytes. Block 0 of
//! every sequence is a DIF header block whose first byte is
//! [`HEADER_SECTION_ID`] and whose byte 3 carries the DIF-sequence-flag
//! exactly where real DV puts it, so standard sniffing works on synthetic and
//! real streams alike. The synthetic payload sits after the flag byte, in
//! sequence 0's header block:
//!
//! ```text
//! byte 0     : HEADER_SECTION_ID (0x1F)
//! bytes 1..3 : reserved (0)
//! byte 3     : DSF flag byte — bit 7 set for 625/50 (PAL), clear for NTSC
//! bytes 4..7 : SYNTH_MAGIC ("SYN") or GAP_MAGIC ("GAP", a dropout frame)
//! bytes 7..10: R, G, B      (the frame's solid color; SYN frames only)
//! ```
//!
//! [`crate::dv::decoder`] and `MockDvSource`'s gap detection are the matched
//! readers of this layout.

use std::ops::Range;

use super::{DvFrame, DSF_BYTE_OFFSET, DSF_PAL_BIT, PAL_FRAME_BYTES, VideoStandard};

pub const DIF_BLOCK_BYTES: usize = 80;
pub const DIF_BLOCKS_PER_SEQUENCE: usize = 150;
pub const DIF_SEQUENCES_PAL: usize = 12;

/// First byte of a DIF header block (block 0 of each sequence).
pub const HEADER_SECTION_ID: u8 = 0x1F;
/// Marks sequence 0's header block as a synthetic-fixture payload.
pub const SYNTH_MAGIC: [u8; 3] = *b"SYN";
/// Marks a synthetic frame as a dropout: the tape carried no usable signal
/// for this frame slot, so a source replaying it reports signal loss.
pub const GAP_MAGIC: [u8; 3] = *b"GAP";

/// Where the payload magic and color sit in sequence 0's header block.
pub const PAYLOAD_MAGIC_RANGE: Range<usize> = 4..7;
pub const PAYLOAD_COLOR_RANGE: Range<usize> = 7..10;

const SEQUENCE_BYTES: usize = DIF_BLOCKS_PER_SEQUENCE * DIF_BLOCK_BYTES;

/// One all-zero frame of the standard's size with a DIF header block (ID +
/// DSF flag) opening every sequence, ready for a payload in sequence 0.
fn frame_skeleton(standard: VideoStandard) -> Vec<u8> {
    let mut bytes = vec![0u8; standard.frame_bytes()];
    let dsf = match standard {
        VideoStandard::Pal => DSF_PAL_BIT,
        VideoStandard::Ntsc => 0,
    };
    for seq in 0..standard.dif_sequences() {
        bytes[seq * SEQUENCE_BYTES] = HEADER_SECTION_ID;
        bytes[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] = dsf;
    }
    bytes
}

/// Encodes one synthetic DV frame filled with a single solid color.
pub fn encode_frame(standard: VideoStandard, color: [u8; 3]) -> DvFrame {
    let mut bytes = frame_skeleton(standard);
    bytes[PAYLOAD_MAGIC_RANGE].copy_from_slice(&SYNTH_MAGIC);
    bytes[PAYLOAD_COLOR_RANGE].copy_from_slice(&color);
    DvFrame::new(bytes)
}

/// Encodes one synthetic dropout frame: a frame slot with no usable signal
/// (head clog, blank tape stretch), used to script signal loss in tests.
pub fn encode_dropout(standard: VideoStandard) -> DvFrame {
    let mut bytes = frame_skeleton(standard);
    bytes[PAYLOAD_MAGIC_RANGE].copy_from_slice(&GAP_MAGIC);
    DvFrame::new(bytes)
}

/// The colors of the bundled fixture clip: a short looping animation that makes
/// the preview visibly move. Both the fixture generator and the provider test
/// read this, so the committed `.dv` stays in step with what tests expect.
pub const FIXTURE_FRAMES: [[u8; 3]; 6] = [
    [0xC8, 0x28, 0x28], // red
    [0xC8, 0x80, 0x28], // orange
    [0xC8, 0xC8, 0x28], // yellow
    [0x28, 0xC8, 0x28], // green
    [0x28, 0x60, 0xC8], // blue
    [0x80, 0x28, 0xC8], // violet
];

/// Concatenates encoded frames into a `.dv` byte clip.
pub fn clip(standard: VideoStandard, colors: &[[u8; 3]]) -> Vec<u8> {
    colors
        .iter()
        .flat_map(|&color| encode_frame(standard, color).as_bytes().to_vec())
        .collect()
}

/// Builds the bundled fixture clip from [`FIXTURE_FRAMES`].
pub fn fixture_clip() -> Vec<u8> {
    clip(VideoStandard::Pal, &FIXTURE_FRAMES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::{DSF_BYTE_OFFSET, DSF_PAL_BIT, NTSC_FRAME_BYTES, VideoStandard};

    #[test]
    fn geometry_constants_match_a_pal_frame() {
        assert_eq!(
            DIF_SEQUENCES_PAL * SEQUENCE_BYTES,
            PAL_FRAME_BYTES,
            "12 DIF sequences of 12000 B must total one 144000 B PAL frame",
        );
    }

    #[test]
    fn encoded_frame_has_the_standard_size_and_a_header_block_per_sequence() {
        for (standard, frame_bytes) in [
            (VideoStandard::Pal, PAL_FRAME_BYTES),
            (VideoStandard::Ntsc, NTSC_FRAME_BYTES),
        ] {
            let frame = encode_frame(standard, [10, 20, 30]);

            assert_eq!(frame.len(), frame_bytes);
            for seq in 0..standard.dif_sequences() {
                assert_eq!(
                    frame.as_bytes()[seq * SEQUENCE_BYTES],
                    HEADER_SECTION_ID,
                    "sequence {seq} must begin with a DIF header block",
                );
            }
        }
    }

    #[test]
    fn every_header_block_declares_the_standard_via_the_dsf_flag() {
        let pal = encode_frame(VideoStandard::Pal, [0, 0, 0]);
        let ntsc = encode_frame(VideoStandard::Ntsc, [0, 0, 0]);

        for seq in 0..VideoStandard::Pal.dif_sequences() {
            assert_eq!(
                pal.as_bytes()[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] & DSF_PAL_BIT,
                DSF_PAL_BIT,
                "PAL header block {seq} must set the DSF bit",
            );
        }
        for seq in 0..VideoStandard::Ntsc.dif_sequences() {
            assert_eq!(
                ntsc.as_bytes()[seq * SEQUENCE_BYTES + DSF_BYTE_OFFSET] & DSF_PAL_BIT,
                0,
                "NTSC header block {seq} must clear the DSF bit",
            );
        }

        assert_eq!(VideoStandard::from_dsf(pal.as_bytes()), Some(VideoStandard::Pal));
        assert_eq!(VideoStandard::from_dsf(ntsc.as_bytes()), Some(VideoStandard::Ntsc));
    }

    #[test]
    fn payload_carries_the_magic_and_color_clear_of_the_dsf_byte() {
        let frame = encode_frame(VideoStandard::Pal, [1, 2, 3]);
        let bytes = frame.as_bytes();

        assert_eq!(&bytes[PAYLOAD_MAGIC_RANGE], &SYNTH_MAGIC);
        assert_eq!(&bytes[PAYLOAD_COLOR_RANGE], &[1, 2, 3]);
    }

    #[test]
    fn dropout_frames_carry_the_gap_magic_at_the_standard_size() {
        for standard in [VideoStandard::Pal, VideoStandard::Ntsc] {
            let frame = encode_dropout(standard);

            assert_eq!(frame.len(), standard.frame_bytes());
            assert_eq!(&frame.as_bytes()[PAYLOAD_MAGIC_RANGE], &GAP_MAGIC);
            assert_eq!(
                VideoStandard::from_dsf(frame.as_bytes()),
                Some(standard),
                "a dropout frame still declares its standard",
            );
        }
    }

    #[test]
    fn clip_concatenates_one_frame_per_color() {
        let bytes = clip(VideoStandard::Pal, &[[1, 2, 3], [4, 5, 6]]);

        assert_eq!(bytes.len(), 2 * PAL_FRAME_BYTES);
        assert_eq!(&bytes[PAYLOAD_COLOR_RANGE], &[1, 2, 3], "frame 0 color");
        assert_eq!(
            &bytes[PAL_FRAME_BYTES + PAYLOAD_COLOR_RANGE.start
                ..PAL_FRAME_BYTES + PAYLOAD_COLOR_RANGE.end],
            &[4, 5, 6],
            "frame 1 color",
        );
    }
}
