//! The add-node palette's entries (#13, #68, #85, #97, docs/guides/editor.md):
//! every builtin from the catalogue grouped by category, the param / out
//! entries, expression presets, "empty block" and the file's own `fn`s, and
//! [`insert`], which writes an entry's statement into the text.
//!
//! The popup that lists them lives in the editor.

use isoline_core::Type;
use isoline_lang::ast::{File, FnDef, StmtKind, is_swizzle};
use isoline_lang::builtins::{self, Builtin, CATALOGUE, Category, Dflt, Kind};

use crate::ports::{self, Source};

/// What an entry inserts.
#[derive(Clone, Copy, Debug)]
pub enum Entry {
    Builtin(&'static Builtin),
    EmptyBlock,
    /// `param NAME: TYPE`: int or float (#47), vec2, vec3, vec4 or color (#50).
    Param(Type),
    /// `out NAME = …` (#47).
    Out,
    /// `pass NAME = …` (#79): the wired value, computed once on a grid.
    Pass,
    /// A call to the `fn` defined by statement `.0` of the file (#68).
    Fn(usize),
    /// An expression preset: index into [`crate::args::PRESETS`] (#85).
    Expr(usize),
    /// An implicit value's node, `uv` or `texel` (#97), or a constant's, `pi`
    /// or `tau` (#177): placed as a transient node, saved once wired; from
    /// an input, wired into it.
    Input(&'static str),
}

impl Entry {
    /// Whether the entry can take a wire from an output port: a param
    /// cannot, so it is hidden from a palette opened from a port.
    pub fn takes_wire(self) -> bool {
        !matches!(self, Entry::Param(_) | Entry::Input(_))
    }

    /// Whether the entry has an input a wire of type `ty` may go into, for a
    /// palette opened from a port of that type (#86): a builtin needs a
    /// parameter whose kind takes `ty`; an empty block, an out and a `fn`
    /// take any wire (a `fn`'s parameters are checked on insertion); a param
    /// takes none. An untyped port (`None`) fits every entry that takes a
    /// wire. Only a filter: [`insert`] still checks the wiring.
    pub fn takes(self, ty: Option<Type>) -> bool {
        match (self, ty) {
            (Entry::Param(_) | Entry::Input(_), _) => false,
            (Entry::Builtin(b), Some(t)) => b.params.iter().any(|p| kind_takes(p.kind, t)),
            _ => true,
        }
    }
}

/// Whether a builtin parameter of kind `k` takes a value of type `t`, as
/// the checker's rule for arguments.
fn kind_takes(k: Kind, t: Type) -> bool {
    use Type::*;
    match k {
        Kind::Float | Kind::FloatField | Kind::Freq | Kind::ConstFloat => t.is_scalar(),
        Kind::ConstInt => matches!(t, Int | Float),
        Kind::Vec2 => matches!(t, Int | Float | Vec2),
        Kind::Vec3 => matches!(t, Int | Float | Vec3),
        Kind::Vec4 | Kind::Color => matches!(t, Int | Float | Vec4 | Color),
        Kind::Sdf | Kind::SdfField => t == Sdf,
        Kind::Generic | Kind::Field => true,
        Kind::Enum(_) | Kind::Stops | Kind::Path(_) | Kind::HexStr => false,
    }
}

/// One line of the palette.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    /// The category heading it is listed under.
    pub group: &'static str,
    pub doc: String,
    pub entry: Entry,
}

/// The heading of "empty block".
pub const BLOCK_GROUP: &str = "block";
/// The heading of the param and out entries.
pub const IO_GROUP: &str = "param / out";
/// The heading of the file's `fn`s.
pub const FN_GROUP: &str = "functions";
/// The heading of the implicit values `uv` and `texel` (#97).
pub const INPUT_GROUP: &str = "input";
/// The heading of the constants `pi` and `tau` (#177).
pub const CONSTANT_GROUP: &str = "constant";
/// The heading of "expression" and the arithmetic presets (#85).
pub const EXPR_GROUP: &str = "expression";
/// The palette entry `hex` (#98): it inserts a colour literal,
/// `let color = #ffffff`, a plain colour node with a swatch and the picker,
/// rather than a `hex("…")` call.
const HEX: &str = "hex";
const HEX_BASE: &str = "color";
const HEX_DOC: &str = "A colour node: let color = #ffffff, with a swatch that opens the colour picker. (In code, hex(\"#ffffff\") is the call form.)";
/// The name "empty block" derives node names from.
const BLOCK_BASE: &str = "node";
/// The names new params and outs derive from.
const INT_BASE: &str = "count";
const FLOAT_BASE: &str = "amount";

/// The name a new param of type `t` derives from.
fn param_base(t: Type) -> &'static str {
    match t {
        Type::Int => INT_BASE,
        Type::Vec2 => "offset",
        Type::Vec3 | Type::Vec4 => "vector",
        Type::Color => "tint",
        _ => FLOAT_BASE,
    }
}

/// A new param's type, value and range, after `param NAME: `.
fn param_value(t: Type) -> &'static str {
    match t {
        Type::Int => "int = 4 in 1..16",
        Type::Vec2 => "vec2 = vec2(0.0, 0.0) in -1.0..1.0",
        Type::Vec3 => "vec3 = vec3(0.5, 0.5, 0.5) in 0.0..1.0",
        Type::Vec4 => "vec4 = vec4(0.5, 0.5, 0.5, 1.0) in 0.0..1.0",
        Type::Color => "color = #ffffff",
        _ => "float = 0.5 in 0.0..1.0",
    }
}
const OUT_BASE: &str = "output";
/// A new pass's name (`pass` itself is a keyword).
const PASS_BASE: &str = "stored";
/// The value of an `out` not opened from a port: a float field, so the
/// output shows a visible ramp.
const OUT_PLACEHOLDER: &str = "uv.x";

/// The param and out entries, as the empty-canvas menu lists them.
pub const IO_ENTRIES: [(&str, Entry); 8] = [
    ("param int", Entry::Param(Type::Int)),
    ("param float", Entry::Param(Type::Float)),
    ("param vec2", Entry::Param(Type::Vec2)),
    ("param vec3", Entry::Param(Type::Vec3)),
    ("param vec4", Entry::Param(Type::Vec4)),
    ("param color", Entry::Param(Type::Color)),
    ("out", Entry::Out),
    ("pass", Entry::Pass),
];

/// Every entry, in palette order: "empty block", the param and out
/// entries, the expression presets, the builtins by category (in the
/// catalogue's category order), one per name, then `uv` and `texel` under
/// "input" (#97) and `pi` and `tau` under "constant" (#177).
pub fn items() -> Vec<Item> {
    let mut v = vec![Item {
        name: "empty block".into(),
        group: BLOCK_GROUP,
        doc: "A new block with one input and one output, to fill in.".into(),
        entry: Entry::EmptyBlock,
    }];
    let docs = [
        "A new integer param with a slider from 1 to 16.",
        "A new float param with a slider from 0 to 1.",
        "A new vec2 param, a slider per component from -1 to 1.",
        "A new vec3 param, a slider per component from 0 to 1.",
        "A new vec4 param, a slider per component from 0 to 1.",
        "A new colour param with a colour picker.",
        "A new output: wired from the port it was opened from, else uv.x.",
        "A new pass (docs/guides/passes.md): the value of the port it was opened from,          computed once on a grid at the bake size and sampled by what reads it.",
    ];
    for ((name, entry), doc) in IO_ENTRIES.into_iter().zip(docs) {
        v.push(Item {
            name: name.into(),
            group: IO_GROUP,
            doc: doc.into(),
            entry,
        });
    }
    for (j, (name, value)) in crate::args::PRESETS.iter().enumerate() {
        let doc = if j == 0 {
            "A new expression node, opened in its editor to write.".to_string()
        } else {
            format!("let {name} = {value}, opened in its editor.")
        };
        v.push(Item {
            name: (*name).into(),
            group: EXPR_GROUP,
            doc,
            entry: Entry::Expr(j),
        });
    }
    // Overloads may sit in different categories: list each name once, under
    // its first.
    let mut seen: Vec<&str> = Vec::new();
    for cat in Category::ALL {
        for b in CATALOGUE.iter().filter(|b| b.category == cat) {
            if seen.contains(&b.name) {
                continue;
            }
            seen.push(b.name);
            v.push(Item {
                name: b.name.into(),
                group: cat.name(),
                doc: if b.name == HEX {
                    HEX_DOC.into()
                } else {
                    b.doc.into()
                },
                entry: Entry::Builtin(b),
            });
        }
    }
    for (name, ty) in crate::graph::IMPLICIT {
        let (group, value) = match name {
            "pi" => (CONSTANT_GROUP, "π = 3.14159…, half a turn in radians. "),
            "tau" => (
                CONSTANT_GROUP,
                "τ = 2π = 6.28318…, a full turn in radians. ",
            ),
            _ => (INPUT_GROUP, ""),
        };
        v.push(Item {
            name: name.into(),
            group,
            doc: format!(
                "{value}A {name} node of its own. Wire it into a {ty} input to keep it: it is saved on that node as #[{name}(dx, dy)]; unwired, it is gone on reload."
            ),
            entry: Entry::Input(name),
        });
    }
    v
}

