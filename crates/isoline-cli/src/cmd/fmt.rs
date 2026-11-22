//! `isoline fmt [PATHS...] [--check] [--paths relative|absolute]`: rewrite
//! graphs in canonical form, and optionally every path argument relative to
//! the graph's folder or absolute (#99).

use std::path::PathBuf;

use serde_json::json;

use crate::term::{MessageFormat, Term};
use crate::{EXIT_DIAGNOSTICS, EXIT_IO};

/// `--paths`: how path arguments are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum PathMode {
    Relative,
    Absolute,
}

impl PathMode {
    fn mode(self) -> isoline_lang::paths::Mode {
        match self {
            PathMode::Relative => isoline_lang::paths::Mode::Relative,
            PathMode::Absolute => isoline_lang::paths::Mode::Absolute,
        }
    }
}

/// `src` with its path arguments written the `mode` way for the graph at
/// `file`, and how many changed.
pub fn convert_paths(src: &str, file: &std::path::Path, mode: PathMode) -> (String, usize) {
    match isoline_lang::paths::graph_dir(file) {
        Some(dir) => isoline_lang::paths::convert_all(src, mode.mode(), &dir),
        None => (src.to_string(), 0),
    }
}

pub fn run(
    paths: &[PathBuf],
    check: bool,
    path_mode: Option<PathMode>,
    format: MessageFormat,
) -> u8 {
    let term = Term::new(format);
    let files = match super::graphs_or_manifest(&term, paths, "format") {
        Ok(f) => f,
        Err(code) => return code,
    };
    let (mut changed, mut failed, mut io) = (0usize, 0usize, false);
    for f in &files {
        let display = super::display_path(f);
        let src = match std::fs::read_to_string(f) {
            Ok(s) => s,
            Err(e) => {
                term.verb("error", format!("{display}: {e}"));
                io = true;
                continue;
            }
        };
        let (converted, _) = match path_mode {
            Some(m) => convert_paths(&src, f, m),
            None => (src.clone(), 0),
        };
        match isoline_lang::fmt::format(&converted) {
            Err(diags) => {
                failed += 1;
                for d in &diags {
                    term.diagnostic(d, &display, &src);
                }
                term.verb(
                    "error",
                    format!("{display}   does not parse; not formatted"),
                );
            }
            Ok(out) if out == src => {
                term.emit(json!({"type": "fmt", "file": display, "changed": false}));
            }
            Ok(out) => {
                changed += 1;
                term.emit(json!({"type": "fmt", "file": display, "changed": true}));
                if check {
                    term.verb("needs fmt", &display);
                } else if let Err(e) = std::fs::write(f, out) {
                    term.verb("error", format!("{display}: {e}"));
                    io = true;
                } else {
                    term.verb("formatted", &display);
                }
            }
        }
    }
    if changed == 0 && failed == 0 && !io {
        term.verb(
            "finished",
            format!("{} file(s) already formatted", files.len()),
        );
    }
    if io {
        EXIT_IO
    } else if failed > 0 || (check && changed > 0) {
        EXIT_DIAGNOSTICS
    } else {
        0
    }
}
