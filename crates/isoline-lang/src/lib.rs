//! The isoline graph language: lexer, parser, AST, diagnostics, the builtin
//! catalogue, the type checker, and lowering to the scalar IR.
//!
//! ```
//! let src = "param f = 4\nout height = perlin(uv, freq=f)";
//! let c = isoline_lang::compile(src, &isoline_lang::Options::default());
//! assert!(!c.has_errors());
//! let program = c.program.unwrap();
//! assert_eq!(program.outputs[0].name, "height");
//! ```

pub mod ast;
pub mod builtins;
pub mod check;
pub mod diag;
pub mod fmt;
pub mod lexer;
pub mod lower;
pub mod parser;

use isoline_core::{Program, Type};

pub use check::{BlockInfo, BlockInputInfo, BlockOutputInfo, ParamInfo, Wire};
pub use diag::{Diagnostic, Severity, Span, render};

/// Compile options: everything that is not in the source.
#[derive(Clone, Debug)]
pub struct Options {
    pub width: u32,
    pub height: u32,
    /// Param overrides (`--param NAME=VALUE`).
    pub params: Vec<(String, f64)>,
    /// Global seed (`--seed`).
    pub seed: i64,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            width: 1024,
            height: 1024,
            params: Vec::new(),
            seed: 0,
        }
    }
}

/// The result of compiling a graph.
#[derive(Debug)]
pub struct Compiled {
    pub file: ast::File,
    /// `None` if there were errors.
    pub program: Option<Program>,
    pub diagnostics: Vec<Diagnostic>,
    pub params: Vec<ParamInfo>,
    /// Declared outputs `(name, type)`, available even when lowering failed.
    pub outputs: Vec<(String, Type)>,
    /// Every `block` item, in source order, for the editor; available even when
    /// checking found errors (empty only after a parse error).
    pub blocks: Vec<BlockInfo>,
    pub tile: bool,
    pub seed: i64,
}

impl Compiled {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.is_error())
    }

    pub fn error_count(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.is_error()).count()
    }

    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }
}

/// Parse, check and lower `src`.
pub fn compile(src: &str, opts: &Options) -> Compiled {
    let parsed = parser::parse(src);
    let mut diagnostics = parsed.diagnostics;
    let mut out = Compiled {
        file: parsed.file,
        program: None,
        diagnostics: Vec::new(),
        params: Vec::new(),
        outputs: Vec::new(),
        blocks: Vec::new(),
        tile: true,
        seed: 0,
    };
    // Parse errors drop whole statements; checking would only cascade.
    if diagnostics.iter().any(|d| d.is_error()) {
        out.diagnostics = diagnostics;
        return out;
    }
    let (checked, check_diags) = check::check(&out.file, &opts.params);
    diagnostics.extend(check_diags);
    out.params = checked.params.clone();
    out.blocks = checked.blocks.clone();
    out.outputs = checked
        .outputs
        .iter()
        .map(|o| (o.name.clone(), o.ty))
        .collect();
    out.tile = checked.tile;
    out.seed = checked.seed;
    if !diagnostics.iter().any(|d| d.is_error()) {
        let (program, lower_diags) = lower::lower(&checked, opts.width, opts.height, opts.seed);
        diagnostics.extend(lower_diags);
        out.program = Some(program);
    }
    out.diagnostics = diagnostics;
    out
}