/// [`items`] with the `fn`s of `file` (parsed from `src`) under
/// "functions", after the param and out entries. Each one's doc is its
/// signature, then its `#[doc]`.
pub fn items_for(file: &File, src: &str) -> Vec<Item> {
    let mut v = items();
    let at = v
        .iter()
        .rposition(|it| it.group == IO_GROUP)
        .map_or(0, |i| i + 1);
    let fns: Vec<Item> = file
        .stmts
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let f = s.func.as_deref()?;
            let mut doc = f.signature(&s.name.name, src);
            if let Some(d) = crate::graph::doc_attr(s) {
                doc = format!("{doc}\n{d}");
            }
            Some(Item {
                name: s.name.name.clone(),
                group: FN_GROUP,
                doc,
                entry: Entry::Fn(i),
            })
        })
        .collect();
    v.splice(at..at, fns);
    v
}

/// How well `query` fuzzily matches `name` (higher is better), or `None` if
/// its characters do not all appear in order. Matches at the start, after
/// `_` or a space, and runs of consecutive characters score higher; exact
/// and prefix matches beat everything; shorter names win ties.
pub fn score(query: &str, name: &str) -> Option<i32> {
    let q: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let s: Vec<char> = name.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let mut score = 0;
    let mut at = 0;
    let mut prev: Option<usize> = None;
    for &c in &q {
        let i = at + s[at..].iter().position(|&x| x == c)?;
        score += 1;
        if i == 0 {
            score += 15;
        } else if matches!(s[i - 1], '_' | ' ') {
            score += 10;
        }
        match prev {
            Some(p) if p + 1 == i => score += 8,
            Some(p) => score -= ((i - p - 1) as i32).min(5),
            None => score -= (i as i32).min(5),
        }
        prev = Some(i);
        at = i + 1;
    }
    let q: String = q.into_iter().collect();
    let s: String = s.into_iter().collect();
    if s == q {
        score += 100;
    } else if s.starts_with(&q) {
        score += 30;
    }
    Some(score * 4 - s.len() as i32)
}

/// The arithmetic operators by symbol (#166): the operator nodes (the
/// expression presets, [`crate::args::PRESETS`]) each one stands for, best
/// first, with how each is written. `isoline nodes --search` reads them too.
pub const OPERATORS: [(&str, &[(&str, &str)]); 5] = [
    ("+", &[("add", "a + b")]),
    ("-", &[("subtract", "a - b"), ("negate", "-a")]),
    ("*", &[("multiply", "a * b")]),
    ("/", &[("divide", "a / b")]),
    ("%", &[("mod", "a % b")]),
];

/// The operator nodes `query` names when it is an operator symbol
/// ([`OPERATORS`]), as their names and forms; empty for any other query.
pub fn operator(query: &str) -> &'static [(&'static str, &'static str)] {
    OPERATORS
        .iter()
        .find(|(sym, _)| *sym == query.trim())
        .map_or(&[], |(_, ops)| ops)
}

/// The items matching `query`, best first (indices into `items`). An empty
/// query lists everything in palette order. A query that matches no name
/// may still match a category heading (`noise`), ranked below name matches.
/// An operator symbol (`+`, `-`, `*`, `/`, `%`) finds its operator nodes
/// ([`operator`], #166).
pub fn search(items: &[Item], query: &str) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..items.len()).collect();
    }
    let ops = operator(query);
    if !ops.is_empty() {
        return ops
            .iter()
            .filter_map(|(name, _)| {
                items
                    .iter()
                    .position(|it| it.group == EXPR_GROUP && it.name == *name)
            })
            .collect();
    }
    let mut hits: Vec<(i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            score(query, &it.name)
                .or_else(|| score(query, it.group).map(|s| s - 1000))
                .map(|s| (s, i))
        })
        .collect();
    hits.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
    hits.into_iter().map(|(_, i)| i).collect()
}

/// The matches of a palette opened on an input taking `ty` (#97): the
/// implicit values of its type, `uv` first on a vec2 input, `pi` first on a
/// float one (#177).
pub fn visible_into(items: &[Item], query: &str, ty: Option<Type>) -> Vec<usize> {
    search(items, query)
        .into_iter()
        .filter(|&i| match items[i].entry {
            Entry::Input(n) => ty.is_some() && crate::graph::implicit_type(n) == ty,
            _ => false,
        })
        .collect()
}

/// The matches the popup lists: [`search`]; opened from a port of type
/// `from` (`Some(ty)`), only the entries with an input that takes it
/// ([`Entry::takes`], #86).
pub fn visible(items: &[Item], query: &str, from: Option<Option<Type>>) -> Vec<usize> {
    search(items, query)
        .into_iter()
        .filter(|&i| from.is_none_or(|ty| items[i].entry.takes(ty)))
        .collect()
}

pub const KEYWORDS: [&str; 9] = [
    "param", "let", "out", "set", "block", "fn", "in", "pass", "with",
];
/// Implicit values and constants, which the checker will not let a
/// statement redefine.
pub const RESERVED: [&str; 6] = ["uv", "texel", "pi", "tau", "true", "false"];

/// Whether `name` may name a new node: not a keyword, implicit value,
/// builtin, swizzle (`xy`, `rgb`) or name already defined in `file`.
pub fn free(file: &File, name: &str) -> bool {
    !KEYWORDS.contains(&name)
        && !RESERVED.contains(&name)
        && !is_swizzle(name)
        && builtins::lookup(name).is_empty()
        && !file.stmts.iter().any(|s| s.name.name == name)
}

/// A fresh name derived from `base`: `base` itself when it is free,
/// otherwise `base_1`, `base_2`, … (#142). A builtin's name is never free,
/// so a `let` does not shadow the function it calls: adding `invert` gives
/// `invert_1` even with no `invert` node, and the `_1` reads as "the first
/// `invert` node", not as a copy of one.
pub fn unique_name(file: &File, base: &str) -> String {
    if free(file, base) {
        return base.to_string();
    }
    (1..)
        .map(|n| format!("{base}_{n}"))
        .find(|n| free(file, n))
        .unwrap_or_default()
}

/// The stand-in a new node writes into a required shape input (`sdf` or
/// `sdf field`) it does not wire: a circle, so the file compiles and the
/// preview shows something. The graph reads it back as an empty port
/// ([`stand_in`], #191).
pub const SDF_PLACEHOLDER: &str = "as_sdf(length(uv - 0.5) - 0.25)";
/// The stand-in for a required field input (a generic float field): a
/// radial gradient, read back as an empty port like [`SDF_PLACEHOLDER`].
pub const FIELD_PLACEHOLDER: &str = "length(uv - 0.5)";

/// The expression placeholder of kind `k`, if its placeholder is an
/// expression rather than a value a widget edits: the graph shows an
/// argument with exactly this text as an empty port, not as a read-only
/// chip (`Binding::Placeholder`, #191).
pub fn stand_in(k: Kind) -> Option<&'static str> {
    match k {
        Kind::Sdf | Kind::SdfField => Some(SDF_PLACEHOLDER),
        Kind::Field => Some(FIELD_PLACEHOLDER),
        _ => None,
    }
}

/// A literal standing in for a required input of kind `k`. Only a position
/// takes `uv` ([`default_arg`], #174): any other `vec2` gets the centre,
/// and a field a radial gradient.
pub fn placeholder(k: Kind) -> String {
    match k {
        Kind::Float | Kind::Generic | Kind::FloatField | Kind::ConstFloat => "0.5".into(),
        Kind::ConstInt => "1".into(),
        Kind::Freq => "8".into(),
        Kind::Vec2 => "vec2(0.5, 0.5)".into(),
        Kind::Vec3 => "vec3(0.5, 0.5, 0.5)".into(),
        Kind::Vec4 => "vec4(0.5, 0.5, 0.5, 1.0)".into(),
        Kind::Color => "#808080".into(),
        Kind::Sdf | Kind::SdfField | Kind::Field => stand_in(k).unwrap_or_default().into(),
        Kind::Stops => "[0.0: #000000, 1.0: #ffffff]".into(),
        Kind::Enum(opts) => opts.first().copied().unwrap_or("0").into(),
        // A file next to the graph; a missing one is a diagnostic on it.
        Kind::Path(_) => "\"texture.png\"".into(),
        Kind::HexStr => "\"#ffffff\"".into(),
    }
}

