use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;

use super::{collect_graphs, load};
use crate::term::{MessageFormat, Term, fmt_ms};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO};

pub fn run(paths: &[PathBuf], args: &CompileArgs, format: MessageFormat) -> u8 {
    let term = Term::new(format);
    let files = match collect_graphs(paths) {
        Ok(f) => f,
        Err(e) => {
            term.verb("error", &e);
            return EXIT_IO;
        }
    };
    let (mut errors, mut warnings, mut io) = (0, 0, false);
    for f in &files {
        let t = Instant::now();
        match load(&term, f, args, (1024, 1024), &[]) {
            Ok(l) => {
                let c = &l.compiled;
                errors += c.error_count();
                warnings += c.warning_count();
                let status = if c.has_errors() {
                    format!("{} error(s)", c.error_count())
                } else {
                    let ops = c.program.as_ref().map_or(0, |p| p.ops.len());
                    format!("{} outputs · {ops} ops", c.outputs.len())
                };
                term.verb(
                    "checked",
                    format!(
                        "{}   {status}  {}",
                        l.display,
                        term.dim(&format!("({})", fmt_ms(t.elapsed())))
                    ),
                );
                term.emit(json!({
                    "type": "checked", "file": l.display,
                    "errors": c.error_count(), "warnings": c.warning_count(),
                    "outputs": c.outputs.iter().map(|(n, t)| json!({"name": n, "type": t.name()})).collect::<Vec<_>>(),
                }));
            }
            Err(e) => {
                term.verb("error", &e);
                io = true;
            }
        }
    }
    if files.len() > 1 || errors > 0 || warnings > 0 {
        let summary = format!(
            "{} file(s) · {errors} error(s) · {warnings} warning(s)",
            files.len()
        );
        term.verb(if errors > 0 { "error" } else { "finished" }, summary);
    }
    if io {
        EXIT_IO
    } else if errors > 0 {
        EXIT_DIAGNOSTICS
    } else {
        0
    }
}
