//! Output side of isoline: PNG/EXR encoders, channel encodings, file naming and
//! the `isoline.toml` project manifest.
//! Depends only on `isoline-core`, never on a windowing or GPU crate.

pub mod encode;
pub mod manifest;

pub use encode::{Error, Format, default_bits, display_rgba8, encode, validate_bits};
pub use manifest::{MANIFEST_NAME, Manifest, find_manifest};

/// Default output file name: `{graph}_{output}.{ext}`.
pub fn output_file_name(graph: &str, output: &str, format: Format) -> String {
    format!("{graph}_{output}.{}", format.ext())
}
