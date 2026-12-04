//! Literals as the editor's inline widgets read and write them (#12, #50,
//! #86, #98, docs/guides/editor.md): numbers, `vec2(x, y)`, colour literals and
//! colour constructor calls, parsed by an input's type, checked as typed, and
//! written back over their span.

use isoline_core::Type;
use isoline_lang::ast::{File, StmtKind};
use isoline_lang::color::{self, Ctor};

/// A colour as written: its sRGBA bytes and its form. A colour literal
/// has 3, 4, 6 or 8 hex digits, upper or lower case; a colour constructor
/// call with literal arguments (#98: `rgb8(255, 136, 0)`, `hsv(…)`,
/// `hex("#f80")`, …) also has `call`, and is written back as that call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hex {
    pub rgba: [u8; 4],
    /// The hex digits of the literal (inside `hex("…")` for a `hex` call).
    pub digits: u8,
    pub upper: bool,
    pub call: Option<Call>,
}

/// A colour constructor call's form (#98).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call {
    pub ctor: Ctor,
    /// The `…a` form: alpha is written.
    pub alpha: bool,
    /// The colour arguments as written (up to three), so a grey keeps the
    /// hue and saturation it had ([`Ctor::from_srgb`]).
    pub args: [f64; 3],
}

/// How an argument of a colour call is written.
#[derive(Clone, Debug, PartialEq)]
enum CallArg {
    Num(f64),
    Str(String),
    /// Anything else: a name (a wire), an expression.
    Other,
}

