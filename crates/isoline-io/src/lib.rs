//! File I/O for isoline: PNG/EXR encoders, channel encodings, file naming,
//! the `isoline.toml` project manifest, and decoding image inputs.
//! Depends only on `isoline-core`, never on a windowing or GPU crate.

pub mod encode;
pub mod input;
pub mod manifest;

pub use encode::{Error, Format, default_bits, display_rgba8, encode, validate_bits};
pub use input::{FileLoader, FileStamp, image_from_bytes};
pub use manifest::{MANIFEST_NAME, Manifest, find_manifest};

/// Default output file name: `{graph}_{output}.{ext}`.
pub fn output_file_name(graph: &str, output: &str, format: Format) -> String {
    format!("{graph}_{output}.{}", format.ext())
}
