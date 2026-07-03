//! Decoding sits *above* the `DvSource` port (ADR-0002): a `DvDecoder` turns a
//! raw [`DvFrame`] into displayable pixels. [`MinimalDvDecoder`] is the matched
//! reader of the synthetic fixture layout in [`crate::dv::synth`]; a
//! full-fidelity DV decoder can replace it behind the [`super::DvDecoder`] seam
//! without touching the pipeline above.

use super::synth::{HEADER_SECTION_ID, PAYLOAD_COLOR_RANGE, PAYLOAD_MAGIC_RANGE, SYNTH_MAGIC};
use super::{DvDecoder, DvFrame, VideoStandard};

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
/// paints a full frame at the standard's geometry (PAL 720×576, NTSC 720×480,
/// classified by frame length). Frames without the synthetic tag decode to
/// black at their geometry, so a bad payload shows as black video, not a
/// wrongly-shaped image.
pub struct MinimalDvDecoder;

impl DvDecoder for MinimalDvDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        let standard = VideoStandard::of_frame(frame).unwrap_or(VideoStandard::Pal);
        let bytes = frame.as_bytes();
        let is_synthetic = bytes.len() >= PAYLOAD_COLOR_RANGE.end
            && bytes[0] == HEADER_SECTION_ID
            && bytes[PAYLOAD_MAGIC_RANGE] == SYNTH_MAGIC;
        let color = if is_synthetic {
            [
                bytes[PAYLOAD_COLOR_RANGE.start],
                bytes[PAYLOAD_COLOR_RANGE.start + 1],
                bytes[PAYLOAD_COLOR_RANGE.start + 2],
            ]
        } else {
            [0, 0, 0]
        };
        RgbImage::solid(standard.width(), standard.height(), color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::{synth, DvFrame, VideoStandard, NTSC_FRAME_BYTES, PAL_FRAME_BYTES};

    #[test]
    fn decodes_a_synthetic_pal_frame_to_a_solid_625_line_image() {
        let color = [12, 34, 56];
        let frame = synth::encode_frame(VideoStandard::Pal, color);

        let image = MinimalDvDecoder.decode(&frame);

        assert_eq!((image.width, image.height), (720, 576));
        assert_eq!(image.pixels.len(), 720 * 576 * 3);
        assert!(
            image.pixels.chunks(3).all(|p| p == color),
            "every pixel should be the encoded color",
        );
    }

    #[test]
    fn decodes_a_synthetic_ntsc_frame_to_a_solid_525_line_image() {
        let color = [65, 43, 21];
        let frame = synth::encode_frame(VideoStandard::Ntsc, color);

        let image = MinimalDvDecoder.decode(&frame);

        assert_eq!((image.width, image.height), (720, 480));
        assert_eq!(image.pixels.len(), 720 * 480 * 3);
        assert!(
            image.pixels.chunks(3).all(|p| p == color),
            "every pixel should be the encoded color",
        );
    }

    #[test]
    fn a_non_synthetic_frame_decodes_to_black_at_its_standard_geometry() {
        let pal = MinimalDvDecoder.decode(&DvFrame::new(vec![0xAA; PAL_FRAME_BYTES]));
        let ntsc = MinimalDvDecoder.decode(&DvFrame::new(vec![0xAA; NTSC_FRAME_BYTES]));

        assert_eq!((pal.width, pal.height), (720, 576));
        assert_eq!((ntsc.width, ntsc.height), (720, 480));
        assert!(pal.pixels.iter().all(|&b| b == 0), "unknown payloads render black");
        assert!(ntsc.pixels.iter().all(|&b| b == 0));
    }
}