/// The constructor of call text `t` (`hsv(0.1, 0.5, x)`), whether it takes
/// alpha, and its arguments in parameter order; `None` unless `t` is one
/// whole call of a colour constructor with the right number of arguments
/// (named ones by their parameter names).
fn ctor_call(t: &str) -> Option<(Ctor, bool, Vec<CallArg>)> {
    let t = t.trim();
    let open = t.find('(')?;
    let (ctor, alpha) = color::ctor(t[..open].trim())?;
    let inner = t[open + 1..].strip_suffix(')')?;
    // Split at top-level commas, outside brackets and strings.
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut from) = (0i32, false, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' | '[' if !quoted => depth += 1,
            ')' | ']' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                parts.push(&inner[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    if depth != 0 || quoted {
        return None;
    }
    let last = inner[from..].trim();
    if !last.is_empty() || !parts.is_empty() {
        parts.push(&inner[from..]);
    }
    let mut names: Vec<&str> = ctor.params().to_vec();
    if alpha {
        names.push("a");
    }
    let mut args: Vec<Option<CallArg>> = vec![None; names.len()];
    for (k, part) in parts.iter().enumerate() {
        let part = part.trim();
        let (slot, value) = match part.split_once('=') {
            Some((n, v)) if names.contains(&n.trim()) => {
                (names.iter().position(|x| *x == n.trim())?, v.trim())
            }
            _ => (k, part),
        };
        let value = if let Some(sv) = value.strip_prefix('"') {
            CallArg::Str(sv.strip_suffix('"')?.to_string())
        } else if let Some((v, _)) = number(value) {
            CallArg::Num(v)
        } else {
            CallArg::Other
        };
        let place = args.get_mut(slot)?;
        if place.is_some() {
            return None;
        }
        *place = Some(value);
    }
    let args: Option<Vec<CallArg>> = args.into_iter().collect();
    Some((ctor, alpha, args?))
}

/// Call text `t` as a colour: `Ok` with every argument a literal, `Err(())`
/// when it is a colour constructor call with a per-pixel (wired) argument,
/// `None` when it is not one.
fn parse_call(t: &str) -> Option<Result<Hex, ()>> {
    let (ctor, alpha, args) = ctor_call(t)?;
    if ctor == Ctor::Hex {
        let CallArg::Str(lit) = &args[0] else {
            return Some(Err(()));
        };
        let mut h = Hex::parse_literal(lit)?;
        h.call = Some(Call {
            ctor,
            alpha: false,
            args: [0.0; 3],
        });
        return Some(Ok(h));
    }
    let nums: Option<Vec<f64>> = args
        .iter()
        .map(|a| match a {
            CallArg::Num(v) => Some(*v),
            _ => None,
        })
        .collect();
    let Some(nums) = nums else {
        return Some(Err(()));
    };
    let n = ctor.params().len();
    let byte = |x: f64| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let rgb = ctor.to_srgb(&nums[..n]).map(byte);
    let a = match (alpha, ctor) {
        (false, _) => 255,
        (true, Ctor::Rgb8) => nums[n].clamp(0.0, 255.0).round() as u8,
        (true, _) => byte(nums[n]),
    };
    let mut kept = [0.0; 3];
    kept[..n].copy_from_slice(&nums[..n]);
    Some(Ok(Hex {
        rgba: [rgb[0], rgb[1], rgb[2], a],
        digits: 6,
        upper: false,
        call: Some(Call {
            ctor,
            alpha,
            args: kept,
        }),
    }))
}

/// `x` as a float argument: at most 4 decimals, always with a decimal point.
fn decimals(x: f64) -> String {
    let mut s = format!("{:.4}", x);
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    if s == "-0.0" { "0.0".into() } else { s }
}

impl Default for Hex {
    /// Opaque black written `#rrggbb`: the form for a colour with no literal.
    fn default() -> Hex {
        Hex {
            rgba: [0, 0, 0, 255],
            digits: 6,
            upper: false,
            call: None,
        }
    }
}

impl Hex {
    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, or a colour constructor
    /// call whose arguments are all literals (#98).
    pub fn parse(text: &str) -> Option<Hex> {
        if text.trim().starts_with('#') {
            return Hex::parse_literal(text);
        }
        parse_call(text)?.ok()
    }

    /// Whether the picker edits alpha: the literal has alpha digits, or the
    /// call is an `…a` form.
    pub fn alpha(self) -> bool {
        match self.call {
            Some(c) if c.ctor != Ctor::Hex => c.alpha,
            _ => self.digits.is_multiple_of(4),
        }
    }

    /// A colour literal only: `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    pub fn parse_literal(text: &str) -> Option<Hex> {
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
            call: None,
        })
    }

    /// The colour `rgba` written in this literal's form: the short form only
    /// if the colour fits it (every byte `0xNN` with equal nibbles), else the
    /// long one; alpha digits if the literal had them or `rgba` is
    /// translucent; the same letter case.
    ///
    /// A call is written as the same call, keeping its argument style
    /// (#98): `rgb8` ints, the others floats with at most 4 decimals, hue
    /// kept on a grey, alpha only in an `…a` form; `hex("…")` keeps its
    /// literal's form inside the string.
    pub fn write(self, rgba: [u8; 4]) -> String {
        let Some(c) = self.call else {
            return self.write_literal(rgba);
        };
        if c.ctor == Ctor::Hex {
            let inner = Hex { call: None, ..self }.write_literal(rgba);
            return format!("hex(\"{inner}\")");
        }
        let n = c.ctor.params().len();
        let srgb = [rgba[0], rgba[1], rgba[2]].map(|b| f64::from(b) / 255.0);
        let args = c.ctor.from_srgb(srgb, &c.args[..n]);
        let mut out: Vec<String> = args
            .iter()
            .map(|&x| match c.ctor {
                Ctor::Rgb8 => format!("{}", x.round() as i64),
                _ => decimals(x),
            })
            .collect();
        if c.alpha {
            out.push(match c.ctor {
                Ctor::Rgb8 => rgba[3].to_string(),
                _ => decimals(f64::from(rgba[3]) / 255.0),
            });
        }
        format!("{}({})", c.ctor.name(c.alpha), out.join(", "))
    }

    fn write_literal(self, rgba: [u8; 4]) -> String {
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

/// A literal a widget can edit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lit {
    Int(i64),
    Float(f64),
    /// A colour literal, in any of its forms.
    Color(Hex),
    /// `vec2(x, y)`, `vec3(x, y, z)` or `vec4(x, y, z, w)` with a plain
    /// number per component (#86, #173): its size and components (unused
    /// ones 0). Its widget is a drag field per component ([`components`]).
    Vec(usize, [f64; 4]),
}

impl Lit {
    /// A `vec2`/`vec3`/`vec4` literal of `c` (2 to 4 components).
    pub fn vector(c: &[f64]) -> Lit {
        let mut v = [0.0; 4];
        v[..c.len()].copy_from_slice(c);
        Lit::Vec(c.len(), v)
    }
}

/// A plain number literal (`3`, `-0.5`, `.25`): its value and whether it is
/// written as an int. No exponents, no space after the sign.
fn number(t: &str) -> Option<(f64, bool)> {
    let digits = t.strip_prefix('-').unwrap_or(t);
    if digits.is_empty()
        || !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return None;
    }
    let v: f64 = t.parse().ok()?;
    Some((v, !digits.contains('.')))
}

