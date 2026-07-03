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
struct Pipeline {
    source: Box<dyn DvSource + Send>,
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
    pub fn new(source: Box<dyn DvSource + Send>, decoder: Box<dyn DvDecoder + Send>) -> Self {
        PreviewController {
            running: Arc::new(AtomicBool::new(false)),
            pipeline: Arc::new(Mutex::new(Pipeline { source, decoder })),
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

    /// Pulls the next preview frame as JPEG bytes, or `None` when the preview
    /// is stopped or the source is exhausted.
    pub fn next_jpeg(&self) -> Option<Vec<u8>> {
        if !self.is_running() {
            return None;
        }
        let mut pipeline = self.pipeline.lock().expect("preview pipeline poisoned");
        let frame = pipeline.source.next_frame()?;
        let image = pipeline.decoder.decode(&frame);
        Some(encode_jpeg(&image))
    }
}

/// Builds a preview controller over the bundled mock source (mock-source build).
#[cfg(feature = "mock-source")]
pub fn mock_controller() -> PreviewController {
    use super::decoder::MinimalDvDecoder;
    use super::provider::DvSourceProvider;
    use super::DvSourceCatalog;
    let source = DvSourceProvider
        .open(&DvSourceProvider.scan()[0].id)
        .expect("the mock build always bundles one source");
    PreviewController::new(source, Box::new(MinimalDvDecoder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::mock_source::MockDvSource;
    use crate::dv::synth;

    fn controller() -> PreviewController {
        let clip = synth::encode_frame([1, 2, 3]).as_bytes().to_vec();
        PreviewController::new(
            Box::new(MockDvSource::from_bytes(clip)),
            Box::new(MinimalDvDecoder),
        )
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
