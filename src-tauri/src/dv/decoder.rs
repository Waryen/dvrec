//! Decoding sits *above* the `DvSource` port (ADR-0002): a `DvDecoder` turns a
//! raw [`DvFrame`] into displayable pixels. [`MinimalDvDecoder`] is the matched
//! reader of the synthetic fixture layout in [`crate::dv::synth`]; a
//! full-fidelity DV decoder can replace it behind the [`super::DvDecoder`] seam
//! without touching the pipeline above.

use super::synth::{HEADER_SECTION_ID, PAL_HEIGHT, PAL_WIDTH, SYNTH_MAGIC};
use super::{DvDecoder, DvFrame};

/// A decoded RGB8 image, row-major, `pixels.len() == width * height * 3`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl RgbImage {
    /// A `width`×`height` image filled with a single color.
    pub fn solid(width: usize, height: usize, color: [u8; 3]) -> Self {
        let pixels = color
            .iter()
            .copied()
            .cycle()
            .take(width * height * 3)
            .collect();
        RgbImage {
            width,
            height,
            pixels,
        }
    }
}

/// Decodes the synthetic fixture layout: reads sequence 0's solid color and
/// paints a full PAL frame. Frames without the synthetic tag decode to black.
pub struct MinimalDvDecoder;

impl DvDecoder for MinimalDvDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        let bytes = frame.as_bytes();
        let is_synthetic =
            bytes.len() >= 7 && bytes[0] == HEADER_SECTION_ID && bytes[1..4] == SYNTH_MAGIC;
        let color = if is_synthetic {
            [bytes[4], bytes[5], bytes[6]]
        } else {
            [0, 0, 0]
        };
        RgbImage::solid(PAL_WIDTH, PAL_HEIGHT, color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::synth;

    #[test]
    fn decodes_a_synthetic_frame_to_a_solid_pal_image() {
        let color = [12, 34, 56];
        let frame = synth::encode_frame(color);

        let image = MinimalDvDecoder.decode(&frame);

        assert_eq!(image.width, 720);
        assert_eq!(image.height, 576);
        assert_eq!(image.pixels.len(), 720 * 576 * 3);
        assert!(
            image.pixels.chunks(3).all(|p| p == color),
            "every pixel should be the encoded color",
        );
    }
}
