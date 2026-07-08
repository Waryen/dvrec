//! Enumerates/opens a `DvSource`. Enumeration is a separate factory from the
//! port because it precedes having a source (ADR-0002). Which adapters exist
//! is a compile-time choice: `--features mock-source` bundles the
//! hardware-free fixture replayer, `--features firewire-source` the real
//! DirectShow adapter (Windows only, issue #2 spike). The features compose —
//! a build with both lists the mock next to any connected camcorder — and
//! with neither a scan finds nothing (the UI's empty state).

use super::{DvSource, DvSourceCatalog, DvSourceInfo};

#[cfg(feature = "mock-source")]
use super::mock_source::MockDvSource;

#[cfg(all(target_os = "windows", feature = "firewire-source"))]
use super::firewire;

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

impl DvSourceCatalog for DvSourceProvider {
    /// Real devices first, so the registry's "auto-select the first source"
    /// picks the camcorder over the mock when both are compiled in.
    fn scan(&self) -> Vec<DvSourceInfo> {
        #[allow(unused_mut)]
        let mut sources = Vec::new();

        #[cfg(all(target_os = "windows", feature = "firewire-source"))]
        sources.extend(firewire::enumerate());

        #[cfg(feature = "mock-source")]
        sources.push(DvSourceInfo {
            id: MOCK_SOURCE_ID.to_string(),
            name: "Mock DV source".to_string(),
            detail: "Synthetic PAL fixture".to_string(),
        });

        sources
    }

    fn open(&self, id: &str) -> Option<Box<dyn DvSource + Send>> {
        #[cfg(feature = "mock-source")]
        if id == MOCK_SOURCE_ID {
            return Some(Box::new(MockDvSource::from_bytes(BUNDLED_FIXTURE.to_vec())));
        }

        #[cfg(all(target_os = "windows", feature = "firewire-source"))]
        if let Some(source) = firewire::FirewireDvSource::open(id) {
            return Some(Box::new(source));
        }

        let _ = id;
        None
    }
}

// The mock-only assertions below assume the catalog holds exactly the mock;
// a firewire build's catalog depends on what hardware is plugged in, so the
// module stays out of that configuration.
#[cfg(all(test, feature = "mock-source", not(feature = "firewire-source")))]
mod tests {
    use super::*;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::synth::FIXTURE_FRAMES;
    use crate::dv::{DvDecoder, DvSourceCatalog};

    #[test]
    fn scan_detects_the_bundled_mock_source() {
        let sources = DvSourceProvider.scan();

        assert_eq!(
            sources.len(),
            1,
            "the mock build bundles exactly one source"
        );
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

    #[test]
    fn the_bundled_fixture_carries_its_recorded_datetime() {
        let detected = DvSourceProvider.scan();

        let mut source = DvSourceProvider
            .open(&detected[0].id)
            .expect("a detected source must open");

        let crate::dv::DvSignal::Frame(first) = source.next_signal() else {
            panic!("fixture yields a first frame");
        };
        assert_eq!(
            crate::dv::metadata::extract_recorded_datetime(&first),
            Some(crate::dv::synth::FIXTURE_RECORDED_DATETIME),
            "the regenerated fixture must carry the design doc's cassette metadata",
        );
    }
}

#[cfg(all(
    test,
    not(feature = "mock-source"),
    not(all(target_os = "windows", feature = "firewire-source"))
))]
mod tests {
    use super::*;
    use crate::dv::DvSourceCatalog;

    #[test]
    fn scan_detects_nothing_without_a_compiled_in_adapter() {
        assert!(
            DvSourceProvider.scan().is_empty(),
            "with no adapter compiled in there is nothing to detect",
        );
    }

    #[test]
    fn open_finds_no_source_to_open() {
        assert!(DvSourceProvider.open("any-id").is_none());
    }
}
