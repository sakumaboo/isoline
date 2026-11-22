//! The add-node palette (#13, docs/DESIGN.md §14.3): a fuzzy-search popup
//! listing every builtin from the catalogue, grouped by its category, plus
//! "empty block" and the file's own `fn`s under "functions" (#68).
//!
//! It opens from the `+` on an output port, from an output's wire dropped on
//! empty canvas (#86), or with a double-click or Tab on empty canvas. Opened
//! from a port, it lists only the entries with an input that takes the
//! port's type ([`Entry::takes`]). Choosing an entry inserts a statement with default inputs at
//! the cursor's canvas position, as `#[pos(x, y)]` snapped to the grid
//! ([`insert`]):
//!
//! - a builtin becomes `let fbm2 = fbm(uv, freq=4, …)`: required inputs
//!   positionally, optional ones by name with their defaults;
//! - "empty block" becomes `block node(v: float = 0.0) -> o: float { v }`;
//! - a `fn` becomes `let ring2 = ring(uv, 0.5)`: required arguments
//!   positionally, with a placeholder of their type, after the `fn` itself
//!   (docs/DESIGN.md §5.8.7);
//! - "param int" / "param float" become `param count: int = 4 in 1..16` /
//!   `param amount: float = 0.5 in 0.0..1.0`; "param vec2" / "vec3" / "vec4" /
//!   "color" become `param offset: vec2 = vec2(0.0, 0.0) in -1.0..1.0`, …,
//!   `param tint: color = #ffffff` (#50); all go
//!   after the last param (#47);
//! - "out" becomes `out output = uv.x`, or `out output = SOURCE` when opened
//!   from an output port, at the end of the file (#47);
//! - "expression" and the arithmetic presets under it (`add`, `subtract`,
//!   `multiply`, `divide`, `mod`, `negate`, `min`, `max`, `mix`) become
//!   `let add = 0.0 + 0.0`-style text with `0.0` placeholders, so it
//!   compiles; opened from a port, the first placeholder is the source
//!   (#85, [`crate::args::PRESETS`]). The app then opens the node editor on
//!   it.
//!
//! A query that is a formula (`(_ + 7) / 4`, `*3+2`) puts a quick-expression
//! entry on top, with its live check; see [`crate::quick`] (#87).
//!
//! Started from an output port, the new node's first input that takes the
//! port is wired from it: each input is tried in turn and the first one the
//! checker accepts wins, as for wiring (#11, [`crate::ports`]). The text goes
//! just after the source's statement (or at the end of the file), so
//! define-before-use holds, and the node gets a fresh name derived from the
//! builtin ([`unique_name`]).

use egui::{Event, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, Ui, vec2};
use isoline_core::Type;
use isoline_lang::ast::{File, FnDef, StmtKind, is_swizzle};
use isoline_lang::builtins::{self, Builtin, CATALOGUE, Category, Dflt, Kind};

use crate::ports::{self, Source};
use crate::theme::{ACCENT, BORDER, DIM, ERROR, PANEL, TEXT};

