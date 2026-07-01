//! Enumerates/opens a `DvSource`. Enumeration is a separate factory from the
//! port because it precedes having a source (ADR-0002). Which adapter it hands
//! back is a compile-time choice: `--features mock-source` selects the
//! hardware-free fixture replayer; the real Firewire adapter is deferred.

use super::DvSource;

#[cfg(feature = "mock-source")]
use super::mock_source::MockDvSource;

/// The bundled synthetic DV clip, replayed by the mock source. Regenerate with
/// `cargo run --example generate_fixture`; swap this file for a real capture to
/// change footage without touching code.
#[cfg(feature = "mock-source")]
static BUNDLED_FIXTURE: &[u8] = include_bytes!("../../fixtures/synthetic-pal.dv");

/// Factory that connects to a DV source.
pub struct DvSourceProvider;

impl DvSourceProvider {
    /// Connects to the configured DV source.
    #[cfg(feature = "mock-source")]
    pub fn connect() -> Box<dyn DvSource + Send> {
        Box::new(MockDvSource::from_bytes(BUNDLED_FIXTURE.to_vec()))
    }

    /// Real Firewire capture is deferred to the on-rig spike (issue #2
    /// remainder); build with `--features mock-source` until then.
    #[cfg(not(feature = "mock-source"))]
    pub fn connect() -> Box<dyn DvSource + Send> {
        unimplemented!("real DV source not implemented; build with --features mock-source")
    }
}

#[cfg(all(test, feature = "mock-source"))]
mod tests {
    use super::*;
    use crate::dv::decoder::MinimalDvDecoder;
    use crate::dv::synth::FIXTURE_FRAMES;
    use crate::dv::DvDecoder;

    #[test]
    fn connects_to_a_source_streaming_the_bundled_fixture() {
        let mut source = DvSourceProvider::connect();

        let first = source.next_frame().expect("fixture yields a first frame");
        let decoded = MinimalDvDecoder.decode(&first);
        assert_eq!(
            &decoded.pixels[0..3],
            &FIXTURE_FRAMES[0],
            "the committed fixture must decode to the declared palette",
        );

        assert!(
            source.next_frame().is_some(),
            "the fixture must keep streaming",
        );
    }
}
