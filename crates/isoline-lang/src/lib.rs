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
pub mod color;
pub mod diag;
pub mod fmt;
pub mod lexer;
pub mod lower;
pub mod outputs;
pub mod parser;
pub mod paths;

use std::path::PathBuf;
use std::sync::Arc;

use isoline_core::{ImageLoader, Program, Staged, Type};

pub use check::{BlockInfo, BlockInputInfo, BlockOutputInfo, CheckedImage, ParamInfo, Wire};
pub use diag::{Diagnostic, Severity, Span, render};

/// Compile options: everything that is not in the source.
#[derive(Clone, Debug)]
pub struct Options {
    pub width: u32,
    pub height: u32,
    /// Param overrides (`--param NAME=VALUE`), one number per component (see
    /// [`ParamInfo::value`] and [`parse_param_value`]).
    pub params: Vec<(String, Vec<f64>)>,
    /// Global seed (`--seed`).
    pub seed: i64,
    /// Where `image()` reads files from (docs/design/compiler.md).
    pub images: Images,
}

/// How a compile reads image inputs: relative paths start at `dir` (the
/// graph's folder; the current directory when `None`), and `loader` decodes
/// the files (`isoline_io::FileLoader` in the CLI and the editor). Without a
/// loader every `image()` call is an error (E0227).
#[derive(Clone, Default)]
pub struct Images {
    pub dir: Option<PathBuf>,
    pub loader: Option<Arc<dyn ImageLoader>>,
}

impl Images {
    /// Read images with `loader`, relative to `dir`.
    pub fn new(dir: Option<PathBuf>, loader: Arc<dyn ImageLoader>) -> Images {
        Images {
            dir,
            loader: Some(loader),
        }
    }
}

impl Images {
    /// Images that are never read: each path stands for a 1×1 image whose
    /// hash is that of its path and colour space. For tools that compare or
    /// inspect programs without baking them (the editor's refactors), so an
    /// `image()` call neither fails nor touches the disk.
    pub fn stub() -> Images {
        Images {
            dir: None,
            loader: Some(Arc::new(StubLoader)),
        }
    }
}

struct StubLoader;

impl ImageLoader for StubLoader {
    fn load(
        &self,
        path: &std::path::Path,
        space: Option<isoline_core::ColorSpace>,
    ) -> Result<Arc<isoline_core::ImageData>, String> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (path, space.map(|s| s.name())).hash(&mut h);
        let name = path.to_string_lossy();
        Ok(Arc::new(isoline_core::ImageData::new(
            &name,
            1,
            1,
            vec![0.0; 4],
            h.finish(),
        )))
    }
}

impl std::fmt::Debug for Images {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Images")
            .field("dir", &self.dir)
            .field("loader", &self.loader.is_some())
            .finish()
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            width: 1024,
            height: 1024,
            params: Vec::new(),
            seed: 0,
            images: Images::default(),
        }
    }
}

/// Parse a param override's text (`--param NAME=VALUE`, a manifest string)
/// into components: a number (`0.5`), `true`/`false`, comma-separated numbers
/// for a vector (`0.1,0.0`), or a colour literal (`#ffcd75`, sRGB, converted
/// to linear like a colour literal in the source). Which of these a param
/// accepts is checked against its type when compiling.
pub fn parse_param_value(text: &str) -> Result<Vec<f64>, String> {
    let t = text.trim();
    if t.starts_with('#') {
        let c = lexer::parse_color(t).ok_or_else(|| {
            format!("`{t}` is not a colour literal (use #rgb, #rgba, #rrggbb or #rrggbbaa)")
        })?;
        let mut v: Vec<f64> = c[..3]
            .iter()
            .map(|&x| f64::from(lexer::srgb_to_linear(x)))
            .collect();
        v.push(f64::from(c[3]));
        return Ok(v);
    }
    t.split(',')
        .map(|p| match p.trim() {
            "true" => Ok(1.0),
            "false" => Ok(0.0),
            p => p.parse::<f64>().map_err(|_| {
                if t.contains(',') {
                    format!("`{p}` in `{t}` is not a number")
                } else {
                    format!("`{p}` is not a number, numbers or a colour literal")
                }
            }),
        })
        .collect()
}

