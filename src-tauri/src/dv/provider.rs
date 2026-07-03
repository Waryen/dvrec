//! Enumerates/opens a `DvSource`. Enumeration is a separate factory from the
//! port because it precedes having a source (ADR-0002). Which adapters exist
//! is a compile-time choice: `--features mock-source` bundles the
//! hardware-free fixture replayer; the real Firewire adapter is deferred, so
//! without the feature a scan finds nothing (the UI's empty state).

use super::{DvSource, DvSourceCatalog, DvSourceInfo};

#[cfg(feature = "mock-source")]
use super::mock_source::MockDvSource;

/// The bundled synthetic DV clip, replayed by the mock source. Regenerate with
/// `cargo run --example generate_fixture`; swap this file for a real capture to
/// change footage without touching code.
#[cfg(feature = "mock-source")]
static BUNDLED_FIXTURE: &[u8] = include_bytes!("../../fixtures/synthetic-pal.dv");

/// Id of the bundled mock source within this provider's catalog.
#[cfg(feature = "mock-source")]
const MOCK_SOURCE_ID: &str = "mock-fixture";

/// The production [`DvSourceCatalog`]: enumerates the adapters compiled into
/// this build.
pub struct DvSourceProvider;

#[cfg(feature = "mock-source")]
impl DvSourceCatalog for DvSourceProvider {
    fn scan(&self) -> Vec<DvSourceInfo> {
        vec![DvSourceInfo {
            id: MOCK_SOURCE_ID.to_string(),
            name: "Mock DV source".to_string(),
            detail: "Synthetic PAL fixture".to_string(),
        }]
    }

    fn open(&self, id: &str) -> Option<Box<dyn DvSource + Send>> {
        (id == MOCK_SOURCE_ID)
            .then(|| Box::new(MockDvSource::from_bytes(BUNDLED_FIXTURE.to_vec())) as _)
    }
}

/// Real Firewire enumeration is deferred to the on-rig spike (issue #2
/// remainder); until it lands, a build without `mock-source` detects nothing.
#[cfg(not(feature = "mock-source"))]
impl DvSourceCatalog for DvSourceProvider {
    fn scan(&self) -> Vec<DvSourceInfo> {
        Vec::new()
    }

    fn open(&self, _id: &str) -> Option<Box<dyn DvSource + Send>> {
        None
    }
}

#[cfg(all(test, feature = "mock-source"))]
mod tests {
    use super::*;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::synth::FIXTURE_FRAMES;
    use crate::dv::{DvDecoder, DvSourceCatalog};

    #[test]
    fn scan_detects_the_bundled_mock_source() {
        let sources = DvSourceProvider.scan();

        assert_eq!(sources.len(), 1, "the mock build bundles exactly one source");
        assert_eq!(sources[0].id, "mock-fixture");
        assert_eq!(sources[0].name, "Mock DV source");
        assert_eq!(sources[0].detail, "Synthetic PAL fixture");
    }

    #[test]
    fn opens_a_detected_source_streaming_the_bundled_fixture() {
        let detected = DvSourceProvider.scan();

        let mut source = DvSourceProvider
            .open(&detected[0].id)
            .expect("a detected source must open");

        let crate::dv::DvSignal::Frame(first) = source.next_signal() else {
            panic!("fixture yields a first frame");
        };
        let decoded = MinimalDvDecoder.decode(&first);
        assert_eq!(
            &decoded.pixels[0..3],
            &FIXTURE_FRAMES[0],
            "the committed fixture must decode to the declared palette",
        );

        assert!(
            matches!(source.next_signal(), crate::dv::DvSignal::Frame(_)),
            "the fixture must keep streaming",
        );
    }

    #[test]
    fn open_rejects_an_unknown_id() {
        assert!(DvSourceProvider.open("not-a-source").is_none());
    }
}

#[cfg(all(test, not(feature = "mock-source")))]
mod tests {
    use super::*;
    use crate::dv::DvSourceCatalog;

    #[test]
    fn scan_detects_nothing_until_the_real_adapter_lands() {
        assert!(
            DvSourceProvider.scan().is_empty(),
            "without the real Firewire adapter there is nothing to detect",
        );
    }

    #[test]
    fn open_finds_no_source_to_open() {
        assert!(DvSourceProvider.open("any-id").is_none());
    }
}
