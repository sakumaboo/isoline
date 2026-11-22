//! Terminal output: an aligned, coloured verb column on stderr (cargo-style),
//! diagnostics with source snippets, or one JSON object per line on stdout.

use std::io::{IsTerminal, Write};

use isoline_lang::{Diagnostic, Severity, diag::LineIndex};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum MessageFormat {
    #[default]
    Human,
    Json,
}

pub struct Term {
    pub color: bool,
    pub json: bool,
    /// When set, human output is collected here instead of printed (used by the editor).
    sink: Option<std::cell::RefCell<Vec<String>>>,
}

pub const ACCENT: &str = "\x1b[38;5;214m";
pub const DIM: &str = "\x1b[38;5;242m";
pub const ERR: &str = "\x1b[38;5;203m";
pub const WARN: &str = "\x1b[38;5;179m";
pub const RESET: &str = "\x1b[0m";

impl Term {
    pub fn new(format: MessageFormat) -> Term {
        let color = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && std::io::stderr().is_terminal();
        Term {
            color,
            json: format == MessageFormat::Json,
            sink: None,
        }
    }

    /// A terminal that records plain (uncoloured) lines instead of printing them.
    pub fn capture() -> Term {
        Term {
            color: false,
            json: false,
            sink: Some(std::cell::RefCell::new(Vec::new())),
        }
    }

    /// Lines recorded by a [`Term::capture`] terminal.
    pub fn take_lines(&self) -> Vec<String> {
        self.sink.as_ref().map(|s| s.take()).unwrap_or_default()
    }

    fn paint(&self, style: &str, s: &str) -> String {
        if self.color {
            format!("{style}{s}{RESET}")
        } else {
            s.to_string()
        }
    }

    /// `    compiled  cells.isoline   3 outputs · 212 ops  (4.1 ms)`
    /// In JSON mode only an error is reported, as
    /// `{"type": "error", "message": …}` on stdout, so a failure (a missing
    /// file, a bad argument) is never silent there.
    pub fn verb(&self, verb: &str, msg: impl AsRef<str>) {
        if self.json {
            if verb == "error" {
                self.emit(json!({ "type": "error", "message": msg.as_ref() }));
            }
            return;
        }
        let style = match verb {
            "error" => ERR,
            "warning" | "seam" | "needs fmt" => WARN,
            "note" | "watching" | "gpu" | "fresh" => DIM,
            _ => ACCENT,
        };
        if let Some(sink) = &self.sink {
            sink.borrow_mut()
                .push(format!("{verb:>10}  {}", msg.as_ref()));
            return;
        }
        let v = self.paint(style, &format!("{verb:>10}"));
        let _ = writeln!(std::io::stderr(), "{v}  {}", msg.as_ref());
    }

    pub fn dim(&self, s: &str) -> String {
        self.paint(DIM, s)
    }

    /// Emit one JSON message on stdout (only in JSON mode).
    pub fn emit(&self, v: Value) {
        if self.json {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{v}");
        }
    }

    pub fn diagnostic(&self, d: &Diagnostic, path: &str, src: &str) {
        if self.json {
            self.emit(diagnostic_json(d, path, src));
        } else {
            let r = isoline_lang::render(d, path, src, self.color);
            match &self.sink {
                Some(sink) => sink.borrow_mut().extend(r.lines().map(str::to_string)),
                None => {
                    let _ = write!(std::io::stderr(), "{r}");
                }
            }
        }
    }
}

pub fn diagnostic_json(d: &Diagnostic, path: &str, src: &str) -> Value {
    let idx = LineIndex::new(src);
    let label = |l: &isoline_lang::diag::Label| {
        let (line, col) = idx.line_col(l.span.start as usize);
        let (end_line, end_col) = idx.line_col(l.span.end as usize);
        json!({
            "line": line, "column": col, "end_line": end_line, "end_column": end_col,
            "byte_start": l.span.start, "byte_end": l.span.end, "message": l.message,
        })
    };
    json!({
        "type": "diagnostic",
        "severity": match d.severity { Severity::Error => "error", Severity::Warning => "warning", Severity::Note => "note" },
        "code": d.code,
        "message": d.message,
        "file": path,
        "primary": d.primary.as_ref().map(label),
        "secondary": d.secondary.iter().map(label).collect::<Vec<_>>(),
        "notes": d.notes,
        "rendered": isoline_lang::render(d, path, src, false),
    })
}

pub fn fmt_ms(d: std::time::Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}