/// What an entry inserts.
#[derive(Clone, Copy, Debug)]
pub enum Entry {
    Builtin(&'static Builtin),
    EmptyBlock,
    /// `param NAME: TYPE`: int or float (#47), vec2, vec3, vec4 or color (#50).
    Param(Type),
    /// `out NAME = …` (#47).
    Out,
    /// A call to the `fn` defined by statement `.0` of the file (#68).
    Fn(usize),
    /// An expression preset: index into [`crate::args::PRESETS`] (#85).
    Expr(usize),
    /// An implicit value's node, `uv` or `texel` (#97): placed as a transient
    /// node, saved once wired; from an input, wired into it.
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
/// The value of an `out` not opened from a port: a float field, so the
/// output shows a visible ramp.
const OUT_PLACEHOLDER: &str = "uv.x";

/// The param and out entries, as the empty-canvas menu lists them.
pub const IO_ENTRIES: [(&str, Entry); 7] = [
    ("param int", Entry::Param(Type::Int)),
    ("param float", Entry::Param(Type::Float)),
    ("param vec2", Entry::Param(Type::Vec2)),
    ("param vec3", Entry::Param(Type::Vec3)),
    ("param vec4", Entry::Param(Type::Vec4)),
    ("param color", Entry::Param(Type::Color)),
    ("out", Entry::Out),
];

/// Every entry, in palette order: "empty block", the param and out
/// entries, the expression presets, the builtins by category (in the
/// catalogue's category order), one per name, then `uv` and `texel` under
/// "input" (#97).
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
    for (name, _) in crate::graph::IMPLICIT {
        v.push(Item {
            name: name.into(),
            group: INPUT_GROUP,
            doc: format!(
                "A {name} node of its own. Wire it into an input to keep it: it is saved on that node as #[{name}(dx, dy)]; unwired, it is gone on reload."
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

/// The items matching `query`, best first (indices into `items`). An empty
/// query lists everything in palette order. A query that matches no name
/// may still match a category heading (`noise`), ranked below name matches.
pub fn search(items: &[Item], query: &str) -> Vec<usize> {
    if query.trim().is_empty() {
        return (0..items.len()).collect();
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
/// implicit values it takes, `uv` first.
pub fn visible_into(items: &[Item], query: &str, ty: Option<Type>) -> Vec<usize> {
    search(items, query)
        .into_iter()
        .filter(|&i| matches!(items[i].entry, Entry::Input(_)) && ty == Some(Type::Vec2))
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

pub(crate) const KEYWORDS: [&str; 7] = ["param", "let", "out", "set", "block", "fn", "in"];
/// Implicit values and constants, which the checker will not let a
/// statement redefine.
pub(crate) const RESERVED: [&str; 6] = ["uv", "texel", "pi", "tau", "true", "false"];

/// Whether `name` may name a new node: not a keyword, implicit value,
/// builtin, swizzle (`xy`, `rgb`) or name already defined in `file`.
pub(crate) fn free(file: &File, name: &str) -> bool {
    !KEYWORDS.contains(&name)
        && !RESERVED.contains(&name)
        && !is_swizzle(name)
        && builtins::lookup(name).is_empty()
        && !file.stmts.iter().any(|s| s.name.name == name)
}

/// A fresh name derived from `base`: `base` itself when it is free,
/// otherwise `base2`, `base3`, … (so `fbm`, a builtin, gives `fbm2`).
pub fn unique_name(file: &File, base: &str) -> String {
    if free(file, base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| free(file, n))
        .unwrap_or_default()
}

/// A literal standing in for a required input of kind `k`.
pub(crate) fn placeholder(k: Kind) -> String {
    match k {
        Kind::Float | Kind::Generic | Kind::FloatField | Kind::ConstFloat => "0.5".into(),
        Kind::ConstInt => "1".into(),
        Kind::Freq => "8".into(),
        Kind::Vec2 | Kind::Field => "uv".into(),
        Kind::Vec3 => "vec3(0.5, 0.5, 0.5)".into(),
        Kind::Vec4 => "vec4(0.5, 0.5, 0.5, 1.0)".into(),
        Kind::Color => "#808080".into(),
        Kind::Sdf | Kind::SdfField => "as_sdf(length(uv - 0.5) - 0.25)".into(),
        Kind::Stops => "[0.0: #000000, 1.0: #ffffff]".into(),
        Kind::Enum(opts) => opts.first().copied().unwrap_or("0").into(),
        // A file next to the graph; a missing one is a diagnostic on it.
        Kind::Path(_) => "\"texture.png\"".into(),
        Kind::HexStr => "\"#ffffff\"".into(),
    }
}

/// A default number as source: an integer for integer kinds, else a float
/// literal (`4` for a frequency, `0.5` for a gain).
pub(crate) fn number(v: f64, k: Kind) -> String {
    let int = matches!(k, Kind::ConstInt | Kind::Freq) && v.fract() == 0.0;
    if int {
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
        Some(Type::Sdf) => "as_sdf(length(uv - 0.5) - 0.25)",
        _ => "0.5",
    }
}

/// The arguments of a call to `fn` `f`: each required parameter
/// positionally with a placeholder of its type, except parameter `wire`,
/// which takes `src` (by name once an optional parameter has been left
/// out before it).
pub fn fn_args(f: &FnDef, wire: Option<(usize, &str)>) -> Vec<String> {
    let mut out = Vec::new();
    let mut named = false;
    for (j, p) in f.params.iter().enumerate() {
        let wired = wire.filter(|&(w, _)| w == j).map(|(_, s)| s.to_string());
        let value = match (wired, &p.default) {
            (Some(w), _) => w,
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

/// The call `b(…)` with every input at its default, except input `wire`,
/// which takes `src`. Required inputs (and leading `uv` inputs) are
/// positional; the rest are named.
pub fn call(b: &Builtin, wire: Option<(usize, &str)>) -> String {
    let args: Vec<String> = args(b, wire).into_iter().map(|(a, _)| a).collect();
    format!("{}({})", b.name, args.join(", "))
}

/// The arguments of [`call`], in order, each with whether it is written by
/// name (`freq=4`) rather than positionally.
pub fn args(b: &Builtin, wire: Option<(usize, &str)>) -> Vec<(String, bool)> {
    let mut args = Vec::new();
    let mut named = false;
    for (j, p) in b.params.iter().enumerate() {
        let wired = wire.filter(|&(w, _)| w == j).map(|(_, s)| s.to_string());
        let value = match p.default {
            Dflt::Required => wired.unwrap_or_else(|| placeholder(p.kind)),
            Dflt::Uv => wired.unwrap_or_else(|| "uv".into()),
            Dflt::Num(v) => wired.unwrap_or_else(|| number(v, p.kind)),
            Dflt::Enum(s) => wired.unwrap_or_else(|| s.into()),
        };
        named |= !matches!(p.default, Dflt::Required | Dflt::Uv);
        args.push(if named {
            (format!("{}={value}", p.name), true)
        } else {
            (value, false)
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
}

/// The statement index defining top-level `name` (a param, `let` or block).
pub(crate) fn defining(file: &File, name: &str) -> Option<usize> {
    file.stmts
        .iter()
        .position(|s| s.name.name == name && !matches!(s.kind, StmtKind::Out | StmtKind::Set))
}

/// `text` with statement `body` (one or more lines, no attribute) inserted
/// with a `#[pos(x, y)]` line above it: after statement `after` or at the
/// end, separated by a blank line.
pub(crate) fn place(
    text: &str,
    file: &File,
    body: &str,
    at: (i64, i64),
    after: Option<usize>,
) -> String {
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
pub(crate) fn errors_of(text: &str, name: &str, kind: StmtKind) -> Vec<String> {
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
            Some(s) => (0..b.params.len())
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
        Entry::Input(_) => Vec::new(),
    };
    let mut first_error = None;
    for body in &bodies {
        let new = place(text, file, body, at, after);
        match errors_of(&new, &name, kind).into_iter().next() {
            None => return Ok(Inserted { text: new, name }),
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

// ---- the popup --------------------------------------------------------------

/// The open palette.
pub struct State {
    pub query: String,
    /// Index into the current matches.
    pub selected: usize,
    /// Where the popup's top-left corner goes (screen).
    pub anchor: Pos2,
    /// Where the node goes (canvas units, not yet snapped).
    pub at: Pos2,
    /// The output port it was opened from: `(node, output)`.
    pub from: Option<(usize, usize)>,
    /// That port's type: only entries with an input taking it are listed
    /// (#86). `None` for an untyped port. Opened on an input, its type.
    pub from_ty: Option<Type>,
    /// The input it was opened on (#97): it lists the implicit values that
    /// input takes, and the one chosen is wired into it.
    pub into: Option<Target>,
    /// Opened this frame.
    pub fresh: bool,
    /// The live check of the query as a quick expression (#87), computed by
    /// the canvas when the query changes ([`crate::quick::preview`]).
    pub quick: Option<crate::quick::Preview>,
    /// The selection moved by key: scroll it into view.
    scroll: bool,
    /// Keyboard input held back from an earlier frame ([`hold_keys`]).
    held: Vec<Event>,
}

impl State {
    pub fn new(anchor: Pos2, at: Pos2, from: Option<(usize, usize)>) -> State {
        State {
            query: String::new(),
            selected: 0,
            anchor,
            at,
            from,
            from_ty: None,
            into: None,
            fresh: true,
            quick: None,
            scroll: false,
            held: Vec::new(),
        }
    }
}

/// The input a palette was opened on (#97).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub node: usize,
    pub input: usize,
    /// The node's top-left corner (canvas units), for the new node's offset.
    pub corner: Pos2,
}

impl State {
    /// The rows listed: [`visible`], or [`visible_into`] on an input.
    pub fn matches(&self, items: &[Item]) -> Vec<usize> {
        match self.into {
            Some(_) => visible_into(items, &self.query, self.from_ty),
            None => visible(items, &self.query, self.from.map(|_| self.from_ty)),
        }
    }

    /// The query as [`pick`] reads it: on an input there is no quick
    /// expression (#97), so none.
    fn pick_query(&self) -> &str {
        if self.into.is_some() { "" } else { &self.query }
    }
}

/// What the popup asks for.
pub enum Action {
    Stay,
    Close,
    /// Insert this item (an index into `items`).
    Choose(usize),
    /// Insert this quick expression (#87, [`crate::quick::insert`]).
    Quick(String),
}

/// Whether row 0 is the quick-expression entry: the query is one (#87).
pub fn quick_row(query: &str) -> bool {
    crate::quick::is_expr(query)
}

/// What Enter (or a click) on row `selected` does. With a quick-expression
/// query row 0 is its entry, inserted only when its live check passed:
/// while the query doesn't compile Enter does nothing (#87). The other rows
/// are `matches`; with no row there, the palette closes.
pub fn pick(
    query: &str,
    quick: Option<&crate::quick::Preview>,
    selected: usize,
    matches: &[usize],
) -> Action {
    let extra = usize::from(quick_row(query));
    if extra == 1 && selected == 0 {
        let ok = quick.is_some_and(|p| p.query == query && p.result.is_ok());
        return if ok {
            Action::Quick(query.to_string())
        } else {
            Action::Stay
        };
    }
    matches
        .get(selected.wrapping_sub(extra))
        .map_or(Action::Close, |&i| Action::Choose(i))
}

const WIDTH: f32 = 360.0;
const LIST_H: f32 = 300.0;

/// Show the popup, keeping it inside `clip` (screen).
/// Whether `e` is keyboard input (text or a key press).
fn is_keyboard(e: &Event) -> bool {
    matches!(e, Event::Text(_) | Event::Key { .. })
}

/// A key the list handles itself: arrows, Enter, Escape.
fn is_list_key(e: &Event) -> bool {
    matches!(
        e,
        Event::Key {
            key: Key::ArrowDown | Key::ArrowUp | Key::Enter | Key::Escape,
            pressed: true,
            ..
        }
    )
}

/// Takes out of `events` the keyboard input that must wait a frame, so keys
/// act in the order they were typed: on the frame the palette opens (its
/// text field is not focused yet) all of it; otherwise, when text comes
/// before a list key in one frame (`fbm` then Enter), that key and the
/// keyboard input after it, so the query is updated before Enter picks.
/// Pointer events stay where they are.
pub fn hold_keys(events: &mut Vec<Event>, fresh: bool) -> Vec<Event> {
    let from = if fresh {
        0
    } else {
        match events.iter().position(is_list_key) {
            Some(n) if events[..n].iter().any(|e| matches!(e, Event::Text(_))) => n,
            _ => return Vec::new(),
        }
    };
    let mut held = Vec::new();
    let mut k = from;
    while k < events.len() {
        if is_keyboard(&events[k]) {
            held.push(events.remove(k));
        } else {
            k += 1;
        }
    }
    held
}

/// The list selection after ↑ / ↓ (#58), kept inside a list of `len` rows.
/// The keys move on from wherever the selection is, a hovered row included.
pub fn step(selected: usize, len: usize, down: bool, up: bool) -> usize {
    let mut s = selected;
    if down {
        s += 1;
    }
    if up {
        s = s.saturating_sub(1);
    }
    s.min(len.saturating_sub(1))
}

/// The list selection after drawing `row` (#58): hovering a row selects it,
/// so the pointer and ↑ / ↓ share one highlight. Only a pointer that moved
/// this frame counts, so a list scrolled under a resting pointer (by the
/// keys or the wheel) keeps the keys' selection.
pub fn hover(selected: usize, row: usize, hovered: bool, moved: bool) -> usize {
    if hovered && moved { row } else { selected }
}

/// The quick-expression entry's note: `→ float`, or the first diagnostic.
fn quick_note(state: &State) -> (String, egui::Color32) {
    match state.quick.as_ref().filter(|p| p.query == state.query) {
        Some(crate::quick::Preview {
            result: Ok((_, ty)),
            ..
        }) => (format!("→ {ty}"), DIM),
        Some(crate::quick::Preview { result: Err(e), .. }) => (e.clone(), ERROR),
        None => ("…".into(), DIM),
    }
}

pub fn show(ui: &Ui, state: &mut State, items: &[Item], clip: Rect) -> Action {
    // Input held back last frame goes first, then this frame's.
    let ctx = ui.ctx();
    let mut held = std::mem::take(&mut state.held);
    let fresh_now = state.fresh;
    state.held = ctx.input_mut(|i| {
        held.append(&mut i.events);
        i.events = held;
        hold_keys(&mut i.events, fresh_now)
    });
    if !state.held.is_empty() {
        ctx.request_repaint();
    }
    let matches = state.matches(items);
    let extra = usize::from(quick_row(state.pick_query()));
    // Keys first, before the text field sees them.
    let (down, up, enter, esc) = ui.ctx().input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    if esc {
        return Action::Close;
    }
    state.selected = step(state.selected, matches.len() + extra, down, up);
    state.scroll |= down || up;
    let moved = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
    if enter {
        match pick(
            state.pick_query(),
            state.quick.as_ref(),
            state.selected,
            &matches,
        ) {
            // A quick expression that doesn't compile: Enter does nothing.
            Action::Stay => {}
            a => return a,
        }
    }
    // The whole popup: text field, list, doc line and key hint, with margins.
    let size = vec2(WIDTH + 18.0, LIST_H + 140.0);
    let max = (clip.max - size).max(clip.min);
    let pos = state.anchor.clamp(clip.min, max);
    let mut action = Action::Stay;
    let area = egui::Area::new(Id::unique("isoline-add-node"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(Stroke::new(1.0, ACCENT))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(WIDTH);
                    ui.horizontal(|ui| {
                        ui.colored_label(ACCENT, "+");
                        let before = state.query.clone();
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut state.query)
                                .frame(egui::Frame::NONE)
                                .hint_text(if state.into.is_some() {
                                    "a node of its own, wired into this input"
                                } else if state.from.is_some() {
                                    "add a node wired from this port, or type _ * 2"
                                } else {
                                    "add a node, or type an expression"
                                })
                                .desired_width(f32::INFINITY),
                        );
                        if state.fresh || !r.has_focus() {
                            r.request_focus();
                        }
                        if state.query != before {
                            state.selected = 0;
                        }
                    });
                    ui.colored_label(BORDER, "─".repeat(46));
                    let matches = state.matches(items);
                    let extra = usize::from(quick_row(state.pick_query()));
                    if matches.is_empty() && extra == 0 {
                        ui.colored_label(DIM, "no match");
                    }
                    let grouped = state.query.trim().is_empty();
                    egui::ScrollArea::vertical()
                        .max_height(LIST_H)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let mut group = "";
                            let mut hovered_row = None;
                            // The quick expression's entry, with its live
                            // check (#87).
                            if extra == 1 {
                                let sel = state.selected == 0;
                                let (note, color) = quick_note(state);
                                let r = ui
                                    .horizontal(|ui| {
                                        let r = ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "{}expression: {}",
                                                    if sel { "▸ " } else { "  " },
                                                    state.query.trim()
                                                ))
                                                .color(if sel { ACCENT } else { TEXT }),
                                            )
                                            .sense(Sense::click()),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(note).color(color),
                                            )
                                            .truncate(),
                                        );
                                        r
                                    })
                                    .inner;
                                if r.clicked()
                                    && let a @ Action::Quick(_) =
                                        pick(&state.query, state.quick.as_ref(), 0, &matches)
                                {
                                    action = a;
                                }
                                if r.hovered() {
                                    hovered_row = Some(0);
                                }
                                if sel && std::mem::take(&mut state.scroll) {
                                    r.scroll_to_me(None);
                                }
                            }
                            for (row, &i) in matches.iter().enumerate() {
                                let row = row + extra;
                                let it = &items[i];
                                if grouped && it.group != group {
                                    group = it.group;
                                    ui.colored_label(DIM, format!("── {group}"));
                                }
                                let sel = row == state.selected;
                                let tag = if grouped { "" } else { it.group };
                                let text = format!(
                                    "{}{:<22}{tag}",
                                    if sel { "▸ " } else { "  " },
                                    it.name
                                );
                                let r = ui.add(
                                    egui::Label::new(egui::RichText::new(text).color(if sel {
                                        ACCENT
                                    } else {
                                        TEXT
                                    }))
                                    .sense(Sense::click()),
                                );
                                if r.clicked() {
                                    action = Action::Choose(i);
                                }
                                if r.hovered() {
                                    hovered_row = Some(row);
                                    // The signature too (#40).
                                    r.clone().on_hover_ui(|ui| {
                                        ui.label(
                                            egui::RichText::new(crate::help::palette(it))
                                                .monospace(),
                                        );
                                    });
                                }
                                if sel && std::mem::take(&mut state.scroll) {
                                    r.scroll_to_me(None);
                                }
                            }
                            if let Some(row) = hovered_row {
                                let to = hover(state.selected, row, true, moved);
                                if to != state.selected {
                                    // Drawn with the new highlight next frame.
                                    state.selected = to;
                                    ui.ctx().request_repaint();
                                }
                            }
                        });
                    ui.colored_label(BORDER, "─".repeat(46));
                    if extra == 1 && state.selected == 0 {
                        // The statement it inserts, or why it can't.
                        let (line, color) = match state.quick.as_ref().map(|p| &p.result) {
                            Some(Ok((stmt, _))) => (stmt.as_str(), DIM),
                            Some(Err(e)) => (e.as_str(), ERROR),
                            None => ("checking…", DIM),
                        };
                        ui.add(
                            egui::Label::new(egui::RichText::new(line).color(color)).truncate(),
                        );
                    } else if let Some(it) = state
                        .selected
                        .checked_sub(extra)
                        .and_then(|s| matches.get(s))
                        .map(|&i| &items[i])
                    {
                        ui.add(
                            egui::Label::new(egui::RichText::new(it.doc.as_str()).color(DIM))
                                .truncate(),
                        );
                    }
                    ui.colored_label(
                        DIM,
                        if state.into.is_some() {
                            "type to filter · ↑↓ · Enter wires it in · Esc closes"
                        } else {
                            "type to filter, or an expression (_ is the source) · ↑↓ · Enter adds · Esc closes"
                        },
                    );
                });
        });
    let fresh = std::mem::take(&mut state.fresh);
    if matches!(action, Action::Stay) && !fresh && area.response.clicked_elsewhere() {
        action = Action::Close;
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_and_keys_share_one_selection() {
        // The pointer moves onto row 3: it is selected.
        let s = hover(0, 3, true, true);
        assert_eq!(s, 3);
        // ↓ goes on from there, while the resting pointer stays on row 3.
        let s = step(s, 10, true, false);
        assert_eq!(s, 4);
        assert_eq!(hover(s, 3, true, false), 4);
        // ↑ at the top and ↓ at the bottom stay inside the list.
        assert_eq!(step(0, 10, false, true), 0);
        assert_eq!(step(9, 10, true, false), 9);
        assert_eq!(step(5, 0, true, false), 0);
        // A shorter list (the query changed) pulls it back in.
        assert_eq!(step(7, 3, false, false), 2);
        // Moving onto another row selects it again.
        assert_eq!(hover(4, 1, true, true), 1);
        assert_eq!(hover(4, 1, false, true), 4);
    }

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
    fn list_keys_wait_for_text_typed_before_them() {
        let text = |t: &str| Event::Text(t.into());
        let key = |k: Key| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let moved = Event::PointerMoved(egui::pos2(1.0, 2.0));
        // `fbm` then Enter in one frame: Enter waits for the query.
        let mut ev = vec![text("fbm"), key(Key::Enter), moved.clone(), text("x")];
        let held = hold_keys(&mut ev, false);
        assert_eq!(ev, vec![text("fbm"), moved.clone()]);
        assert_eq!(held, vec![key(Key::Enter), text("x")]);
        // Next frame the held keys come first; nothing more waits.
        let mut ev = held;
        assert!(hold_keys(&mut ev, false).is_empty());
        // Arrows before any text act at once.
        let mut ev = vec![key(Key::ArrowDown), text("a")];
        assert!(hold_keys(&mut ev, false).is_empty());
        // The frame the palette opens, all keyboard input waits.
        let mut ev = vec![text("f"), moved.clone(), key(Key::Enter)];
        let held = hold_keys(&mut ev, true);
        assert_eq!(ev, vec![moved]);
        assert_eq!(held, vec![text("f"), key(Key::Enter)]);
    }

    /// A quick-expression query (#87) puts its entry on row 0: Enter inserts
    /// it only once its live check passed for that very query; the other
    /// rows shift down by one. A plain name is still a fuzzy search.
    #[test]
    fn enter_on_a_quick_expression_needs_it_to_compile() {
        let items = items();
        let fbm = visible(&items, "fbm", None);
        assert!(!quick_row("fbm") && !quick_row("smooth_union"));
        assert!(matches!(pick("fbm", None, 0, &fbm), Action::Choose(i) if i == fbm[0]));
        let t = "let add = uv.x\n\nout o = add\n";
        let add = From {
            src: Source {
                name: "add".into(),
                output: None,
            },
            ty: Some(Type::Float),
        };
        let q = "(_ + 7) / 4";
        assert!(quick_row(q));
        let ok = crate::quick::preview(t, q, Some(&add));
        assert_eq!(
            ok.result,
            Ok(("let expr = (add + 7) / 4".into(), "float".into()))
        );
        assert!(matches!(pick(q, Some(&ok), 0, &[]), Action::Quick(s) if s == q));
        // Not checked yet, checked for another query, or broken: nothing.
        assert!(matches!(pick(q, None, 0, &[]), Action::Stay));
        assert!(matches!(pick("_ + 1", Some(&ok), 0, &[]), Action::Stay));
        let bad = crate::quick::preview(t, "(_ +", Some(&add));
        assert!(bad.result.is_err());
        assert!(matches!(pick("(_ +", Some(&bad), 0, &[]), Action::Stay));
        // Row 1 is the first match.
        assert!(matches!(pick(q, Some(&ok), 1, &[7]), Action::Choose(7)));
        assert!(matches!(pick(q, Some(&ok), 2, &[7]), Action::Close));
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

    /// #97: `image` has its own category; "input" holds only the implicit
    /// values, `uv` then `texel`, and comes last.
    #[test]
    fn image_and_input_categories() {
        let names: Vec<&str> = Category::ALL.iter().map(|c| c.name()).collect();
        assert!(
            names.contains(&"image") && !names.contains(&"input"),
            "{names:?}"
        );
        assert_eq!(builtins::lookup("image")[0].category, Category::Image);
        let items = items();
        let group = |g: &str| -> Vec<&str> {
            items
                .iter()
                .filter(|it| it.group == g)
                .map(|it| it.name.as_str())
                .collect()
        };
        assert_eq!(group("image"), ["image"]);
        assert_eq!(group(INPUT_GROUP), ["uv", "texel"]);
        assert_eq!(items.last().map(|it| it.group), Some(INPUT_GROUP));
        let uv = items.iter().position(|it| it.name == "uv").unwrap();
        assert!(matches!(items[uv].entry, Entry::Input("uv")));
        assert!(!items[uv].entry.takes_wire());
        // A palette from an output lists no implicit value: they take no
        // wire.
        for ty in [None, Some(Type::Vec2), Some(Type::Float)] {
            let shown = visible(&items, "", Some(ty));
            assert!(
                shown
                    .iter()
                    .all(|&i| !matches!(items[i].entry, Entry::Input(_)))
            );
        }
        // One opened on a vec2 input lists them, `uv` first; on any other
        // input, none.
        let into = visible_into(&items, "", Some(Type::Vec2));
        let into: Vec<&str> = into.iter().map(|&i| items[i].name.as_str()).collect();
        assert_eq!(into, ["uv", "texel"]);
        assert_eq!(visible_into(&items, "tex", Some(Type::Vec2)).len(), 1);
        assert!(visible_into(&items, "", Some(Type::Float)).is_empty());
        // No statement of their own: the canvas places them.
        let f = compiled("out o = 1").file;
        assert!(insert("out o = 1", &f, items[uv].entry, (0, 0), None).is_err());
        // The quick-expression row is off on an input.
        let mut st = State::new(Pos2::ZERO, Pos2::ZERO, None);
        st.query = "_ * 2".into();
        assert!(quick_row(st.pick_query()));
        st.into = Some(Target {
            node: 0,
            input: 0,
            corner: Pos2::ZERO,
        });
        assert!(!quick_row(st.pick_query()));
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
        let t = "let fbm2 = fbm(uv)\nlet node = 1.0\nlet circle3 = 0.0\nout o = fbm2\n";
        let file = compiled(t).file;
        // Builtin names are avoided.
        assert_eq!(unique_name(&file, "fbm"), "fbm3");
        assert_eq!(unique_name(&file, "circle"), "circle2");
        assert_eq!(unique_name(&file, "node"), "node2");
        assert_eq!(unique_name(&file, "grain"), "grain");
        // Swizzles, keywords and implicit values too.
        assert_eq!(unique_name(&file, "xy"), "xy2");
        assert_eq!(unique_name(&file, "rgb"), "rgb2");
        assert_eq!(unique_name(&file, "uv"), "uv2");
        assert_eq!(unique_name(&file, "block"), "block2");
        // `out` names count as taken, too.
        assert_eq!(unique_name(&file, "o"), "o2");
    }

    #[test]
    fn every_builtin_inserts_compiling_fmt_clean_text() {
        let t = example();
        let file = compiled(&t).file;
        // Implicit values have no statement of their own (#97).
        for it in items().into_iter().filter(|it| it.group != INPUT_GROUP) {
            let r = insert(&t, &file, it.entry, (40, 600), None)
                .unwrap_or_else(|e| panic!("{}: {e}", it.name));
            clean(&r.text);
            assert!(r.text.contains("#[pos(40, 600)]\n"), "{}", it.name);
            // Idempotent: formatting again changes nothing.
            let f = isoline_lang::fmt::format(&r.text).unwrap();
            assert_eq!(isoline_lang::fmt::format(&f).unwrap(), f);
        }
        let r = insert(&t, &file, builtin("fbm"), (40, 600), None).unwrap();
        assert_eq!(r.name, "fbm2");
        assert!(
            r.text.contains("\n\n#[pos(40, 600)]\nlet fbm2 = fbm(uv, "),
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
        assert_eq!(r2.name, "node2");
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

    #[test]
    fn wired_from_a_port_takes_the_first_compatible_input() {
        let t = example();
        let file = compiled(&t).file;
        // fbm from uv: `p` (a vec2) takes it.
        let r = insert(&t, &file, builtin("fbm"), (600, 400), Some(&uv())).unwrap();
        clean(&r.text);
        assert!(r.text.contains("let fbm2 = fbm(uv, freq="), "{}", r.text);
        // The graph has the edge uv → fbm2.
        let c = compiled(&r.text);
        let g = crate::graph::build(&r.text, &c);
        let f = g.nodes.iter().position(|n| n.name == "fbm2").unwrap();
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
        assert_eq!(r2.name, "count2");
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
        assert_eq!(r2.name, "output2");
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
        // An untyped port only hides the params and the implicit values.
        assert_eq!(
            visible(&items, "", Some(None)).len(),
            visible(&items, "", None).len() - IO_ENTRIES.len() + 1 - crate::graph::IMPLICIT.len()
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
                "out"
            ]
        );
        assert_eq!(items[search(&items, "param fl")[0]].name, "param float");
    }

    // ---- functions (#68) ----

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
        assert_eq!(r.name, "ring2");
        assert!(
            r.text
                .contains("#[pos(40, 600)]\nlet ring2 = ring(uv, 0.5)\n"),
            "{}",
            r.text
        );
        clean(&r.text);
        // Required arguments by type; optional ones are left out.
        let src = "fn f(a: float = 1, n: int, c: color) -> float = a + n + c.r\nout o = 1\n";
        let c = compiled(src);
        let r = insert(src, &c.file, Entry::Fn(0), (0, 0), None).unwrap();
        assert!(r.text.contains("let f2 = f(n=1, c=#808080)"), "{}", r.text);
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
        assert!(r.text.contains("let g2 = g(0.5, a)"), "{}", r.text);
        let c2 = compiled(&r.text);
        assert!(!c2.has_errors(), "{}", r.text);
        assert!(stmt(&r.text, "g2") > stmt(&r.text, "g"));
        // A stale index is refused.
        assert!(insert(src, &c.file, Entry::Fn(0), (0, 0), None).is_err());
    }
}
