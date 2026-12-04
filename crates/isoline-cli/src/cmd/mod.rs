pub mod build;
pub mod check;
pub mod fmt;
pub mod graph;
pub mod init;
pub mod ir;
pub mod nodes;
pub mod session;
pub mod stamp;
pub mod watch;

use std::path::{Path, PathBuf};

use isoline_lang::{BlockInfo, Compiled, Extra, ExtraOutput, Options, compile_with_extra_outputs};

use crate::CompileArgs;
use crate::term::Term;

/// Expand files and directories (recursively) into `.isoline` files, sorted.
/// The graphs a command operates on: the given files/directories, or (with no
/// paths) every target of the project manifest. Errors are printed; the `Err`
/// value is the exit code.
pub fn graphs_or_manifest(term: &Term, paths: &[PathBuf], what: &str) -> Result<Vec<PathBuf>, u8> {
    if paths.is_empty() {
        match build::find_manifest(None) {
            Ok(Some(m)) => Ok(m.targets.iter().map(|t| m.graph_path(t)).collect()),
            Ok(None) => {
                term.verb(
                    "error",
                    format!("nothing to {what}: pass .isoline files or directories, or run inside a project with an isoline.toml"),
                );
                Err(crate::EXIT_USAGE)
            }
            Err(e) => {
                term.verb("error", e);
                Err(crate::EXIT_USAGE)
            }
        }
    } else {
        collect_graphs(paths).map_err(|e| {
            term.verb("error", e);
            crate::EXIT_IO
        })
    }
}

pub fn collect_graphs(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            walk(p, &mut out).map_err(|e| format!("{}: {e}", p.display()))?;
        } else if p.exists() {
            out.push(p.clone());
        } else {
            return Err(format!("{}: no such file or directory", p.display()));
        }
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "isoline") {
            out.push(p);
        }
    }
    Ok(())
}

/// Display form of a path: relative to the current directory when possible, `/`-separated.
pub fn display_path(p: &Path) -> String {
    let rel = std::env::current_dir()
        .ok()
        .and_then(|cwd| p.strip_prefix(&cwd).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| p.to_path_buf());
    rel.to_string_lossy().replace('\\', "/")
}

pub struct Loaded {
    pub display: String,
    pub compiled: Compiled,
}

/// Read and compile a graph, printing its diagnostics. `Err` is an I/O failure.
pub fn load(
    term: &Term,
    path: &Path,
    args: &CompileArgs,
    size: (u32, u32),
    extra_params: &[(String, Vec<f64>)],
) -> Result<Loaded, String> {
    load_with_extra(term, path, args, size, extra_params, |_, _| Vec::new()).map(|(l, _)| l)
}

/// [`load`], also lowering the values `select` picks (given the source and
/// the graph's blocks) as a second program at the same size
/// ([`isoline_lang::compile_with_extra_outputs`]): how `build --only` bakes a
/// `let`, a param or a block output (#100).
pub fn load_with_extra(
    term: &Term,
    path: &Path,
    args: &CompileArgs,
    size: (u32, u32),
    extra_params: &[(String, Vec<f64>)],
    select: impl FnOnce(&str, &[BlockInfo]) -> Vec<ExtraOutput>,
) -> Result<(Loaded, Option<Extra>), String> {
    let display = display_path(path);
    let src = std::fs::read_to_string(path).map_err(|e| format!("{display}: {e}"))?;
    Ok(compile_src(
        term,
        display,
        Some(path),
        &src,
        args,
        size,
        extra_params,
        select,
    ))
}

/// The compile options for a graph at `path` baked at `size`.
pub fn options(
    path: Option<&Path>,
    args: &CompileArgs,
    size: (u32, u32),
    extra_params: &[(String, Vec<f64>)],
) -> Options {
    let mut params = extra_params.to_vec();
    params.extend(args.params.iter().cloned());
    Options {
        width: size.0,
        height: size.1,
        params,
        seed: args.seed.unwrap_or(0),
        images: crate::images_for(path),
    }
}

/// [`load_with_extra`] for source text already in hand (the editor's
/// buffer, for `check --live`): `path` is where image paths are relative to.
#[allow(clippy::too_many_arguments)]
pub fn compile_src(
    term: &Term,
    display: String,
    path: Option<&Path>,
    src: &str,
    args: &CompileArgs,
    size: (u32, u32),
    extra_params: &[(String, Vec<f64>)],
    select: impl FnOnce(&str, &[BlockInfo]) -> Vec<ExtraOutput>,
) -> (Loaded, Option<Extra>) {
    let opts = options(path, args, size, extra_params);
    let (compiled, extra) = compile_with_extra_outputs(src, &opts, size, |b| select(src, b));
    for d in &compiled.diagnostics {
        term.diagnostic(d, &display, src);
    }
    (Loaded { display, compiled }, extra)
}
