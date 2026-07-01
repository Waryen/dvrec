//! DV capture pipeline: the `DvSource` port and the pieces that sit above it
//! (decode, preview transport). See `docs/adr/0002-*` and `docs/adr/0003-*`.

pub mod decoder;
pub mod mock_source;
pub mod preview;
pub mod provider;
pub mod synth;

/// Bytes in one PAL DV frame (25 Mbps, 25 fps): 10 DIF sequences of 150 blocks
/// of 80 bytes each. This is the unit `MockDvSource` slices a `.dv` clip into.
pub const PAL_FRAME_BYTES: usize = 144_000;

/// One DV-encoded video frame as raw DIF blocks, as emitted by a `DvSource`
/// before decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DvFrame(Vec<u8>);

impl DvFrame {
    pub fn new(bytes: Vec<u8>) -> Self {
        DvFrame(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The backend abstraction over a connected DV device: it emits raw DV frames.
/// (Transport control and cassette metadata are out of scope for issue #3.)
pub trait DvSource {
    /// Returns the next raw DV frame in the stream, or `None` when exhausted.
    fn next_frame(&mut self) -> Option<DvFrame>;
}

/// Turns a raw [`DvFrame`] into displayable pixels. Decoding is a stage *above*
/// the [`DvSource`] port (ADR-0002); this seam lets a full DV decoder replace
/// the minimal one without changing the pipeline.
pub trait DvDecoder {
    fn decode(&self, frame: &DvFrame) -> decoder::RgbImage;
}
