//! The open document: source text (the source of truth), its file, and the
//! latest compile result. Every edit made from the params or graph panes is a
//! text edit to a precise span, so it shows up in git exactly like a hand edit.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use isoline_core::Type;
use isoline_lang::Compiled;

pub const STARTER: &str = r#"// New graph. Edit me; the preview updates as you type.
#[pos(40, 0)]
param scale: int = 6 in 1..32
#[pos(40, 120)]
param soft = 0.004 in 0.0..0.05

#[pos(300, 0), preview]
block cells(freq: int = scale) -> h: float {
    worley(uv, freq=freq, jitter=0.9) |> smoothstep(0.0, 0.6) |> invert
}

#[pos(300, 200)]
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
    /// The preview size `(W, H)` the program is compiled for (affects
    /// `texel`); not square for a 2:1 preview (#148).
    pub size: (u32, u32),
    /// Bumped on every change; used to discard stale preview results.
    pub generation: u64,
    /// The node thumbnail program (#14), from the same compile.
    pub thumbs: Option<isoline_lang::Extra>,
    /// Every thumbnail hidden (#86): no thumbnail program is built.
    pub thumbs_hidden: bool,
    /// The image files the graph reads (#70), as they were at the last
    /// compile: a change to one recompiles, which reloads it.
    image_stamps: Vec<(PathBuf, Option<isoline_io::FileStamp>)>,
    /// When the image files were last looked at.
    images_checked: Instant,
}

/// How often the editor looks for changed image files.
pub const IMAGE_POLL: Duration = Duration::from_millis(500);

/// The current stamp of every image file `compiled` reads.
fn image_stamps(compiled: &Compiled) -> Vec<(PathBuf, Option<isoline_io::FileStamp>)> {
    compiled
        .images
        .iter()
        .map(|i| (i.path.clone(), isoline_io::FileStamp::of(&i.path)))
        .collect()
}

impl Document {
    /// A new graph from the starter text. It is not dirty: closing it
    /// unchanged loses nothing (#48).
    pub fn untitled(size: (u32, u32)) -> Document {
        Document::with_text(None, STARTER.to_string(), STARTER.to_string(), size)
    }