/// Whether parameter `j` of `b` is a position: the point it is evaluated
/// at (`p`, or the `q` of `at`), the one input a new node takes `uv` into
/// (#174).
pub fn is_position(b: &Builtin, j: usize) -> bool {
    let p = &b.params[j];
    p.kind == Kind::Vec2 && (p.name == "p" || (b.name == "at" && p.name == "q"))
}

/// Visible defaults for required `vec2` inputs that are not positions
/// (#174): endpoints and control points that draw inside the unit square,
/// a cell count, a zero offset.
const VEC2_DEFAULTS: [(&str, &str, &str); 8] = [
    ("segment", "a", "vec2(0.2, 0.2)"),
    ("segment", "b", "vec2(0.8, 0.8)"),
    ("bezier", "a", "vec2(0.2, 0.8)"),
    ("bezier", "b", "vec2(0.5, 0.2)"),
    ("bezier", "c", "vec2(0.8, 0.8)"),
    ("warp", "by", "vec2(0.0, 0.0)"),
    ("repeat", "n", "vec2(4.0, 4.0)"),
    ("cell_id", "n", "vec2(4.0, 4.0)"),
];

/// The value parameter `j` of `b` takes when a new node does not wire it:
/// its documented default, `uv` for a position, else a visible placeholder
/// for its kind. The one source of defaults for the palette, a node made
/// from a wire, `graph add` and the unknown-reference fixes (#174).
pub fn default_arg(b: &Builtin, j: usize) -> String {
    let p = &b.params[j];
    match p.default {
        Dflt::Num(x) => number(x, p.kind),
        Dflt::Enum(s) => s.into(),
        Dflt::Uv => "uv".into(),
        Dflt::Required if is_position(b, j) => "uv".into(),
        Dflt::Required => VEC2_DEFAULTS
            .iter()
            .find(|(f, n, _)| *f == b.name && *n == p.name)
            .map_or_else(|| placeholder(p.kind), |(_, _, v)| v.to_string()),
    }
}

/// A default number as source: an integer for integer kinds, a vector
/// literal for vector kinds, so its row shows a vector widget (#178:
/// `vec2(0.0, 0.0)` for a shape's `center`), else a float literal (`4` for
/// a frequency, `0.5` for a gain).
pub fn number(v: f64, k: Kind) -> String {
    let int = matches!(k, Kind::ConstInt | Kind::Freq) && v.fract() == 0.0;
    let n = match k {
        Kind::Vec2 => 2,
        Kind::Vec3 => 3,
        Kind::Vec4 => 4,
        _ => 0,
    };
    if n > 0 {
        let x = number(v, Kind::Float);
        format!("vec{n}({})", vec![x; n].join(", "))
    } else if int {
        format!("{}", v as i64)
    } else {
        let mut s = format!("{v}");
        if !s.contains('.') {
            s.push_str(".0");
        }
        s
    }
}

/// A literal standing in for a required `fn` parameter of type `ty` (a
/// type name; anything unknown gets a float).
fn fn_placeholder(ty: Option<&str>) -> &'static str {
    match ty.and_then(Type::from_name) {
        Some(Type::Int) => "1",
        Some(Type::Vec2) => "uv",
        Some(Type::Vec3) => "vec3(0.5, 0.5, 0.5)",
        Some(Type::Vec4) => "vec4(0.5, 0.5, 0.5, 1.0)",
        Some(Type::Color) => "#808080",
        Some(Type::Sdf) => SDF_PLACEHOLDER,
        _ => "0.5",
    }
}

/// The arguments of a call to `fn` `f`: each required parameter
/// positionally with a placeholder of its type, except parameter `wire`,
/// which takes `src` (by name once an optional parameter has been left
/// out before it). Only the first `vec2` parameter, the position, takes
/// `uv`; any later one gets the centre (#174).
pub fn fn_args(f: &FnDef, wire: Option<(usize, &str)>) -> Vec<String> {
    let mut out = Vec::new();
    let mut named = false;
    let ty = |j: usize| {
        f.params[j]
            .ty
            .as_ref()
            .map(|t| t.name.as_str())
            .and_then(Type::from_name)
    };
    let position = (0..f.params.len()).find(|&j| ty(j) == Some(Type::Vec2));
    for (j, p) in f.params.iter().enumerate() {
        let wired = wire.filter(|&(w, _)| w == j).map(|(_, s)| s.to_string());
        let value = match (wired, &p.default) {
            (Some(w), _) => w,
            (None, None) if ty(j) == Some(Type::Vec2) && position != Some(j) => {
                "vec2(0.5, 0.5)".into()
            }
            (None, None) => fn_placeholder(p.ty.as_ref().map(|t| t.name.as_str())).into(),
            (None, Some(_)) => {
                named = true;
                continue;
            }
        };
        out.push(if named {
            format!("{}={value}", p.name.name)
        } else {
            value
        });
    }
    out
}

/// Where a new centred shape node is centred when its position is `uv`
/// (#178): the middle of the texture, so the whole shape shows straight
/// away. The builtin's own default, the origin, would show a quarter of it
/// in the corner.
pub const NEW_CENTER: &str = "vec2(0.5, 0.5)";

/// Whether parameter `j` of `b` is a centred shape's `center` (#178).
pub fn is_center(b: &Builtin, j: usize) -> bool {
    b.category == Category::SdfPrimitive && b.params[j].name == "center"
}

/// The call `b(…)` an insertion writes, with input `wire` taking `src`.
/// Required inputs (and leading `uv` inputs) are positional; an input with
/// a number or option default is left out (#142), as the editor's "setting
/// it back removes it", so the node shows it as a dimmed default; except a
/// shape's `center` when its position takes `uv`, which is [`NEW_CENTER`].
pub fn call(b: &Builtin, wire: Option<(usize, &str)>) -> String {
    let args: Vec<String> = args(b, wire).into_iter().map(|(_, a, _)| a).collect();
    format!("{}({})", b.name, args.join(", "))
}

/// The arguments of [`call`], in order, each with its parameter's index and
/// whether it is written by name (`freq=8`) rather than positionally. Once
/// an input is left out, the ones after it are named.
pub fn args(b: &Builtin, wire: Option<(usize, &str)>) -> Vec<(usize, String, bool)> {
    let mut args = Vec::new();
    let mut named = false;
    let mut at_uv = false;
    for (j, p) in b.params.iter().enumerate() {
        let wired = wire.filter(|&(w, _)| w == j).map(|(_, s)| s.to_string());
        let value = match (p.default, wired) {
            (_, Some(w)) => w,
            (Dflt::Required, None) => default_arg(b, j),
            (Dflt::Uv, None) => "uv".into(),
            (Dflt::Num(_), None) if at_uv && is_center(b, j) => NEW_CENTER.into(),
            (Dflt::Num(_) | Dflt::Enum(_), None) => {
                named = true;
                continue;
            }
        };
        named |= !matches!(p.default, Dflt::Required | Dflt::Uv);
        at_uv |= is_position(b, j) && value == "uv";
        args.push(if named {
            (j, format!("{}={value}", p.name), true)
        } else {
            (j, value, false)
        });
    }
    args
}

/// Where the inserted node takes its wire from: an output port.
#[derive(Clone, Debug)]
pub struct From {
    pub src: Source,
    /// The port's type, used to type an empty block's input.
    pub ty: Option<Type>,
}

/// The result of an insertion.
#[derive(Clone, Debug, PartialEq)]
pub struct Inserted {
    pub text: String,
    /// The new node's name.
    pub name: String,
    /// The builtin input the wire went into, when the entry is a builtin.
    pub into: Option<String>,
    /// Set when no input takes the wire's type as it is, so it went into one
    /// that converts it (a float into `vec2 p` fills both coordinates,
    /// #142): what happened, for the caller to show.
    pub warning: Option<String>,
}

/// Whether a builtin parameter of kind `k` takes a value of type `t` as it
/// is, without broadcasting a scalar into a vector (#142): what `--from`
/// prefers.
fn kind_exact(k: Kind, t: Type) -> bool {
    use Type::*;
    match k {
        Kind::Vec2 => t == Vec2,
        Kind::Vec3 => t == Vec3,
        Kind::Vec4 | Kind::Color => matches!(t, Vec4 | Color),
        _ => kind_takes(k, t),
    }
}

