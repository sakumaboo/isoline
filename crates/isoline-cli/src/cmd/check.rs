use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;

use super::{collect_graphs, load};
use crate::term::{MessageFormat, Term, fmt_ms};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};

/// Border discontinuity above which `--seams` reports a seam.
const SEAM_TOLERANCE: f32 = 2e-3;
const SEAM_SIZE: u32 = 256;

pub fn run(paths: &[PathBuf], args: &CompileArgs, seams: bool, format: MessageFormat) -> u8 {
    let term = Term::new(format);
    let files = if paths.is_empty() {
        match super::build::find_manifest(None) {
            Ok(Some(m)) => m.targets.iter().map(|t| m.graph_path(t)).collect(),
            Ok(None) => {
                term.verb("error", "nothing to check: pass .isoline files or directories, or run inside a project with an isoline.toml");
                return EXIT_USAGE;
            }
            Err(e) => {
                term.verb("error", e);
                return EXIT_USAGE;
            }
        }
    } else {
        match collect_graphs(paths) {
            Ok(f) => f,
            Err(e) => {
                term.verb("error", &e);
                return EXIT_IO;
            }
        }
    };
    let (mut errors, mut warnings, mut seam_count, mut io) = (0, 0, 0, false);
    for f in &files {
        let t = Instant::now();
        let size = (SEAM_SIZE, SEAM_SIZE);
        match load(&term, f, args, size, &[]) {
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
                let mut seam_json = Vec::new();
                if seams && let Some(p) = &c.program {
                    for (output, e) in isoline_cpu::seam_error(p, SEAM_SIZE, SEAM_SIZE) {
                        let ok = e <= SEAM_TOLERANCE;
                        seam_json
                            .push(json!({"output": output, "max_discontinuity": e, "tiles": ok}));
                        if !ok {
                            seam_count += 1;
                            let hint = if c.tile {
                                ""
                            } else {
                                " (the graph sets `tile = false`)"
                            };
                            term.verb(
                                "seam",
                                format!("{}   output `{output}` jumps by {e:.4} across the border{hint}", l.display),
                            );
                        }
                    }
                }
                term.emit(json!({
                    "type": "checked", "file": l.display,
                    "errors": c.error_count(), "warnings": c.warning_count(),
                    "outputs": c.outputs.iter().map(|(n, t)| json!({"name": n, "type": t.name()})).collect::<Vec<_>>(),
                    "seams": seam_json,
                }));
            }
            Err(e) => {
                term.verb("error", &e);
                io = true;
            }
        }
    }
    if files.len() > 1 || errors > 0 || warnings > 0 || seam_count > 0 {
        let mut summary = format!(
            "{} file(s) · {errors} error(s) · {warnings} warning(s)",
            files.len()
        );
        if seams {
            summary.push_str(&format!(" · {seam_count} seam(s)"));
        }
        term.verb(
            if errors > 0 || seam_count > 0 {
                "error"
            } else {
                "finished"
            },
            summary,
        );
    }
    if io {
        EXIT_IO
    } else if errors > 0 || seam_count > 0 {
        EXIT_DIAGNOSTICS
    } else {
        0
    }
}
