use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::json;

use super::graph::Live;
use super::load;
use super::session::Failed;
use crate::term::{MessageFormat, Term, fmt_ms};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};

/// Border discontinuity above which `--seams` reports a seam.
const SEAM_TOLERANCE: f32 = 2e-3;

/// A graph to check: a file, or the running editor's buffer (`--live`).
struct Source {
    path: Option<PathBuf>,
    /// The buffer's text and its display name, for `--live`.
    live: Option<(String, String)>,
}

/// The running editor's buffer, and the file it belongs to.
fn live_source(file: Option<&Path>, live: &Live) -> Result<Source, Failed> {
    use super::session::{call, connect};
    let s = connect(live.session.as_deref(), file)?;
    let r = call(&s, "text", json!({}))?;
    let path = r["file"].as_str().map(PathBuf::from);
    let display = path
        .as_deref()
        .map_or("untitled.isoline".to_string(), super::display_path);
    let text = r["text"].as_str().unwrap_or_default().to_string();
    Ok(Source {
        path,
        live: Some((text, display)),
    })
}

/// Each exported output's seam error, measured at its own `#[size]` or else
/// at `size` (#215): `(output, size, error)` in output order. Preview-only
/// outputs (`#[export(false)]`, #152) are skipped.
fn seams_by_size(
    src: &Source,
    c: &isoline_lang::Compiled,
    staged: &isoline_core::Staged,
    args: &CompileArgs,
    size: (u32, u32),
) -> Vec<(String, (u32, u32), f32)> {
    let settings = isoline_lang::outputs::out_settings(&c.file);
    let setting = |n: &str| settings.iter().find(|o| o.name == n);
    let exported = staged
        .main
        .outputs
        .iter()
        .map(|o| o.name.as_str())
        .filter(|n| setting(n).is_none_or(|s| s.export));
    let groups = isoline_lang::outputs::by_size(exported, |n| {
        setting(n).and_then(|s| s.size).unwrap_or(size)
    });
    let text = match (&src.live, &src.path) {
        (Some((text, _)), _) => Some(text.clone()),
        (None, Some(p)) => std::fs::read_to_string(p).ok(),
        (None, None) => None,
    };
    let mut out = Vec::new();
    for (at, names) in groups {
        let program = if at == size {
            Some(staged.select_outputs(&names))
        } else {
            text.as_deref()
                .and_then(|t| super::build::staged_at(t, src.path.as_deref(), args, at, &[]).ok())
                .map(|(p, _)| p.select_outputs(&names))
        };
        if let Some(p) = program {
            for (name, e) in isoline_cpu::seam_error_staged(&p, at.0, at.1) {
                out.push((name, at, e));
            }
        }
    }
    let rank = |n: &str| staged.main.outputs.iter().position(|o| o.name == n);
    out.sort_by_key(|(n, ..)| rank(n));
    out
}

pub fn run(
    paths: &[PathBuf],
    args: &CompileArgs,
    // `--seams`, with the size to measure at (non-square works, #148).
    seams: Option<(u32, u32)>,
    live: &Live,
    format: MessageFormat,
) -> u8 {
    let term = Term::new(format);
    let sources: Vec<Source> = if live.live {
        if paths.len() > 1 {
            term.verb(
                "error",
                "--live checks one editor's buffer: give at most one FILE",
            );
            return EXIT_USAGE;
        }
        match live_source(paths.first().map(PathBuf::as_path), live) {
            Ok(s) => vec![s],
            Err(f) => {
                if term.json {
                    term.emit(json!({
                        "type": "error", "message": f.message, "error": f.response["error"],
                    }));
                } else {
                    term.verb("error", &f.message);
                }
                return f.code;
            }
        }
    } else {
        match super::graphs_or_manifest(&term, paths, "check") {
            Ok(f) => f
                .into_iter()
                .map(|p| Source {
                    path: Some(p),
                    live: None,
                })
                .collect(),
            Err(code) => return code,
        }
    };
    let (mut errors, mut warnings, mut seam_count, mut io) = (0, 0, 0, false);
    for src in &sources {
        let t = Instant::now();
        let size = seams.unwrap_or((256, 256));
        let loaded = match (&src.live, &src.path) {
            (Some((text, display)), path) => Ok(super::compile_src(
                &term,
                display.clone(),
                path.as_deref(),
                text,
                args,
                size,
                &[],
                |_, _| Vec::new(),
            )
            .0),
            (None, Some(path)) => load(&term, path, args, size, &[]),
            (None, None) => unreachable!("a file or a buffer"),
        };
        match loaded {
            Ok(l) => {
                let c = &l.compiled;
                errors += c.error_count();
                warnings += c.warning_count();
                let status = if c.has_errors() {
                    format!("{} error(s)", c.error_count())
                } else {
                    let ops = c
                        .staged
                        .as_ref()
                        .map_or("0 ops".into(), super::build::ops_summary);
                    format!("{} outputs · {ops}", c.outputs.len())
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
                if seams.is_some()
                    && let Some(p) = &c.staged
                {
                    for (output, at, e) in seams_by_size(src, c, p, args, size) {
                        let ok = e <= SEAM_TOLERANCE;
                        seam_json.push(json!({
                            "output": output, "max_discontinuity": e, "tiles": ok,
                            "size": [at.0, at.1],
                        }));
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
                    "type": "checked", "file": l.display, "live": src.live.is_some(),
                    "errors": c.error_count(), "warnings": c.warning_count(),
                    "outputs": c.outputs.iter().map(|(n, t)| {
                        let s = isoline_lang::outputs::out_settings(&c.file)
                            .into_iter()
                            .find(|o| &o.name == n);
                        json!({
                            "name": n, "type": t.name(),
                            "export": s.as_ref().is_none_or(|s| s.export),
                            "size": s.and_then(|s| s.size).map(|(w, h)| [w, h]),
                        })
                    }).collect::<Vec<_>>(),
                    "seams": seam_json,
                    "size": seams.map(|(w, h)| [w, h]),
                }));
            }
            Err(e) => {
                term.verb("error", &e);
                io = true;
            }
        }
    }
    if sources.len() > 1 || errors > 0 || warnings > 0 || seam_count > 0 {
        let mut summary = format!(
            "{} file(s) · {errors} error(s) · {warnings} warning(s)",
            sources.len()
        );
        if seams.is_some() {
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
