//! `isoline build`: compile, bake and write graphs.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use isoline_core::{Baked, BakedOutput, PassKind, Staged};
use isoline_gpu::Gpu;
use isoline_io::manifest::{self, Manifest};
use isoline_io::{Format, encode, output_file_name, validate_bits};
use serde_json::json;

use isoline_lang::ast::{self, StmtKind};
use isoline_lang::{BlockInfo, ExtraOutput, ExtraTarget, outputs};

use super::{collect_graphs, display_path, load_with_extra, stamp};
use crate::term::{MessageFormat, Term, fmt_ms};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum Backend {
    /// GPU if an adapter is available, else CPU
    #[default]
    Auto,
    /// Deterministic reference backend (bit-identical everywhere)
    Cpu,
    /// Headless wgpu compute
    Gpu,
}

impl Backend {
    /// The manifest's `backend` value: `cpu`, `gpu`, anything else `auto`.
    pub fn from_name(s: &str) -> Backend {
        match s {
            "cpu" => Backend::Cpu,
            "gpu" => Backend::Gpu,
            _ => Backend::Auto,
        }
    }

    /// The name `from_name` and `--backend` read.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Auto => "auto",
            Backend::Cpu => "cpu",
            Backend::Gpu => "gpu",
        }
    }
}

#[derive(clap::Args, Clone, Debug, Default)]
pub struct BuildArgs {
    /// Graph files or directories (default: every target in the nearest isoline.toml)
    pub paths: Vec<PathBuf>,
    /// Output size: N or WxH (outputs with their own `#[size]` keep it)
    #[arg(long, value_parser = crate::parse_size)]
    pub size: Option<(u32, u32)>,
    /// Multiply every output's size by this, keeping their ratios: 0.25,
    /// 0.5, 2, 4, or any factor such as 1/3 (default 1)
    #[arg(long, value_parser = parse_scale)]
    pub scale: Option<f64>,
    /// Output directory (default: the manifest's out_dir, or ./out)
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Which backend bakes: auto (the GPU when there is one, else the CPU),
    /// cpu or gpu
    #[arg(long, value_enum)]
    pub backend: Option<Backend>,
    /// Image format (default: the manifest's, else png)
    #[arg(
        long,
        value_parser = clap::builder::TypedValueParser::map(
            clap::builder::PossibleValuesParser::new(["png", "exr"]),
            |s: String| parse_format(&s).expect("a listed format"),
        ),
    )]
    pub format: Option<Format>,
    /// Bits per channel: 8|16 for PNG, 16|32 for EXR (default depends on output type)
    #[arg(long)]
    pub bits: Option<u8>,
    /// Bake only these (comma-separated): outputs, or any top-level `let`,
    /// param or block output (`terrain.height`)
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    /// Use this manifest instead of searching for isoline.toml
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Bake even if the outputs are up to date
    #[arg(long)]
    pub force: bool,
    /// Also write `NAME.tiled.png`, each output repeated N×M times (N or
    /// NxM, up to 16), to check seams by eye
    #[arg(long, value_name = "NxM", value_parser = parse_tile)]
    pub tile: Option<(u32, u32)>,
    #[command(flatten)]
    pub compile: CompileArgs,
    #[arg(long, value_enum, default_value_t)]
    pub message_format: MessageFormat,
}

/// `--scale`: a positive factor, as a number (`0.5`, `2`) or a fraction
/// (`1/4`), at most 16.
pub fn parse_scale(s: &str) -> Result<f64, String> {
    let t = s.trim().trim_start_matches(['x', 'X', '×']);
    let v = match t.split_once('/') {
        Some((a, b)) => a
            .trim()
            .parse::<f64>()
            .ok()
            .zip(b.trim().parse::<f64>().ok())
            .map(|(a, b)| a / b),
        None => t.parse::<f64>().ok(),
    };
    v.filter(|v| v.is_finite() && *v > 0.0 && *v <= 16.0)
        .ok_or_else(|| {
            format!("invalid scale `{s}` (expected a factor such as 0.5, 2 or 1/4, up to 16)")
        })
}

/// `--tile`: `N` or `NxM`, each 1..=16.
pub fn parse_tile(s: &str) -> Result<(u32, u32), String> {
    let (n, m) =
        crate::parse_size(s).map_err(|_| format!("invalid tile `{s}` (expected N or NxM)"))?;
    if n > MAX_TILE || m > MAX_TILE {
        return Err(format!(
            "invalid tile `{s}` (at most {MAX_TILE}x{MAX_TILE})"
        ));
    }
    Ok((n, m))
}

/// The most repeats `--tile` takes per side.
pub const MAX_TILE: u32 = 16;

pub fn parse_format(s: &str) -> Result<Format, String> {
    Format::from_name(s).ok_or_else(|| format!("unknown format `{s}` (expected png or exr)"))
}

/// Per-output overrides (from the manifest).
#[derive(Clone, Debug, Default)]
pub struct OutputSpec {
    pub format: Option<Format>,
    pub bits: Option<u8>,
    pub file: Option<String>,
    /// Its size, over the graph's `#[size]` (#215).
    pub size: Option<(u32, u32)>,
}