/// The order a wire of type `ty` tries a builtin's inputs in: those taking
/// it as it is first, then the ones that convert it, each in parameter
/// order.
pub fn wire_order(b: &Builtin, ty: Option<Type>) -> Vec<usize> {
    let exact = |j: usize| ty.is_none_or(|t| kind_exact(b.params[j].kind, t));
    let (mut a, rest): (Vec<usize>, Vec<usize>) = (0..b.params.len()).partition(|&j| exact(j));
    a.extend(rest);
    a
}

/// The statement index defining top-level `name` (a param, `let` or block).
pub fn defining(file: &File, name: &str) -> Option<usize> {
    file.stmts
        .iter()
        .position(|s| s.name.name == name && !matches!(s.kind, StmtKind::Out | StmtKind::Set))
}

/// `text` with statement `body` (one or more lines, no attribute) inserted
/// with a `#[pos(x, y)]` line above it: after statement `after` or at the
/// end, separated by a blank line.
pub fn place(text: &str, file: &File, body: &str, at: (i64, i64), after: Option<usize>) -> String {
    let nl = ports::newline(text);
    let body = body.replace('\n', nl);
    let stmt = format!("#[pos({}, {})]{nl}{body}{nl}", at.0, at.1);
    let mut out = text.to_string();
    match after {
        Some(i) => {
            let end = ports::line_end(text, file.stmts[i].span.end as usize);
            let lead = if text[..end].ends_with('\n') { "" } else { nl };
            out.insert_str(end, &format!("{lead}{nl}{stmt}"));
        }
        None => {
            let lead = if text.is_empty() {
                ""
            } else if text.ends_with('\n') {
                nl
            } else {
                "\n\n"
            };
            out.push_str(&format!("{}{stmt}", lead.replace('\n', nl)));
        }
    }
    let was_clean = isoline_lang::fmt::format(text).is_ok_and(|f| f == text);
    match isoline_lang::fmt::format(&out) {
        Ok(f) if was_clean => f,
        _ => out,
    }
}

/// The error messages inside the statement named `name` (of kind `kind`)
/// in `text`.
pub fn errors_of(text: &str, name: &str, kind: StmtKind) -> Vec<String> {
    let parsed = isoline_lang::parser::parse(text);
    if let Some(d) = parsed.diagnostics.iter().find(|d| d.is_error()) {
        return vec![d.message.clone()];
    }
    let (_, diags) = isoline_lang::check::check(&parsed.file, &[]);
    let Some(s) = parsed
        .file
        .stmts
        .iter()
        .find(|s| s.name.name == name && s.kind == kind)
    else {
        return vec![format!("`{name}` was not inserted")];
    };
    ports::errors_in(&diags, s.span)
        .into_iter()
        .map(|d| d.message.clone())
        .collect()
}

