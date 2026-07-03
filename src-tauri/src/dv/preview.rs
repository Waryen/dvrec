//! Preview transport: decoded frames are JPEG-encoded and pushed to the UI as
//! individual JPEG frames over a Tauri IPC `Channel`, which the webview turns
//! into per-frame blob URLs on an `<img>` (ADR-0005, superseding the MJPEG
//! design of ADR-0003 — Tauri's custom-scheme responder delivers only a single
//! finite body, so it cannot stream continuously).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use image::{codecs::jpeg::JpegEncoder, ExtendedColorType};

use super::decoder::RgbImage;
use super::{DvDecoder, DvSource};

/// Encodes a decoded frame as JPEG bytes for the preview stream.
pub fn encode_jpeg(image: &RgbImage) -> Vec<u8> {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode(
            &image.pixels,
            image.width as u32,
            image.height as u32,
            ExtendedColorType::Rgb8,
        )
        .expect("encoding an in-memory RGB8 buffer cannot fail");
    jpeg
}

/// The source → decode → JPEG stage a running preview pulls frames through.
/// The source slot is empty until one is selected (issue #4) and can be
/// swapped live, which is how the preview switches to a newly selected source.
struct Pipeline {
    source: Option<Box<dyn DvSource + Send>>,
    decoder: Box<dyn DvDecoder + Send>,
}

/// Drives the preview lifecycle. Shared (cheaply cloneable) between the
/// `start_preview`/`stop_preview` commands and the async-URI stream handler,
/// which loops `next_chunk` at real-time pace while `is_running`. Stopping
/// flips the flag so the handler's loop ends and the stream tears down.
#[derive(Clone)]
pub struct PreviewController {
    running: Arc<AtomicBool>,
    pipeline: Arc<Mutex<Pipeline>>,
}

impl PreviewController {
    /// Builds a controller with an empty source slot; frames only flow once a
    /// source is selected via [`PreviewController::set_source`].
    pub fn new(decoder: Box<dyn DvDecoder + Send>) -> Self {
        PreviewController {
            running: Arc::new(AtomicBool::new(false)),
            pipeline: Arc::new(Mutex::new(Pipeline {
                source: None,
                decoder,
            })),
        }
    }

    pub fn start(&self) {
        self.running.store(true, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Swaps the selected source into the pipeline; a running preview switches
    /// to it on the next frame.
    pub fn set_source(&self, source: Box<dyn DvSource + Send>) {
        let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        pipeline.source = Some(source);
    }

    /// Empties the source slot (the active source disappeared) and stops the
    /// preview so it doesn't sit frozen on a stale frame.
    pub fn clear_source(&self) {
        let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        pipeline.source = None;
        self.stop();
    }

    pub fn has_source(&self) -> bool {
        let pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        pipeline.source.is_some()
    }

    /// Pulls the next preview frame as JPEG bytes, or `None` when the preview
    /// is stopped, no source is selected, or the source is exhausted.
    pub fn next_jpeg(&self) -> Option<Vec<u8>> {
        if !self.is_running() {
            return None;
        }
        let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        let frame = pipeline.source.as_mut()?.next_frame()?;
        let image = pipeline.decoder.decode(&frame);
        Some(encode_jpeg(&image))
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::mock_source::MockDvSource;
    use crate::dv::synth;

    fn source_of(color: [u8; 3]) -> Box<MockDvSource> {
        Box::new(MockDvSource::from_bytes(
            synth::encode_frame(color).as_bytes().to_vec(),
        ))
    }

    fn controller() -> PreviewController {
        let controller = PreviewController::new(Box::new(MinimalDvDecoder));
        controller.set_source(source_of([1, 2, 3]));
        controller
    }

    /// Decodes a preview JPEG and returns its top-left pixel (JPEG is lossy,
    /// so callers compare with tolerance).
    fn top_left_pixel(jpeg: &[u8]) -> [u8; 3] {
        let decoded = image::load_from_memory(jpeg).expect("valid JPEG").to_rgb8();
        decoded.get_pixel(0, 0).0
    }

    fn assert_close(actual: [u8; 3], expected: [u8; 3]) {
        for (a, e) in actual.iter().zip(expected.iter()) {
            assert!(
                a.abs_diff(*e) <= 12,
                "pixel {actual:?} should be within JPEG tolerance of {expected:?}",
            );
        }
    }

    #[test]
    fn produces_nothing_without_a_source() {
        let controller = PreviewController::new(Box::new(MinimalDvDecoder));

        assert!(!controller.has_source());
        controller.start();
        assert!(
            controller.next_jpeg().is_none(),
            "a preview with no source has nothing to stream",
        );
    }

    #[test]
    fn switches_the_stream_when_the_source_is_swapped() {
        let controller = PreviewController::new(Box::new(MinimalDvDecoder));
        controller.set_source(source_of([200, 40, 40]));
        controller.start();

        let before = controller.next_jpeg().expect("frame from the first source");
        assert_close(top_left_pixel(&before), [200, 40, 40]);

        // Selecting another source swaps it in without restarting the preview.
        controller.set_source(source_of([40, 200, 40]));

        let after = controller.next_jpeg().expect("frame from the new source");
        assert_close(top_left_pixel(&after), [40, 200, 40]);
    }

    #[test]
    fn clearing_the_source_stops_the_preview() {
        let controller = controller();
        controller.start();
        controller.next_jpeg().expect("frame while a source is set");

        controller.clear_source();

        assert!(!controller.has_source());
        assert!(
            !controller.is_running(),
            "losing the source must stop the preview, not freeze it",
        );
        assert!(controller.next_jpeg().is_none());
    }

    #[test]
    fn produces_no_frames_until_started_and_none_after_stop() {
        let controller = controller();

        assert!(!controller.is_running());
        assert!(controller.next_jpeg().is_none());

        controller.start();
        assert!(controller.is_running());
        let jpeg = controller.next_jpeg().expect("a frame while running");
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "frames are JPEG (SOI marker)");

        controller.stop();
        assert!(!controller.is_running());
        assert!(
            controller.next_jpeg().is_none(),
            "stopping must tear the stream down cleanly",
        );
    }

    #[test]
    fn can_be_restarted_after_stopping() {
        let controller = controller();

        controller.start();
        controller.next_jpeg().expect("frame on first run");
        controller.stop();

        controller.start();
        assert!(
            controller.next_jpeg().is_some(),
            "preview must resume after a stop/start (UI restart)",
        );
    }


    #[test]
    fn encodes_an_rgb_image_as_a_decodable_jpeg() {
        let frame = RgbImage::solid(16, 16, [200, 100, 50]);

        let jpeg = encode_jpeg(&frame);

        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "JPEG must start with an SOI marker");
        assert_eq!(
            &jpeg[jpeg.len() - 2..],
            &[0xFF, 0xD9],
            "JPEG must end with an EOI marker",
        );
        // Round-trip through an independent decoder to confirm it is real JPEG
        // of the right size.
        let decoded = image::load_from_memory(&jpeg).expect("valid JPEG").to_rgb8();
        assert_eq!(decoded.dimensions(), (16, 16));
    }
}
