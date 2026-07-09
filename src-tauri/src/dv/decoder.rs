//! Decoding sits *above* the `DvSource` port (ADR-0002): a `DvDecoder` turns a
//! raw [`DvFrame`] into displayable pixels. Three decoders share this seam:
//! [`MinimalDvDecoder`] is the matched reader of the synthetic fixture layout
//! in [`crate::dv::synth`]; [`crate::dv::dif_video::DifDvVideoDecoder`] is the
//! full-fidelity DV25 (VLC/IDCT) decoder for real DV (issue #27); and
//! [`FullDvDecoder`] is the dispatcher the app actually wires (`lib.rs`'s
//! `run`), routing each frame to whichever of the other two matches its
//! payload so one decoder pair serves the mock source and any real adapter
//! alike.

use super::dif_video::DifDvVideoDecoder;
use super::synth::{self, HEADER_SECTION_ID, PAYLOAD_COLOR_RANGE, PAYLOAD_MAGIC_RANGE, SYNTH_MAGIC};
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

/// Whether `bytes` carries [`crate::dv::synth`]'s solid-color payload (a
/// `SYNTH_MAGIC`-tagged header, specifically — not a `GAP_MAGIC` dropout,
/// which has no color to read).
fn has_synthetic_color(bytes: &[u8]) -> bool {
    bytes.len() >= PAYLOAD_COLOR_RANGE.end
        && bytes[0] == HEADER_SECTION_ID
        && bytes[PAYLOAD_MAGIC_RANGE] == SYNTH_MAGIC
}

/// Decodes the synthetic fixture layout: reads sequence 0's solid color and
/// paints a full frame at the standard's geometry (PAL 720×576, NTSC 720×480,
/// classified by frame length). Anything else — a dropout, real DV, garbage —
/// decodes to black at its geometry, so a bad payload shows as black video,
/// not a wrongly-shaped image.
pub struct MinimalDvDecoder;

impl DvDecoder for MinimalDvDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        let standard = VideoStandard::of_frame(frame).unwrap_or(VideoStandard::Pal);
        let bytes = frame.as_bytes();
        let color = if has_synthetic_color(bytes) {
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

/// The app-wired [`DvDecoder`] (issue #27): dispatches each frame to the
/// decoder matching its payload rather than its source, so the mock source
/// (still synthetic) and any real adapter (raw DV) are served by the same
/// pair the app constructs once. A frame carrying
/// [`crate::dv::synth`]'s fixture magic — [`SYNTH_MAGIC`] or `GAP_MAGIC`,
/// [`synth::is_synthetic_frame`] — decodes via [`MinimalDvDecoder`], its
/// matched reader; everything else — real DV, dropouts on a real tape,
/// garbage — decodes via [`DifDvVideoDecoder`], the full DIF/VLC/IDCT
/// decoder. See [`crate::dv::audio::FullDvAudioDecoder`] for the audio-side
/// mirror of this same seam.
pub struct FullDvDecoder;

impl DvDecoder for FullDvDecoder {
    fn decode(&self, frame: &DvFrame) -> RgbImage {
        if synth::is_synthetic_frame(frame.as_bytes()) {
            MinimalDvDecoder.decode(frame)
        } else {
            DifDvVideoDecoder.decode(frame)
        }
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

    mod full_decoder_dispatch {
        use super::*;

        #[test]
        fn a_synthetic_frame_decodes_exactly_as_the_minimal_decoder_would() {
            let frame = synth::encode_frame(VideoStandard::Pal, [12, 34, 56]);

            assert_eq!(
                FullDvDecoder.decode(&frame),
                MinimalDvDecoder.decode(&frame),
                "a synthetic frame must take the same minimal path either way",
            );
        }

        #[test]
        fn a_reference_fixture_frame_decodes_via_the_dif_path() {
            const PAL_RED: &[u8] = include_bytes!("../../fixtures/reference-pal-red.dv");
            let frame = DvFrame::new(PAL_RED[..PAL_FRAME_BYTES].to_vec());

            let image = FullDvDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            let reds: Vec<u8> = image.pixels.iter().step_by(3).copied().collect();
            let mean_red = reds.iter().map(|&b| b as f64).sum::<f64>() / reds.len() as f64;
            assert!(
                mean_red > 200.0,
                "a real DV fixture must decode through the DIF path, not black or synthetic",
            );
        }

        #[test]
        fn a_dropout_frame_stays_black() {
            let frame = synth::encode_dropout(VideoStandard::Pal);

            let image = FullDvDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert!(image.pixels.iter().all(|&b| b == 0), "a dropout frame renders black");
        }

        #[test]
        fn a_torn_garbage_frame_stays_black_at_the_pal_fallback_geometry() {
            let frame = DvFrame::new(vec![0xAAu8; 1000]);

            let image = FullDvDecoder.decode(&frame);

            assert_eq!((image.width, image.height), (720, 576));
            assert!(image.pixels.iter().all(|&b| b == 0), "unrecognizable garbage renders black");
        }
    }
}
