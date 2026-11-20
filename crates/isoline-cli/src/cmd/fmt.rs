//! `isoline fmt [PATHS...] [--check]`: rewrite graphs in canonical form.

use std::path::PathBuf;

use serde_json::json;

use crate::term::{MessageFormat, Term};
use crate::{EXIT_DIAGNOSTICS, EXIT_IO};

pub fn run(paths: &[PathBuf], check: bool, format: MessageFormat) -> u8 {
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
        match isoline_lang::fmt::format(&src) {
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
