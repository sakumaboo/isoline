//! Inline widgets for literal block inputs (#12, docs/DESIGN.md §14.3).
//!
//! A block input bound to a literal is edited in place on its node, as in
//! ComfyUI:
//!
//! - **numbers** (`float` / `int` literals, negatives included): a drag-value.
//!   Dragging sideways scrubs it, in steps scaled to the value's magnitude
//!   when the drag started ([`quantum`]; ints step by 1); Shift makes the
//!   steps ten times finer. A double-click types a value.
//! - **colours** (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`): a swatch that
//!   opens a colour picker. Picking rewrites the literal in its own form
//!   ([`Hex::write`]). Colour literals that are not a whole input binding
//!   (`gradient_map` stops, a colour param, a colour in an expression) get a
//!   swatch in the node's strip instead (#50).
//!
//! Block inputs have no enum type, so there is no dropdown: the enum-valued
//! arguments of builtins (`basis=`, `mode=`) only appear inside expressions.
//! Any other binding (`vec2(…)`, a call) keeps its read-only text label.
//!
//! Every change rewrites the literal's span in the source ([`set_literal`])
//! and goes through the shared history; a whole drag is one undo step
//! ([`Run`]).

use isoline_core::Type;
use isoline_lang::ast::{File, StmtKind};

use crate::history::{History, Snapshot};

/// A colour literal as written: its sRGBA bytes, how many hex digits it has
/// (3, 4, 6 or 8) and whether they are upper case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hex {
    pub rgba: [u8; 4],
    pub digits: u8,
    pub upper: bool,
}

impl Default for Hex {
    /// Opaque black written `#rrggbb`: the form for a colour with no literal.
    fn default() -> Hex {
        Hex {
            rgba: [0, 0, 0, 255],
            digits: 6,
            upper: false,
        }
    }
}

impl Hex {
    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    pub fn parse(text: &str) -> Option<Hex> {
        let hex = text.trim().strip_prefix('#')?;
        let digits = hex.len();
        if !matches!(digits, 3 | 4 | 6 | 8) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut rgba = [0, 0, 0, 255];
        let short = digits <= 4;
        let width = if short { 1 } else { 2 };
        for (k, c) in rgba.iter_mut().enumerate().take(digits / width) {
            let v = u8::from_str_radix(&hex[k * width..(k + 1) * width], 16).ok()?;
            *c = if short { v * 17 } else { v };
        }
        Some(Hex {
            rgba,
            digits: digits as u8,
            upper: hex.chars().any(|c| c.is_ascii_uppercase()),
        })
    }

    /// The colour `rgba` written in this literal's form: the short form only
    /// if the colour fits it (every byte `0xNN` with equal nibbles), else the
    /// long one; alpha digits if the literal had them or `rgba` is
    /// translucent; the same letter case.
    pub fn write(self, rgba: [u8; 4]) -> String {
        let alpha = self.digits == 4 || self.digits == 8 || rgba[3] != 255;
        let used = if alpha { &rgba[..] } else { &rgba[..3] };
        let short = self.digits <= 4 && used.iter().all(|b| b % 17 == 0);
        let mut s = String::from("#");
        for b in used {
            if short {
                s.push_str(&format!("{:x}", b / 17));
            } else {
                s.push_str(&format!("{b:02x}"));
            }
        }
        if self.upper { s.to_uppercase() } else { s }
    }
}

/// Linear RGBA components (a `color` value, 3 or 4 of them) as sRGBA bytes,
/// the inverse of how a colour literal is read.
pub fn linear_to_rgba(v: &[f64]) -> [u8; 4] {
    let byte = |x: f64| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let srgb = |c: f64| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    };
    let at = |i: usize, d: f64| v.get(i).copied().unwrap_or(d);
    [
        byte(srgb(at(0, 0.0))),
        byte(srgb(at(1, 0.0))),
        byte(srgb(at(2, 0.0))),
        byte(at(3, 1.0)),
    ]
}

/// Below this zoom widgets are drawn as plain text and take no input.
pub const MIN_ZOOM: f32 = 0.6;