/// Insert `entry` into `text` (whose parse is `file`) at canvas position `at`
/// (already snapped), wired from `from` if given. The new statement goes
/// after the source's statement, or at the end of the file.
pub fn insert(
    text: &str,
    file: &File,
    entry: Entry,
    at: (i64, i64),
    from: Option<&From>,
) -> Result<Inserted, String> {
    // An implicit value has no statement of its own (#97): the canvas
    // places it.
    if let Entry::Input(n) = entry {
        return Err(format!("{n} is placed on the canvas, not inserted"));
    }
    // A `fn` entry: the definition it calls, which must still be there.
    let func = match entry {
        Entry::Fn(i) => {
            let s = file
                .stmts
                .get(i)
                .filter(|s| s.kind == StmtKind::Fn)
                .ok_or("that fn is no longer in the file")?;
            Some((
                i,
                s.name.name.as_str(),
                s.func.as_deref().ok_or("not a fn")?,
            ))
        }
        _ => None,
    };
    let base = match entry {
        Entry::Builtin(b) if b.name == HEX => HEX_BASE,
        Entry::Builtin(b) => b.name,
        Entry::EmptyBlock => BLOCK_BASE,
        Entry::Param(t) => param_base(t),
        Entry::Out => OUT_BASE,
        Entry::Pass => PASS_BASE,
        Entry::Fn(_) => func.map_or("call", |f| f.1),
        Entry::Expr(j) => crate::args::PRESETS.get(j).ok_or("no such preset")?.0,
        Entry::Input(n) => n,
    };
    let name = unique_name(file, base);
    // A param takes no wire.
    let from = from.filter(|_| entry.takes_wire());
    let after = match entry {
        // Params stay together, after the last one; outs go at the end.
        Entry::Param(_) => file.stmts.iter().rposition(|s| s.kind == StmtKind::Param),
        Entry::Out => None,
        // After both the source and the `fn` (define-before-use).
        Entry::Fn(_) => {
            let i = func.map(|f| f.0);
            from.and_then(|f| defining(file, &f.src.name)).max(i)
        }
        _ => from.and_then(|f| defining(file, &f.src.name)),
    };
    let src = from.map(|f| f.src.text());
    let kind = match entry {
        Entry::Builtin(_) | Entry::Fn(_) | Entry::Expr(_) | Entry::Input(_) => StmtKind::Let,
        Entry::EmptyBlock => StmtKind::Block,
        Entry::Param(_) => StmtKind::Param,
        Entry::Out => StmtKind::Out,
        Entry::Pass => StmtKind::Pass,
    };
    // The candidate statements, in order of preference.
    let bodies: Vec<String> = match entry {
        // "hex" is a colour literal node, with its swatch (#98).
        // It takes no wire.
        Entry::Builtin(b) if b.name == HEX => match src {
            None => vec![format!("let {name} = #ffffff")],
            Some(_) => Vec::new(),
        },
        Entry::Builtin(b) => match &src {
            None => vec![format!("let {name} = {}", call(b, None))],
            Some(s) => wire_order(b, from.and_then(|f| f.ty))
                .into_iter()
                .map(|j| format!("let {name} = {}", call(b, Some((j, s)))))
                .collect(),
        },
        Entry::EmptyBlock => {
            let ty = from.map_or(Some(Type::Float), |f| f.ty);
            let value = src.clone().unwrap_or_else(|| "0.0".into());
            let body = match ty {
                Some(t) => format!("block {name}(v: {t} = {value}) -> o: {t} {{\n    v\n}}"),
                None => format!("block {name}(v = {value}) -> o {{\n    v\n}}"),
            };
            vec![body]
        }
        Entry::Fn(_) => {
            let (_, fname, f) = func.expect("checked above");
            let call = |wire| format!("let {name} = {fname}({})", fn_args(f, wire).join(", "));
            match &src {
                None => vec![call(None)],
                Some(s) => (0..f.params.len()).map(|j| call(Some((j, s)))).collect(),
            }
        }
        Entry::Expr(j) => {
            let value = crate::args::PRESETS[j].1;
            vec![format!(
                "let {name} = {}",
                match &src {
                    Some(s) => value.replacen("0.0", s, 1),
                    None => value.to_string(),
                }
            )]
        }
        Entry::Param(t) => vec![format!("param {name}: {}", param_value(t))],
        Entry::Out => vec![format!(
            "out {name} = {}",
            src.as_deref().unwrap_or(OUT_PLACEHOLDER)
        )],
        Entry::Pass => vec![format!(
            "pass {name} = {}",
            src.as_deref().unwrap_or(OUT_PLACEHOLDER)
        )],
        Entry::Input(_) => Vec::new(),
    };
    let mut first_error = None;
    for (k, body) in bodies.iter().enumerate() {
        let new = place(text, file, body, at, after);
        match errors_of(&new, &name, kind).into_iter().next() {
            None => {
                let ty = from.and_then(|f| f.ty);
                let (into, warning) = match (entry, &src) {
                    (Entry::Builtin(b), Some(s)) if b.name != HEX => {
                        let j = wire_order(b, ty)[k];
                        let p = &b.params[j];
                        let warning = ty.filter(|&t| !kind_exact(p.kind, t)).map(|t| {
                            format!(
                                "no input of {} takes a {t} as it is: {s} went into `{}`, which converts it",
                                b.name, p.name
                            )
                        });
                        (Some(p.name.to_string()), warning)
                    }
                    _ => (None, None),
                };
                return Ok(Inserted {
                    text: new,
                    name,
                    into,
                    warning,
                });
            }
            Some(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    let what = match entry {
        Entry::Builtin(b) => b.name,
        Entry::Fn(_) => func.map_or("a fn", |f| f.1),
        Entry::EmptyBlock => "an empty block",
        Entry::Param(_) => "a param",
        Entry::Out => "an out",
        Entry::Pass => "a pass",
        Entry::Expr(j) => crate::args::PRESETS[j].0,
        Entry::Input(n) => n,
    };
    Err(match src {
        Some(s) => format!("can't connect {s} to {what}: no input takes it"),
        None => format!(
            "can't add {what}: {}",
            first_error.unwrap_or_else(|| "it does not compile".into())
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compiled(src: &str) -> isoline_lang::Compiled {
        // `image()` inserts a placeholder path, which no file backs here.
        isoline_lang::compile(
            src,
            &isoline_lang::Options {
                width: 16,
                height: 16,
                images: isoline_lang::Images::stub(),
                ..Default::default()
            },
        )
    }

    fn example() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap()
    }

    fn builtin(name: &str) -> Entry {
        Entry::Builtin(builtins::lookup(name)[0])
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    fn uv() -> From {
        From {
            src: Source {
                name: "uv".into(),
                output: None,
            },
            ty: Some(Type::Vec2),
        }
    }

    fn stmt(text: &str, name: &str) -> usize {
        compiled(text)
            .file
            .stmts
            .iter()
            .position(|s| s.name.name == name && s.kind != StmtKind::Out)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn items_are_grouped_by_category() {
        let items = items();
        assert_eq!(items[0].name, "empty block");
        let groups: Vec<&str> = items.iter().map(|i| i.group).fold(Vec::new(), |mut v, g| {
            if v.last() != Some(&g) {
                v.push(g);
            }
            v
        });
        // Each group appears once, in category order.
        let mut distinct = groups.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(groups.len(), distinct.len(), "{groups:?}");
        assert_eq!(groups[0], BLOCK_GROUP);
        assert_eq!(groups[1], IO_GROUP);
        assert_eq!(groups[2], EXPR_GROUP);
        assert!(groups.contains(&"noise") && groups.contains(&"math"));
        assert!(groups.len() > 5, "{groups:?}");
        // One entry per builtin name.
        let fbm = items.iter().filter(|i| i.name == "fbm").count();
        assert_eq!(fbm, 1);
        let names = builtins::names();
        let mut distinct = names.clone();
        distinct.sort_unstable();
        distinct.dedup();
        let presets = crate::args::PRESETS.len();
        let implicit = crate::graph::IMPLICIT.len();
        assert_eq!(
            items.len(),
            distinct.len() + 1 + IO_ENTRIES.len() + presets + implicit
        );
    }

    /// #98: the colour constructors are under "color" (`rgb` moved from
    /// "output"), and its `hex` entry inserts a colour literal node.
    #[test]
    fn color_category_and_hex_entry() {
        let items = items();
        let group = |g: &str| -> Vec<&str> {
            items
                .iter()
                .filter(|it| it.group == g)
                .map(|it| it.name.as_str())
                .collect()
        };
        assert_eq!(group("output"), ["pack"]);
        assert_eq!(
            group("color"),
            [
                "rgb", "rgba", "srgb", "srgba", "rgb8", "rgba8", "hsv", "hsva", "hsl", "hsla",
                "gray", "graya", "hex"
            ]
        );
        let f = compiled(
            "out o = 1
",
        )
        .file;
        let hex = items.iter().find(|it| it.name == "hex").unwrap();
        let r = insert(
            "out o = 1
",
            &f,
            hex.entry,
            (40, 80),
            None,
        )
        .unwrap();
        assert!(
            r.text.contains(
                "#[pos(40, 80)]
let color = #ffffff
"
            ),
            "{}",
            r.text
        );
        assert!(crate::help::palette(hex).contains("#ffffff"));
        // Not offered from a port: it takes no wire.
        assert!(
            !visible(&items, "hex", Some(Some(Type::Color)))
                .iter()
                .any(|&i| items[i].name == "hex")
        );
    }

    #[test]
    fn fuzzy_ranking() {
        let items = items();
        let top = |q: &str| items[search(&items, q)[0]].name.clone();
        assert_eq!(top("fbm"), "fbm");
        assert_eq!(top("worl"), "worley", "shorter wins among prefixes");
        assert_eq!(top("un"), "union", "a prefix beats a later word");
        assert_eq!(top("nfh"), "normal_from_height", "word starts");
        assert_eq!(top("smun"), "smooth_union");
        assert_eq!(top("empty"), "empty block");
        assert_eq!(top("grad map"), "gradient_map");
        // Exact beats prefix: `mix` before anything starting with `mix`.
        assert!(score("mix", "mix") > score("mix", "mixer"));
        assert!(score("sm", "smoothstep") > score("sm", "posterize_smooth"));
        assert_eq!(score("zz", "fbm"), None);
        assert_eq!(score("bf", "fbm"), None, "order matters");
        // A category name finds its members, after any name match.
        let noise = search(&items, "noise");
        assert!(!noise.is_empty());
        assert!(noise.iter().all(|&i| items[i].group == "noise"));
        // An empty query lists everything in palette order.
        assert_eq!(search(&items, " "), (0..items.len()).collect::<Vec<_>>());
    }

    #[test]
    fn names_are_fresh() {
        let t = "let fbm_1 = fbm(uv)\nlet node = 1.0\nlet circle_2 = 0.0\nout o = fbm_1\n";
        let file = compiled(t).file;
        // Builtin names are avoided, with `_1` and up (#142).
        assert_eq!(unique_name(&file, "fbm"), "fbm_2");
        assert_eq!(unique_name(&file, "circle"), "circle_1");
        assert_eq!(unique_name(&file, "invert"), "invert_1");
        assert_eq!(unique_name(&file, "node"), "node_1");
        assert_eq!(unique_name(&file, "grain"), "grain");
        // A name ending in a digit stays readable.
        assert_eq!(unique_name(&file, "vec2"), "vec2_1");
        // Swizzles, keywords and implicit values too.
        assert_eq!(unique_name(&file, "xy"), "xy_1");
        assert_eq!(unique_name(&file, "rgb"), "rgb_1");
        assert_eq!(unique_name(&file, "uv"), "uv_1");
        assert_eq!(unique_name(&file, "block"), "block_1");
        // `out` names count as taken, too.
        assert_eq!(unique_name(&file, "o"), "o_1");
    }

    /// #166: an operator symbol finds its operator nodes, the binary one
    /// before `negate`; `pi` and `tau` are found by name.
    #[test]
    fn operator_symbols_find_their_operators() {
        let items = items();
        let found = |q: &str| -> Vec<&str> {
            search(&items, q)
                .iter()
                .map(|&i| items[i].name.as_str())
                .collect()
        };
        assert_eq!(found("+"), ["add"]);
        assert_eq!(found("-"), ["subtract", "negate"]);
        assert_eq!(found(" * "), ["multiply"]);
        assert_eq!(found("/"), ["divide"]);
        assert_eq!(found("%"), ["mod"]);
        for (sym, ops) in OPERATORS {
            for &i in &search(&items, sym) {
                assert_eq!(items[i].group, EXPR_GROUP, "{sym}");
                assert!(ops.iter().any(|(n, _)| *n == items[i].name));
            }
        }
        // Not an operator alone: searched as usual.
        assert!(operator("+1").is_empty() && operator("add").is_empty());
        assert_eq!(found("add")[0], "add");
        assert_eq!(found("pi")[0], "pi");
        assert_eq!(found("tau")[0], "tau");
        let pi = search(&items, "pi")[0];
        assert_eq!(items[pi].group, CONSTANT_GROUP);
    }

    #[test]
    fn every_builtin_inserts_compiling_fmt_clean_text() {
        let t = example();
        let file = compiled(&t).file;
        // Implicit values have no statement of their own (#97).
        for it in items()
            .into_iter()
            .filter(|it| !matches!(it.entry, Entry::Input(_)))
        {
            let r = insert(&t, &file, it.entry, (40, 600), None)
                .unwrap_or_else(|e| panic!("{}: {e}", it.name));
            clean(&r.text);
            assert!(r.text.contains("#[pos(40, 600)]\n"), "{}", it.name);
            // Idempotent: formatting again changes nothing.
            let f = isoline_lang::fmt::format(&r.text).unwrap();
            assert_eq!(isoline_lang::fmt::format(&f).unwrap(), f);
        }
        let r = insert(&t, &file, builtin("fbm"), (40, 600), None).unwrap();
        assert_eq!(r.name, "fbm_1");
        assert!(
            r.text
                .contains("\n\n#[pos(40, 600)]\nlet fbm_1 = fbm(uv)\n"),
            "{}",
            r.text
        );
    }

    #[test]
    fn empty_block_inserts_a_minimal_block() {
        let t = example();
        let file = compiled(&t).file;
        let r = insert(&t, &file, Entry::EmptyBlock, (0, 480), None).unwrap();
        assert_eq!(r.name, "node");
        assert!(
            r.text
                .ends_with("#[pos(0, 480)]\nblock node(v: float = 0.0) -> o: float {\n    v\n}\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        // A second one gets a fresh name.
        let file = compiled(&r.text).file;
        let r2 = insert(&r.text, &file, Entry::EmptyBlock, (0, 600), None).unwrap();
        assert_eq!(r2.name, "node_1");
        clean(&r2.text);
    }

    #[test]
    fn insertion_goes_after_dependencies() {
        let t = example();
        let file = compiled(&t).file;
        // Unwired: at the end of the file.
        let r = insert(&t, &file, builtin("perlin"), (0, 0), None).unwrap();
        assert!(r.text.starts_with(&t), "appended");
        // Wired from `gap`: just after its statement, before its first use.
        let gap = From {
            src: Source {
                name: "gap".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("smoothstep"), (100, 240), Some(&gap)).unwrap();
        clean(&r.text);
        let new = stmt(&r.text, &r.name);
        assert_eq!(new, stmt(&r.text, "gap") + 1, "{}", r.text);
        assert!(new < stmt(&r.text, "shape"));
        // Wired from a block: after the block.
        let mask = From {
            src: Source {
                name: "mask".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("invert"), (880, 300), Some(&mask)).unwrap();
        clean(&r.text);
        assert_eq!(stmt(&r.text, &r.name), stmt(&r.text, "mask") + 1);
        assert!(r.text.contains(&format!("let {} = invert(mask", r.name)));
    }

    /// The inputs of node `name` in `text` wired from node `from`: bound to
    /// it, not an expression chip that reads it (`length(uv - 0.5)`).
    fn wired_from(text: &str, name: &str, from: &str) -> Vec<String> {
        let c = compiled(text);
        let g = crate::graph::build(text, &c);
        let n = g.nodes.iter().position(|n| n.name == name).unwrap();
        g.edges
            .iter()
            .filter(|e| e.to == n && g.nodes[e.from].name == from)
            .map(|e| &g.nodes[n].inputs[e.input])
            .filter(|p| p.binding == crate::graph::Binding::Wire)
            .map(|p| p.name.clone())
            .collect()
    }

    /// #174: every builtin added with its defaults compiles, and only its
    /// position input is wired to `uv`. Added from a port (here `uv`, then
    /// a `vec2` node), exactly one input takes the wire, and still no other
    /// input is wired to `uv`.
    #[test]
    fn every_builtin_wires_only_its_position_to_uv() {
        let base = "let w = uv * 2.0
out o = w.x
";
        let file = compiled(base).file;
        let w = From {
            src: Source {
                name: "w".into(),
                output: None,
            },
            ty: Some(Type::Vec2),
        };
        for b in CATALOGUE.iter().filter(|b| b.name != HEX) {
            let positions: Vec<String> = (0..b.params.len())
                .filter(|&j| is_position(b, j) || b.params[j].default == Dflt::Uv)
                .map(|j| b.params[j].name.to_string())
                .collect();
            assert!(positions.len() <= 1, "{}: {positions:?}", b.name);
            for from in [None, Some(uv()), Some(w.clone())] {
                let Ok(r) = insert(base, &file, Entry::Builtin(b), (0, 0), from.as_ref()) else {
                    assert!(from.is_some(), "{}", b.name);
                    continue;
                };
                let c = compiled(&r.text);
                if from.is_some() && c.has_errors() {
                    // No input takes a vec2 (an sdf or colour input): the
                    // canvas refuses the wire.
                    continue;
                }
                assert!(
                    !c.has_errors(),
                    "{}
{:?}",
                    r.text,
                    c.diagnostics
                );
                let into = r.into.clone();
                let mut uvs = wired_from(&r.text, &r.name, "uv");
                if let Some(f) = &from {
                    let got = wired_from(&r.text, &r.name, &f.src.name);
                    let got: Vec<String> = match f.src.name.as_str() {
                        // A position also takes uv by default.
                        "uv" => got
                            .into_iter()
                            .filter(|g| Some(g) == into.as_ref())
                            .collect(),
                        _ => got,
                    };
                    assert_eq!(
                        got.len(),
                        1,
                        "{}: {got:?}
{}",
                        b.name,
                        r.text
                    );
                    assert_eq!(Some(&got[0]), into.as_ref(), "{}", b.name);
                    uvs.retain(|u| Some(u) != into.as_ref());
                }
                assert!(
                    uvs.iter().all(|u| positions.contains(u)),
                    "{}: {uvs:?} wired to uv
{}",
                    b.name,
                    r.text
                );
            }
        }
    }

    /// #174: a bezier draws a visible curve; a segment's ends are apart.
    #[test]
    fn bezier_and_segment_get_visible_defaults() {
        let bz = builtins::lookup("bezier")[0];
        assert_eq!(
            call(bz, Some((0, "uv"))),
            "bezier(uv, vec2(0.2, 0.8), vec2(0.5, 0.2), vec2(0.8, 0.8))"
        );
        let sg = builtins::lookup("segment")[0];
        assert_eq!(
            call(sg, None),
            "segment(uv, vec2(0.2, 0.2), vec2(0.8, 0.8))"
        );
    }

    /// #178: a new centred shape at `uv` is centred in the texture, so the
    /// whole shape shows; wired into anything else (a cell's local
    /// coordinates) it keeps the builtin's origin. `segment` and `bezier`
    /// take their points explicitly and have no `center`.
    #[test]
    fn new_centred_shapes_sit_in_the_middle() {
        for name in ["circle", "box", "ngon", "ellipse", "arc", "star", "heart"] {
            let b = builtins::lookup(name)[0];
            let at_uv = format!("{name}(uv, center=vec2(0.5, 0.5))");
            assert_eq!(call(b, None), at_uv);
            assert_eq!(call(b, Some((0, "uv"))), at_uv);
            assert_eq!(call(b, Some((0, "cell"))), format!("{name}(cell)"));
            let src = format!("out o = {at_uv}\n");
            assert!(!compiled(&src).has_errors(), "{src}");
        }
        // A wire into another input keeps `p` at `uv`, and the centre.
        let circle = builtins::lookup("circle")[0];
        assert_eq!(
            call(circle, Some((1, "r"))),
            "circle(uv, r=r, center=vec2(0.5, 0.5))"
        );
        for name in ["segment", "bezier"] {
            let b = builtins::lookup(name)[0];
            assert!(b.params.iter().all(|p| p.name != "center"), "{name}");
        }
        // Completion writes only the required arguments.
        assert_eq!(crate::complete::call_text(circle, false).0, "circle(uv)");
    }

    #[test]
    fn wired_from_a_port_takes_the_first_compatible_input() {
        let t = example();
        let file = compiled(&t).file;
        // fbm from uv: `p` (a vec2) takes it.
        let r = insert(&t, &file, builtin("fbm"), (600, 400), Some(&uv())).unwrap();
        clean(&r.text);
        assert!(r.text.contains("let fbm_1 = fbm(uv)"), "{}", r.text);
        // The graph has the edge uv → fbm_1.
        let c = compiled(&r.text);
        let g = crate::graph::build(&r.text, &c);
        let f = g.nodes.iter().position(|n| n.name == "fbm_1").unwrap();
        // Its own uv node (#108).
        let u = g
            .nodes
            .iter()
            .position(|n| n.name == "uv" && n.instance.as_ref().is_some_and(|i| i.owner == f))
            .unwrap();
        assert!(g.edges.iter().any(|e| e.from == u && e.to == f));
        // mix from `height` (a float): its first input `a`.
        let h = From {
            src: Source {
                name: "height".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, builtin("mix"), (1000, 400), Some(&h)).unwrap();
        clean(&r.text);
        assert!(
            r.text.contains(&format!("let {} = mix(height, ", r.name)),
            "{}",
            r.text
        );
        assert_eq!(r.into.as_deref(), Some("a"));
        assert_eq!(r.warning, None);
        // fbm from a float (#142): every input taking a float as it is is
        // compile-time, so it goes into `vec2 p`, with a warning.
        let r = insert(&t, &file, builtin("fbm"), (1000, 400), Some(&h)).unwrap();
        clean(&r.text);
        assert!(
            r.text.contains(&format!("let {} = fbm(height)", r.name)),
            "{}",
            r.text
        );
        assert_eq!(r.into.as_deref(), Some("p"));
        assert!(r.warning.as_deref().is_some_and(|w| w.contains("`p`")));
        // A float into a builtin taking only vectors converts, with a warning.
        let r = insert(&t, &file, builtin("repeat"), (1000, 400), Some(&h)).unwrap();
        assert_eq!(r.into.as_deref(), Some("p"), "{}", r.text);
        assert!(r.warning.as_deref().is_some_and(|w| w.contains("converts")));
        // An empty block from a port: typed like the port.
        let r = insert(&t, &file, Entry::EmptyBlock, (0, 0), Some(&uv())).unwrap();
        assert!(
            r.text.contains("block node(v: vec2 = uv) -> o: vec2 {"),
            "{}",
            r.text
        );
        clean(&r.text);
        // A source no input takes is refused.
        let c = From {
            src: Source {
                name: "nope".into(),
                output: None,
            },
            ty: None,
        };
        let e = insert(&t, &file, builtin("fbm"), (0, 0), Some(&c)).unwrap_err();
        assert!(e.contains("can't connect nope to fbm"), "{e}");
    }

    #[test]
    fn params_go_after_the_last_param_with_a_range() {
        let t = example();
        let file = compiled(&t).file;
        let r = insert(&t, &file, Entry::Param(Type::Float), (0, 120), None).unwrap();
        assert_eq!(r.name, "amount");
        assert!(
            r.text
                .contains("\n\n#[pos(0, 120)]\nparam amount: float = 0.5 in 0.0..1.0\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        // It lands right after the last param, before any other statement.
        let c = compiled(&r.text);
        let at = stmt(&r.text, "amount");
        assert_eq!(c.file.stmts[at - 1].kind, StmtKind::Param);
        assert!(
            c.file.stmts[at + 1..]
                .iter()
                .all(|s| s.kind != StmtKind::Param)
        );
        // And shows up as a param with its range.
        let p = c
            .params
            .iter()
            .find(|p| p.name == "amount")
            .expect("a param");
        assert_eq!(p.name, "amount");
        // An int param; a second one gets a fresh name.
        let r = insert(&t, &file, Entry::Param(Type::Int), (0, 0), None).unwrap();
        assert!(
            r.text.contains("param count: int = 4 in 1..16"),
            "{}",
            r.text
        );
        clean(&r.text);
        let file2 = compiled(&r.text).file;
        let r2 = insert(&r.text, &file2, Entry::Param(Type::Int), (0, 0), None).unwrap();
        assert_eq!(r2.name, "count_1");
        clean(&r2.text);
        // With no param in the file: at the end.
        let t = "out o = uv.x\n";
        let file = compiled(t).file;
        let r = insert(t, &file, Entry::Param(Type::Float), (0, 0), None).unwrap();
        assert_eq!(
            r.text,
            "out o = uv.x\n\n#[pos(0, 0)]\nparam amount: float = 0.5 in 0.0..1.0\n"
        );
        clean(&r.text);
        // Opened from a port, a param ignores the wire.
        let r = insert(t, &file, Entry::Param(Type::Int), (0, 0), Some(&uv())).unwrap();
        assert!(r.text.contains("param count: int = 4 in 1..16"));
    }

    #[test]
    fn outs_take_the_port_they_were_opened_from() {
        let t = example();
        let file = compiled(&t).file;
        // Unwired: a placeholder float field, at the end.
        let r = insert(&t, &file, Entry::Out, (900, 40), None).unwrap();
        assert_eq!(r.name, "output");
        assert!(r.text.starts_with(&t));
        assert!(
            r.text.ends_with("\n#[pos(900, 40)]\nout output = uv.x\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        assert!(compiled(&r.text).outputs.iter().any(|o| o.0 == "output"));
        // Wired from a port: `out NAME = source`, and the graph has the edge.
        let mask = From {
            src: Source {
                name: "mask".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, Entry::Out, (900, 40), Some(&mask)).unwrap();
        assert!(r.text.ends_with("out output = mask\n"), "{}", r.text);
        clean(&r.text);
        let c = compiled(&r.text);
        let g = crate::graph::build(&r.text, &c);
        let o = g
            .nodes
            .iter()
            .position(|n| n.name == "output" && n.kind == Some(StmtKind::Out))
            .unwrap();
        let m = g.nodes.iter().position(|n| n.name == "mask").unwrap();
        assert!(g.edges.iter().any(|e| e.from == m && e.to == o));
        // A second out gets a fresh name.
        let file = c.file;
        let r2 = insert(&r.text, &file, Entry::Out, (900, 200), Some(&uv())).unwrap();
        assert_eq!(r2.name, "output_1");
    }

    /// "pass" (#79): `pass NAME = source`, right after the source, wired.
    #[test]
    fn passes_take_the_port_they_were_opened_from() {
        let t = example();
        let file = compiled(&t).file;
        let mask = From {
            src: Source {
                name: "mask".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let r = insert(&t, &file, Entry::Pass, (900, 40), Some(&mask)).unwrap();
        assert_eq!(r.name, "stored");
        assert!(
            r.text.contains(
                "pass stored = mask
"
            ),
            "{}",
            r.text
        );
        clean(&r.text);
        let c = compiled(&r.text);
        let g = crate::graph::build(&r.text, &c);
        let p = g
            .nodes
            .iter()
            .position(|n| n.name == "stored" && n.kind == Some(StmtKind::Pass))
            .unwrap();
        let m = g.nodes.iter().position(|n| n.name == "mask").unwrap();
        assert!(g.edges.iter().any(|e| e.from == m && e.to == p));
        assert_eq!(crate::graph::subtitle(&g.nodes[p]), "pass auto wrap");
    }

    #[test]
    fn vector_and_colour_params_compile() {
        let t = "out o = uv.x\n";
        let file = compiled(t).file;
        for (ty, want) in [
            (
                Type::Vec2,
                "param offset: vec2 = vec2(0.0, 0.0) in -1.0..1.0",
            ),
            (
                Type::Vec3,
                "param vector: vec3 = vec3(0.5, 0.5, 0.5) in 0.0..1.0",
            ),
            (
                Type::Vec4,
                "param vector: vec4 = vec4(0.5, 0.5, 0.5, 1.0) in 0.0..1.0",
            ),
            (Type::Color, "param tint: color = #ffffff"),
        ] {
            let r = insert(t, &file, Entry::Param(ty), (0, 0), None).unwrap();
            assert!(r.text.contains(want), "{}", r.text);
            clean(&r.text);
            let c = compiled(&r.text);
            assert_eq!(c.params[0].ty, ty);
        }
    }

    /// A wire dropped on empty canvas (#86) opens the palette from its port,
    /// listing only entries with an input of the port's type. Choosing one
    /// inserts it at the drop point with `#[pos]`, wired from the port; a
    /// builtin the filter hides could not have been wired.
    #[test]
    fn a_dropped_wire_lists_only_entries_that_take_it() {
        let t = example();
        let file = compiled(&t).file;
        let items = items();
        let src = |name: &str, ty| From {
            src: Source {
                name: name.into(),
                output: None,
            },
            ty: Some(ty),
        };
        let cases = [
            ("uv", Type::Vec2),
            ("mask", Type::Float),
            ("tint3", Type::Vec3),
        ];
        // A vec3 source to drop from.
        let t3 = format!("{t}\nlet tint3 = vec3(0.5, 0.25, 1.0)\n");
        let file3 = compiled(&t3).file;
        for (name, ty) in cases {
            let (text, file) = if ty == Type::Vec3 {
                (&t3, &file3)
            } else {
                (&t, &file)
            };
            let shown = visible(&items, "", Some(Some(ty)));
            assert!(shown.len() < items.len(), "{ty:?} filters");
            assert!(
                shown
                    .iter()
                    .all(|&i| !matches!(items[i].entry, Entry::Param(_)))
            );
            for (i, item) in items.iter().enumerate() {
                let Entry::Builtin(_) = item.entry else {
                    continue;
                };
                if !shown.contains(&i) {
                    assert!(
                        insert(text, file, item.entry, (0, 0), Some(&src(name, ty))).is_err(),
                        "{} is hidden from a {ty:?} wire but takes it",
                        item.name
                    );
                }
            }
        }
        // From a float wire, `invert` is listed; dropped at (440, 620) it
        // goes there, wired from the port, as one statement.
        let shown = visible(&items, "invert", Some(Some(Type::Float)));
        assert_eq!(items[shown[0]].name, "invert");
        let r = insert(
            &t,
            &file,
            items[shown[0]].entry,
            (440, 620),
            Some(&src("mask", Type::Float)),
        )
        .unwrap();
        clean(&r.text);
        assert!(
            r.text
                .contains(&format!("#[pos(440, 620)]\nlet {} = invert(mask", r.name)),
            "{}",
            r.text
        );
        // An sdf wire hides the builtins that take no sdf.
        let sdf = visible(&items, "", Some(Some(Type::Sdf)));
        assert!(sdf.iter().all(|&i| match items[i].entry {
            Entry::Builtin(b) => b.params.iter().any(|p| kind_takes(p.kind, Type::Sdf)),
            _ => true,
        }));
        // An untyped port only hides the params and the implicit values
        // (the IO entries less "out" and "pass").
        assert_eq!(
            visible(&items, "", Some(None)).len(),
            visible(&items, "", None).len() - IO_ENTRIES.len() + 2 - crate::graph::IMPLICIT.len()
        );
    }

    #[test]
    fn a_palette_opened_from_a_port_hides_params() {
        let items = items();
        let all = visible(&items, "param", None);
        assert!(
            all.iter()
                .any(|&i| matches!(items[i].entry, Entry::Param(_)))
        );
        let wired = visible(&items, "param", Some(None));
        assert!(wired.iter().all(|&i| items[i].entry.takes_wire()));
        assert!(
            visible(&items, "out", Some(None))
                .iter()
                .any(|&i| items[i].name == "out")
        );
        // Entries for the empty-canvas menu, by name.
        let names: Vec<&str> = IO_ENTRIES.iter().map(|e| e.0).collect();
        assert_eq!(
            names,
            [
                "param int",
                "param float",
                "param vec2",
                "param vec3",
                "param vec4",
                "param color",
                "out",
                "pass"
            ]
        );
        assert_eq!(items[search(&items, "param fl")[0]].name, "param float");
    }

    const FNS: &str = crate::graph::tests::FNS;

    #[test]
    fn fns_are_listed_under_functions() {
        let c = compiled(FNS);
        let items = items_for(&c.file, FNS);
        let fns: Vec<&Item> = items.iter().filter(|it| it.group == FN_GROUP).collect();
        assert_eq!(fns.len(), 2);
        assert_eq!(fns[0].name, "ring");
        assert!(matches!(fns[0].entry, Entry::Fn(0)));
        assert_eq!(
            fns[0].doc,
            "fn ring(p: vec2, r: float, w: float = 0.02) -> sdf\nA ring of radius r"
        );
        // After the param and out entries, before the builtins.
        let pos = |g: &str| items.iter().position(|it| it.group == g).unwrap();
        assert!(pos(IO_GROUP) < pos(FN_GROUP));
        assert!(pos(FN_GROUP) < pos(Category::ALL[0].name()));
        assert_eq!(search(&items, "rin")[0], pos(FN_GROUP));
        assert_eq!(crate::help::palette(fns[0]), fns[0].doc);
        // A file without fns lists none.
        assert_eq!(
            items_for(&compiled("out o = 1").file, "out o = 1").len(),
            super::items().len()
        );
    }

    #[test]
    fn a_fn_entry_inserts_a_call_after_the_fn() {
        let c = compiled(FNS);
        let r = insert(FNS, &c.file, Entry::Fn(0), (40, 600), None).unwrap();
        assert_eq!(r.name, "ring_1");
        assert!(
            r.text
                .contains("#[pos(40, 600)]\nlet ring_1 = ring(uv, 0.5)\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        // Required arguments by type; optional ones are left out.
        let src = "fn f(a: float = 1, n: int, c: color) -> float = a + n + c.r\nout o = 1\n";
        let c = compiled(src);
        let r = insert(src, &c.file, Entry::Fn(0), (0, 0), None).unwrap();
        assert!(r.text.contains("let f_1 = f(n=1, c=#808080)"), "{}", r.text);
        // From a port: the first parameter that takes it, and after the fn
        // even when the source is defined above it.
        let src = "let a = uv\nfn g(x: float, p: vec2) -> float = x + p.x\nout o = 1\n";
        let c = compiled(src);
        let from = From {
            src: Source {
                name: "a".into(),
                output: None,
            },
            ty: Some(Type::Vec2),
        };
        let r = insert(src, &c.file, Entry::Fn(1), (0, 0), Some(&from)).unwrap();
        assert!(r.text.contains("let g_1 = g(0.5, a)"), "{}", r.text);
        let c2 = compiled(&r.text);
        assert!(!c2.has_errors(), "{}", r.text);
        assert!(stmt(&r.text, "g_1") > stmt(&r.text, "g"));
        // A stale index is refused.
        assert!(insert(src, &c.file, Entry::Fn(0), (0, 0), None).is_err());
    }

    /// The bindings of node `name`'s inputs in `text`'s graph, and how many
    /// edges arrive at it.
    fn bindings(text: &str, name: &str) -> (Vec<crate::graph::Binding>, usize) {
        let g = crate::graph::build(text, &compiled(text));
        let n = g.nodes.iter().position(|n| n.name == name).unwrap();
        let rows = g.nodes[n].inputs.iter().map(|p| p.binding.clone());
        (rows.collect(), g.edges.iter().filter(|e| e.to == n).count())
    }

    /// #191: a new node's unwired shape inputs hold the shape placeholder,
    /// which the graph shows as empty ports: no chip, no `uv` node or edge,
    /// and no `#[uv]` attribute. Wiring one replaces it as usual.
    #[test]
    fn new_shape_inputs_are_empty_ports() {
        use crate::graph::Binding::{Placeholder, Wire};
        let base = "let c = circle(uv, 0.2)\nout o = fill(c)\n";
        let file = compiled(base).file;
        let r = insert(base, &file, builtin("union"), (0, 0), None).unwrap();
        let text = crate::instances::with_own(&r.text, &r.name);
        clean(&text);
        let ph = || Placeholder(SDF_PLACEHOLDER.into());
        assert!(text.contains(&format!("union({SDF_PLACEHOLDER}, {SDF_PLACEHOLDER})")));
        assert!(!text.contains("uv(-160"), "no uv instance: {text}");
        assert_eq!(bindings(&text, &r.name), (vec![ph(), ph()], 0));
        let g = crate::graph::build(&text, &compiled(&text));
        let uvs = g.nodes.iter().filter(|n| n.name == "uv").count();
        assert_eq!(uvs, 1, "only `c`'s own uv node");
        // Wiring `c` into `b` replaces its placeholder; `a` stays empty.
        let f = compiled(&text).file;
        let to = f.stmts.iter().position(|s| s.name.name == r.name).unwrap();
        let src = Source {
            name: "c".into(),
            output: None,
        };
        let w = crate::args::connect(&text, &f, &src, to, 1).unwrap();
        clean(&w.text);
        assert_eq!(bindings(&w.text, &r.name), (vec![ph(), Wire], 1));
        // A node made from a wire has one placeholder, too.
        let from = From {
            src,
            ty: Some(Type::Sdf),
        };
        let r = insert(base, &file, builtin("union"), (0, 0), Some(&from)).unwrap();
        assert_eq!(bindings(&r.text, &r.name), (vec![Wire, ph()], 1));
    }

    /// #191: a field input's placeholder is an empty port too; the same text
    /// written by hand into an input of another kind, or any other shape
    /// expression, is still a chip.
    #[test]
    fn only_exact_placeholders_are_empty() {
        use crate::graph::Binding::{Chip, Expr, Placeholder};
        let file = compiled("out o = 1\n").file;
        let r = insert("out o = 1\n", &file, builtin("warp"), (0, 0), None).unwrap();
        let text = crate::instances::with_own(&r.text, &r.name);
        clean(&text);
        assert!(!text.contains("uv(-160"), "no uv instance: {text}");
        let by = Expr("vec2(0.0, 0.0)".into());
        let ph = Placeholder(FIELD_PLACEHOLDER.into());
        assert_eq!(bindings(&text, &r.name), (vec![ph, by], 0));
        // A float input (`as_sdf`'s `x`) is not a field: a chip, wired
        // from its `uv` node.
        let src = format!("let s = as_sdf({FIELD_PLACEHOLDER})\nout o = fill(s)\n");
        let (rows, edges) = bindings(&src, "s");
        assert_eq!(rows, [Chip(FIELD_PLACEHOLDER.into())]);
        assert_eq!(edges, 1);
        // A different circle is the user's own expression.
        let own = "as_sdf(length(uv - 0.5) - 0.3)";
        let src = format!("let u = union({own}, {SDF_PLACEHOLDER})\nout o = fill(u)\n");
        let (rows, edges) = bindings(&src, "u");
        assert_eq!(
            rows,
            [Chip(own.into()), Placeholder(SDF_PLACEHOLDER.into())]
        );
        assert_eq!(edges, 1);
        // `fn` parameters of type `sdf` get the shape placeholder.
        let src = "fn g(s: sdf, k: float) -> sdf = s\nout o = 1\n";
        let c = compiled(src);
        let r = insert(src, &c.file, Entry::Fn(0), (0, 0), None).unwrap();
        clean(&r.text);
        let (rows, _) = bindings(&r.text, &r.name);
        assert_eq!(rows[0], Placeholder(SDF_PLACEHOLDER.into()));
    }
}
