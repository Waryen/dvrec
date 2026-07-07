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

/// Tag opening a [`DvFrame`] that carries **pre-decoded RGB pixels** instead of
/// DV DIF blocks. Spike scaffolding for the Firewire adapter (issue #2): the
/// DirectShow graph decodes DV in-graph with Windows' own DV codec, and the
/// adapter emits ready pixels in this envelope because [`MinimalDvDecoder`]
/// cannot decode real DV yet. A full in-Rust DV decoder retires this tag and
/// restores ADR-0002's raw-DV emission for the real adapter.
///
/// Layout: `magic (4) · width u16-LE (2) · height u16-LE (2) · RGB8 pixels`.
pub const PREDECODED_MAGIC: [u8; 4] = *b"RGB0";

/// Header bytes in front of a pre-decoded frame's pixels.
pub const PREDECODED_HEADER_BYTES: usize = 8;

/// Wraps already-decoded RGB pixels in the pre-decoded frame envelope.
pub fn encode_predecoded(image: &RgbImage) -> DvFrame {
    let mut bytes = Vec::with_capacity(PREDECODED_HEADER_BYTES + image.pixels.len());
    bytes.extend_from_slice(&PREDECODED_MAGIC);
    bytes.extend_from_slice(&(image.width as u16).to_le_bytes());
    bytes.extend_from_slice(&(image.height as u16).to_le_bytes());
    bytes.extend_from_slice(&image.pixels);
    DvFrame::new(bytes)
}

/// Unwraps a pre-decoded frame, or `None` when the envelope doesn't match.
fn decode_predecoded(bytes: &[u8]) -> Option<RgbImage> {
    if bytes.len() < PREDECODED_HEADER_BYTES || bytes[0..4] != PREDECODED_MAGIC {
        return None;
    }
    let width = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let height = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
    let pixels = &bytes[PREDECODED_HEADER_BYTES..];
    (pixels.len() == width * height * 3).then(|| RgbImage {
        width,
        height,
        pixels: pixels.to_vec(),
    })
}

/// Decodes the synthetic fixture layout: reads sequence 0's solid color and
/// paints a full frame at the standard's geometry (PAL 720×576, NTSC 720×480,
/// classified by frame length). Pre-decoded envelopes ([`PREDECODED_MAGIC`])
/// pass through as-is. Anything else decodes to black at its geometry, so a
/// bad payload shows as black video, not a wrongly-shaped image.
pub struct MinimalDvDecoder;

impl DvDecoder for MinimalDvDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        let standard = VideoStandard::of_frame(frame).unwrap_or(VideoStandard::Pal);
        let bytes = frame.as_bytes();
        if let Some(image) = decode_predecoded(bytes) {
            return image;
        }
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
    fn round_trips_a_predecoded_frame() {
        let image = RgbImage::solid(4, 2, [10, 20, 30]);

        let decoded = MinimalDvDecoder.decode(&encode_predecoded(&image));

        assert_eq!(decoded, image, "pre-decoded pixels must pass through as-is");
    }

    #[test]
    fn rejects_a_predecoded_frame_whose_size_disagrees_with_its_header() {
        let image = RgbImage::solid(4, 2, [10, 20, 30]);
        let mut bytes = encode_predecoded(&image).as_bytes().to_vec();
        bytes.truncate(bytes.len() - 3); // one pixel short of the header's claim

        let decoded = MinimalDvDecoder.decode(&DvFrame::new(bytes));

        assert_eq!(
            decoded,
            RgbImage::solid(720, 576, [0, 0, 0]),
            "a corrupt envelope falls back to the black frame, not a panic",
        );
    }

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