/// A literal a widget can edit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lit {
    Int(i64),
    Float(f64),
    /// A colour literal, in any of its forms.
    Color(Hex),
}

/// The widget literal in `text` (a binding's source), for an input of type
/// `ty`: a number for a `float`, `int` or untyped input, a colour literal
/// for a `color`, `vec4` or untyped input. `None` for anything else.
pub fn parse(text: &str, ty: Option<Type>) -> Option<Lit> {
    let t = text.trim();
    if t.starts_with('#') {
        if !matches!(ty, None | Some(Type::Color | Type::Vec4)) {
            return None;
        }
        return Hex::parse(t).map(Lit::Color);
    }
    let digits = t.strip_prefix('-').unwrap_or(t);
    if digits.is_empty()
        || !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return None;
    }
    let v: f64 = t.parse().ok()?;
    let int = !digits.contains('.');
    match ty {
        Some(Type::Int) if int => t.parse().ok().map(Lit::Int),
        Some(Type::Float) => Some(Lit::Float(v)),
        None if int => t.parse().ok().map(Lit::Int),
        None => Some(Lit::Float(v)),
        _ => None,
    }
}

/// How a literal is written back.
pub fn text(lit: Lit) -> String {
    match lit {
        Lit::Int(i) => i.to_string(),
        Lit::Float(v) => shortest(v),
        Lit::Color(h) => h.write(h.rgba),
    }
}

/// `v` as a float literal: the shortest text that reads back as `v`, always
/// with a decimal point (`2.0`, `0.004`).
fn shortest(v: f64) -> String {
    let mut s = format!("{v}");
    if !s.contains('.') {
        s.push_str(".0");
    }
    if s == "-0.0" {
        s = "0.0".into();
    }
    s
}

/// The drag step for a float starting at `v`: one hundredth of its order of
/// magnitude (`0.004` → `0.00001`, `0.5` → `0.001`, `3.0` → `0.01`); `0.01`
/// for zero.
pub fn quantum(v: f64) -> f64 {
    let mag = if v.abs() < 1e-9 { 1.0 } else { v.abs() };
    10f64.powi(mag.log10().floor() as i32 - 2)
}

/// `v` rounded to multiples of `q` and written with just the decimals `q`
/// needs, trailing zeros trimmed (but keeping `.0`), like the params pane.
pub fn format_float(v: f64, q: f64) -> String {
    let dec = (-q.log10()).ceil().clamp(1.0, 10.0) as usize;
    let v = (v / q).round() * q;
    let mut s = format!("{v:.dec$}");
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    if s == "-0.0" {
        s = "0.0".into();
    }
    s
}

/// Screen pixels of drag per integer step (four times as many with Shift).
pub const INT_PX: f32 = 6.0;

/// The text of number literal `start` after a sideways drag of `dx` screen
/// pixels; `fine` (Shift) makes the steps ten times finer for floats and
/// four times slower for ints. `None` for a colour.
pub fn dragged(start: Lit, dx: f32, fine: bool) -> Option<String> {
    match start {
        Lit::Int(i) => {
            let px = if fine { INT_PX * 4.0 } else { INT_PX };
            Some((i + (dx / px).round() as i64).to_string())
        }
        Lit::Float(v) => {
            let q = quantum(v) / if fine { 10.0 } else { 1.0 };
            Some(format_float(v + dx as f64 * q, q))
        }
        Lit::Color(..) => None,
    }
}

/// The text for a typed value, in the kind of `like`: ints round, floats are
/// written shortest. `None` if `typed` is not a finite number.
pub fn typed(typed: &str, like: Lit) -> Option<String> {
    let v: f64 = typed.trim().parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    match like {
        Lit::Int(_) => Some((v.round() as i64).to_string()),
        Lit::Float(_) => Some(shortest(v)),
        Lit::Color(..) => None,
    }
}