/// The value of `t` when it is a constant expression of the language's
/// constants (#177): numbers, `pi` and `tau`, unary minus, `+ - * /` and
/// parentheses, naming `pi` or `tau` at least once (`pi`, `-pi`, `tau / 4`,
/// `(pi + 1) * 0.5`). `None` for anything else, a plain number included: a
/// value field shows the result and keeps the text as written.
pub fn constant(t: &str) -> Option<f64> {
    struct Eval<'a> {
        s: &'a [u8],
        i: usize,
        named: bool,
    }
    impl Eval<'_> {
        fn peek(&mut self) -> Option<u8> {
            while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
                self.i += 1;
            }
            self.s.get(self.i).copied()
        }
        fn run(&mut self, pred: impl Fn(u8) -> bool) -> &str {
            let from = self.i;
            while self.s.get(self.i).is_some_and(|&c| pred(c)) {
                self.i += 1;
            }
            std::str::from_utf8(&self.s[from..self.i]).unwrap_or("")
        }
        fn sum(&mut self) -> Option<f64> {
            let mut v = self.product()?;
            while let Some(op @ (b'+' | b'-')) = self.peek() {
                self.i += 1;
                let r = self.product()?;
                v = if op == b'+' { v + r } else { v - r };
            }
            Some(v)
        }
        fn product(&mut self) -> Option<f64> {
            let mut v = self.unary()?;
            while let Some(op @ (b'*' | b'/')) = self.peek() {
                self.i += 1;
                let r = self.unary()?;
                v = if op == b'*' { v * r } else { v / r };
            }
            Some(v)
        }
        fn unary(&mut self) -> Option<f64> {
            match self.peek()? {
                b'-' => {
                    self.i += 1;
                    Some(-self.unary()?)
                }
                b'(' => {
                    self.i += 1;
                    let v = self.sum()?;
                    (self.peek()? == b')').then_some(())?;
                    self.i += 1;
                    Some(v)
                }
                c if c.is_ascii_digit() || c == b'.' => {
                    number(self.run(|c| c.is_ascii_digit() || c == b'.')).map(|(v, _)| v)
                }
                c if c.is_ascii_alphabetic() => {
                    let v = match self.run(|c| c.is_ascii_alphanumeric() || c == b'_') {
                        "pi" => std::f64::consts::PI,
                        "tau" => std::f64::consts::TAU,
                        _ => return None,
                    };
                    self.named = true;
                    Some(v)
                }
                _ => None,
            }
        }
    }
    let mut e = Eval {
        s: t.as_bytes(),
        i: 0,
        named: false,
    };
    let v = e.sum()?;
    (e.peek().is_none() && e.named && v.is_finite()).then_some(v)
}

/// Constant expression `t` ([`constant`]) as `isoline fmt` writes it
/// (`tau/4` → `tau / 4`).
fn constant_text(t: &str) -> Option<String> {
    constant(t)?;
    let f = isoline_lang::fmt::format(&format!("let x = {}\n", t.trim())).ok()?;
    Some(f.strip_prefix("let x = ")?.trim_end().to_string())
}