/// The result of compiling a graph.
#[derive(Debug)]
pub struct Compiled {
    /// The AST. After a parse error: every statement that parsed, plus an
    /// error item per broken one (`file.errors`, docs/reference/language.md).
    pub file: ast::File,
    /// `None` if there were errors. For a graph with passes this is the
    /// final stage, which reads the passes of [`Compiled::staged`]: bake
    /// that instead.
    pub program: Option<Program>,
    /// `program` with every non-structural param loaded from a uniform slot
    /// instead of folded (docs/design/compiler.md): what the GPU bakes, so a
    /// change to such a param keeps the pipeline. It computes the same
    /// values; `program` stays the canonical, bit-identical reference.
    /// `None` if there were errors. For a graph with passes, the final stage
    /// of [`Compiled::gpu_staged`].
    pub gpu_program: Option<Program>,
    /// The whole graph as a stage DAG (docs/design/passes.md): its passes,
    /// then `program` as `main`. A graph without passes has none, and
    /// `main` is exactly `program`. `None` if there were errors.
    pub staged: Option<Staged>,
    /// [`Compiled::staged`] with non-structural params as uniforms; its
    /// `main` is `gpu_program`. Every stage shares the uniform slots.
    pub gpu_staged: Option<Staged>,
    pub diagnostics: Vec<Diagnostic>,
    /// Every param; [`ParamInfo::structural`] says which ones shape the program.
    pub params: Vec<ParamInfo>,
    /// The literals the GPU's program compiles in, by span, in source order:
    /// the ones a builtin needs at compile time (an `octaves`, a `seed`, a
    /// tiled `freq`, docs/design/compiler.md). Editing one recompiles the
    /// GPU pipeline; any other literal is a uniform slot. Empty when the
    /// graph has errors.
    pub structural_literals: Vec<diag::Span>,
    /// Declared outputs `(name, type)`, available even when lowering failed.
    pub outputs: Vec<(String, Type)>,
    /// Every `block` item, in source order, for the editor; available even when
    /// checking found errors (empty only after a parse error).
    pub blocks: Vec<BlockInfo>,
    /// The type of each top-level `let`, as `(statement index, type)` in
    /// source order, so the editor can type a plain `let` node. A `let` whose
    /// value has an error is left out.
    pub let_types: Vec<(usize, Type)>,
    /// Every image input the graph reads (docs/design/compiler.md), also when
    /// one could not be read: the files to watch for changes (`isoline
    /// watch`, the editor's preview). Empty after a parse error.
    pub images: Vec<CheckedImage>,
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

    /// Does the graph have passes (more than one stage)?
    pub fn has_passes(&self) -> bool {
        self.staged.as_ref().is_some_and(|s| !s.is_single())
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
    compile_with_extra_outputs(src, opts, (0, 0), |_| Vec::new()).0
}

/// The extra program of [`compile_with_extra_outputs`], in both forms (see
/// [`Compiled::program`] and [`Compiled::gpu_program`]).
/// Each is staged: it reads the image inputs it shows (never a computed
/// pass, see [`lower::lower_lets`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Extra {
    pub program: Staged,
    pub gpu_program: Staged,
}

