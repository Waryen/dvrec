//! Generator for a **synthetic** DV fixture: valid PAL geometry (720×576,
//! 144 000 B/frame, 12 DIF sequences) carrying a simplified, self-describing
//! payload. It lets the whole pipeline run in CI without a real WinDV capture;
//! a real `pal-sample.dv` is a separate follow-up (ADR-0002, issue #3 brief).
//!
//! ## Layout (a documented synthetic subset of DV, not full DCT video)
//!
//! A frame is `DIF_SEQUENCES_PAL` sequences of `DIF_BLOCKS_PER_SEQUENCE` DIF
//! blocks of `DIF_BLOCK_BYTES` bytes. Block 0 of every sequence is a DIF header
//! block whose first byte is [`HEADER_SECTION_ID`], so a parser sees header
//! blocks at the correct cadence. The frame's solid preview color is stored in
//! sequence 0's header block, tagged with [`SYNTH_MAGIC`]:
//!
//! ```text
//! byte 0     : HEADER_SECTION_ID (0x1F)
//! bytes 1..4 : SYNTH_MAGIC  ("SYN")
//! bytes 4..7 : R, G, B      (the frame's solid color)
//! ```
//!
//! [`crate::dv::decoder`] is the matched reader of this layout.

use super::{DvFrame, PAL_FRAME_BYTES};

pub const DIF_BLOCK_BYTES: usize = 80;
pub const DIF_BLOCKS_PER_SEQUENCE: usize = 150;
pub const DIF_SEQUENCES_PAL: usize = 12;

/// Decoded PAL frame geometry.
pub const PAL_WIDTH: usize = 720;
pub const PAL_HEIGHT: usize = 576;

/// First byte of a DIF header block (block 0 of each sequence).
pub const HEADER_SECTION_ID: u8 = 0x1F;
/// Marks sequence 0's header block as a synthetic-fixture payload.
pub const SYNTH_MAGIC: [u8; 3] = *b"SYN";

const SEQUENCE_BYTES: usize = DIF_BLOCKS_PER_SEQUENCE * DIF_BLOCK_BYTES;

/// Encodes one synthetic DV frame filled with a single solid color.
pub fn encode_frame(color: [u8; 3]) -> DvFrame {
    let mut bytes = vec![0u8; PAL_FRAME_BYTES];

    // A DIF header block opens every sequence, at the correct cadence.
    for seq in 0..DIF_SEQUENCES_PAL {
        bytes[seq * SEQUENCE_BYTES] = HEADER_SECTION_ID;
    }

    // Sequence 0's header block carries the synthetic payload: magic + color.
    bytes[1..4].copy_from_slice(&SYNTH_MAGIC);
    bytes[4..7].copy_from_slice(&color);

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
pub fn clip(colors: &[[u8; 3]]) -> Vec<u8> {
    colors
        .iter()
        .flat_map(|&color| encode_frame(color).as_bytes().to_vec())
        .collect()
}

/// Builds the bundled fixture clip from [`FIXTURE_FRAMES`].
pub fn fixture_clip() -> Vec<u8> {
    clip(&FIXTURE_FRAMES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_constants_match_a_pal_frame() {
        assert_eq!(
            DIF_SEQUENCES_PAL * SEQUENCE_BYTES,
            PAL_FRAME_BYTES,
            "12 DIF sequences of 12000 B must total one 144000 B PAL frame",
        );
    }

    #[test]
    fn clip_concatenates_one_pal_frame_per_color() {
        let bytes = clip(&[[1, 2, 3], [4, 5, 6]]);

        assert_eq!(bytes.len(), 2 * PAL_FRAME_BYTES);
        assert_eq!(&bytes[4..7], &[1, 2, 3], "frame 0 color");
        assert_eq!(
            &bytes[PAL_FRAME_BYTES + 4..PAL_FRAME_BYTES + 7],
            &[4, 5, 6],
            "frame 1 color",
        );
    }

    #[test]
    fn encoded_frame_has_pal_size_and_a_header_block_per_sequence() {
        let frame = encode_frame([10, 20, 30]);

        assert_eq!(frame.len(), PAL_FRAME_BYTES);
        for seq in 0..DIF_SEQUENCES_PAL {
            assert_eq!(
                frame.as_bytes()[seq * SEQUENCE_BYTES],
                HEADER_SECTION_ID,
                "sequence {seq} must begin with a DIF header block",
            );
        }
    }
}
