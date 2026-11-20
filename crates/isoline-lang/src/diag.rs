//! Source spans and diagnostics, with a terminal renderer.

use std::fmt::Write as _;

/// A byte range in the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span {
            start: start as u32,
            end: end as u32,
        }
    }

    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    pub fn len(self) -> usize {
        (self.end - self.start) as usize
    }

    pub fn is_empty(self) -> bool {
        self.end == self.start
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub span: Span,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    /// `None` for diagnostics not tied to the source (e.g. a bad `--param`).
    pub primary: Option<Label>,
    pub secondary: Vec<Label>,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code,
            message: message.into(),
            primary: None,
            secondary: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            severity: Severity::Warning,
            ..Diagnostic::error(code, message)
        }
    }

    pub fn at(mut self, span: Span, label: impl Into<String>) -> Diagnostic {
        self.primary = Some(Label {
            span,
            message: label.into(),
        });
        self
    }

    pub fn with(mut self, span: Span, label: impl Into<String>) -> Diagnostic {
        self.secondary.push(Label {
            span,
            message: label.into(),
        });
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Diagnostic {
        self.notes.push(note.into());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// Maps byte offsets to 1-based line/column numbers.
pub struct LineIndex<'a> {
    src: &'a str,
    starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(src: &'a str) -> LineIndex<'a> {
        let mut starts = vec![0];
        starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { src, starts }
    }

    /// 0-based line index containing `offset`.
    pub fn line_of(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        }
    }

    /// 1-based `(line, column)`; columns count characters.
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let line = self.line_of(offset);
        let start = self.starts[line];
        let col = self.src[start..offset.min(self.src.len())].chars().count() + 1;
        (line + 1, col)
    }

    /// Text of 0-based line `line` without the trailing newline.
    pub fn line_text(&self, line: usize) -> &'a str {
        let start = self.starts[line];
        let end = self
            .starts
            .get(line + 1)
            .map(|&e| e - 1)
            .unwrap_or(self.src.len());
        self.src[start..end].trim_end_matches('\r')
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.starts[line]
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }
}

/// ANSI styling used by the renderer; all empty when colour is off.
struct Style {
    sev: &'static str,
    accent: &'static str,
    dim: &'static str,
    bold: &'static str,
    reset: &'static str,
}

impl Style {
    fn new(color: bool, sev: Severity) -> Style {
        if !color {
            return Style {
                sev: "",
                accent: "",
                dim: "",
                bold: "",
                reset: "",
            };
        }
        Style {
            sev: match sev {
                Severity::Error => "\x1b[38;5;203m",
                Severity::Warning => "\x1b[38;5;179m",
                Severity::Note => "\x1b[38;5;108m",
            },
            accent: "\x1b[38;5;214m",
            dim: "\x1b[38;5;242m",
            bold: "\x1b[1m",
            reset: "\x1b[0m",
        }
    }
}

/// Render a diagnostic with source snippets and labelled spans.
pub fn render(d: &Diagnostic, path: &str, src: &str, color: bool) -> String {
    let st = Style::new(color, d.severity);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}{}[{}]{}: {}{}{}",
        st.sev,
        d.severity.as_str(),
        d.code,
        st.reset,
        st.bold,
        d.message,
        st.reset
    );
    let idx = LineIndex::new(src);
    let mut labels: Vec<(&Label, bool)> = Vec::new();
    if let Some(p) = &d.primary {
        labels.push((p, true));
    }
    labels.extend(d.secondary.iter().map(|l| (l, false)));
    if labels.is_empty() {
        for n in &d.notes {
            let _ = writeln!(out, "   {}={} {}", st.dim, st.reset, n);
        }
        if d.primary.is_none() {
            let _ = writeln!(out, "   {}╰─[{}]{}", st.dim, path, st.reset);
        }
        return out;
    }
    let max_line = labels
        .iter()
        .map(|(l, _)| idx.line_of(l.span.start as usize) + 1)
        .max()
        .unwrap_or(1);
    let gw = max_line.to_string().len() + 1;
    let pad = " ".repeat(gw);
    let anchor = d
        .primary
        .as_ref()
        .map(|l| l.span)
        .unwrap_or(labels[0].0.span);
    let (al, ac) = idx.line_col(anchor.start as usize);
    let _ = writeln!(out, "{pad}{}╭─[{path}:{al}:{ac}]{}", st.dim, st.reset);
    let _ = writeln!(out, "{pad}{}│{}", st.dim, st.reset);

    labels.sort_by_key(|(l, _)| (l.span.start, l.span.end));
    let mut last_line = None;
    for (label, primary) in &labels {
        let start = label.span.start as usize;
        let line = idx.line_of(start);
        if last_line != Some(line) {
            if let Some(prev) = last_line
                && line > prev + 1
            {
                let _ = writeln!(out, "{pad}{}┆{}", st.dim, st.reset);
            }
            let _ = writeln!(
                out,
                "{}{:>w$} │{} {}",
                st.dim,
                line + 1,
                st.reset,
                idx.line_text(line),
                w = gw - 1
            );
            last_line = Some(line);
        }
        let text = idx.line_text(line);
        let ls = idx.line_start(line);
        let col0 = src[ls..start.min(ls + text.len())].chars().count();
        let end = (label.span.end as usize).min(ls + text.len()).max(start);
        let width = src[start.min(ls + text.len())..end].chars().count().max(1);
        let color = if *primary { st.sev } else { st.accent };
        let mid = width / 2;
        let mut underline = String::new();
        for i in 0..width {
            underline.push(if i == mid { '┬' } else { '─' });
        }
        let _ = writeln!(
            out,
            "{pad}{}│{} {}{color}{underline}{}",
            st.dim,
            st.reset,
            " ".repeat(col0),
            st.reset
        );
        if !label.message.is_empty() {
            let _ = writeln!(
                out,
                "{pad}{}│{} {}{color}╰── {}{}",
                st.dim,
                st.reset,
                " ".repeat(col0 + mid),
                label.message,
                st.reset
            );
        }
    }
    for n in &d.notes {
        let _ = writeln!(out, "{pad}{}│{}", st.dim, st.reset);
        let _ = writeln!(out, "{pad}{}={} {}", st.dim, st.reset, n);
    }
    let _ = writeln!(out, "{}{}╯{}", st.dim, "─".repeat(gw), st.reset);
    out
}

/// Levenshtein distance, for "did you mean" suggestions.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The closest candidate to `name`, if it is close enough to be a plausible typo.
pub fn suggest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .map(|c| (edit_distance(name, c), c))
        .filter(|&(d, _)| d <= limit)
        .min_by_key(|&(d, c)| (d, c))
        .map(|(_, c)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_design_example() {
        let src = "param x = 1\nparam y = 2\nparam z = 3\nlet warped = fbm(uv, freq=4, octave=5)\n";
        let start = src.find("octave").unwrap();
        let d = Diagnostic::error("E0203", "unknown argument `octave` for `fbm`")
            .at(Span::new(start, start + 6), "did you mean `octaves`?");
        let r = render(&d, "examples/cells.isoline", src, false);
        let expected = "\
error[E0203]: unknown argument `octave` for `fbm`
  ╭─[examples/cells.isoline:4:30]
  │
4 │ let warped = fbm(uv, freq=4, octave=5)
  │                              ───┬──
  │                                 ╰── did you mean `octaves`?
──╯
";
        assert_eq!(r, expected);
    }

    #[test]
    fn suggestions() {
        assert_eq!(
            suggest("octave", ["freq", "octaves", "seed"]),
            Some("octaves")
        );
        assert_eq!(suggest("zzz", ["freq", "octaves"]), None);
    }
}
