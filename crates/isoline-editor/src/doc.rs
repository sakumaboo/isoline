//! The open document: source text (the source of truth), its file, and the
//! latest compile result. Every edit made from the params or graph panes is a
//! text edit to a precise span, so it shows up in git exactly like a hand edit.

use std::path::{Path, PathBuf};

use isoline_core::Type;
use isoline_lang::{Compiled, Options, compile};

pub const STARTER: &str = r#"// New graph. Edit me; the preview updates as you type.
#[pos(40, 0)]
param scale: int = 6 in 1..32
#[pos(40, 120)]
param soft       = 0.004 in 0.0..0.05

#[pos(300, 0), preview]
block cells(freq: int = scale) -> h: float {
    worley(uv, freq=freq, jitter=0.9) |> smoothstep(0.0, 0.6) |> invert
}

#[pos(300, 180)]
block dots(soft: float = soft) -> m: float {
    circle(repeat(uv, 4), 0.08) |> fill(soft=soft)
}

#[pos(580, 80)]
let height = mix(cells, 1.0, dots)

#[pos(860, 0)]
out height = height
#[pos(860, 120)]
out normal = normal_from_height(height, strength=2.0)
#[pos(860, 240)]
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
"#;

pub struct Document {
    pub path: Option<PathBuf>,
    pub text: String,
    saved: String,
    pub compiled: Compiled,
    /// Size the program is compiled for (affects `texel`).
    pub size: u32,
    /// Bumped on every change; used to discard stale preview results.
    pub generation: u64,
    /// The node thumbnail program (#14), from the same compile.
    pub thumbs: Option<isoline_core::Program>,
}

impl Document {
    /// A new graph from the starter text. It is not dirty: closing it
    /// unchanged loses nothing (#48).
    pub fn untitled(size: u32) -> Document {
        Document::with_text(None, STARTER.to_string(), STARTER.to_string(), size)
    }

    /// Open `path`; a missing file becomes a new, empty buffer with that path (like vim).
    pub fn open(path: &Path, size: u32) -> std::io::Result<Document> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Document::with_text(
                Some(path.to_path_buf()),
                text.clone(),
                text,
                size,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Document::with_text(
                Some(path.to_path_buf()),
                String::new(),
                String::new(),
                size,
            )),
            Err(e) => Err(e),
        }
    }

    fn with_text(path: Option<PathBuf>, text: String, saved: String, size: u32) -> Document {
        let (compiled, thumbs) = crate::thumbs::compile(&text, size);
        Document {
            thumbs,
            path,
            text,
            saved,
            compiled,
            size,
            generation: 0,
        }
    }

    pub fn name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled.isoline".into())
    }

    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    /// Recompile after the text (or size) changed.
    pub fn changed(&mut self) {
        (self.compiled, self.thumbs) = crate::thumbs::compile(&self.text, self.size);
        self.generation += 1;
    }

    pub fn set_size(&mut self, size: u32) {
        if size != self.size {
            self.size = size;
            self.changed();
        }
    }

    pub fn save(&mut self) -> std::io::Result<PathBuf> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| std::io::Error::other("no file name (use :w FILE)"))?;
        std::fs::write(&path, &self.text)?;
        self.saved = self.text.clone();
        Ok(path)
    }

    pub fn save_as(&mut self, path: PathBuf) -> std::io::Result<PathBuf> {
        self.path = Some(path);
        self.save()
    }

    /// Apply `isoline fmt` to the buffer. `Ok(true)` if the text changed;
    /// `Err` if it does not parse (the text is left alone).
    pub fn format(&mut self) -> Result<bool, String> {
        match isoline_lang::fmt::format(&self.text) {
            Ok(out) if out == self.text => Ok(false),
            Ok(out) => {
                self.text = out;
                self.changed();
                Ok(true)
            }
            Err(d) => Err(format!(
                "not formatted: {}",
                d.first().map_or("parse error", |d| d.message.as_str())
            )),
        }
    }

    /// Rewrite the value of param `index` in the source. Returns the new text span end.
    pub fn set_param(&mut self, index: usize, value: f64) -> bool {
        let Some(p) = self.compiled.params.get(index) else {
            return false;
        };
        let value = match p.range {
            Some((lo, hi)) => value.clamp(lo.min(hi), hi.max(lo)),
            None => value,
        };
        let new = format_param(value, p.ty);
        let span = p.value_span.range();
        if self.text.get(span.clone()) == Some(new.as_str()) {
            return false;
        }
        self.text.replace_range(span, &new);
        self.changed();
        true
    }

    /// Index of the statement (with its attributes) containing byte `offset`.
    pub fn statement_at(&self, offset: usize) -> Option<usize> {
        self.compiled.file.stmts.iter().position(|s| {
            let span = s.full_span();
            (span.start as usize..=span.end as usize).contains(&offset)
        })
    }
}