/// The value of number field text `t`: a number, or a constant expression
/// ([`constant`]).
pub fn value(t: &str) -> Option<f64> {
    let t = t.trim();
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .or_else(|| constant(t))
}

/// The components of vector literal `t` (`vec2(x, y)`, `vec3(…)` or
/// `vec4(…)`, spaces allowed, one plain number per component: no splat), as
/// the byte range of each component's text in `t` (a minus included) and
/// its value (#173).
pub fn components(t: &str) -> Option<Vec<(std::ops::Range<usize>, f64)>> {
    let lead = t.len() - t.trim_start().len();
    let body = t.trim();
    let n = match body.get(..4)? {
        "vec2" => 2,
        "vec3" => 3,
        "vec4" => 4,
        _ => return None,
    };
    let rest = body[4..].trim_start();
    let open = lead + body.len() - rest.len();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    let mut out = Vec::new();
    let mut at = open + 1;
    for part in inner.split(',') {
        let start = at + (part.len() - part.trim_start().len());
        let v = number(part.trim())?.0;
        out.push((start..start + part.trim().len(), v));
        at += part.len() + 1;
    }
    (out.len() == n).then_some(out)
}

/// Vector literal `t` with component `j` written as `value` (#173): only
/// that component's text changes, so a drag keeps the literal's form and
/// the program's structure (its numbers are uniforms, #138). The component's
/// text includes its minus, and the value replaces it whole (`-0.4` dragged
/// past zero is `0.1`, the #171 rule): the field always reads back the value
/// it wrote. `None` unless `t` is a vector literal with a component `j`.
pub fn with_component(t: &str, j: usize, value: &str) -> Option<String> {
    let (r, _) = components(t)?.into_iter().nth(j)?;
    let mut out = t.to_string();
    out.replace_range(r, value.trim());
    Some(out)
}

/// The type of an `n`-component vector.
fn vec_type(n: usize) -> Type {
    match n {
        2 => Type::Vec2,
        3 => Type::Vec3,
        _ => Type::Vec4,
    }
}

