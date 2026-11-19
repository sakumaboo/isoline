//! Output side of isoline: PNG/EXR encoders, channel encodings and file naming.
//! Depends only on `isoline-core`, never on a windowing or GPU crate.

pub mod encode;

pub use encode::{Error, Format, default_bits, encode, validate_bits};

/// Default output file name: `{graph}_{output}.{ext}`.
pub fn output_file_name(graph: &str, output: &str, format: Format) -> String {
    format!("{graph}_{output}.{}", format.ext())
}