/// `text` with the binding of input `input` of the block at statement `stmt`
/// of `file` (parsed from `text`) replaced by `lit`: a span rewrite, so the
/// rest of the file is untouched.
pub fn set_literal(
    text: &str,
    file: &File,
    stmt: usize,
    input: usize,
    lit: &str,
) -> Result<String, String> {
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    if s.kind != StmtKind::Block {
        return Err(format!("`{}` is not a block", s.name.name));
    }
    let b = s.block.as_deref().ok_or("not a block")?;
    let inp = b.inputs.get(input).ok_or("no such input")?;
    let binding = inp
        .binding
        .as_ref()
        .ok_or_else(|| format!("{}.{} has no value", s.name.name, inp.name.name))?;
    let mut out = text.to_string();
    out.replace_range(binding.span.range(), lit);
    Ok(out)
}

/// `text` with the literal at `span` replaced by `lit` (a colour literal in a
/// swatch strip or the code pane, #50). `Err` unless `span` holds a colour
/// literal, so a stale span never rewrites anything else.
pub fn set_span(text: &str, span: isoline_lang::Span, lit: &str) -> Result<String, String> {
    match text.get(span.range()) {
        Some(old) if Hex::parse(old).is_some() => {
            let mut out = text.to_string();
            out.replace_range(span.range(), lit);
            Ok(out)
        }
        _ => Err("that colour literal has moved; try again".into()),
    }
}

/// The colour literals of `text` (`#` and 3, 4, 6 or 8 hex digits, as the
/// lexer reads them, attributes included), with their spans: every swatch of
/// the code pane (#50).
pub fn color_literals(text: &str) -> Vec<(isoline_lang::Span, Hex)> {
    isoline_lang::lexer::lex(text)
        .tokens
        .iter()
        .filter(|t| t.tok == isoline_lang::lexer::Tok::Color)
        .filter_map(|t| Some((t.span, Hex::parse(text.get(t.span.range())?)?)))
        .collect()
}

/// Coalesces the edits of one gesture (a press-drag-release on a widget)
/// into one undo step, as the params pane does for its sliders: the step is
/// recorded at the gesture's first edit; later edits with the same label
/// while the pointer stays down join it.
#[derive(Debug, Default)]
pub struct Run(Option<String>);

impl Run {
    /// An edit labelled `label` (e.g. "set mask.soft"); `before` is the
    /// buffer just before it.
    pub fn edit(
        &mut self,
        history: &mut History,
        before: Snapshot,
        label: String,
        pointer_down: bool,
    ) {
        if self.0.as_ref() != Some(&label) {
            history.record(before, Some(label.clone()));
        }
        self.0 = pointer_down.then_some(label);
    }

    /// The pointer is up (or the buffer was replaced): the gesture is over.
    pub fn end(&mut self) {
        self.0 = None;
    }
}

