//! Regenerates the bundled synthetic DV fixture:
//!
//! ```sh
//! cargo run --example generate_fixture
//! ```
//!
//! The output (`fixtures/synthetic-pal.dv`) is committed and loaded by the
//! `mock-source` build. A real WinDV-captured `pal-sample.dv` can replace the
//! file later with no code change (ADR-0002). Keep the palette/frame count in
//! `dv::synth::FIXTURE_FRAMES` small so the committed file stays CI-friendly.

use std::fs;
use std::path::Path;

use dvrec_lib::dv::synth;

fn main() {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/synthetic-pal.dv");
    fs::create_dir_all(out.parent().unwrap()).expect("create fixtures dir");
    let clip = synth::fixture_clip();
    fs::write(&out, &clip).expect("write fixture");
    println!("wrote {} bytes to {}", clip.len(), out.display());
}
