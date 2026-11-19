//! `isoline build`: compile, bake and write graphs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use isoline_core::{Baked, Program};
use isoline_io::{Format, encode, output_file_name, validate_bits};
use serde_json::json;

use super::{collect_graphs, display_path, load};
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

#[derive(clap::Args, Clone, Debug)]
pub struct BuildArgs {
    /// Graph files or directories
    pub paths: Vec<PathBuf>,
    /// Output size: N or WxH
    #[arg(long, value_parser = crate::parse_size)]
    pub size: Option<(u32, u32)>,
    /// Output directory (default: ./out)
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[arg(long, value_enum)]
    pub backend: Option<Backend>,
    /// Image format
    #[arg(long, value_parser = parse_format)]
    pub format: Option<Format>,
    /// Bits per channel: 8|16 for PNG, 16|32 for EXR (default depends on output type)
    #[arg(long)]
    pub bits: Option<u8>,
    /// Bake only these outputs (comma-separated)
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    #[command(flatten)]
    pub compile: CompileArgs,
    #[arg(long, value_enum, default_value_t)]
    pub message_format: MessageFormat,
}

pub fn parse_format(s: &str) -> Result<Format, String> {
    Format::from_name(s).ok_or_else(|| format!("unknown format `{s}` (expected png or exr)"))
}

/// Per-output overrides (from the manifest).
#[derive(Clone, Debug, Default)]
pub struct OutputSpec {
    pub format: Option<Format>,
    pub bits: Option<u8>,
    pub file: Option<String>,
}

/// One graph to bake, with all settings resolved.
#[derive(Clone, Debug)]
pub struct Target {
    pub graph: PathBuf,
    pub size: (u32, u32),
    pub out_dir: PathBuf,
    pub backend: Backend,
    pub format: Format,
    pub bits: Option<u8>,
    pub params: Vec<(String, f64)>,
    pub only: Vec<String>,
    pub outputs: BTreeMap<String, OutputSpec>,
}

pub fn run(args: &BuildArgs) -> u8 {
    let term = Term::new(args.message_format);
    let files = match collect_graphs(&args.paths) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            term.verb(
                "error",
                "no graphs to build (pass .isoline files or directories)",
            );
            return EXIT_USAGE;
        }
        Err(e) => {
            term.verb("error", &e);
            return EXIT_IO;
        }
    };
    let targets: Vec<Target> = files
        .into_iter()
        .map(|graph| Target {
            graph,
            size: args.size.unwrap_or((1024, 1024)),
            out_dir: args.out.clone().unwrap_or_else(|| PathBuf::from("out")),
            backend: args.backend.unwrap_or_default(),
            format: args.format.unwrap_or(Format::Png),
            bits: args.bits,
            params: Vec::new(),
            only: args.only.clone(),
            outputs: BTreeMap::new(),
        })
        .collect();
    build_targets(&term, &targets, &args.compile)
}

/// Bake every target; returns the process exit code.
pub fn build_targets(term: &Term, targets: &[Target], compile: &CompileArgs) -> u8 {
    let mut worst = 0u8;
    let mut written = 0usize;
    let t0 = Instant::now();
    for t in targets {
        let code = build_one(term, t, compile, &mut written);
        worst = worst.max(code);
    }
    let ok = worst == 0;
    term.emit(json!({"type": "build-finished", "success": ok, "files": written}));
    if targets.len() > 1 || !ok {
        let msg = format!(
            "{} graph(s) · {written} file(s) {}",
            targets.len(),
            term.dim(&format!("({})", fmt_ms(t0.elapsed())))
        );
        term.verb(if ok { "finished" } else { "error" }, msg);
    }
    worst
}

fn build_one(term: &Term, t: &Target, compile: &CompileArgs, written: &mut usize) -> u8 {
    let tc = Instant::now();
    let l = match load(term, &t.graph, compile, t.size, &t.params) {
        Ok(l) => l,
        Err(e) => {
            term.verb("error", e);
            return EXIT_IO;
        }
    };
    let Some(program) = &l.compiled.program else {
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
    for name in &t.only {
        if !program.outputs.iter().any(|o| &o.name == name) {
            let names: Vec<&str> = program.outputs.iter().map(|o| o.name.as_str()).collect();
            term.verb(
                "error",
                format!(
                    "{}: no output named `{name}` (outputs: {})",
                    l.display,
                    names.join(", ")
                ),
            );
            return EXIT_USAGE;
        }
    }
    let program = if t.only.is_empty() {
        program.clone()
    } else {
        let names: Vec<&str> = t.only.iter().map(String::as_str).collect();
        program.select_outputs(&names)
    };
    // Validate encodings before spending time baking.
    for o in &program.outputs {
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
            "{}   {} outputs · {} ops  {}",
            l.display,
            program.outputs.len(),
            program.ops.len(),
            term.dim(&format!("({})", fmt_ms(tc.elapsed())))
        ),
    );
    let graph_name = t
        .graph
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "graph".into());
    let tb = Instant::now();
    let (baked, backend_name) = match bake(&program, t.size, t.backend) {
        Ok(b) => b,
        Err(e) => {
            term.verb("error", format!("{}: {e}", l.display));
            return EXIT_IO;
        }
    };
    term.verb(
        "baked",
        format!(
            "{graph_name}   {backend_name} · {}×{}  {}",
            t.size.0,
            t.size.1,
            term.dim(&format!("({})", fmt_ms(tb.elapsed())))
        ),
    );
    if let Err(e) = std::fs::create_dir_all(&t.out_dir) {
        term.verb("error", format!("{}: {e}", t.out_dir.display()));
        return EXIT_IO;
    }
    let mut paths = Vec::new();
    for o in &baked.outputs {
        let (format, bits) = encoding_for(t, &o.name);
        let file = t
            .outputs
            .get(&o.name)
            .and_then(|s| s.file.clone())
            .unwrap_or_else(|| output_file_name(&graph_name, &o.name, format));
        let path = t.out_dir.join(file);
        let bytes = match encode(&baked, o, format, bits) {
            Ok(b) => b,
            Err(e) => {
                term.verb("error", format!("{}: {e}", display_path(&path)));
                return EXIT_IO;
            }
        };
        if let Err(e) = write_if_changed(&path, &bytes) {
            term.verb("error", format!("{}: {e}", display_path(&path)));
            return EXIT_IO;
        }
        *written += 1;
        let shown = display_path(&path);
        term.emit(json!({
            "type": "artifact", "graph": l.display, "output": o.name, "path": shown,
            "format": format.ext(), "bits": bits.unwrap_or_else(|| isoline_io::default_bits(format, o.ty)),
            "width": t.size.0, "height": t.size.1, "backend": backend_name,
        }));
        paths.push(shown);
    }
    term.verb("wrote", paths.join("  "));
    0
}

fn encoding_for(t: &Target, output: &str) -> (Format, Option<u8>) {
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

/// Avoid touching files whose content is unchanged (keeps build systems quiet).
fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes)
}

/// Bake on the requested backend; returns the result and the backend actually used.
pub fn bake(
    program: &Program,
    size: (u32, u32),
    backend: Backend,
) -> Result<(Baked, &'static str), String> {
    match backend {
        Backend::Cpu | Backend::Auto => Ok((isoline_cpu::bake(program, size.0, size.1), "cpu")),
        Backend::Gpu => {
            Err("the GPU backend is not available in this build yet; use --backend cpu".into())
        }
    }
}