/// The widget literal in `text` (a binding's source), for an input of type
/// `ty`: a number for a `float`, `int` or untyped input, a colour literal
/// for a `color`, `vec4` or untyped input, a `vec2`/`vec3`/`vec4` literal
/// ([`components`]) for an input of its type or an untyped one, the value
/// of a constant expression ([`constant`]) for a `float` or untyped input.
/// `None` for anything else.
pub fn parse(text: &str, ty: Option<Type>) -> Option<Lit> {
    let t = text.trim();
    if t.starts_with("vec") {
        let c: Vec<f64> = components(t)?.into_iter().map(|(_, v)| v).collect();
        if ty.is_some_and(|ty| ty != vec_type(c.len())) {
            return None;
        }
        return Some(Lit::vector(&c));
    }
    if t.starts_with('#') || parse_call(t).is_some() {
        if !matches!(ty, None | Some(Type::Color | Type::Vec4)) {
            return None;
        }
        return Hex::parse(t).map(Lit::Color);
    }
    // `pi`, `tau / 4` (#177): a float, shown as its value.
    if let Some(v) = constant(t) {
        return matches!(ty, None | Some(Type::Float)).then_some(Lit::Float(v));
    }
    let (v, int) = number(t)?;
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
        Lit::Vec(n, v) => {
            let c: Vec<String> = v[..n].iter().map(|&x| shortest(x)).collect();
            format!("vec{n}({})", c.join(", "))
        }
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

/// The literal text for `typed`, checked against the kind of `like` (#86):
/// an int takes a whole number, a float any finite number (written with a
/// decimal point) or a constant expression of `pi` and `tau` ([`constant`],
/// written as an expression, #177), a colour a hex literal (as typed), a `vecN` `vecN(…)` or
/// its components alone (`x, y`). `Err` says what was expected; nothing is
/// committed then.
pub fn checked(typed: &str, like: Lit) -> Result<String, String> {
    let t = typed.trim();
    let num = |t: &str| {
        t.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("`{t}` is not a number"))
    };
    match like {
        Lit::Int(_) => {
            let v = num(t)?;
            if v.fract() != 0.0 || v.abs() > 9.0e15 {
                return Err(format!("`{t}` is not a whole number (int)"));
            }
            Ok((v as i64).to_string())
        }
        // A constant expression is kept as written, formatted (#177).
        Lit::Float(_) => match constant_text(t) {
            Some(e) => Ok(e),
            None => Ok(shortest(num(t)?)),
        },
        Lit::Color(_) => match Hex::parse(t) {
            Some(_) => Ok(t.to_string()),
            None => Err(format!(
                "`{t}` is not a colour (#rgb, #rgba, #rrggbb or #rrggbbaa, or a colour call such as rgb8(255, 136, 0))"
            )),
        },
        Lit::Vec(n, _) => {
            let name = format!("vec{n}");
            let inner = match t.strip_prefix(name.as_str()) {
                Some(r) => r
                    .trim()
                    .strip_prefix('(')
                    .and_then(|r| r.strip_suffix(')'))
                    .unwrap_or(""),
                None => t,
            };
            let xs = ["x", "y", "z", "w"][..n].join(", ");
            let bad = || format!("`{t}` is not a {name}: write {name}({xs}) or {xs}");
            let c = inner
                .split(',')
                .map(|c| num(c.trim()).map_err(|_| bad()))
                .collect::<Result<Vec<f64>, String>>()?;
            if c.len() != n {
                return Err(bad());
            }
            Ok(text(Lit::vector(&c)))
        }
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
/// lexer reads them, attributes included) and its colour constructor calls
/// with literal arguments (#98), with their spans: every swatch of the code
/// pane (#50).
pub fn color_literals(text: &str) -> Vec<(isoline_lang::Span, Hex)> {
    colours(text)
        .into_iter()
        .filter_map(|(s, h)| Some((s, h?)))
        .collect()
}

/// [`color_literals`], plus the colour constructor calls with a per-pixel
/// argument (`None`), in text order (#98). A call's span runs from its name
/// to its `)`; a method call (`x.hsv(…)`) does not count.
pub fn colours(text: &str) -> Vec<(isoline_lang::Span, Option<Hex>)> {
    use isoline_lang::lexer::Tok;
    let toks = isoline_lang::lexer::lex(text).tokens;
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let Some(word) = text.get(t.span.range()) else {
            continue;
        };
        if t.tok == Tok::Color {
            if let Some(h) = Hex::parse_literal(word) {
                out.push((t.span, Some(h)));
            }
            continue;
        }
        let call = t.tok == Tok::Ident
            && color::ctor(word).is_some()
            && toks.get(i + 1).is_some_and(|n| n.tok == Tok::LParen)
            && (i == 0 || toks[i - 1].tok != Tok::Dot);
        if !call {
            continue;
        }
        let mut depth = 0;
        let close = toks[i + 1..].iter().find(|n| {
            match n.tok {
                Tok::LParen => depth += 1,
                Tok::RParen => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        let Some(close) = close.filter(|n| n.tok == Tok::RParen) else {
            continue;
        };
        let span = isoline_lang::Span::new(t.span.start as usize, close.span.end as usize);
        match text.get(span.range()).and_then(parse_call) {
            Some(Ok(h)) => out.push((span, Some(h))),
            Some(Err(())) => out.push((span, None)),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #98: colour constructor calls are colours too, written back in
    /// their own form.
    #[test]
    fn colour_calls_read_and_write_in_their_own_form() {
        let orange = [255, 136, 0, 255];
        for t in [
            "rgb8(255, 136, 0)",
            "srgb(1.0, 0.5333, 0.0)",
            "hsv(0.0889, 1.0, 1.0)",
            "hsl(0.0889, 1.0, 0.5)",
            "hex(\"#ff8800\")",
            "hex(\"#F80\")",
            "rgb(1.0, 0.2462, 0.0)",
        ] {
            let h = Hex::parse(t).unwrap_or_else(|| panic!("{t}"));
            assert_eq!(h.rgba, orange, "{t}");
            assert!(!h.alpha(), "{t}");
            // Unchanged, it reads back the same colour.
            assert_eq!(Hex::parse(&h.write(h.rgba)).unwrap().rgba, orange, "{t}");
        }
        let w = |t: &str, rgba: [u8; 4]| Hex::parse(t).unwrap().write(rgba);
        assert_eq!(w("rgb8(1, 2, 3)", [255, 136, 0, 255]), "rgb8(255, 136, 0)");
        assert_eq!(
            w("rgba8(1, 2, 3, 4)", [255, 136, 0, 51]),
            "rgba8(255, 136, 0, 51)"
        );
        assert_eq!(
            w("srgb(0.0, 0.0, 0.0)", [255, 128, 0, 255]),
            "srgb(1.0, 0.502, 0.0)"
        );
        assert_eq!(
            w("srgba(0, 0, 0, 1)", [255, 255, 255, 51]),
            "srgba(1.0, 1.0, 1.0, 0.2)"
        );
        assert_eq!(w("gray(0.1)", [128, 128, 128, 255]), "gray(0.502)");
        assert_eq!(w("hex(\"#F80\")", [0, 255, 0, 255]), "hex(\"#0F0\")");
        // Alpha is written only in an `…a` form.
        assert_eq!(
            w("hsv(0.5, 0.5, 0.5)", [255, 0, 0, 128]),
            "hsv(0.0, 1.0, 1.0)"
        );
        assert!(Hex::parse("hsva(0.5, 0.5, 0.5, 1)").unwrap().alpha());
        // A grey keeps the hue (and black the saturation).
        assert_eq!(
            w("hsv(0.3, 0.8, 0.9)", [128, 128, 128, 255]),
            "hsv(0.3, 0.0, 0.502)"
        );
        assert_eq!(
            w("hsv(0.3, 0.8, 0.9)", [0, 0, 0, 255]),
            "hsv(0.3, 0.8, 0.0)"
        );
        // Named arguments, and calls that are not colours or not literal.
        assert_eq!(Hex::parse("rgb8(b=0, g=136, r=255)").unwrap().rgba, orange);
        assert!(Hex::parse("rgb8(k, 136, 0)").is_none());
        assert!(Hex::parse("rgb8(255, 136)").is_none());
        assert!(Hex::parse("fbm(uv)").is_none());
        // In text: literal calls and literals, then the per-pixel ones.
        let t = "let a = mix(hsv(0.1, 0.5, 0.5), #fff, x.rgb8(1, 2, 3)) * rgb8(k, 0, 0)";
        let found: Vec<(&str, bool)> = colours(t)
            .iter()
            .map(|(s, h)| (&t[s.range()], h.is_some()))
            .collect();
        assert_eq!(
            found,
            [
                ("hsv(0.1, 0.5, 0.5)", true),
                ("#fff", true),
                ("rgb8(k, 0, 0)", false)
            ]
        );
        assert_eq!(color_literals(t).len(), 2);
    }

    /// Picking writes text that compiles and is fmt-stable, in every form.
    #[test]
    fn picked_colour_calls_compile() {
        for t in [
            "rgb8(1, 2, 3)",
            "hsla(0.2, 0.3, 0.4, 0.5)",
            "hex(\"#123\")",
            "graya(0.2, 1.0)",
            "rgba(0.1, 0.2, 0.3, 1.0)",
        ] {
            let new = Hex::parse(t).unwrap().write([200, 40, 90, 255]);
            let src = format!(
                "out o = {new}
"
            );
            clean(&src);
        }
    }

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
            "vec2(0.5, gap)",
            "vec2(0.5)",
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
        assert_eq!(
            parse("vec2(0.5, -1)", Some(Vec2)),
            Some(Lit::vector(&[0.5, -1.0]))
        );
        assert_eq!(
            parse(" vec2( 2 ,3.5 ) ", None),
            Some(Lit::vector(&[2.0, 3.5]))
        );
        assert_eq!(parse("vec2(0.5, 0.5)", Some(Float)), None);
        // #173: vec3 and vec4 literals too, each in its own type.
        assert_eq!(
            parse("vec3(0.1, -2, 3.0)", Some(Vec3)),
            Some(Lit::vector(&[0.1, -2.0, 3.0]))
        );
        assert_eq!(
            parse("vec4(1, 0, 0, 1)", None),
            Some(Lit::vector(&[1.0, 0.0, 0.0, 1.0]))
        );
        assert_eq!(parse("vec3(0.1, 0.2, 0.3)", Some(Vec2)), None);
        assert_eq!(parse("vec3(0.1, 0.2)", None), None, "too few");
        assert_eq!(parse("vec4(0.5)", Some(Vec4)), None, "a splat");
    }

    /// #173: each component of a vector literal is its own field, and an
    /// edit rewrites only that component's text, its minus included (#171).
    #[test]
    fn vector_components_are_edited_one_at_a_time() {
        fn parts(t: &str) -> Vec<(&str, f64)> {
            components(t)
                .unwrap()
                .into_iter()
                .map(|(r, v)| (&t[r], v))
                .collect()
        }
        assert_eq!(parts("vec2(0.2, 0.8)"), [("0.2", 0.2), ("0.8", 0.8)]);
        assert_eq!(
            parts(" vec3( -1 ,0.5,  2.0 ) "),
            [("-1", -1.0), ("0.5", 0.5), ("2.0", 2.0)]
        );
        assert_eq!(parts("vec4(1, 0, 0, 1)").len(), 4);
        for no in [
            "vec2(0.5)",
            "vec2(0.5, x)",
            "vec3(1, 2)",
            "vec5(1, 2)",
            "uv * 2.0",
        ] {
            assert_eq!(components(no), None, "{no}");
        }
        let w = |t: &str, j, v| with_component(t, j, v).unwrap();
        assert_eq!(w("vec2(0.2, 0.8)", 1, "0.85"), "vec2(0.2, 0.85)");
        assert_eq!(
            w("vec3(1, 2, 3)", 0, "1.5"),
            "vec3(1.5, 2, 3)",
            "others kept"
        );
        // Across zero, the sign is the component's own: no other text moves.
        assert_eq!(w("vec2(0.1, 0.0)", 0, "-0.1"), "vec2(-0.1, 0.0)");
        assert_eq!(w("vec2(-0.1, 0.0)", 0, "0.2"), "vec2(0.2, 0.0)");
        assert_eq!(with_component("vec2(0.1, 0.2)", 2, "1.0"), None);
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
    fn typed_values_are_checked_against_the_kind() {
        let ok = |t: &str, like| checked(t, like).unwrap();
        assert_eq!(ok(" 0.25 ", Lit::Float(0.0)), "0.25");
        assert_eq!(ok("2", Lit::Float(0.0)), "2.0");
        assert_eq!(ok("-0", Lit::Float(0.0)), "0.0");
        assert_eq!(ok("1e-3", Lit::Float(0.0)), "0.001");
        assert_eq!(ok("12", Lit::Int(0)), "12");
        assert_eq!(ok("-3.0", Lit::Int(0)), "-3");
        for (bad, like) in [
            ("2.6", Lit::Int(0)),
            ("abc", Lit::Int(0)),
            ("", Lit::Float(0.0)),
            ("inf", Lit::Float(0.0)),
            ("NaN", Lit::Float(0.0)),
            ("1 + 2", Lit::Float(0.0)),
            ("#ffcd7", Lit::Color(Hex::default())),
            ("red", Lit::Color(Hex::default())),
            ("vec2(1)", Lit::vector(&[0.0; 2])),
            ("vec2(1, x)", Lit::vector(&[0.0; 2])),
            ("vec2 1, 2", Lit::vector(&[0.0; 2])),
            ("0.5", Lit::vector(&[0.0; 2])),
            ("1, 2", Lit::vector(&[0.0; 3])),
        ] {
            assert!(checked(bad, like).is_err(), "{bad:?} is refused");
        }
        let hex = Lit::Color(Hex::parse("#abcdef").unwrap());
        assert_eq!(ok(" #FC8 ", hex), "#FC8");
        assert_eq!(ok("#10a0ff80", hex), "#10a0ff80");
        let v = Lit::vector(&[0.0; 2]);
        assert_eq!(ok("vec2(1, -0.5)", v), "vec2(1.0, -0.5)");
        assert_eq!(ok(" 0.25 ,2 ", v), "vec2(0.25, 2.0)");
        assert_eq!(text(Lit::vector(&[0.5, 3.0])), "vec2(0.5, 3.0)");
        let v3 = Lit::vector(&[0.0; 3]);
        assert_eq!(ok("1, 2, 3", v3), "vec3(1.0, 2.0, 3.0)");
        assert_eq!(ok("vec3(0, 0.5, -1)", v3), "vec3(0.0, 0.5, -1.0)");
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

    /// #177: a constant expression of `pi` and `tau` is a float field
    /// showing its value; typed, it is kept as an expression, formatted.
    #[test]
    fn constants_in_value_fields() {
        use std::f64::consts::{PI, TAU};
        for (t, v) in [
            ("pi", PI),
            ("tau", TAU),
            ("-pi", -PI),
            ("pi / 2", PI / 2.0),
            ("tau/4", TAU / 4.0),
            (" (pi + 1) * 0.5 ", (PI + 1.0) * 0.5),
            ("- -tau", TAU),
            ("2 * pi - 1", 2.0 * PI - 1.0),
        ] {
            assert_eq!(constant(t), Some(v), "{t}");
            assert_eq!(parse(t, Some(Type::Float)), Some(Lit::Float(v)), "{t}");
            assert_eq!(parse(t, None), Some(Lit::Float(v)), "{t}");
            assert_eq!(value(t), Some(v), "{t}");
        }
        // No `pi` or `tau`, an unknown name, bad syntax: not a constant.
        for no in [
            "0.5", "1 + 2", "pi2", "2pi", "pi(", "(pi", "pi +", "e", "uv.x", "pi % 2", "",
        ] {
            assert_eq!(constant(no), None, "{no:?}");
        }
        assert_eq!(constant("pi / 0"), None, "not finite");
        // Only a float (or untyped) input takes one.
        assert_eq!(parse("pi", Some(Type::Int)), None);
        assert_eq!(parse("pi", Some(Type::Vec2)), None);
        assert_eq!(value("0.25"), Some(0.25));
        let ok = |t: &str| checked(t, Lit::Float(0.5)).unwrap();
        assert_eq!(ok(" pi "), "pi");
        assert_eq!(ok("-pi"), "-pi");
        assert_eq!(ok("tau/4"), "tau / 4");
        assert_eq!(ok("pi/2"), "pi / 2");
        assert!(checked("pi", Lit::Int(0)).is_err());
        assert!(checked("pi * x", Lit::Float(0.0)).is_err());
        // Written into the file, each compiles and stays fmt-clean.
        let t = example();
        let file = compiled(&t).file;
        let mask = block(&t, "mask");
        for typed in ["pi", "-pi", "tau/4", "(pi + 1) * 0.5"] {
            let lit = checked(typed, Lit::Float(0.004)).unwrap();
            clean(&set_literal(&t, &file, mask, 1, &lit).unwrap());
        }
    }

    /// Typed values written into the file compile and stay fmt-clean.
    #[test]
    fn typed_values_compile() {
        let t = example();
        let file = compiled(&t).file;
        let mask = block(&t, "mask");
        for typed in ["0.25", "2", "-1e-2", " .5 "] {
            let lit = checked(typed, Lit::Float(0.004)).unwrap();
            clean(&set_literal(&t, &file, mask, 1, &lit).unwrap());
        }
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
}