/// Call inside an open menu (#58): Tab moves the keyboard focus through the
/// menu's own entries, and Enter or Space presses the focused one. Without
/// this, egui hands Tab focus to the first focusable widget of the frame,
/// which is under the menu. While the menu is open, the widgets under it
/// take no clicks: a click outside only closes the menu.
pub fn menu_keys(ui: &egui::Ui) {
    let layer = ui.layer_id();
    ui.ctx().memory_mut(|m| m.set_modal_layer(layer));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap()
    }

    fn compiled(src: &str) -> isoline_lang::Compiled {
        crate::doc::compile_at(src, 16)
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    #[test]
    fn literals_parse_by_input_type() {
        use Type::*;
        assert_eq!(parse("0.004", Some(Float)), Some(Lit::Float(0.004)));
        assert_eq!(parse("-0.5", Some(Float)), Some(Lit::Float(-0.5)));
        // An int literal in a float input edits as a float.
        assert_eq!(parse("6", Some(Float)), Some(Lit::Float(6.0)));
        assert_eq!(parse("8", Some(Int)), Some(Lit::Int(8)));
        assert_eq!(parse("-3", None), Some(Lit::Int(-3)));
        assert_eq!(parse("1.5", Some(Int)), None);
        assert_eq!(
            parse("#8a4b2f", Some(Color)),
            Some(Lit::Color(Hex::parse("#8a4b2f").unwrap()))
        );
        assert_eq!(
            parse("#C47A52", None),
            Some(Lit::Color(Hex::parse("#C47A52").unwrap()))
        );
        for no in [
            "#ffff0",
            "vec2(0.5, 0.5)",
            "gap",
            "sea * 2",
            "1e3",
            "-",
            ".",
            "- 1",
        ] {
            assert_eq!(parse(no, None), None, "{no} keeps its label");
        }
        assert_eq!(parse("#8a4b2f", Some(Float)), None);
        assert_eq!(parse("0.5", Some(Vec2)), None);
        // Every colour form, in colour, vec4 and untyped inputs.
        for (t, ty) in [
            ("#fff", None),
            ("#fc8a", Some(Color)),
            ("#00000080", Some(Vec4)),
        ] {
            assert_eq!(parse(t, ty), Hex::parse(t).map(Lit::Color), "{t}");
        }
        assert_eq!(parse("#fff", Some(Vec3)), None);
        assert_eq!(parse("as_sdf(1.0)", Some(Sdf)), None);
    }

    #[test]
    fn hex_literals_keep_their_form() {
        let h = |t: &str| Hex::parse(t).unwrap();
        assert_eq!(h("#fc8").rgba, [0xff, 0xcc, 0x88, 0xff]);
        assert_eq!(h("#fc88").rgba, [0xff, 0xcc, 0x88, 0x88]);
        assert_eq!(h(" #FFCD75 ").rgba, [0xff, 0xcd, 0x75, 0xff]);
        assert_eq!(h("#00000080").rgba, [0, 0, 0, 0x80]);
        assert!(h("#ABC").upper && !h("#abc").upper && !h("#123").upper);
        for no in ["#ff", "#fffff", "#ggg", "fff", "#", "#ffcd7"] {
            assert_eq!(Hex::parse(no), None, "{no}");
        }
        // Short stays short only when the colour fits it.
        assert_eq!(h("#fc8").write([0x11, 0x22, 0x33, 0xff]), "#123");
        assert_eq!(h("#fc8").write([0x12, 0x22, 0x33, 0xff]), "#122233");
        assert_eq!(h("#FC8").write([0xaa, 0xbb, 0xcc, 0xff]), "#ABC");
        // Alpha digits are kept when written, and added when needed.
        assert_eq!(h("#fc88").write([0xff, 0, 0, 0xff]), "#f00f");
        assert_eq!(h("#fc8").write([0xff, 0, 0, 0x88]), "#f008");
        assert_eq!(h("#ffcd75").write([1, 2, 3, 0x80]), "#01020380");
        assert_eq!(h("#ffcd7580").write([1, 2, 3, 0xff]), "#010203ff");
        assert_eq!(h("#ffcd75").write([0x11, 0x22, 0x33, 0xff]), "#112233");
        assert_eq!(Hex::default().write([0xff, 0xcd, 0x75, 0xff]), "#ffcd75");
        // Every written literal reads back as the same colour.
        for (lit, c) in [("#fc8", [7, 200, 13, 255]), ("#abcd", [0, 0, 0, 9])] {
            assert_eq!(h(&h(lit).write(c)).rgba, c);
        }
    }

    #[test]
    fn linear_values_round_trip_to_bytes() {
        let lin = |b: u8| f64::from(isoline_lang::lexer::srgb_to_linear(f32::from(b) / 255.0));
        for b in [0u8, 1, 10, 117, 128, 200, 254, 255] {
            assert_eq!(linear_to_rgba(&[lin(b), lin(b), lin(b), 1.0])[..3], [b; 3]);
        }
        assert_eq!(linear_to_rgba(&[2.0, -1.0, 0.0]), [255, 0, 0, 255]);
        assert_eq!(linear_to_rgba(&[0.0, 0.0, 0.0, 0.5])[3], 128);
    }

    #[test]
    fn drags_step_by_magnitude() {
        assert!((quantum(0.004) - 1e-5).abs() < 1e-15);
        assert!((quantum(0.5) - 1e-3).abs() < 1e-15);
        assert!((quantum(3.0) - 0.01).abs() < 1e-12);
        let f = |v, dx, fine| dragged(Lit::Float(v), dx, fine).unwrap();
        assert_eq!(f(0.004, 0.0, false), "0.004");
        assert_eq!(f(0.004, 100.0, false), "0.005");
        assert_eq!(f(0.004, 30.0, false), "0.0043");
        assert_eq!(f(0.004, 30.0, true), "0.00403");
        assert_eq!(f(0.004, 35.0, true), "0.004035");
        assert_eq!(f(0.5, 100.0, false), "0.6");
        assert_eq!(f(0.5, -600.0, false), "-0.1");
        assert_eq!(f(-0.5, 500.0, false), "0.0");
        assert_eq!(f(3.0, 1.0, false), "3.01");
        assert_eq!(f(0.0, 7.0, false), "0.07");
        let i = |v, dx, fine| dragged(Lit::Int(v), dx, fine).unwrap();
        assert_eq!(i(8, 0.0, false), "8");
        assert_eq!(i(8, INT_PX * 3.0, false), "11");
        assert_eq!(i(8, INT_PX * 3.0, true), "9");
        assert_eq!(i(2, -INT_PX * 5.0, false), "-3");
        assert_eq!(dragged(Lit::Color(Hex::default()), 10.0, false), None);
    }

    #[test]
    fn typed_values_keep_the_literal_kind() {
        assert_eq!(typed(" 0.25 ", Lit::Float(0.0)).as_deref(), Some("0.25"));
        assert_eq!(typed("2", Lit::Float(0.0)).as_deref(), Some("2.0"));
        assert_eq!(typed("-0", Lit::Float(0.0)).as_deref(), Some("0.0"));
        assert_eq!(typed("2.6", Lit::Int(0)).as_deref(), Some("3"));
        assert_eq!(typed("abc", Lit::Int(0)), None);
        assert_eq!(typed("inf", Lit::Float(0.0)), None);
        assert_eq!(
            text(Lit::Color(Hex::parse("#2b1d14").unwrap())),
            "#2b1d14".to_string()
        );
        assert_eq!(text(Lit::Color(Hex::parse("#2B1D14").unwrap())), "#2B1D14");
        assert_eq!(text(Lit::Color(Hex::parse("#fC8a").unwrap())), "#FC8A");
    }

    /// The block statement called `name` in `text`.
    fn block(text: &str, name: &str) -> usize {
        let c = compiled(text);
        c.file
            .stmts
            .iter()
            .position(|s| s.name.name == name && s.kind == StmtKind::Block)
            .unwrap()
    }

    #[test]
    fn set_literal_rewrites_only_the_span() {
        let t = example();
        let file = compiled(&t).file;
        let mask = block(&t, "mask");
        let shape = block(&t, "shape");
        // Float, negative float.
        for lit in ["0.0125", "-0.25"] {
            let out = set_literal(&t, &file, mask, 1, lit).unwrap();
            assert_eq!(
                out,
                t.replace("soft: float = 0.004", &format!("soft: float = {lit}"))
            );
            clean(&out);
        }
        // Int: disconnect `rows` first so it holds a literal.
        let t2 = t.replace("rows: int = rows", "rows: int = 8");
        let file2 = compiled(&t2).file;
        for lit in ["12", "-2"] {
            let out = set_literal(&t2, &file2, shape, 0, lit).unwrap();
            assert!(out.contains(&format!("block shape(rows: int = {lit}, cols")));
            assert_eq!(isoline_lang::fmt::format(&out).unwrap(), out);
        }
        clean(&set_literal(&t2, &file2, shape, 0, "12").unwrap());
        // Colour.
        let t3 = t.replace(
            "#[pos(1160, 360)]",
            "#[pos(1400, 80)]\nblock tint(c: color = #8a4b2f) -> o: color {\n    c\n}\n\n#[pos(1160, 360)]",
        );
        let t3 = isoline_lang::fmt::format(&t3).unwrap();
        clean(&t3);
        let file3 = compiled(&t3).file;
        let tint = block(&t3, "tint");
        let lit = Hex::parse("#8a4b2f")
            .unwrap()
            .write([0x10, 0xa0, 0xff, 0xff]);
        let out = set_literal(&t3, &file3, tint, 0, &lit).unwrap();
        assert!(out.contains("block tint(c: color = #10a0ff) -> o: color {"));
        clean(&out);
        // Errors.
        assert!(set_literal(&t, &file, 0, 0, "1").is_err());
        assert!(set_literal(&t, &file, mask, 9, "1").is_err());
    }

    /// A pick in a swatch strip or the code pane rewrites only that literal,
    /// keeps the file compiling and fmt-clean, and refuses a stale span.
    #[test]
    fn picks_rewrite_only_the_literal() {
        let t = isoline_lang::fmt::format(
            "#[color(#ffb000)]\nparam tint = #fc8\nout albedo = gradient_map(uv.x, [0.0: #1a1c2c, 1.0: #FFCD75]) * tint\n",
        )
        .unwrap();
        clean(&t);
        let lits = color_literals(&t);
        let texts: Vec<&str> = lits.iter().map(|(s, _)| &t[s.range()]).collect();
        assert_eq!(texts, ["#ffb000", "#fc8", "#1a1c2c", "#FFCD75"]);
        // The last stop: upper case kept.
        let (span, hex) = lits[3];
        let out = set_span(&t, span, &hex.write([0x10, 0x20, 0x30, 0xff])).unwrap();
        assert_eq!(out, t.replace("#FFCD75", "#102030"));
        clean(&out);
        // The short param keeps its form when the colour fits.
        let (span, hex) = lits[1];
        let out = set_span(&t, span, &hex.write([0, 0x11, 0xff, 0xff])).unwrap();
        assert_eq!(out, t.replace("#fc8", "#01f"));
        clean(&out);
        // Translucent: alpha digits appear and it still compiles.
        let out = set_span(&t, span, &hex.write([0, 0x11, 0xff, 0x80])).unwrap();
        assert_eq!(out, t.replace("#fc8", "#0011ff80"));
        clean(&out);
        // A span that no longer holds a colour literal is refused.
        assert!(set_span(&t, isoline_lang::Span::new(0, 2), "#000").is_err());
        assert!(set_span(&t, isoline_lang::Span::new(t.len(), t.len() + 4), "#000").is_err());
    }

    #[test]
    fn a_drag_is_one_undo_step() {
        let mut h = History::default();
        let mut run = Run::default();
        let snap = |t: &str| Snapshot {
            text: t.into(),
            cursor: 0,
        };
        let label = || "set mask.soft".to_string();
        // Five edits during one press-drag-release.
        let mut text = "soft = 0.004".to_string();
        for v in ["0.0041", "0.0042", "0.0043", "0.0044", "0.0045"] {
            let before = snap(&text);
            text = format!("soft = {v}");
            run.edit(&mut h, before, label(), true);
        }
        // The release frame: one last edit, pointer up.
        let before = snap(&text);
        text = "soft = 0.005".into();
        run.edit(&mut h, before, label(), false);
        let r = h.undo(snap(&text)).unwrap();
        assert_eq!(r.state.text, "soft = 0.004");
        assert_eq!(r.label.as_deref(), Some("set mask.soft"));
        assert!(!h.can_undo(), "the whole drag is one step");
        // A second drag is a second step.
        let mut h = History::default();
        let mut run = Run::default();
        run.edit(&mut h, snap("a"), label(), true);
        run.end();
        run.edit(&mut h, snap("b"), label(), true);
        assert_eq!(h.undo(snap("c")).unwrap().state.text, "b");
        assert_eq!(h.undo(snap("b")).unwrap().state.text, "a");
        // Another input in the same gesture starts its own step.
        let mut h = History::default();
        let mut run = Run::default();
        run.edit(&mut h, snap("a"), label(), true);
        run.edit(&mut h, snap("b"), "set shape.gap".into(), true);
        assert_eq!(
            h.undo(snap("c")).unwrap().label.as_deref(),
            Some("set shape.gap")
        );
    }

    #[test]
    fn dragged_text_compiles_and_stays_fmt_clean() {
        let t = example();
        let file = compiled(&t).file;
        let mask = block(&t, "mask");
        for dx in [-900.0, -37.0, 0.0, 12.0, 250.0] {
            for fine in [false, true] {
                let lit = dragged(Lit::Float(0.004), dx, fine).unwrap();
                let out = set_literal(&t, &file, mask, 1, &lit).unwrap();
                clean(&out);
            }
        }
    }
}
