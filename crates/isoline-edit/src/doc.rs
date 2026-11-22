//! Compiling a graph's text for the edits' checks.

use isoline_lang::{Compiled, Options, compile};

/// Compile `text` for a `size`² preview, without the thumbnail program (the
/// editor's document uses its thumbnail compile).
pub fn compile_at(text: &str, size: u32) -> Compiled {
    compile(
        text,
        &Options {
            width: size,
            height: size,
            ..Options::default()
        },
    )
}