/// One graph to bake, with all settings resolved.
#[derive(Clone, Debug)]
pub struct Target {
    pub graph: PathBuf,
    /// The bake size: of every output without a size of its own.
    pub size: (u32, u32),
    /// The export multiplier, applied to every output's size (#215).
    pub scale: f64,
    pub out_dir: PathBuf,
    pub backend: Backend,
    pub format: Format,
    pub bits: Option<u8>,
    pub seed: Option<i64>,
    pub params: Vec<(String, Vec<f64>)>,
    pub only: Vec<String>,
    pub outputs: BTreeMap<String, OutputSpec>,
    /// Ignore the stamp file and always bake.
    pub force: bool,
    /// Also write each output repeated N×M times as `NAME.tiled.png` (#100).
    pub tile: Option<(u32, u32)>,
}

/// Locate the manifest: `--manifest`, else search upwards from the current directory.
pub fn find_manifest(explicit: Option<&Path>) -> Result<Option<Manifest>, String> {
    let path = match explicit {
        Some(p) => Some(p.to_path_buf()),
        None => std::env::current_dir()
            .ok()
            .and_then(|d| manifest::find_manifest(&d)),
    };
    match path {
        Some(p) => Manifest::load(&p).map(Some).map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

/// A target's `params` as overrides: a number or boolean, an array of numbers
/// for a vector (`offset = [0.1, 0.0]`), or a string in `--param` syntax
/// (`tint = "#ffcd75"`, `offset = "0.1,0.0"`).
fn manifest_params(t: &manifest::Target) -> Result<Vec<(String, Vec<f64>)>, String> {
    t.params
        .iter()
        .map(|(k, v)| {
            let v = match v {
                manifest::ParamValue::Text(s) => isoline_lang::parse_param_value(s),
                v => v
                    .numbers()
                    .ok_or_else(|| "an array may only hold numbers".to_string()),
            };
            v.map(|v| (k.clone(), v))
                .map_err(|e| format!("manifest param `{k}` of `{}`: {e}", t.graph))
        })
        .collect()
}

/// Resolve the targets to build: explicit paths (with manifest defaults), or
/// every manifest target. CLI flags override manifest values.
pub fn resolve_targets(
    args: &BuildArgs,
    m: Option<&Manifest>,
) -> Result<Vec<Target>, (u8, String)> {
    for t in m.iter().flat_map(|m| &m.targets) {
        manifest_params(t).map_err(|e| (EXIT_USAGE, e))?;
    }
    let fmt = |s: &Option<String>| s.as_deref().and_then(Format::from_name);
    let defaults = m.map(|m| m.defaults.clone()).unwrap_or_default();
    let base = |mt: Option<&manifest::Target>, graph: PathBuf| Target {
        size: args
            .size
            .or(mt.and_then(|t| t.size).map(|s| s.get()))
            .or(defaults.size.map(|s| s.get()))
            .unwrap_or((1024, 1024)),
        scale: args.scale.unwrap_or(1.0),
        out_dir: args
            .out
            .clone()
            .or_else(|| m.map(|m| m.out_dir(mt)))
            .unwrap_or_else(|| PathBuf::from("out")),
        backend: args
            .backend
            .or(mt
                .and_then(|t| t.backend.as_deref())
                .map(Backend::from_name))
            .or(defaults.backend.as_deref().map(Backend::from_name))
            .unwrap_or_default(),
        format: args
            .format
            .or(mt.and_then(|t| fmt(&t.format)))
            .or(fmt(&defaults.format))
            .unwrap_or(Format::Png),
        bits: args.bits.or(mt.and_then(|t| t.bits)).or(defaults.bits),
        seed: args.compile.seed.or(defaults.seed),
        params: mt.and_then(|t| manifest_params(t).ok()).unwrap_or_default(),
        only: if args.only.is_empty() {
            mt.map(|t| t.only.clone()).unwrap_or_default()
        } else {
            args.only.clone()
        },
        outputs: mt
            .map(|t| {
                t.outputs
                    .iter()
                    .map(|(k, o)| {
                        (
                            k.clone(),
                            OutputSpec {
                                format: fmt(&o.format),
                                bits: o.bits,
                                file: o.file.clone(),
                                size: o.size.map(|s| s.get()),
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        force: args.force,
        tile: args.tile,
        graph,
    };
    if args.paths.is_empty() {
        let Some(m) = m else {
            return Err((
                EXIT_USAGE,
                "nothing to build: pass .isoline files or directories, or run inside a project with an isoline.toml (see `isoline init`)".into(),
            ));
        };
        if m.targets.is_empty() {
            return Err((EXIT_USAGE, "the manifest has no [[target]] entries".into()));
        }
        return Ok(m
            .targets
            .iter()
            .map(|t| base(Some(t), m.graph_path(t)))
            .collect());
    }
    let files = collect_graphs(&args.paths).map_err(|e| (EXIT_IO, e))?;
    if files.is_empty() {
        return Err((EXIT_USAGE, "no .isoline files found".into()));
    }
    // A graph the manifest has a target for is baked as that target (#141):
    // its file names, size, params and folder, under the flags given here,
    // so `isoline build FILE` and `isoline build` write the same files.
    // Other graphs get the `[defaults]`.
    Ok(files
        .into_iter()
        .flat_map(|f| {
            let mine = m.map(|m| m.targets_for(&f)).unwrap_or_default();
            if mine.is_empty() {
                vec![base(None, f)]
            } else {
                mine.into_iter().map(|t| base(Some(t), f.clone())).collect()
            }
        })
        .collect())
}

pub fn run(args: &BuildArgs) -> u8 {
    let term = Term::new(args.message_format);
    let m = match find_manifest(args.manifest.as_deref()) {
        Ok(m) => m,
        Err(e) => {
            term.verb("error", e);
            return EXIT_USAGE;
        }
    };
    let targets = match resolve_targets(args, m.as_ref()) {
        Ok(t) => t,
        Err((code, msg)) => {
            term.verb("error", msg);
            return code;
        }
    };
    let baker = Baker::default();
    build_targets(&term, &baker, &targets, &args.compile)
}

/// Bakes programs, on the process's shared GPU device ([`Gpu::shared`],
/// docs/design/backends.md), opened lazily when a target first asks for it. A
/// `watch` or `mcp` process that makes a `Baker` per build still opens the
/// device once.
#[derive(Default)]
pub struct Baker {
    gpu: OnceCell<Result<Gpu, String>>,
    /// Pipelines this baker's bakes compiled (their cache misses).
    created: std::cell::Cell<usize>,
    warned: std::cell::Cell<bool>,
    /// The image files each graph read when it was last compiled, for
    /// `watch` (docs/design/compiler.md).
    images: std::cell::RefCell<BTreeMap<PathBuf, Vec<PathBuf>>>,
}

impl Baker {
    /// The image files (also missing ones) each graph built so far reads,
    /// by graph path as the target names it.
    pub fn image_deps(&self) -> BTreeMap<PathBuf, Vec<PathBuf>> {
        self.images.borrow().clone()
    }

    fn record_images(&self, graph: &Path, images: &[isoline_lang::CheckedImage]) {
        let mut paths: Vec<PathBuf> = images.iter().map(|i| i.path.clone()).collect();
        paths.dedup();
        self.images.borrow_mut().insert(graph.to_path_buf(), paths);
    }

    fn gpu(&self, term: &Term) -> Result<&Gpu, &str> {
        self.gpu
            .get_or_init(|| {
                let t = Instant::now();
                let g = Gpu::shared().map_err(|e| e.to_string());
                if let Ok(g) = &g {
                    let i = g.info();
                    let opened = t.elapsed();
                    term.verb(
                        "gpu",
                        format!(
                            "{}  {}",
                            gpu_summary(&i),
                            term.dim(&format!("(opened in {})", fmt_ms(opened)))
                        ),
                    );
                    term.emit(json!({
                        "type": "gpu", "adapter": i.adapter, "backend": i.backend,
                        "device_type": i.device_type, "driver": i.driver,
                        "software": i.software, "shader_compiler": i.shader_compiler,
                        "chosen_by": i.chosen_by,
                        "open_ms": opened.as_secs_f64() * 1e3,
                    }));
                }
                g
            })
            .as_ref()
            .map_err(|e| e.as_str())
    }

    /// GPU pipelines this baker's bakes created (0 when none ran on the
    /// GPU). Targets whose programs differ only in non-structural params
    /// share one (docs/design/backends.md); a pipeline already in the shared
    /// device's cache (an earlier build in this process) is not created
    /// again.
    pub fn pipelines_created(&self) -> usize {
        self.created.get()
    }

    fn bake_gpu(
        &self,
        g: &Gpu,
        gpu_program: &Staged,
        size: (u32, u32),
    ) -> Result<(Baked, &'static str), String> {
        let (b, t) = g
            .bake_staged_timed(gpu_program, size.0, size.1)
            .map_err(|e| e.to_string())?;
        self.created
            .set(self.created.get() + t.cache_misses as usize);
        Ok((b, "gpu"))
    }

    /// Bake on the requested backend; returns the result and the backend
    /// used. The CPU bakes `program`, the GPU `gpu_program`: the same graph
    /// with its non-structural params as uniforms ([`isoline_lang::Compiled`]).
    /// A graph with passes runs its stages on either backend (docs/design/passes.md);
    /// one without bakes exactly as a single program.
    pub fn bake(
        &self,
        term: &Term,
        program: &Staged,
        gpu_program: &Staged,
        size: (u32, u32),
        backend: Backend,
    ) -> Result<(Baked, &'static str), String> {
        let cpu = || isoline_cpu::bake_staged(program, size.0, size.1);
        match backend {
            Backend::Cpu => Ok((cpu(), "cpu")),
            Backend::Gpu => {
                let g = self.gpu(term).map_err(|e| e.to_string())?;
                self.bake_gpu(g, gpu_program, size)
            }
            Backend::Auto => match self.gpu(term) {
                Ok(g) => self.bake_gpu(g, gpu_program, size),
                Err(e) => {
                    if !self.warned.replace(true) {
                        term.verb("note", format!("{e}; using the CPU backend"));
                    }
                    Ok((cpu(), "cpu"))
                }
            },
        }
    }
}

/// `NVIDIA GeForce RTX 4060 (DX12 · FXC · WGPU_BACKEND=dx12)`: the adapter,
/// its backend, DX12's shader compiler, and what chose it unless isoline's
/// default ranking did (docs/design/backends.md#choosing-an-adapter).
fn gpu_summary(i: &isoline_gpu::GpuInfo) -> String {
    let mut parts = vec![i.backend.to_string()];
    parts.extend(i.shader_compiler.clone());
    if i.chosen_by != "default" {
        parts.push(i.chosen_by.clone());
    }
    format!("{} ({})", i.adapter, parts.join(" · "))
}

/// Bake every target; returns the process exit code.
pub fn build_targets(term: &Term, baker: &Baker, targets: &[Target], compile: &CompileArgs) -> u8 {
    let mut worst = 0u8;
    let mut stats = Stats::default();
    let t0 = Instant::now();
    for t in targets {
        let code = build_one(term, baker, t, compile, &mut stats);
        worst = worst.max(code);
    }
    let ok = worst == 0;
    term.emit(json!({
        "type": "build-finished", "success": ok,
        "files": stats.written, "fresh_graphs": stats.fresh,
        "gpu_pipelines": baker.pipelines_created(),
    }));
    if targets.len() > 1 || !ok {
        let mut msg = format!("{} graph(s) · {} file(s)", targets.len(), stats.written);
        if stats.fresh > 0 {
            msg.push_str(&format!(" · {} up to date", stats.fresh));
        }
        msg.push_str(&format!(
            " {}",
            term.dim(&format!("({})", fmt_ms(t0.elapsed())))
        ));
        term.verb(if ok { "finished" } else { "error" }, msg);
    }
    worst
}

#[derive(Default)]
struct Stats {
    /// Files written (or confirmed unchanged) by a bake.
    written: usize,
    /// Graphs skipped because their stamp was current.
    fresh: usize,
}

/// One program `build_one` bakes, and its size.
struct Bake {
    program: Staged,
    gpu: Staged,
    size: (u32, u32),
}

/// `graph` compiled for a bake of `size` (an output's own size, #215):
/// `texel` is compiled in. Diagnostics were already printed at the bake
/// size.
fn compile_at(
    graph: &Path,
    args: &CompileArgs,
    size: (u32, u32),
    params: &[(String, Vec<f64>)],
) -> Result<(Staged, Staged), String> {
    let src = std::fs::read_to_string(graph).map_err(|e| e.to_string())?;
    staged_at(&src, Some(graph), args, size, params)
}

/// [`compile_at`] for source text in hand (`check --live`).
pub fn staged_at(
    src: &str,
    graph: Option<&Path>,
    args: &CompileArgs,
    size: (u32, u32),
    params: &[(String, Vec<f64>)],
) -> Result<(Staged, Staged), String> {
    let c = isoline_lang::compile(src, &super::options(graph, args, size, params));
    let errors = c.error_count();
    match (c.staged, c.gpu_staged) {
        (Some(p), Some(g)) => Ok((p, g)),
        _ => Err(format!("{errors} error(s), not baked")),
    }
}

/// One file a target produces.
struct Planned {
    /// Index of the program (in `build_one`'s bakes) that makes it.
    bake: usize,
    output: String,
    ty: isoline_core::Type,
    path: PathBuf,
    format: Format,
    bits: Option<u8>,
    /// Where its `--tile` sheet goes, when asked for.
    tiled: Option<PathBuf>,
}

/// What a `--only` name bakes (#100).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The `out` of this (bare) name: an output of the graph's program.
    Out(String),
    /// A `let`, a param or a block output: an output of the extra program
    /// ([`isoline_lang::compile_with_extra_outputs`]).
    Value(ExtraTarget),
}

/// The prefixes that say which kind of item a `--only` name is, for when an
/// `out`, a `let` and a param share a name: `out:height`, `let:height`,
/// `param:height`.
pub const ONLY_PREFIXES: [&str; 3] = ["out", "let", "param"];

/// What `name` in `--only` names in a graph. With a prefix (`let:NAME`,
/// [`ONLY_PREFIXES`]) only that kind is looked up. Without one: an `out`
/// first, then a block output (`terrain.height`, or a block with one output
/// by its own name), a top-level `let`, a param. `None` when it names none
/// of these.
pub fn pick(name: &str, file: &ast::File, blocks: &[BlockInfo]) -> Option<Pick> {
    let has = |k: StmtKind, name: &str| {
        file.stmts
            .iter()
            .any(|s| s.kind == k && s.name.name == name)
    };
    if let Some((prefix, bare)) = name.split_once(':') {
        let (kind, pick) = match prefix {
            "out" => (StmtKind::Out, Pick::Out(bare.to_string())),
            "let" => (
                StmtKind::Let,
                Pick::Value(ExtraTarget::Let(bare.to_string())),
            ),
            "param" => (
                StmtKind::Param,
                Pick::Value(ExtraTarget::Param(bare.to_string())),
            ),
            _ => return None,
        };
        return has(kind, bare).then_some(pick);
    }
    let block_output = |block: &str, output: &str| {
        Pick::Value(ExtraTarget::BlockOutput {
            block: block.to_string(),
            output: output.to_string(),
        })
    };
    if has(StmtKind::Out, name) {
        return Some(Pick::Out(name.to_string()));
    }
    if let Some((block, output)) = name.split_once('.') {
        let b = blocks.iter().find(|b| b.name == block)?;
        return b
            .outputs
            .iter()
            .any(|o| o.name == output)
            .then(|| block_output(block, output));
    }
    if let Some(b) = blocks.iter().find(|b| b.name == name) {
        return match b.outputs.as_slice() {
            [o] => Some(block_output(name, &o.name)),
            _ => None,
        };
    }
    if has(StmtKind::Let, name) {
        return Some(Pick::Value(ExtraTarget::Let(name.to_string())));
    }
    if has(StmtKind::Param, name) {
        return Some(Pick::Value(ExtraTarget::Param(name.to_string())));
    }
    None
}

/// Every name `--only` accepts in a graph, by group: `outputs`, `lets`,
/// `params`, `block_outputs` (`block.output`), each in source order.
pub fn only_names(file: &ast::File, blocks: &[BlockInfo]) -> Vec<(&'static str, Vec<String>)> {
    let of = |k: StmtKind| {
        let mut v: Vec<String> = Vec::new();
        for s in file.stmts.iter().filter(|s| s.kind == k) {
            if !v.contains(&s.name.name) {
                v.push(s.name.name.clone());
            }
        }
        v
    };
    let block_outputs: Vec<String> = blocks
        .iter()
        .flat_map(|b| {
            b.outputs
                .iter()
                .map(move |o| format!("{}.{}", b.name, o.name))
        })
        .collect();
    vec![
        ("outputs", of(StmtKind::Out)),
        ("lets", of(StmtKind::Let)),
        ("params", of(StmtKind::Param)),
        ("block_outputs", block_outputs),
    ]
}

/// [`only_names`] as text: `outputs: a, b; lets: c; block outputs: e.f`
/// (empty groups left out).
fn only_names_text(groups: &[(&str, Vec<String>)]) -> String {
    groups
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(what, v)| format!("{}: {}", what.replace('_', " "), v.join(", ")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `--only` names no `out`, `let`, param or block output (exit 2).
pub const E_ONLY_UNKNOWN: &str = "E0901";

/// Report a `--only` name that cannot be baked: an error line, and in JSON
/// mode a diagnostic with `code`, the name and every valid name (#100).
fn only_error(term: &Term, l: &super::Loaded, code: &str, name: &str, message: String) -> u8 {
    let groups = only_names(&l.compiled.file, &l.compiled.blocks);
    let text = format!("{}: {message} ({})", l.display, only_names_text(&groups));
    term.verb("error", &text);
    let valid: serde_json::Map<String, serde_json::Value> = groups
        .into_iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();
    term.emit(json!({
        "type": "diagnostic", "severity": "error", "code": code,
        "message": message, "file": l.display, "name": name,
        "valid_names": valid, "primary": null, "secondary": [], "notes": [],
        "rendered": format!("error[{code}]: {text}\n"),
    }));
    EXIT_USAGE
}

/// The file-name part of an output called `name`: `let:height` →
/// `let-height` (`:` is not allowed in Windows file names).
fn file_part(name: &str) -> String {
    name.replace(':', "-")
}

fn build_one(
    term: &Term,
    baker: &Baker,
    t: &Target,
    compile: &CompileArgs,
    stats: &mut Stats,
) -> u8 {
    let tc = Instant::now();
    let args = CompileArgs {
        params: compile.params.clone(),
        seed: t.seed,
    };
    let mut only: Vec<&str> = Vec::new();
    for n in &t.only {
        if !only.contains(&n.as_str()) {
            only.push(n);
        }
    }
    // The bake size, times the multiplier (#215).
    let base = outputs::scaled(t.size, t.scale);
    // Names that are not `out`s are lowered as a second program (#100).
    let loaded = load_with_extra(term, &t.graph, &args, base, &t.params, |src, blocks| {
        if only.is_empty() {
            return Vec::new();
        }
        let file = isoline_lang::parser::parse(src).file;
        only.iter()
            .filter_map(|n| match pick(n, &file, blocks)? {
                Pick::Out(_) => None,
                Pick::Value(target) => Some(ExtraOutput {
                    name: n.to_string(),
                    target,
                }),
            })
            .collect()
    });
    let (l, extra) = match loaded {
        Ok(l) => l,
        Err(e) => {
            term.verb("error", e);
            return EXIT_IO;
        }
    };
    baker.record_images(&t.graph, &l.compiled.images);
    let (Some(program), Some(gpu_program)) = (&l.compiled.staged, &l.compiled.gpu_staged) else {
        term.verb(
            "error",
            format!(
                "{}   {} error(s), not baked",
                l.display,
                l.compiled.error_count()
            ),
        );
        return EXIT_DIAGNOSTICS;
    };
    let (mut outs, mut values): (Vec<String>, Vec<&str>) = (Vec::new(), Vec::new());
    for &name in &only {
        match pick(name, &l.compiled.file, &l.compiled.blocks) {
            Some(Pick::Out(out)) => {
                if !outs.contains(&out) {
                    outs.push(out);
                }
            }
            Some(Pick::Value(_)) => {
                let lowered = extra
                    .as_ref()
                    .is_some_and(|x| x.program.main.outputs.iter().any(|o| o.name == name));
                // Every value is lowered, passes and all (#79); a stale
                // pick is the only miss.
                if !lowered {
                    return only_error(
                        term,
                        &l,
                        E_ONLY_UNKNOWN,
                        name,
                        format!("`{name}` cannot be baked on its own"),
                    );
                }
                values.push(name);
            }
            None => {
                return only_error(
                    term,
                    &l,
                    E_ONLY_UNKNOWN,
                    name,
                    format!("no output, let, param or block output named `{name}`"),
                );
            }
        }
    }
    // Without `--only` (or the manifest's `only`), the graph's exported
    // outs: all but the preview-only ones (`#[export(false)]`, #152).
    let settings = outputs::out_settings(&l.compiled.file);
    if only.is_empty() {
        let skipped = |n: &str| settings.iter().any(|o| o.name == n && !o.export);
        outs = program
            .main
            .outputs
            .iter()
            .map(|o| o.name.clone())
            .filter(|n| !skipped(n))
            .collect();
        if outs.is_empty() && !program.main.outputs.is_empty() {
            term.verb(
                "skipped",
                format!(
                    "{}   every output is preview-only (`#[export(false)]`); nothing to export",
                    l.display
                ),
            );
            return 0;
        }
    }
    // Each output's size (#215): the manifest's, else its `#[size]`, else
    // the bake size; times the multiplier.
    let out_size = |name: &str| {
        t.outputs
            .get(name)
            .and_then(|s| s.size)
            .or_else(|| settings.iter().find(|o| o.name == name)?.size)
            .map_or(base, |s| outputs::scaled(s, t.scale))
    };
    let outs: Vec<&str> = outs.iter().map(String::as_str).collect();
    // The programs to bake: the graph's outs, one bake per size (`texel`
    // follows the size, so each size is its own compile), then the other
    // values asked for, at the bake size.
    let groups = outputs::by_size(outs.iter().copied(), out_size);
    let mut bakes: Vec<Bake> = Vec::new();
    for (size, names) in groups {
        let at = if size == base {
            (program.clone(), gpu_program.clone())
        } else {
            match compile_at(&t.graph, &args, size, &t.params) {
                Ok(p) => p,
                Err(e) => {
                    term.verb(
                        "error",
                        format!("{}: at {}×{}: {e}", l.display, size.0, size.1),
                    );
                    return EXIT_DIAGNOSTICS;
                }
            }
        };
        let all =
            at.0.main
                .outputs
                .iter()
                .map(|o| o.name.as_str())
                .eq(names.iter().copied());
        bakes.push(if all {
            Bake {
                program: at.0,
                gpu: at.1,
                size,
            }
        } else {
            Bake {
                program: at.0.select_outputs(&names),
                gpu: at.1.select_outputs(&names),
                size,
            }
        });
    }
    if let Some(x) = extra.as_ref().filter(|_| !values.is_empty()) {
        bakes.push(Bake {
            program: x.program.select_outputs(&values),
            gpu: x.gpu_program.select_outputs(&values),
            size: base,
        });
    }
    // In the order asked for (or the graph's), whatever bake makes them.
    let order: Vec<&str> = outs.iter().chain(&values).copied().collect();
    let rank = |n: &str| order.iter().position(|o| *o == n).unwrap_or(usize::MAX);
    let outputs = || {
        let mut v: Vec<(usize, &isoline_core::Output)> = bakes
            .iter()
            .enumerate()
            .flat_map(|(i, b)| b.program.main.outputs.iter().map(move |o| (i, o)))
            .collect();
        v.sort_by_key(|(_, o)| rank(&o.name));
        v
    };
    // Validate encodings before spending time baking.
    for (_, o) in outputs() {
        let (format, bits) = encoding_for(t, &o.name);
        if let Some(b) = bits
            && let Err(e) = validate_bits(format, b)
        {
            term.verb("error", format!("{}: output `{}`: {e}", l.display, o.name));
            return EXIT_USAGE;
        }
    }
    term.verb(
        "compiled",
        format!(
            "{}   {} outputs · {}  {}",
            l.display,
            outputs().len(),
            bakes
                .iter()
                .map(|b| ops_summary(&b.program))
                .collect::<Vec<_>>()
                .join(" + "),
            term.dim(&format!("({})", fmt_ms(tc.elapsed())))
        ),
    );
    let graph_name = t
        .graph
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "graph".into());
    let plan: Vec<Planned> = outputs()
        .into_iter()
        .map(|(bake, o)| {
            let (format, bits) = encoding_for(t, &o.name);
            let file = t
                .outputs
                .get(&o.name)
                .and_then(|s| s.file.clone())
                .unwrap_or_else(|| output_file_name(&graph_name, &file_part(&o.name), format));
            Planned {
                bake,
                output: o.name.clone(),
                ty: o.ty,
                tiled: t.tile.map(|_| tiled_path(&t.out_dir.join(&file))),
                path: t.out_dir.join(file),
                format,
                bits,
            }
        })
        .collect();
    // Incremental build: skip if the stamp matches and every file exists.
    let key = {
        let mut h = stamp::Fnv::new();
        h.write(env!("CARGO_PKG_VERSION").as_bytes());
        for b in &bakes {
            h.write(b.program.to_string().as_bytes())
                .write(&b.size.0.to_le_bytes())
                .write(&b.size.1.to_le_bytes());
        }
        h.write(format!("{:?}", t.backend).as_bytes());
        for p in &plan {
            h.write(p.output.as_bytes())
                .write(p.path.to_string_lossy().as_bytes())
                .write(p.format.ext().as_bytes())
                .write(&[p.bits.unwrap_or(0)]);
        }
        if let Some((n, m)) = t.tile {
            h.write(format!("tile {n}x{m}").as_bytes());
        }
        h.finish()
    };
    let stamp_path = stamp::path(&t.out_dir, &graph_name);
    let files: Vec<PathBuf> = plan
        .iter()
        .flat_map(|p| std::iter::once(p.path.clone()).chain(p.tiled.clone()))
        .collect();
    if !t.force && stamp::is_fresh(&stamp_path, key, &files) {
        stats.fresh += 1;
        for p in &plan {
            let size = bakes[p.bake].size;
            term.emit(json!({
                "type": "artifact", "graph": l.display, "output": p.output,
                "path": display_path(&p.path), "format": p.format.ext(),
                "bits": p.bits.unwrap_or_else(|| isoline_io::default_bits(p.format, p.ty)),
                "width": size.0, "height": size.1, "fresh": true,
            }));
        }
        term.verb(
            "fresh",
            format!(
                "{graph_name}   up to date ({} file(s); --force to rebake)",
                files.len()
            ),
        );
        return 0;
    }
    let tb = Instant::now();
    let mut baked = Vec::new();
    let mut backend_name = "cpu";
    for b in &bakes {
        match baker.bake(term, &b.program, &b.gpu, b.size, t.backend) {
            Ok((b, name)) => {
                baked.push(b);
                backend_name = name;
            }
            Err(e) => {
                term.verb("error", format!("{}: {e}", l.display));
                return EXIT_IO;
            }
        }
    }
    term.verb(
        "baked",
        format!(
            "{graph_name}   {backend_name} · {}  {}",
            bakes
                .iter()
                .map(|b| format!("{}×{}", b.size.0, b.size.1))
                .collect::<Vec<_>>()
                .join(" + "),
            term.dim(&format!("({})", fmt_ms(tb.elapsed())))
        ),
    );
    if let Err(e) = std::fs::create_dir_all(&t.out_dir) {
        term.verb("error", format!("{}: {e}", t.out_dir.display()));
        return EXIT_IO;
    }
    let mut paths = Vec::new();
    for p in &plan {
        let baked = &baked[p.bake];
        let fail = |e: String| {
            term.verb("error", format!("{}: {e}", display_path(&p.path)));
            stamp::remove(&stamp_path);
            EXIT_IO
        };
        let Some(o) = baked.outputs.iter().find(|o| o.name == p.output) else {
            return fail(format!("output `{}` was not baked", p.output));
        };
        let bytes = match encode(baked, o, p.format, p.bits) {
            Ok(b) => b,
            Err(e) => return fail(e.to_string()),
        };
        if let Err(e) = write_if_changed(&p.path, &bytes) {
            return fail(e.to_string());
        }
        stats.written += 1;
        let shown = display_path(&p.path);
        term.emit(json!({
            "type": "artifact", "graph": l.display, "output": o.name, "path": shown,
            "format": p.format.ext(), "bits": p.bits.unwrap_or_else(|| isoline_io::default_bits(p.format, o.ty)),
            "width": baked.width, "height": baked.height, "backend": backend_name, "fresh": false,
        }));
        paths.push(shown);
        if let (Some(tiled_file), Some(tile)) = (&p.tiled, t.tile) {
            let sheet = tiled(baked, o, tile);
            // A contact sheet is for eyes: always PNG, at the output's
            // depth when that is a PNG depth.
            let bits = p.bits.filter(|_| p.format == Format::Png);
            let bytes = match encode(&sheet, &sheet.outputs[0], Format::Png, bits) {
                Ok(b) => b,
                Err(e) => return fail(e.to_string()),
            };
            if let Err(e) = write_if_changed(tiled_file, &bytes) {
                return fail(e.to_string());
            }
            stats.written += 1;
            let shown = display_path(tiled_file);
            term.emit(json!({
                "type": "artifact", "graph": l.display, "output": o.name, "path": shown,
                "format": "png", "bits": bits.unwrap_or_else(|| isoline_io::default_bits(Format::Png, o.ty)),
                "width": sheet.width, "height": sheet.height, "backend": backend_name,
                "fresh": false, "tile": [tile.0, tile.1],
            }));
            paths.push(shown);
        }
    }
    term.verb("wrote", paths.join("  "));
    if let Err(e) = stamp::write(&stamp_path, key, &files) {
        term.verb(
            "warning",
            format!("could not write {}: {e}", display_path(&stamp_path)),
        );
    }
    0
}

/// `N ops`, or `P passes · I images · N ops` (over every stage) for a graph
/// with passes or image inputs.
pub fn ops_summary(s: &Staged) -> String {
    let ops: usize = s
        .passes
        .iter()
        .filter_map(|p| p.program().map(|prog| prog.ops.len()))
        .sum::<usize>()
        + s.main.ops.len();
    let images = s
        .passes
        .iter()
        .filter(|p| matches!(p.kind, PassKind::Image(_)))
        .count();
    let mut parts = Vec::new();
    match s.passes.len() - images {
        0 => {}
        1 => parts.push("1 pass".to_string()),
        n => parts.push(format!("{n} passes")),
    }
    match images {
        0 => {}
        1 => parts.push("1 image".to_string()),
        n => parts.push(format!("{n} images")),
    }
    parts.push(format!("{ops} ops"));
    parts.join(" · ")
}

/// An output's format and requested bit depth (`None`: the default for its
/// type): its `[target.outputs]` entry, else its file's extension, else the
/// target's. The editor's Export dialog (#64) starts from the same answer.
pub fn encoding_for(t: &Target, output: &str) -> (Format, Option<u8>) {
    let spec = t.outputs.get(output);
    let format = spec
        .and_then(|s| s.format)
        .or_else(|| {
            spec.and_then(|s| s.file.as_deref())
                .and_then(|f| Path::new(f).extension())
                .and_then(|e| Format::from_name(&e.to_string_lossy()))
        })
        .unwrap_or(t.format);
    let bits = spec.and_then(|s| s.bits).or(t.bits);
    (format, bits)
}

/// `out/bricks_height.png` → `out/bricks_height.tiled.png`.
pub fn tiled_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!("{stem}.tiled.png"))
}

/// Output `o` of `baked` repeated `n` times across and `m` down, as a bake
/// of its own with that one output (#100).
pub fn tiled(baked: &Baked, o: &BakedOutput, (n, m): (u32, u32)) -> Baked {
    let (w, h) = (baked.width as usize, baked.height as usize);
    let (tw, th) = (w * n as usize, h * m as usize);
    let mut data = Vec::with_capacity(o.channels * tw * th);
    for plane in baked.output_planes(o) {
        for y in 0..th {
            let row = &plane[(y % h) * w..(y % h + 1) * w];
            for _ in 0..n {
                data.extend_from_slice(row);
            }
        }
    }
    Baked {
        width: tw as u32,
        height: th as u32,
        outputs: vec![BakedOutput {
            first_channel: 0,
            ..o.clone()
        }],
        data,
    }
}

/// Avoid touching files whose content is unchanged (keeps build systems quiet).
fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiled_repeats_each_plane() {
        let o = BakedOutput {
            name: "v".into(),
            ty: isoline_core::Type::Vec2,
            first_channel: 1,
            channels: 2,
        };
        // Three planes of 2×1: an unrelated one, then the output's two.
        let baked = Baked {
            width: 2,
            height: 1,
            outputs: vec![o.clone()],
            data: vec![9.0, 9.0, 1.0, 2.0, 3.0, 4.0],
        };
        let t = tiled(&baked, &o, (2, 2));
        assert_eq!((t.width, t.height), (4, 2));
        assert_eq!(t.outputs[0].first_channel, 0);
        assert_eq!(
            t.data,
            [
                1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 4.0, 3.0, 4.0, 3.0, 4.0
            ]
        );
    }

    #[test]
    fn tile_names_and_parsing() {
        assert_eq!(
            tiled_path(Path::new("out/bricks_height.exr")),
            Path::new("out/bricks_height.tiled.png")
        );
        assert_eq!(parse_tile("3"), Ok((3, 3)));
        assert_eq!(parse_tile("2x4"), Ok((2, 4)));
        assert!(parse_tile("0x2").is_err());
        assert!(parse_tile("17").is_err());
    }
}
