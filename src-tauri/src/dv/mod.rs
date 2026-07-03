//! DV capture pipeline: the `DvSource` port and the pieces that sit above it
//! (decode, preview transport). See `docs/adr/0002-*` and `docs/adr/0003-*`.

pub mod decoder;
#[cfg(all(target_os = "windows", feature = "firewire-source"))]
pub mod firewire;
pub mod mock_source;
pub mod preview;
pub mod provider;
pub mod sources;
pub mod synth;

/// Helpers shared by the dv test modules: solid-color mock sources and
/// pixel-level assertions on preview JPEGs.
#[cfg(test)]
pub(crate) mod test_support {
    use super::mock_source::MockDvSource;
    use super::synth;

    /// A mock source replaying a single solid-color synthetic frame.
    pub fn source_of(color: [u8; 3]) -> Box<MockDvSource> {
        Box::new(MockDvSource::from_bytes(
            synth::encode_frame(color).as_bytes().to_vec(),
        ))
    }

    /// Decodes a preview JPEG and returns its top-left pixel (JPEG is lossy,
    /// so callers compare with tolerance).
    pub fn top_left_pixel(jpeg: &[u8]) -> [u8; 3] {
        let decoded = image::load_from_memory(jpeg).expect("valid JPEG").to_rgb8();
        decoded.get_pixel(0, 0).0
    }

    pub fn assert_close(actual: [u8; 3], expected: [u8; 3]) {
        for (a, e) in actual.iter().zip(expected.iter()) {
            assert!(
                a.abs_diff(*e) <= 12,
                "pixel {actual:?} should be within JPEG tolerance of {expected:?}",
            );
        }
    }
}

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

/// Identity of an enumerable DV source, as shown in the UI's source list.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct DvSourceInfo {
    /// Stable handle used to open/select the source.
    pub id: String,
    /// Primary label (e.g. the device name).
    pub name: String,
    /// Secondary label (e.g. bus / adapter kind).
    pub detail: String,
}

/// The enumeration side of the port (ADR-0002): lists the DV sources currently
/// available and opens one by id. Enumeration precedes having a source, so it
/// lives in a factory rather than on [`DvSource`] itself.
pub trait DvSourceCatalog: Send {
    /// Enumerates the DV sources available right now.
    fn scan(&self) -> Vec<DvSourceInfo>;

    /// Opens the source with the given id, or `None` when it is not
    /// (or no longer) available.
    fn open(&self, id: &str) -> Option<Box<dyn DvSource + Send>>;
}

/// Turns a raw [`DvFrame`] into displayable pixels. Decoding is a stage *above*
/// the [`DvSource`] port (ADR-0002); this seam lets a full DV decoder replace
/// the minimal one without changing the pipeline.
pub trait DvDecoder {
    fn decode(&self, frame: &DvFrame) -> decoder::RgbImage;
}