    /// Open `path`; a missing file becomes a new, empty buffer with that path (like vim).
    pub fn open(path: &Path, size: (u32, u32)) -> std::io::Result<Document> {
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

    fn with_text(path: Option<PathBuf>, text: String, saved: String, size: (u32, u32)) -> Document {
        let images = isoline_cli::images_for(path.as_deref());
        let (compiled, thumbs) = crate::thumbs::compile(&text, size, true, images);
        Document {
            image_stamps: image_stamps(&compiled),
            images_checked: Instant::now(),
            thumbs,
            thumbs_hidden: false,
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

    /// The text last loaded or saved: the base of a merge with the disk (#103).
    pub fn saved_text(&self) -> &str {
        &self.saved
    }

    /// The disk holds `text` now (a reload or merge, #103): the buffer is
    /// dirty when it differs.
    pub fn set_saved(&mut self, text: String) {
        self.saved = text;
    }

    /// Recompile after the text (or size) changed.
    pub fn changed(&mut self) {
        let images = isoline_cli::images_for(self.path.as_deref());
        (self.compiled, self.thumbs) =
            crate::thumbs::compile(&self.text, self.size, !self.thumbs_hidden, images);
        self.image_stamps = image_stamps(&self.compiled);
        self.images_checked = Instant::now();
        self.generation += 1;
    }

    /// Does the graph read image files (so they are worth polling)?
    pub fn reads_images(&self) -> bool {
        !self.image_stamps.is_empty()
    }

    /// Has an image file the graph reads changed (been written, created or
    /// removed) since the last compile? Looks at most every [`IMAGE_POLL`];
    /// the caller recompiles ([`Self::changed`]), which reloads the file
    /// and so the preview and the thumbnails (#70).
    pub fn images_changed(&mut self) -> bool {
        if !self.reads_images() || self.images_checked.elapsed() < IMAGE_POLL {
            return false;
        }
        self.images_checked = Instant::now();
        self.images_stale()
    }

    /// Has an image file changed since the last compile (no rate limit)?
    fn images_stale(&self) -> bool {
        self.image_stamps
            .iter()
            .any(|(p, s)| isoline_io::FileStamp::of(p) != *s)
    }

    pub fn set_size(&mut self, size: (u32, u32)) {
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
        let moved = self.path.as_deref().and_then(Path::parent) != path.parent();
        self.path = Some(path);
        let r = self.save();
        if moved && self.reads_images() {
            // Image paths are relative to the graph's folder.
            self.changed();
        }
        r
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

    /// Rewrite component `comp` of param `index` (component 0 of a scalar).
    /// For a vector written `vecN(a, b, …)` only that argument is rewritten;
    /// any other value (a splat `0.5`, an expression) is replaced by
    /// `vecN(…)` of the current components. `true` if the text changed.
    pub fn set_param_component(&mut self, index: usize, comp: usize, value: f64) -> bool {
        let Some(p) = self.compiled.params.get(index) else {
            return false;
        };
        if comp >= p.value.len() || p.ty == Type::Color {
            return false;
        }
        let value = match p.range {
            Some((lo, hi)) => value.clamp(lo.min(hi), hi.max(lo)),
            None => value,
        };
        let new = format_param(value, p.ty);
        let (span, new) = if p.ty.is_scalar() {
            (p.value_span, new)
        } else if let Some(args) = vector_args(&self.compiled.file, p) {
            (args[comp], new)
        } else {
            let mut v = p.value.clone();
            v[comp] = value;
            (p.value_span, format_vector(&v, p.ty))
        };
        self.replace(span, &new)
    }

    /// Rewrite colour param `index` as the sRGBA colour `rgba`: a colour
    /// literal keeps its form ([`crate::widgets::Hex::write`]); any other
    /// value becomes `#rrggbb` (`#rrggbbaa` if translucent).
    pub fn set_param_color(&mut self, index: usize, rgba: [u8; 4]) -> bool {
        let Some(p) = self.compiled.params.get(index) else {
            return false;
        };
        if p.ty != Type::Color {
            return false;
        }
        let old = self.text.get(p.value_span.range()).unwrap_or("");
        let new = crate::widgets::Hex::parse(old)
            .unwrap_or_default()
            .write(rgba);
        self.replace(p.value_span, &new)
    }

    /// The sRGBA bytes a colour param shows: its literal's, else its value's.
    pub fn param_rgba(&self, index: usize) -> Option<[u8; 4]> {
        let p = self.compiled.params.get(index)?;
        if p.ty != Type::Color {
            return None;
        }
        let old = self.text.get(p.value_span.range()).unwrap_or("");
        Some(match crate::widgets::Hex::parse(old) {
            Some(h) => h.rgba,
            None => crate::widgets::linear_to_rgba(&p.value),
        })
    }

    fn replace(&mut self, span: isoline_lang::Span, new: &str) -> bool {
        let span = span.range();
        if self.text.get(span.clone()) == Some(new) {
            return false;
        }
        self.text.replace_range(span, new);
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

pub use isoline_edit::doc::compile_at;

/// Marks a structural param's slider (after its type).
pub const STRUCTURAL_MARK: &str = "◆";

/// The hover note for a structural param's slider; `None` for a param whose
/// change only rewrites the GPU's uniform buffer (docs/design/compiler.md).
pub fn structural_note(p: &isoline_lang::ParamInfo) -> Option<&'static str> {
    p.structural.then_some(
        "structural: its value shapes the program (an octave count, a seed, a tiling \
         frequency…), so changing it rebuilds the GPU pipeline",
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

/// A param's value as the panes show it: `0.5`, or `0.1, 0.0` for a vector.
pub fn format_param_value(p: &isoline_lang::ParamInfo) -> String {
    if p.ty == Type::Color {
        return crate::widgets::Hex::default().write(crate::widgets::linear_to_rgba(&p.value));
    }
    let v: Vec<String> = p.value.iter().map(|&x| format_param(x, p.ty)).collect();
    v.join(", ")
}

/// `vec2(0.1, 0.0)`: a vector value as source text.
pub fn format_vector(v: &[f64], ty: Type) -> String {
    let v: Vec<String> = v.iter().map(|&x| format_param(x, Type::Float)).collect();
    format!("{ty}({})", v.join(", "))
}

/// The span of each argument when vector param `p` is written as a plain
/// `vecN(a, b, …)` with one positional argument per component.
fn vector_args(
    file: &isoline_lang::ast::File,
    p: &isoline_lang::ParamInfo,
) -> Option<Vec<isoline_lang::Span>> {
    use isoline_lang::ast::{CallStyle, ExprKind, StmtKind};
    let s = file
        .stmts
        .iter()
        .find(|s| s.kind == StmtKind::Param && s.name.name == p.name)?;
    let ExprKind::Call {
        func,
        args,
        style: CallStyle::Plain,
    } = &s.value.kind
    else {
        return None;
    };
    (func.name == p.ty.to_string()
        && args.len() == p.value.len()
        && args.iter().all(|a| a.name.is_none()))
    .then(|| args.iter().map(|a| a.value.span).collect())
}

/// The slider range for a param: its declared range, or a guess around its
/// value (around every component of a vector).
pub fn param_range(p: &isoline_lang::ParamInfo) -> (f64, f64) {
    if let Some((lo, hi)) = p.range
        && hi > lo
    {
        return (lo, hi);
    }
    let unit = p.default.iter().all(|v| (0.0..=1.0).contains(v));
    if unit && p.ty != Type::Int {
        (0.0, 1.0)
    } else {
        let big = p.default.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        let m = (big * 2.0).max(1.0);
        let neg = p.default.iter().any(|&v| v < 0.0);
        (if neg { -m } else { 0.0 }, m)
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

/// The byte offset of 1-based line `line`, column `col` (in chars), clamped
/// to the end of that line and of the text.
pub fn byte_at(text: &str, line: usize, col: usize) -> usize {
    let mut start = 0;
    for _ in 1..line.max(1) {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return text.len(),
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    let line_text = text[start..end].trim_end_matches('\r');
    start
        + line_text
            .char_indices()
            .nth(col.max(1) - 1)
            .map_or(line_text.len(), |(b, _)| b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The preview and thumbnail reload path (#70): a graph that reads an
    /// image notices when the file changes, and recompiling reads the new
    /// file into both the preview program and the thumbnail program.
    #[test]
    fn a_changed_image_is_reloaded() {
        let dir = std::env::temp_dir().join(format!("isoline-doc-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tests = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests");
        let img = dir.join("rock.png");
        std::fs::copy(format!("{tests}/images/tile.png"), &img).unwrap();
        let graph = dir.join("g.isoline");
        std::fs::write(
            &graph,
            "#[preview]
let t = image(\"rock.png\")
out o = t
",
        )
        .unwrap();
        let mut d = Document::open(&graph, (16, 16)).unwrap();
        assert!(!d.compiled.has_errors(), "{:?}", d.compiled.diagnostics);
        assert!(d.reads_images() && !d.images_stale());
        let hash = |d: &Document| d.compiled.staged.as_ref().unwrap().to_string();
        let thumb = |d: &Document| d.thumbs.as_ref().unwrap().program.to_string();
        let (before, thumb_before) = (hash(&d), thumb(&d));
        // Thumbnails of image reads are kept, with the image pass.
        assert!(thumb_before.contains("image "), "{thumb_before}");
        // Rate-limited: just compiled, so not looked at yet.
        assert!(!d.images_changed());

        std::fs::copy(format!("{tests}/golden/rings_albedo.png"), &img).unwrap();
        assert!(d.images_stale());
        let generation = d.generation;
        d.changed();
        assert!(d.generation > generation && !d.images_stale());
        assert_ne!(hash(&d), before);
        assert_ne!(thumb(&d), thumb_before);

        // Removed: an error on the path, and still watched, so putting it
        // back is noticed.
        std::fs::remove_file(&img).unwrap();
        assert!(d.images_stale());
        d.changed();
        assert_eq!(d.compiled.diagnostics[0].code, "E0227");
        std::fs::copy(format!("{tests}/images/tile.png"), &img).unwrap();
        assert!(d.images_stale());
        d.changed();
        assert!(!d.compiled.has_errors());
        assert_eq!(hash(&d), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn param_edits_are_text_edits() {
        let mut d = Document::with_text(
            None,
            "param gap = 0.03 in 0.0..0.1\nparam n: int = 4\nout o = uv.x * gap * n\n".into(),
            String::new(),
            (64, 64),
        );
        assert!(d.set_param_component(0, 0, 0.05));
        assert!(d.text.starts_with("param gap = 0.05 in 0.0..0.1\n"));
        // Out-of-range values clamp to the declared range.
        d.set_param_component(0, 0, 0.7);
        assert!(d.text.starts_with("param gap = 0.1 in"));
        d.set_param_component(1, 0, 6.6);
        assert!(d.text.contains("param n: int = 7\n"), "{}", d.text);
        assert_eq!(d.compiled.params[1].value, [7.0]);
        assert!(d.dirty());
    }

    /// #66: a drag on a non-structural slider keeps the GPU program's
    /// structure (so the preview reuses its pipeline and only rewrites the
    /// uniform buffer); a structural one changes it and says so.
    #[test]
    fn non_structural_drags_keep_the_gpu_structure() {
        let mut d = Document::with_text(
            None,
            "param gap = 0.03 in 0.0..0.1\nparam o: int = 3 in 1..8\n\
             out m = bricks(uv, rows=4, cols=2, gap=gap) |> fill(soft=gap * 0.1)\n\
             out n = fbm(uv, freq=4, octaves=o)\n"
                .into(),
            String::new(),
            (64, 64),
        );
        let gpu = |d: &Document| d.compiled.gpu_program.clone().unwrap();
        let (gap, o) = (&d.compiled.params[0], &d.compiled.params[1]);
        assert!(structural_note(gap).is_none());
        assert!(structural_note(o).is_some());
        let before = gpu(&d);
        for v in [0.05, 0.0, 0.08] {
            assert!(d.set_param_component(0, 0, v));
            let after = gpu(&d);
            assert!(before.same_structure(&after), "gap = {v}");
            assert_ne!(before.uniforms, after.uniforms);
        }
        assert!(d.set_param_component(1, 0, 5.0));
        assert!(!before.same_structure(&gpu(&d)));
    }

    /// #171: dragging an operand of `a - 0.4` across zero, frame by frame,
    /// keeps the GPU program's structure (only the uniform buffer changes,
    /// #138), and the value in effect falls with the drag.
    #[test]
    fn operand_drags_across_zero_keep_the_gpu_structure() {
        let mut d = Document::with_text(
            None,
            "let a = uv.x\nlet b = a - 0.4\nout o = b\n".into(),
            String::new(),
            (64, 64),
        );
        let gpu = |d: &Document| d.compiled.gpu_program.clone().unwrap();
        let before = gpu(&d);
        let mut last = before.uniforms.clone();
        for v in ["0.2", "0.0", "-0.2", "-0.4", "0.1"] {
            let c = &d.compiled;
            let g = isoline_edit::graph::build(&d.text, c);
            let n = g.nodes.iter().find(|n| n.name == "b").unwrap();
            let input = n.inputs.len() - 1;
            let (_, r) = isoline_edit::actions::set_value(&d.text, &c.file, n, input, v).unwrap();
            d.text = r.unwrap();
            assert!(d.text.contains("let b = a - "), "{}", d.text);
            d.changed();
            let after = gpu(&d);
            assert!(before.same_structure(&after), "{v}: {}", d.text);
            assert_ne!(last, after.uniforms, "{v}");
            last = after.uniforms;
        }
    }

    /// #173: dragging one component of a vector literal, a bezier's
    /// argument or an expression's operand, across zero too, rewrites only
    /// that component and keeps the GPU program's structure (#138).
    #[test]
    fn vector_component_drags_keep_the_gpu_structure() {
        let mut d = Document::with_text(
            None,
            "let bz = bezier(uv, vec2(0.2, 0.8), vec2(0.5, 0.2), vec2(0.8, 0.8))\n\
             let m = uv * vec2(0.5, 0.5)\nout o = bz + m.x\n"
                .into(),
            String::new(),
            (64, 64),
        );
        let gpu = |d: &Document| d.compiled.gpu_program.clone().unwrap();
        let before = gpu(&d);
        let mut last = before.uniforms.clone();
        for (node, row, part, v) in [
            ("bz", 1, 0, "0.1"),
            ("bz", 1, 0, "-0.1"),
            ("bz", 2, 1, "0.0"),
            ("bz", 3, 1, "0.75"),
            ("m", 1, 0, "-0.25"),
            ("m", 1, 0, "0.3"),
        ] {
            let c = &d.compiled;
            let g = isoline_edit::graph::build(&d.text, c);
            let n = g.nodes.iter().find(|n| n.name == node).unwrap();
            let (t, lit) = crate::canvas::slot_lit(n, row).unwrap();
            assert!(
                matches!(lit, crate::widgets::Lit::Vec(2, _)),
                "{node}.{row}: {t}"
            );
            let (cur, _) = crate::canvas::field_lit(n, row, Some(part)).unwrap();
            let with = crate::widgets::with_component(&t, part, v).unwrap();
            let (_, r) = isoline_edit::actions::set_value(&d.text, &c.file, n, row, &with).unwrap();
            let next = r.unwrap();
            assert_eq!(
                next.replacen(&with, &t, 1),
                d.text,
                "only {node}.{row} changes ({cur} → {v})"
            );
            d.text = next;
            d.changed();
            let after = gpu(&d);
            assert!(before.same_structure(&after), "{node} {v}: {}", d.text);
            assert_ne!(last, after.uniforms, "{node} {v}");
            last = after.uniforms;
        }
        assert!(
            d.text
                .contains("bezier(uv, vec2(-0.1, 0.8), vec2(0.5, 0.0), vec2(0.8, 0.75))")
        );
        assert!(d.text.contains("let m = uv * vec2(0.3, 0.5)"), "{}", d.text);
    }

    /// A document holding `src`, formatted.
    fn formatted(src: &str) -> Document {
        let text = isoline_lang::fmt::format(src).unwrap();
        Document::with_text(None, text, String::new(), (64, 64))
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compile_at(text, 16);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    #[test]
    fn vector_param_edits_rewrite_one_argument() {
        let mut d = formatted(
            "param gap = 0.1\nparam offset = vec2(gap, -0.5) in -1.0..1.0\nparam s: vec3 = 0.5\nout o = uv + offset + s.xy\n",
        );
        assert_eq!(d.compiled.params[1].value, [0.1, -0.5]);
        // Only `y`'s argument changes; `gap` stays a reference.
        assert!(d.set_param_component(1, 1, 0.25));
        assert!(d.text.contains("= vec2(gap, 0.25) in"), "{}", d.text);
        // Clamped per component.
        d.set_param_component(1, 1, 3.0);
        assert!(d.text.contains("vec2(gap, 1.0)"), "{}", d.text);
        // A splat is written out as a constructor.
        assert!(d.set_param_component(2, 2, 0.75));
        assert!(
            d.text.contains("param s: vec3 = vec3(0.5, 0.5, 0.75)\n"),
            "{}",
            d.text
        );
        assert_eq!(d.compiled.params[2].value, [0.5, 0.5, 0.75]);
        assert!(!d.set_param_component(2, 3, 1.0), "no fourth component");
        clean(&d.text);
    }

    #[test]
    fn colour_param_edits_keep_the_literal_form() {
        let mut d = formatted(
            "param a = #fc8\nparam b: color = #FFCD75\nparam c: color = rgb(1.0, 0.0, 0.0)\nout o = a * b * c\n",
        );
        assert_eq!(d.param_rgba(0), Some([0xff, 0xcc, 0x88, 0xff]));
        assert_eq!(d.param_rgba(2), Some([0xff, 0, 0, 0xff]));
        assert!(d.set_param_color(0, [0x11, 0x22, 0x33, 0xff]));
        assert!(d.text.contains("= #123\n"), "{}", d.text);
        assert!(d.set_param_color(0, [0x12, 0x22, 0x33, 0xff]));
        assert!(d.text.contains("= #122233\n"), "{}", d.text);
        assert!(d.set_param_color(1, [0xab, 0xcd, 0xef, 0x80]));
        assert!(d.text.contains("param b: color = #ABCDEF80\n"));
        // A constructor call keeps its form (#98): linear floats for `rgb`.
        assert!(d.set_param_color(2, [0, 0x80, 0, 0xff]));
        assert!(
            d.text.contains("param c: color = rgb(0.0, 0.2159, 0.0)\n"),
            "{}",
            d.text
        );
        assert!(!d.set_param_color(2, [0, 0x80, 0, 0xff]), "no change");
        assert!(!d.set_param_component(2, 0, 0.5), "colours are picked");
        clean(&d.text);
        assert_eq!(format_param_value(&d.compiled.params[2]), "#008000");
    }

    #[test]
    fn vector_ranges_cover_every_component() {
        let d = Document::with_text(
            None,
            "param o = vec2(0.2, -3.0)\nparam u = vec3(0.1, 0.2, 0.9)\nout x = uv + o + u.xy\n"
                .into(),
            String::new(),
            (64, 64),
        );
        assert_eq!(param_range(&d.compiled.params[0]), (-6.0, 6.0));
        assert_eq!(param_range(&d.compiled.params[1]), (0.0, 1.0));
        assert_eq!(format_param_value(&d.compiled.params[0]), "0.2, -3.0");
        assert_eq!(format_vector(&[0.1, 0.0], Type::Vec2), "vec2(0.1, 0.0)");
    }

    #[test]
    fn format_buffer() {
        let mut d =
            Document::with_text(None, "let  a=1\nout o=a\n".into(), String::new(), (64, 64));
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
        let d = Document::untitled((128, 128));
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