/// Compile `text` for a `size`² preview, without the thumbnail program (the
/// document itself uses [`crate::thumbs::compile`]).
#[cfg_attr(not(test), allow(dead_code))]
pub fn compile_at(text: &str, size: u32) -> Compiled {
    compile(
        text,
        &Options {
            width: size,
            height: size,
            ..Options::default()
        },
    )
}

/// Format a param value as source text: integers for `int`, short decimals otherwise.
pub fn format_param(v: f64, ty: Type) -> String {
    if ty == Type::Int {
        return format!("{}", v.round() as i64);
    }
    let mut s = format!("{v:.4}");
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    if s == "-0.0" {
        s = "0.0".into();
    }
    s
}

/// The slider range for a param: its declared range, or a guess around its value.
pub fn param_range(p: &isoline_lang::ParamInfo) -> (f64, f64) {
    if let Some((lo, hi)) = p.range
        && hi > lo
    {
        return (lo, hi);
    }
    let v = p.default;
    if (0.0..=1.0).contains(&v) && p.ty != Type::Int {
        (0.0, 1.0)
    } else {
        let m = (v.abs() * 2.0).max(1.0);
        (if v < 0.0 { -m } else { 0.0 }, m)
    }
}

/// Byte offset → character index (egui cursors count characters).
pub fn byte_to_char(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

/// Character index → byte offset.
pub fn char_to_byte(text: &str, ch: usize) -> usize {
    text.char_indices().nth(ch).map_or(text.len(), |(b, _)| b)
}

/// 1-based line and column of a byte offset.
pub fn line_col(text: &str, byte: usize) -> (usize, usize) {
    let before = &text[..byte.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_edits_are_text_edits() {
        let mut d = Document::with_text(
            None,
            "param gap = 0.03 in 0.0..0.1\nparam n: int = 4\nout o = uv.x * gap * n\n".into(),
            String::new(),
            64,
        );
        assert!(d.set_param(0, 0.05));
        assert!(d.text.starts_with("param gap = 0.05 in 0.0..0.1\n"));
        // Out-of-range values clamp to the declared range.
        d.set_param(0, 0.7);
        assert!(d.text.starts_with("param gap = 0.1 in"));
        d.set_param(1, 6.6);
        assert!(d.text.contains("param n: int = 7\n"), "{}", d.text);
        assert_eq!(d.compiled.params[1].value, 7.0);
        assert!(d.dirty());
    }

    #[test]
    fn format_buffer() {
        let mut d = Document::with_text(None, "let  a=1\nout o=a\n".into(), String::new(), 64);
        assert_eq!(d.format(), Ok(true));
        assert_eq!(d.text, "let a = 1\nout o = a\n");
        assert_eq!(d.format(), Ok(false));
        d.text = "let = ".into();
        assert!(d.format().is_err());
        assert_eq!(d.text, "let = ", "unparsable text is left alone");
    }

    #[test]
    fn formatting() {
        assert_eq!(format_param(0.5, Type::Float), "0.5");
        assert_eq!(format_param(2.0, Type::Float), "2.0");
        assert_eq!(format_param(0.12345, Type::Float), "0.1235");
        assert_eq!(format_param(-0.00001, Type::Float), "0.0");
        assert_eq!(format_param(3.4, Type::Int), "3");
    }

    #[test]
    fn positions() {
        let t = "ab\ncdé\nf";
        assert_eq!(line_col(t, 4), (2, 2));
        assert_eq!(byte_to_char(t, 7), 6);
        assert_eq!(char_to_byte(t, 6), 7);
    }

    /// The new-file text compiles with no diagnostics at all, is already
    /// formatted, and shows the canvas features: blocks, `#[pos]` on every
    /// node and a `#[preview]` (#20).
    #[test]
    fn starter_compiles() {
        let d = Document::untitled(128);
        assert!(!d.dirty(), "an unchanged new graph has nothing to save");
        assert!(
            d.compiled.diagnostics.is_empty(),
            "{:?}",
            d.compiled.diagnostics
        );
        assert_eq!(
            isoline_lang::fmt::format(STARTER).ok().as_deref(),
            Some(STARTER)
        );
        assert!(STARTER.contains("block ") && STARTER.contains("preview]"));
        let lines: Vec<&str> = STARTER.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            if ["param ", "let ", "out ", "block "]
                .iter()
                .any(|k| l.starts_with(k))
            {
                assert!(lines[i - 1].starts_with("#[pos("), "no #[pos] on `{l}`");
            }
        }
    }
}