/// Parse, check and lower `src` like [`compile`], and also lower the block
/// outputs that `select` picks as a second program at `extra_size` (the
/// editor's node thumbnails, #14). The two share the parse and the check; the
/// main program is exactly what [`compile`] gives. The extra program is `None`
/// when there are errors or nothing was selected.
pub fn compile_with_extra_outputs(
    src: &str,
    opts: &Options,
    extra_size: (u32, u32),
    select: impl FnOnce(&[BlockInfo]) -> Vec<ExtraOutput>,
) -> (Compiled, Option<Extra>) {
    let mut extra = None;
    let parsed = parser::parse(src);
    let mut diagnostics = parsed.diagnostics;
    let mut out = Compiled {
        file: parsed.file,
        program: None,
        gpu_program: None,
        staged: None,
        gpu_staged: None,
        diagnostics: Vec::new(),
        params: Vec::new(),
        structural_literals: Vec::new(),
        outputs: Vec::new(),
        blocks: Vec::new(),
        let_types: Vec::new(),
        images: Vec::new(),
        tile: true,
        seed: 0,
    };
    // Parse errors drop whole statements; checking would only cascade.
    if diagnostics.iter().any(|d| d.is_error()) {
        out.diagnostics = diagnostics;
        return (out, extra);
    }
    let env = check::ImageEnv {
        dir: opts.images.dir.as_deref(),
        loader: opts.images.loader.as_deref(),
    };
    let (checked, check_diags) = check::check_with_images(&out.file, &opts.params, env);
    out.images = checked.images.clone();
    diagnostics.extend(check_diags);
    out.params = checked.params.clone();
    out.blocks = checked.blocks.clone();
    out.let_types = checked.let_types.clone();
    out.outputs = checked
        .outputs
        .iter()
        .map(|o| (o.name.clone(), o.ty))
        .collect();
    out.tile = checked.tile;
    out.seed = checked.seed;
    if !diagnostics.iter().any(|d| d.is_error()) {
        let (program, lower_diags) = lower::lower(&checked, opts.width, opts.height, opts.seed);
        // Lowering reports few errors (a blur radius over the limit, E0312);
        // with one, there is nothing to bake.
        let lower_failed = lower_diags.iter().any(|d| d.is_error());
        diagnostics.extend(lower_diags);
        if lower_failed {
            out.diagnostics = diagnostics;
            return (out, extra);
        }
        let lets = extra_lets(&checked, select);
        let lower::Uniform {
            main: gpu_program,
            extra: gpu_extra,
            structural_params,
            structural_literals,
        } = lower::lower_uniform(
            &checked,
            opts.width,
            opts.height,
            opts.seed,
            (!lets.is_empty()).then_some((lets.as_slice(), extra_size.0, extra_size.1)),
        );
        for (p, s) in out.params.iter_mut().zip(structural_params) {
            p.structural = s;
        }
        out.structural_literals = structural_literals.into_iter().collect();
        out.program = Some(program.main.clone());
        out.gpu_program = Some(gpu_program.main.clone());
        out.staged = Some(program);
        out.gpu_staged = Some(gpu_program);
        extra = gpu_extra.map(|gpu_program| Extra {
            program: lower::lower_lets(&checked, &lets, extra_size.0, extra_size.1, opts.seed),
            gpu_program,
        });
    }
    out.diagnostics = diagnostics;
    (out, extra)
}

/// One extra output for [`compile_with_extra_outputs`]: the value of
/// `target`, named `name` in the extra program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraOutput {
    pub name: String,
    pub target: ExtraTarget,
}

/// What an [`ExtraOutput`] shows (#14, #86). A target that does not exist
/// is skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtraTarget {
    /// Output `output` of block `block`.
    BlockOutput { block: String, output: String },
    /// The top-level `let` (or `pass` item, #79) of this name.
    Let(String),
    /// The param of this name, at its current value.
    Param(String),
    /// The `out` of this name.
    Out(String),
}

/// The values (named) of the targets `select` picks, as expressions of the
/// checked tree.
fn extra_lets(
    checked: &check::Checked,
    select: impl FnOnce(&[BlockInfo]) -> Vec<ExtraOutput>,
) -> Vec<(String, check::TExpr)> {
    let let_expr = |i: usize| {
        let e = &checked.lets[i];
        check::TExpr {
            kind: check::TKind::Let(i),
            ty: e.ty,
            span: e.span,
            konst: None,
        }
    };
    let find_let = |name: &str| checked.let_names.iter().rposition(|n| n == name);
    select(&checked.blocks)
        .into_iter()
        .filter_map(|x| {
            let e = match &x.target {
                // The checker names a block output's let `block.output`.
                ExtraTarget::BlockOutput { block, output } => {
                    let_expr(find_let(&format!("{block}.{output}"))?)
                }
                // A `pass` item is read like a `let` (#79).
                ExtraTarget::Let(name) => match find_let(name) {
                    Some(i) => let_expr(i),
                    None => {
                        let i = checked.passes.iter().rposition(|p| p.name == *name)?;
                        let p = &checked.passes[i];
                        check::TExpr {
                            kind: check::TKind::Pass(i),
                            ty: p.ty,
                            span: p.span,
                            konst: None,
                        }
                    }
                },
                ExtraTarget::Param(name) => {
                    let index = checked.params.iter().position(|p| p.name == *name)?;
                    let p = &checked.params[index];
                    check::TExpr {
                        kind: check::TKind::Param {
                            index,
                            value: p.value.clone(),
                        },
                        ty: p.ty,
                        span: p.stmt_span,
                        konst: p.ty.is_scalar().then(|| p.value[0]),
                    }
                }
                ExtraTarget::Out(name) => checked
                    .outputs
                    .iter()
                    .find(|o| o.name == *name)?
                    .value
                    .clone(),
            };
            Some((x.name, e))
        })
        .collect()
}
