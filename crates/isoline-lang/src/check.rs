//! Name resolution and type checking: AST → typed tree.
//!
//! Params and settings are compile-time constants and are folded here; every
//! `int` expression must constant-fold. Builtin calls are bound against their
//! signatures (positional + named arguments, defaults filled in).

use std::collections::HashMap;

use isoline_core::Type;

use crate::ast::*;
use crate::builtins::{self, Builtin, Dflt, Kind, Ret};
use crate::diag::{Diagnostic, Span, suggest};

#[derive(Clone, Debug)]
pub struct TExpr {
    pub ty: Type,
    pub kind: TKind,
    pub span: Span,
    /// Compile-time value of a scalar expression, if it folds.
    pub konst: Option<f64>,
}

#[derive(Clone, Debug)]
pub enum TKind {
    Number(f64),
    Color([f32; 4]),
    /// A constant vector or colour (a `vec2`/`vec3`/`vec4`/`color` param).
    Vector(Vec<f64>),
    Uv,
    Texel,
    Let(usize),
    /// Re-typed (splat / vec4↔color / sdf→float) inner expression.
    Cast(Box<TExpr>),
    Neg(Box<TExpr>),
    Arith(BinaryOp, Box<TExpr>, Box<TExpr>),
    Swizzle(Box<TExpr>, Vec<u8>),
    Call(Box<TCall>),
    Error,
}

#[derive(Clone, Debug)]
pub struct TCall {
    pub builtin: &'static Builtin,
    /// One entry per builtin parameter, defaults filled in.
    pub args: Vec<TArg>,
    /// The unified generic type `T` (Float when the builtin has no generic params).
    pub t: Type,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TArg {
    Expr(TExpr),
    Enum(&'static str, Span),
    Stops(Vec<(TExpr, TExpr)>),
}

impl TExpr {
    fn error(span: Span) -> TExpr {
        TExpr {
            ty: Type::Float,
            kind: TKind::Error,
            span,
            konst: None,
        }
    }

    fn number(v: f64, ty: Type, span: Span) -> TExpr {
        TExpr {
            ty,
            kind: TKind::Number(v),
            span,
            konst: Some(v),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self.kind, TKind::Error)
    }
}

/// Information about a `param`, for the CLI and the editor.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamInfo {
    pub name: String,
    /// `int`, `float`, `vec2`, `vec3`, `vec4` or `color`.
    pub ty: Type,
    /// Effective value (default or override): one number per component of
    /// `ty`. A `color` is linear RGBA, as `rgba(…)` takes it.
    pub value: Vec<f64>,
    /// Value written in the source, like `value`.
    pub default: Vec<f64>,
    /// The declared range; on a vector param it applies to every component.
    pub range: Option<(f64, f64)>,
    /// Span of the value expression in the source (rewritten by the editor).
    pub value_span: Span,
    pub stmt_span: Span,
}

impl ParamInfo {
    /// The value of a scalar (`int` or `float`) param; the first component of
    /// a vector one.
    pub fn scalar(&self) -> f64 {
        self.value.first().copied().unwrap_or(0.0)
    }
}

/// The types a `param` may have.
pub const PARAM_TYPES: [Type; 6] = [
    Type::Int,
    Type::Float,
    Type::Vec2,
    Type::Vec3,
    Type::Vec4,
    Type::Color,
];

#[derive(Clone, Debug)]
pub struct CheckedOutput {
    pub name: String,
    pub ty: Type,
    pub value: TExpr,
    pub span: Span,
}

/// A `block` item, for the editor (docs/DESIGN.md §5.7). Spans index the
/// source, so the editor can rewrite a header, a binding or the body by span.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockInfo {
    pub name: String,
    pub name_span: Span,
    /// Index of the block's statement in [`File::stmts`].
    pub stmt: usize,
    /// The item from `block` to `}` (attributes not included).
    pub span: Span,
    /// From `block` to the end of the output list.
    pub header_span: Span,
    /// From `{` to `}`.
    pub body_span: Span,
    /// Each `#[...]` group above the block, `#[` to `]`.
    pub attr_groups: Vec<Span>,
    /// Each attribute: its name and its span (name to `)`).
    pub attrs: Vec<(String, Span)>,
    /// The output chosen by the last `#[preview(name)]`, when `name` is one of
    /// the block's outputs (otherwise the editor shows the first output).
    pub preview_output: Option<String>,
    pub inputs: Vec<BlockInputInfo>,
    pub outputs: Vec<BlockOutputInfo>,
}

/// One input (port) of a block.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockInputInfo {
    pub name: String,
    pub name_span: Span,
    /// `name: type = binding`, the whole input.
    pub span: Span,
    /// The annotated type, else the binding's type; `None` if neither is known.
    pub ty: Option<Type>,
    /// The binding expression (`None` for an unconnected input).
    pub binding_span: Option<Span>,
    /// Set when the binding is a wire: a bare name (`= shape`) or a block output
    /// (`= terrain.height`).
    pub wire: Option<Wire>,
}

/// The source of a wired input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wire {
    /// The referenced top-level name (a param, a let or a block).
    pub node: String,
    /// The output, for `block.output`.
    pub output: Option<String>,
}

/// One output of a block.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockOutputInfo {
    pub name: String,
    pub name_span: Span,
    pub span: Span,
    /// The annotated type, else the tail's type; `None` if neither is known.
    pub ty: Option<Type>,
}

#[derive(Clone, Debug, Default)]
pub struct Checked {
    pub lets: Vec<TExpr>,
    pub let_names: Vec<String>,
    pub outputs: Vec<CheckedOutput>,
    pub params: Vec<ParamInfo>,
    pub blocks: Vec<BlockInfo>,
    /// The type of each top-level `let`, as `(statement index, type)` in
    /// source order. A `let` whose value has an error is left out.
    pub let_types: Vec<(usize, Type)>,
    pub tile: bool,
    pub seed: i64,
}

/// A block as seen by later statements: its outputs by name.
#[derive(Clone, Debug)]
struct BlockScope {
    name: String,
    outputs: Vec<(String, Binding)>,
}

/// Set while checking a block body (the closed scope, §5.7.3).
struct BodyCtx {
    block: String,
    /// The top-level scope, restored after the body.
    outer: HashMap<String, Def>,
    /// Every body `let`, for "used before it is defined".
    lets: HashMap<String, Span>,
}

#[derive(Clone, Debug)]
enum Binding {
    Param {
        value: Vec<f64>,
        ty: Type,
    },
    /// A definition that failed to check; uses are silently errors (no cascade).
    Poisoned,
    Let {
        idx: usize,
        ty: Type,
        konst: Option<f64>,
    },
    /// A `block`: index into `Checker::blocks`.
    Block(usize),
}

#[derive(Clone, Debug)]
struct Def {
    binding: Binding,
    stmt: usize,
    span: Span,
}

const IMPLICIT: &[&str] = &["uv", "texel", "pi", "tau", "true", "false"];

struct Checker<'a> {
    diags: Vec<Diagnostic>,
    scope: HashMap<String, Def>,
    /// Index of the statement being checked (for define-before-use).
    current: usize,
    tile: bool,
    out: Checked,
    overrides: &'a [(String, Vec<f64>)],
    /// Every param/let/block definition in the file: name → (statement index, span).
    all_defs: HashMap<String, (usize, Span)>,
    blocks: Vec<BlockScope>,
    body: Option<BodyCtx>,
}

/// Check a parsed file. `overrides` replace param values (e.g. from
/// `--param`): one number per component, see [`ParamInfo::value`].
pub fn check(file: &File, overrides: &[(String, Vec<f64>)]) -> (Checked, Vec<Diagnostic>) {
    let mut c = Checker {
        diags: Vec::new(),
        scope: HashMap::new(),
        current: 0,
        tile: true,
        out: Checked {
            tile: true,
            ..Checked::default()
        },
        overrides,
        all_defs: HashMap::new(),
        blocks: Vec::new(),
        body: None,
    };
    for s in &file.stmts {
        c.attributes(s);
    }
    for (i, s) in file.stmts.iter().enumerate() {
        if matches!(s.kind, StmtKind::Param | StmtKind::Let | StmtKind::Block) {
            c.all_defs
                .entry(s.name.name.clone())
                .or_insert((i, s.name.span));
        }
    }
    // Phase 1: params and settings (constants; may only reference earlier params).
    for (i, s) in file.stmts.iter().enumerate() {
        c.current = i;
        match s.kind {
            StmtKind::Param => c.param(s),
            StmtKind::Set => c.setting(s),
            _ => {}
        }
    }
    c.out.tile = c.tile;
    for (name, _) in overrides {
        if !c.out.params.iter().any(|p| &p.name == name) {
            let mut d =
                Diagnostic::error("E0209", format!("no param named `{name}` in this graph"));
            let names: Vec<&str> = c.out.params.iter().map(|p| p.name.as_str()).collect();
            if let Some(s) = suggest(name, names.iter().copied()) {
                d = d.note(format!("did you mean `{s}`?"));
            } else if !names.is_empty() {
                d = d.note(format!("params: {}", names.join(", ")));
            }
            c.diags.push(d);
        }
    }
    // Phase 2: lets and outputs, in order.
    let mut out_names: HashMap<String, Span> = HashMap::new();
    for (i, s) in file.stmts.iter().enumerate() {
        c.current = i;
        match s.kind {
            StmtKind::Let => c.let_stmt(s, i),
            StmtKind::Block => c.block_stmt(s, i),
            StmtKind::Out => {
                if let Some(prev) = out_names.get(&s.name.name) {
                    c.diags.push(
                        Diagnostic::error(
                            "E0207",
                            format!("output `{}` is defined twice", s.name.name),
                        )
                        .at(s.name.span, "redefined here")
                        .with(*prev, "first defined here"),
                    );
                    continue;
                }
                out_names.insert(s.name.name.clone(), s.name.span);
                let mut e = c.expr(&s.value);
                if let Some(t) = &s.ty {
                    e = c.annotate(e, t);
                }
                if e.ty == Type::Int {
                    e = cast(e, Type::Float);
                }
                c.out.outputs.push(CheckedOutput {
                    name: s.name.name.clone(),
                    ty: e.ty,
                    value: e,
                    span: s.span,
                });
            }
            _ => {}
        }
    }
    if c.out.outputs.is_empty() && !file.stmts.is_empty() && c.diags.iter().all(|d| !d.is_error()) {
        c.diags.push(
            Diagnostic::warning("W0003", "graph has no outputs")
                .note("add an output with `out NAME = EXPR`"),
        );
    }
    (c.out, c.diags)
}

fn cast(e: TExpr, ty: Type) -> TExpr {
    if e.ty == ty {
        return e;
    }
    let span = e.span;
    let konst = if ty.is_scalar() { e.konst } else { None };
    TExpr {
        ty,
        kind: TKind::Cast(Box::new(e)),
        span,
        konst,
    }
}

/// Can a value of type `from` be used where `to` is expected (implicitly)?
fn assignable(from: Type, to: Type) -> bool {
    use Type::*;
    from == to
        || matches!(
            (from, to),
            (Int, Float)
                | (Int | Float, Vec2 | Vec3 | Vec4 | Color)
                | (Vec4, Color)
                | (Color, Vec4)
                | (Sdf, Float)
        )
}

/// Unify two types for generic parameters and arithmetic.
pub fn unify(a: Type, b: Type) -> Option<Type> {
    use Type::*;
    Some(match (a, b) {
        _ if a == b => a,
        (Int, Float) | (Float, Int) => Float,
        (Int | Float, x) | (x, Int | Float) => x,
        (Vec4, Color) | (Color, Vec4) => Color,
        (Sdf, x) | (x, Sdf) if !x.is_scalar() => x,
        _ => return None,
    })
}

fn fold(op: BinaryOp, a: f64, b: f64) -> f64 {
    match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div => a / b,
        BinaryOp::Rem => a - b * (a / b).floor(),
    }
}

fn is_integral(v: f64) -> bool {
    v.is_finite() && v == v.round()
}

/// The constant components of a param value: scalars that fold, colour
/// literals, other params, `vec2`/`vec3`/`vec4`/`rgb`/`rgba` of constants,
/// and arithmetic, negation, casts and swizzles of those. `None` if it does
/// not fold.
pub fn fold_const(e: &TExpr) -> Option<Vec<f64>> {
    if let Some(k) = e.konst
        && e.ty.is_scalar()
    {
        return Some(vec![k]);
    }
    let n = e.ty.components();
    Some(match &e.kind {
        TKind::Number(x) => vec![*x],
        TKind::Color(c) => c.iter().map(|&x| f64::from(x)).collect(),
        TKind::Vector(v) => v.clone(),
        TKind::Cast(inner) => {
            let v = fold_const(inner)?;
            match v.len() {
                1 => vec![v[0]; n],
                len if len == n => v,
                _ => return None,
            }
        }
        TKind::Neg(a) => fold_const(a)?.iter().map(|x| -x).collect(),
        TKind::Arith(op, a, b) => {
            let (a, b) = (fold_const(a)?, fold_const(b)?);
            let at = |v: &[f64], i: usize| if v.len() == 1 { v[0] } else { v[i] };
            (0..a.len().max(b.len()))
                .map(|i| fold(*op, at(&a, i), at(&b, i)))
                .collect()
        }
        TKind::Swizzle(base, idx) => {
            let v = fold_const(base)?;
            idx.iter()
                .map(|&i| v.get(i as usize).copied())
                .collect::<Option<_>>()?
        }
        TKind::Call(c) if matches!(c.builtin.name, "vec2" | "vec3" | "vec4" | "rgb" | "rgba") => {
            let mut v = c
                .args
                .iter()
                .map(|a| match a {
                    TArg::Expr(x) => match fold_const(x)?.as_slice() {
                        [x] => Some(*x),
                        _ => None,
                    },
                    _ => None,
                })
                .collect::<Option<Vec<f64>>>()?;
            if c.builtin.name == "rgb" {
                v.push(1.0);
            }
            v
        }
        _ => return None,
    })
}

/// An override (`--param`, the manifest) for a param of type `ty`, as `ty`'s
/// components: one number splats to every component, and a `color` also takes
/// three (alpha 1). `Err` holds a note on what was expected.
pub fn override_components(v: &[f64], ty: Type) -> Result<Vec<f64>, String> {
    let n = ty.components();
    match v.len() {
        k if k == n => Ok(v.to_vec()),
        1 => Ok(vec![v[0]; n]),
        3 if ty == Type::Color => Ok(vec![v[0], v[1], v[2], 1.0]),
        _ if ty.is_scalar() => Err("give one number, e.g. `--param NAME=0.5`".into()),
        _ if ty == Type::Color => {
            Err("give a colour literal (`--param NAME=#ffcd75`) or 3 or 4 linear components".into())
        }
        _ => Err(format!(
            "give {n} comma-separated numbers (`--param NAME={}`), or one for every component",
            vec!["0.5"; n].join(",")
        )),
    }
}

/// `0.5`, or `(0.1, 0)` for a vector.
fn show_components(v: &[f64]) -> String {
    match v {
        [x] => format!("{x}"),
        _ => format!(
            "({})",
            v.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

impl<'a> Checker<'a> {
    fn err(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }

    fn define(&mut self, name: &Ident, binding: Binding) -> bool {
        if IMPLICIT.contains(&name.name.as_str()) {
            self.err(
                Diagnostic::error(
                    "E0207",
                    format!("`{}` is a builtin name and cannot be redefined", name.name),
                )
                .at(name.span, "choose another name"),
            );
            return false;
        }
        if let Some(prev) = self.scope.get(&name.name) {
            let prev = prev.span;
            self.err(
                Diagnostic::error("E0207", format!("`{}` is defined twice", name.name))
                    .at(name.span, "redefined here")
                    .with(prev, "first defined here")
                    .note("names cannot be reassigned; pick a new name"),
            );
            return false;
        }
        self.scope.insert(
            name.name.clone(),
            Def {
                binding,
                stmt: self.current,
                span: name.span,
            },
        );
        true
    }

    fn resolve_type(&mut self, t: &Ident) -> Option<Type> {
        let ty = Type::from_name(&t.name);
        if ty.is_none() {
            let names = ["float", "int", "vec2", "vec3", "vec4", "color", "sdf"];
            let mut d = Diagnostic::error("E0213", format!("unknown type `{}`", t.name))
                .at(t.span, "not a type");
            if let Some(s) = suggest(&t.name, names) {
                d = d.note(format!("did you mean `{s}`?"));
            } else {
                d = d.note(format!("types are: {}", names.join(", ")));
            }
            self.err(d);
        }
        ty
    }

    fn annotate(&mut self, e: TExpr, t: &Ident) -> TExpr {
        let Some(ty) = self.resolve_type(t) else {
            return e;
        };
        self.coerce(e, ty, t)
    }

    /// Check `e` against the annotation `t`, already resolved to `ty`.
    fn coerce(&mut self, e: TExpr, ty: Type, t: &Ident) -> TExpr {
        if e.is_error() {
            return TExpr { ty, ..e };
        }
        if !assignable(e.ty, ty) {
            let mut d = Diagnostic::error("E0301", format!("expected `{ty}`, found `{}`", e.ty))
                .at(e.span, format!("this is `{}`", e.ty))
                .with(t.span, "expected because of this annotation");
            if ty == Type::Sdf && e.ty.is_scalar() {
                d = d.note("use `as_sdf(x)` to treat a number as a distance");
            }
            self.err(d);
            return TExpr::error(e.span);
        }
        cast(e, ty)
    }

    fn const_value(&mut self, e: &Expr, what: &str) -> Option<(f64, Type)> {
        let t = self.expr(e);
        if t.is_error() {
            return None;
        }
        match t.konst {
            Some(v) if t.ty.is_scalar() => Some((
                v,
                if t.ty == Type::Int {
                    Type::Int
                } else {
                    Type::Float
                },
            )),
            _ => {
                self.err(
                    Diagnostic::error("E0303", format!("{what} must be a compile-time constant"))
                        .at(e.span, "this depends on `uv`")
                        .note("only numbers, other params and arithmetic on them are allowed here"),
                );
                None
            }
        }
    }

    fn param(&mut self, s: &Stmt) {
        let n = self.diags.iter().filter(|d| d.is_error()).count();
        self.param_inner(s);
        if self.diags.iter().filter(|d| d.is_error()).count() > n
            && !self.scope.contains_key(&s.name.name)
        {
            self.scope.insert(
                s.name.name.clone(),
                Def {
                    binding: Binding::Poisoned,
                    stmt: self.current,
                    span: s.name.span,
                },
            );
        }
    }

    fn param_inner(&mut self, s: &Stmt) {
        let unsupported = |other: Type| {
            Diagnostic::error(
                "E0301",
                format!(
                    "params must be `int`, `float`, `vec2`, `vec3`, `vec4` or `color`, not `{other}`"
                ),
            )
        };
        let ann = match &s.ty {
            Some(t) => match self.resolve_type(t) {
                Some(ty) if PARAM_TYPES.contains(&ty) => Some((ty, t)),
                Some(other) => {
                    self.err(unsupported(other).at(t.span, "unsupported param type"));
                    return;
                }
                None => return,
            },
            None => None,
        };
        let mut e = self.expr(&s.value);
        if e.is_error() {
            return;
        }
        let ty = match ann {
            Some((ty, t)) if !ty.is_scalar() || !e.ty.is_scalar() => {
                // A vector param, or a vector value for a scalar param (E0301).
                e = self.coerce(e, ty, t);
                if e.is_error() {
                    return;
                }
                ty
            }
            Some((ty, _)) => ty,
            None => match e.ty {
                Type::Int => Type::Int,
                t if t.is_scalar() => Type::Float,
                t if PARAM_TYPES.contains(&t) => t,
                other => {
                    self.err(unsupported(other).at(s.value.span, format!("this is `{other}`")));
                    return;
                }
            },
        };
        let Some(default) = fold_const(&e) else {
            let note = if ty.is_scalar() {
                "only numbers, other params and arithmetic on them are allowed here"
            } else {
                "use a constructor of constants like `vec2(0.1, 0.0)`, or a colour literal like `#ffcd75`"
            };
            self.err(
                Diagnostic::error("E0303", "a param value must be a compile-time constant")
                    .at(s.value.span, "this depends on `uv`")
                    .note(note),
            );
            return;
        };
        let n = ty.components();
        let default = match default.len() {
            1 if n > 1 => vec![default[0]; n],
            _ => default,
        };
        if ty == Type::Int && !is_integral(default[0]) {
            self.err(
                Diagnostic::error(
                    "E0304",
                    format!(
                        "param `{}` is `int` but its value is not an integer",
                        s.name.name
                    ),
                )
                .at(s.value.span, format!("this is {}", default[0])),
            );
            return;
        }
        let range = match &s.range {
            Some((lo, hi)) if ty == Type::Color => {
                self.err(
                    Diagnostic::error(
                        "E0307",
                        format!("`color` param `{}` cannot have a range", s.name.name),
                    )
                    .at(lo.span.to(hi.span), "remove this range")
                    .note("a colour is picked, not slid; ranges apply to `int`, `float` and vector params"),
                );
                return;
            }
            Some((lo, hi)) => {
                let lo = self.const_value(lo, "a range bound").map(|v| v.0);
                let hi = self.const_value(hi, "a range bound").map(|v| v.0);
                match (lo, hi) {
                    (Some(l), Some(h)) => Some((l, h)),
                    _ => None,
                }
            }
            None => None,
        };
        let mut value = default.clone();
        if let Some((_, v)) = self.overrides.iter().rev().find(|(o, _)| *o == s.name.name) {
            match override_components(v, ty) {
                Err(expected) => self.err(
                    Diagnostic::error(
                        "E0308",
                        format!(
                            "param `{}` is `{ty}` but the override has {} value{}",
                            s.name.name,
                            v.len(),
                            if v.len() == 1 { "" } else { "s" }
                        ),
                    )
                    .at(s.name.span, format!("declared as `{ty}` here"))
                    .note(expected),
                ),
                Ok(v) if ty == Type::Int && !is_integral(v[0]) => self.err(
                    Diagnostic::error(
                        "E0304",
                        format!(
                            "param `{}` is `int` but the override `{}` is not an integer",
                            s.name.name, v[0]
                        ),
                    )
                    .at(s.name.span, "declared as int here"),
                ),
                Ok(v) => value = v,
            }
        }
        if let Some((lo, hi)) = range
            && value.iter().any(|&v| v < lo || v > hi)
        {
            self.diags.push(
                Diagnostic::warning(
                    "W0002",
                    format!(
                        "param `{}` = {} is outside its range {lo}..{hi}",
                        s.name.name,
                        show_components(&value)
                    ),
                )
                .at(s.name.span, "range declared here"),
            );
        }
        let binding = Binding::Param {
            value: value.clone(),
            ty,
        };
        if self.define(&s.name, binding) {
            self.out.params.push(ParamInfo {
                name: s.name.name.clone(),
                ty,
                value,
                default,
                range,
                value_span: s.value.span,
                stmt_span: s.span,
            });
        }
    }

    fn setting(&mut self, s: &Stmt) {
        let Some((v, _)) = self.const_value(&s.value, "a setting") else {
            return;
        };
        match s.name.name.as_str() {
            "tile" => self.tile = v != 0.0,
            "seed" => {
                if !is_integral(v) {
                    self.err(
                        Diagnostic::error("E0304", "`seed` must be an integer")
                            .at(s.value.span, ""),
                    );
                } else {
                    self.out.seed = v as i64;
                }
            }
            other => {
                let mut d = Diagnostic::error("E0208", format!("unknown setting `{other}`"))
                    .at(s.name.span, "not a setting");
                d = match suggest(other, ["tile", "seed"]) {
                    Some(sug) => d.note(format!("did you mean `{sug}`?")),
                    None => d.note("settings are `tile` and `seed`"),
                };
                self.err(d);
            }
        }
    }

    fn let_stmt(&mut self, s: &Stmt, i: usize) {
        let errors = self.diags.iter().filter(|d| d.is_error()).count();
        let mut e = self.expr(&s.value);
        if let Some(t) = &s.ty {
            e = self.annotate(e, t);
        }
        if self.diags.iter().filter(|d| d.is_error()).count() == errors {
            self.out.let_types.push((i, e.ty));
        }
        let idx = self.out.lets.len();
        let binding = Binding::Let {
            idx,
            ty: e.ty,
            konst: e.konst,
        };
        if self.define(&s.name, binding) {
            self.out.lets.push(e);
            self.out.let_names.push(s.name.name.clone());
        }
    }

    /// Add a checked value to the let table.
    fn push_let(&mut self, e: TExpr, name: String) -> Binding {
        let idx = self.out.lets.len();
        let binding = Binding::Let {
            idx,
            ty: e.ty,
            konst: e.konst,
        };
        self.out.lets.push(e);
        self.out.let_names.push(name);
        binding
    }

    /// A `block` item (docs/DESIGN.md §5.7). Every input, body `let` and output
    /// becomes an ordinary let, so lowering inlines the block.
    fn block_stmt(&mut self, s: &Stmt, i: usize) {
        let b = s
            .block
            .as_deref()
            .expect("a block statement carries its block");
        let bname = s.name.name.clone();

        // Inputs: bindings are checked in the enclosing scope.
        let mut inputs: Vec<(Ident, Binding)> = Vec::new();
        let mut input_info = Vec::new();
        let mut seen: HashMap<&str, Span> = HashMap::new();
        for inp in &b.inputs {
            let wire = self.wire(inp.binding.as_ref());
            let ann = inp.ty.as_ref().and_then(|t| self.resolve_type(t));
            let value = match &inp.binding {
                Some(x) => {
                    let e = self.expr(x);
                    Some(match (&inp.ty, ann) {
                        (Some(t), Some(ty)) => self.coerce(e, ty, t),
                        _ => e,
                    })
                }
                None => {
                    let n = &inp.name.name;
                    let mut d = Diagnostic::error(
                        "E0220",
                        format!("input `{n}` of block `{bname}` is not connected"),
                    )
                    .at(inp.name.span, "no value")
                    .note(format!("wire it with `{n} = NAME` or give it a value"));
                    if inp.ty.is_none() {
                        d = d.note(format!("an unconnected input needs a type: `{n}: float`"));
                    }
                    self.err(d);
                    None
                }
            };
            let ty = match &value {
                Some(e) if !e.is_error() => Some(e.ty),
                _ => ann,
            };
            input_info.push(BlockInputInfo {
                name: inp.name.name.clone(),
                name_span: inp.name.span,
                span: inp.span,
                ty,
                binding_span: inp.binding.as_ref().map(|e| e.span),
                wire,
            });
            if let Some(&first) = seen.get(inp.name.name.as_str()) {
                self.declared_twice(&inp.name, first, &bname);
                continue;
            }
            seen.insert(&inp.name.name, inp.name.span);
            let lname = format!("{bname}({})", inp.name.name);
            let binding = match (value, ty) {
                (Some(e), _) if !e.is_error() => self.push_let(e, lname),
                // Unconnected or broken: the body is still checked with the
                // annotated type (or the error type), without cascading.
                (_, Some(ty)) => self.push_let(
                    TExpr {
                        ty,
                        kind: TKind::Error,
                        span: inp.span,
                        konst: None,
                    },
                    lname,
                ),
                _ => Binding::Poisoned,
            };
            inputs.push((inp.name.clone(), binding));
        }

        // Output names and types.
        let mut out_types = Vec::new();
        seen.clear();
        for o in &b.outputs {
            let n = o.name.name.as_str();
            let why = if is_swizzle(n) {
                Some(format!("`{bname}.{n}` would read as a swizzle"))
            } else if IMPLICIT.contains(&n) {
                Some(format!("`{n}` is a builtin value"))
            } else if !builtins::lookup(n).is_empty() {
                Some(format!(
                    "`{bname}.{n}` would read as a call to the builtin `{n}`"
                ))
            } else {
                None
            };
            if let Some(why) = why {
                self.err(
                    Diagnostic::error("E0218", format!("`{n}` cannot be an output name"))
                        .at(o.name.span, "choose another name")
                        .note(why),
                );
            }
            if let Some(&first) = seen.get(n) {
                self.declared_twice(&o.name, first, &bname);
            } else {
                seen.insert(n, o.name.span);
            }
            out_types.push(o.ty.as_ref().and_then(|t| self.resolve_type(t)));
        }

        // The body, in a closed scope.
        let outer = std::mem::take(&mut self.scope);
        let mut lets = HashMap::new();
        for l in &b.lets {
            lets.entry(l.name.name.clone()).or_insert(l.name.span);
        }
        self.body = Some(BodyCtx {
            block: bname.clone(),
            outer,
            lets,
        });
        for (name, binding) in inputs {
            self.define(&name, binding);
        }
        for l in &b.lets {
            self.let_stmt(l, i);
            if let Some(body) = &mut self.body {
                body.lets.remove(&l.name.name);
            }
        }

        // The tail gives each output its value.
        let n_out = b.outputs.len();
        let mut values: Vec<Option<TExpr>> = vec![None; n_out];
        let declared = "outputs declared here";
        match &b.tail.kind {
            TailKind::Expr(e) => {
                let t = self.expr(e);
                if n_out == 1 {
                    values[0] = Some(t);
                } else {
                    let shape: Vec<String> = b
                        .outputs
                        .iter()
                        .map(|o| format!("{}: …", o.name.name))
                        .collect();
                    self.err(
                        Diagnostic::error(
                            "E0217",
                            format!(
                                "block `{bname}` declares {n_out} outputs; end the body with `({})`",
                                shape.join(", ")
                            ),
                        )
                        .at(b.tail.span, "this gives one value")
                        .with(b.outputs_span, declared),
                    );
                }
            }
            TailKind::Named(entries) => {
                let mut given: Vec<Option<Span>> = vec![None; n_out];
                for en in entries {
                    let t = self.expr(&en.value);
                    let n = &en.name.name;
                    match b.outputs.iter().position(|o| o.name.name == *n) {
                        None => self.err(
                            Diagnostic::error(
                                "E0217",
                                format!("block `{bname}` has no output `{n}`"),
                            )
                            .at(en.name.span, "not an output")
                            .with(b.outputs_span, declared),
                        ),
                        Some(k) if given[k].is_some() => self.err(
                            Diagnostic::error("E0217", format!("output `{n}` is given twice"))
                                .at(en.name.span, "given again here")
                                .with(given[k].unwrap(), "first given here")
                                .with(b.outputs_span, declared),
                        ),
                        Some(k) => {
                            given[k] = Some(en.name.span);
                            values[k] = Some(t);
                        }
                    }
                }
                for (k, o) in b.outputs.iter().enumerate() {
                    // A repeated output (E0219) is given through its first entry.
                    let first = b.outputs.iter().position(|x| x.name.name == o.name.name);
                    if given[k].is_none() && first == Some(k) {
                        self.err(
                            Diagnostic::error(
                                "E0217",
                                format!("output `{}` of block `{bname}` is not given", o.name.name),
                            )
                            .at(b.tail.span, format!("`{}: …` is missing", o.name.name))
                            .with(b.outputs_span, declared),
                        );
                    }
                }
            }
            // A parse error; checking never runs then.
            TailKind::Error => {}
        }

        let mut outputs = Vec::new();
        let mut output_info = Vec::new();
        for ((o, value), ann) in b.outputs.iter().zip(values).zip(out_types) {
            let value = match (value, &o.ty, ann) {
                (Some(e), Some(t), Some(ty)) => Some(self.coerce(e, ty, t)),
                (v, ..) => v,
            };
            let (binding, ty) = match value {
                Some(e) if !e.is_error() => {
                    let ty = e.ty;
                    (
                        self.push_let(e, format!("{bname}.{}", o.name.name)),
                        Some(ty),
                    )
                }
                _ => (Binding::Poisoned, ann),
            };
            outputs.push((o.name.name.clone(), binding));
            output_info.push(BlockOutputInfo {
                name: o.name.name.clone(),
                name_span: o.name.span,
                span: o.span,
                ty,
            });
        }

        let ctx = self.body.take().expect("inside a body");
        self.scope = ctx.outer;
        let bi = self.blocks.len();
        self.blocks.push(BlockScope {
            name: bname.clone(),
            outputs,
        });
        self.define(&s.name, Binding::Block(bi));
        self.out.blocks.push(BlockInfo {
            name: bname,
            name_span: s.name.span,
            stmt: i,
            span: s.span,
            header_span: b.header,
            body_span: b.body,
            attr_groups: s.attr_groups.clone(),
            attrs: s
                .attrs
                .iter()
                .map(|a| (a.name.name.clone(), a.span))
                .collect(),
            preview_output: s
                .attrs
                .iter()
                .rfind(|a| a.name.name == "preview")
                .and_then(preview_arg)
                .filter(|o| b.output(&o.name).is_some())
                .map(|o| o.name.clone()),
            inputs: input_info,
            outputs: output_info,
        });
    }

    /// E0219: two inputs or two outputs of one block share a name.
    fn declared_twice(&mut self, name: &Ident, first: Span, block: &str) {
        self.err(
            Diagnostic::error(
                "E0219",
                format!("`{}` is declared twice in block `{block}`", name.name),
            )
            .at(name.span, "declared again here")
            .with(first, "first declared here"),
        );
    }

    /// Is an input's binding a wire (§5.7.2): a top-level name or `block.output`?
    fn wire(&self, binding: Option<&Expr>) -> Option<Wire> {
        match &binding?.kind {
            ExprKind::Name(id) if !IMPLICIT.contains(&id.name.as_str()) => Some(Wire {
                node: id.name.clone(),
                output: None,
            }),
            ExprKind::Call {
                func,
                args,
                style: CallStyle::Method { parens: false },
            } if args.len() == 1 => {
                let ExprKind::Name(recv) = &args[0].value.kind else {
                    return None;
                };
                let bi = self.block_named(&recv.name)?;
                self.blocks[bi]
                    .outputs
                    .iter()
                    .any(|(o, _)| *o == func.name)
                    .then(|| Wire {
                        node: recv.name.clone(),
                        output: Some(func.name.clone()),
                    })
            }
            _ => None,
        }
    }

    /// W0005–W0007: attributes are editor metadata, so problems are warnings
    /// (docs/DESIGN.md §5.7.1).
    fn attributes(&mut self, s: &Stmt) {
        const KNOWN: [&str; 5] = ["pos", "preview", "collapsed", "color", "doc"];
        let number = |e: &Expr| match &e.kind {
            ExprKind::Number { .. } => true,
            ExprKind::Neg(x) => matches!(x.kind, ExprKind::Number { .. }),
            _ => false,
        };
        let mut valid: Vec<&Attr> = Vec::new();
        for a in &s.attrs {
            let n = a.name.name.as_str();
            if !KNOWN.contains(&n) {
                let label = match suggest(n, KNOWN) {
                    Some(k) => format!("did you mean `{k}`?"),
                    None => "ignored".to_string(),
                };
                self.diags.push(
                    Diagnostic::warning("W0005", format!("unknown attribute `{n}`"))
                        .at(a.name.span, label)
                        .note("known attributes: `pos`, `preview`, `collapsed`, `color`, `doc`"),
                );
                continue;
            }
            let args = &a.args;
            let (ok, expects) = match n {
                "pos" => (
                    args.len() == 2
                        && args
                            .iter()
                            .all(|x| matches!(x, AttrArg::Expr(e) if number(e))),
                    "two numbers",
                ),
                "color" => (
                    matches!(
                        args.as_slice(),
                        [AttrArg::Expr(Expr {
                            kind: ExprKind::Color(_),
                            ..
                        })]
                    ),
                    "a colour literal",
                ),
                "doc" => (matches!(args.as_slice(), [AttrArg::Str(..)]), "a string"),
                // On a block, `preview(name)` picks the output to show.
                "preview" if let Some(b) = &s.block => match preview_arg(a) {
                    Some(o) if b.output(&o.name).is_none() => {
                        let outputs: Vec<String> = b
                            .outputs
                            .iter()
                            .map(|o| format!("`{}`", o.name.name))
                            .collect();
                        self.diags.push(
                            Diagnostic::warning(
                                "W0006",
                                format!(
                                    "attribute `preview` expects an output of `{}`",
                                    s.name.name
                                ),
                            )
                            .at(o.span, "ignored")
                            .note(format!("outputs: {}", outputs.join(", "))),
                        );
                        // The thumbnail still shows, of the first output.
                        valid.push(a);
                        continue;
                    }
                    Some(_) => (true, ""),
                    None => (args.is_empty(), "no arguments or an output name"),
                },
                _ => (args.is_empty(), "no arguments"),
            };
            if ok {
                valid.push(a);
                continue;
            }
            let span = match (args.first(), args.last()) {
                (Some(f), Some(l)) => f.span().to(l.span()),
                _ => a.span,
            };
            self.diags.push(
                Diagnostic::warning("W0006", format!("attribute `{n}` expects {expects}"))
                    .at(span, "ignored"),
            );
        }
        for name in KNOWN {
            let given: Vec<&&Attr> = valid.iter().filter(|a| a.name.name == name).collect();
            if let [earlier @ .., last] = given.as_slice()
                && !earlier.is_empty()
            {
                let mut d =
                    Diagnostic::warning("W0007", format!("attribute `{name}` is given twice"))
                        .at(last.span, "this one is used");
                for e in earlier {
                    d = d.with(e.span, "this one is ignored");
                }
                self.diags.push(d);
            }
        }
    }

    fn name(&mut self, id: &Ident) -> TExpr {
        let span = id.span;
        match id.name.as_str() {
            "uv" => {
                return TExpr {
                    ty: Type::Vec2,
                    kind: TKind::Uv,
                    span,
                    konst: None,
                };
            }
            "texel" => {
                return TExpr {
                    ty: Type::Vec2,
                    kind: TKind::Texel,
                    span,
                    konst: None,
                };
            }
            "pi" => return TExpr::number(std::f64::consts::PI, Type::Float, span),
            "tau" => return TExpr::number(std::f64::consts::TAU, Type::Float, span),
            "true" => return TExpr::number(1.0, Type::Int, span),
            "false" => return TExpr::number(0.0, Type::Int, span),
            _ => {}
        }
        if let Some(def) = self.scope.get(&id.name).cloned() {
            if def.stmt > self.current {
                self.err(
                    Diagnostic::error(
                        "E0201",
                        format!("`{}` is used before it is defined", id.name),
                    )
                    .at(span, "used here")
                    .with(def.span, "defined later here")
                    .note("names must be defined before they are used"),
                );
                return TExpr::error(span);
            }
            return match def.binding {
                Binding::Block(bi) => self.bare_block(bi, span),
                b => self.use_binding(b, span),
            };
        }
        if let Some(body) = &self.body {
            if let Some(&def_span) = body.lets.get(&id.name) {
                self.err(
                    Diagnostic::error(
                        "E0201",
                        format!("`{}` is used before it is defined", id.name),
                    )
                    .at(span, "used here")
                    .with(def_span, "defined later here")
                    .note("names must be defined before they are used"),
                );
                return TExpr::error(span);
            }
            let outer = body
                .outer
                .get(&id.name)
                .map(|d| d.span)
                .or_else(|| self.all_defs.get(&id.name).map(|d| d.1));
            if let Some(def_span) = outer {
                let b = body.block.clone();
                self.err(
                    Diagnostic::error(
                        "E0214",
                        format!("`{}` is not visible inside block `{b}`", id.name),
                    )
                    .at(span, "defined outside this block")
                    .with(def_span, "defined here")
                    .note("a block body sees only its inputs, builtins and `uv`, `texel`, `pi`, `tau`")
                    .note(format!("add an input: `block {b}(…, {0} = {0})`", id.name)),
                );
                return TExpr::error(span);
            }
        } else if let Some(&(stmt, def_span)) = self.all_defs.get(&id.name)
            && stmt >= self.current
        {
            self.err(
                Diagnostic::error(
                    "E0201",
                    format!("`{}` is used before it is defined", id.name),
                )
                .at(span, "used here")
                .with(def_span, "defined later here")
                .note("names must be defined before they are used"),
            );
            return TExpr::error(span);
        }
        if !builtins::lookup(&id.name).is_empty() {
            self.err(
                Diagnostic::error("E0211", format!("`{}` is a function, not a value", id.name))
                    .at(span, "call it with arguments")
                    .note(format!(
                        "for example `{}(uv)`, or pipe into it: `x |> {}`",
                        id.name, id.name
                    )),
            );
            return TExpr::error(span);
        }
        let mut d = Diagnostic::error("E0201", format!("unknown name `{}`", id.name))
            .at(span, "not defined");
        let mut cands: Vec<&str> = self.scope.keys().map(|s| s.as_str()).collect();
        cands.extend(IMPLICIT);
        cands.sort();
        if let Some(s) = suggest(&id.name, cands) {
            d.primary.as_mut().unwrap().message = format!("did you mean `{s}`?");
        }
        self.err(d);
        TExpr::error(span)
    }

    /// A use of a resolved (non-block) name.
    fn use_binding(&mut self, b: Binding, span: Span) -> TExpr {
        match b {
            Binding::Poisoned => TExpr::error(span),
            Binding::Param { value, ty } if ty.is_scalar() => TExpr::number(value[0], ty, span),
            Binding::Param { value, ty } => TExpr {
                ty,
                kind: TKind::Vector(value),
                span,
                konst: None,
            },
            Binding::Let { idx, ty, konst } => TExpr {
                ty,
                kind: TKind::Let(idx),
                span,
                konst,
            },
            Binding::Block(bi) => self.bare_block(bi, span),
        }
    }

    /// A block referenced by its name alone: its only output, or E0216.
    fn bare_block(&mut self, bi: usize, span: Span) -> TExpr {
        let b = &self.blocks[bi];
        if let [(_, out)] = b.outputs.as_slice() {
            let out = out.clone();
            return self.use_binding(out, span);
        }
        let picks: Vec<String> = b
            .outputs
            .iter()
            .map(|(o, _)| format!("`{}.{o}`", b.name))
            .collect();
        let d = Diagnostic::error("E0216", format!("block `{}` has several outputs", b.name))
            .at(span, format!("pick one: {}", or_list(&picks)))
            .note("only a block with one output can be used by its name alone");
        self.err(d);
        TExpr::error(span)
    }

    /// `B.X` where `B` names a block: its output `X`. `None` if `X` is not an
    /// output but a builtin, so `.X` keeps its meaning as a method call.
    fn block_member(&mut self, bi: usize, func: &Ident, span: Span) -> Option<TExpr> {
        let b = &self.blocks[bi];
        if let Some((_, out)) = b.outputs.iter().find(|(o, _)| *o == func.name) {
            let out = out.clone();
            return Some(self.use_binding(out, span));
        }
        if !builtins::lookup(&func.name).is_empty() {
            return None;
        }
        let names: Vec<&str> = b.outputs.iter().map(|(o, _)| o.as_str()).collect();
        let label = match suggest(&func.name, names.iter().copied()) {
            Some(s) => format!("did you mean `{s}`?"),
            None => "not an output".to_string(),
        };
        let list: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
        let d = Diagnostic::error(
            "E0215",
            format!("block `{}` has no output `{}`", b.name, func.name),
        )
        .at(func.span, label)
        .note(format!("outputs of `{}`: {}", b.name, list.join(", ")));
        self.err(d);
        Some(TExpr::error(span))
    }

    /// The block bound to `name` in the current scope, if any.
    fn block_named(&self, name: &str) -> Option<usize> {
        match self.scope.get(name)?.binding {
            Binding::Block(bi) => Some(bi),
            _ => None,
        }
    }

    pub fn expr(&mut self, e: &Expr) -> TExpr {
        let span = e.span;
        match &e.kind {
            ExprKind::Number { value, is_int } => {
                TExpr::number(*value, if *is_int { Type::Int } else { Type::Float }, span)
            }
            ExprKind::Color(c) => TExpr {
                ty: Type::Color,
                kind: TKind::Color(*c),
                span,
                konst: None,
            },
            ExprKind::Name(id) => self.name(id),
            ExprKind::Paren(inner) => {
                let mut t = self.expr(inner);
                t.span = span;
                t
            }
            ExprKind::Neg(inner) => {
                let t = self.expr(inner);
                if t.is_error() {
                    return TExpr::error(span);
                }
                TExpr {
                    ty: t.ty,
                    konst: t.konst.map(|v| -v),
                    kind: TKind::Neg(Box::new(t)),
                    span,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, span),
            ExprKind::Swizzle { base, comps } => {
                let b = self.expr(base);
                if b.is_error() {
                    return TExpr::error(span);
                }
                let n = b.ty.components();
                let idx: Vec<u8> = comps
                    .name
                    .chars()
                    .map(|c| match c {
                        'x' | 'r' => 0,
                        'y' | 'g' => 1,
                        'z' | 'b' => 2,
                        _ => 3,
                    })
                    .collect();
                if let Some(&bad) = idx.iter().find(|&&i| i as usize >= n) {
                    let ch = comps
                        .name
                        .chars()
                        .nth(idx.iter().position(|&i| i == bad).unwrap())
                        .unwrap();
                    self.err(
                        Diagnostic::error(
                            "E0305",
                            format!("invalid swizzle `.{}` on `{}`", comps.name, b.ty),
                        )
                        .at(comps.span, format!("`{}` has no component `{ch}`", b.ty)),
                    );
                    return TExpr::error(span);
                }
                let ty = Type::vec(idx.len());
                let konst = if idx.len() == 1 && b.ty.is_scalar() {
                    b.konst
                } else {
                    None
                };
                TExpr {
                    ty,
                    kind: TKind::Swizzle(Box::new(b), idx),
                    span,
                    konst,
                }
            }
            ExprKind::Stops(_) => {
                self.err(
                    Diagnostic::error(
                        "E0306",
                        "a gradient `[t: value, ...]` is only valid as a builtin argument",
                    )
                    .at(span, "not allowed here")
                    .note("pass it to `gradient_map(x, [...])`"),
                );
                TExpr::error(span)
            }
            ExprKind::Call {
                func,
                args,
                style: CallStyle::Method { parens: false },
            } if args.len() == 1
                && let ExprKind::Name(recv) = &args[0].value.kind
                && let Some(bi) = self.block_named(&recv.name) =>
            {
                match self.block_member(bi, func, span) {
                    Some(t) => t,
                    None => self.call(func, args, span),
                }
            }
            ExprKind::Call { func, args, .. } => self.call(func, args, span),
            ExprKind::Error => TExpr::error(span),
        }
    }

    fn binary(&mut self, op: BinaryOp, lhs: &Expr, rhs: &Expr, span: Span) -> TExpr {
        use Type::*;
        let a = self.expr(lhs);
        let b = self.expr(rhs);
        if a.is_error() || b.is_error() {
            return TExpr::error(span);
        }
        let ty = match (a.ty, b.ty) {
            (Int, Int) => {
                if op == BinaryOp::Div {
                    Float
                } else {
                    Int
                }
            }
            (Sdf, Sdf) => match op {
                BinaryOp::Add | BinaryOp::Sub => {
                    self.err(
                        Diagnostic::error("E0302", format!("cannot {} two distance fields", if op == BinaryOp::Add { "add" } else { "subtract" }))
                            .at(span, "`sdf` and `sdf`")
                            .note("combine shapes with `union`, `smooth_union`, `subtract` or `min`/`max`"),
                    );
                    return TExpr::error(span);
                }
                _ => Float,
            },
            (Sdf, Int | Float) => {
                if op == BinaryOp::Rem {
                    Float
                } else {
                    Sdf
                }
            }
            (Int | Float, Sdf) => {
                if matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
                    Sdf
                } else {
                    Float
                }
            }
            (x, y) => match unify(x, y) {
                Some(t) => t,
                None => {
                    self.err(
                        Diagnostic::error("E0301", format!("cannot apply `{}` to `{x}` and `{y}`", op.symbol()))
                            .at(lhs.span, format!("`{x}`"))
                            .with(rhs.span, format!("`{y}`"))
                            .note("vector operands must have the same number of components; a scalar is broadcast"),
                    );
                    return TExpr::error(span);
                }
            },
        };
        let konst = match (a.konst, b.konst) {
            (Some(x), Some(y)) if ty.is_scalar() => Some(fold(op, x, y)),
            _ => None,
        };
        TExpr {
            ty,
            kind: TKind::Arith(op, Box::new(a), Box::new(b)),
            span,
            konst,
        }
    }

    fn call(&mut self, func: &Ident, args: &[Arg], span: Span) -> TExpr {
        let cands = builtins::lookup(&func.name);
        if cands.is_empty() {
            let mut d = Diagnostic::error("E0202", format!("unknown function `{}`", func.name))
                .at(func.span, "not a builtin");
            if let Some(s) = suggest(&func.name, builtins::names()) {
                d.primary.as_mut().unwrap().message = format!("did you mean `{s}`?");
            } else if self.block_named(&func.name).is_none() {
                d = d.note("run `isoline nodes` to list builtins");
            }
            if let Some(bi) = self.block_named(&func.name) {
                let b = &self.blocks[bi];
                d = d.note(match b.outputs.as_slice() {
                    [(o, _)] => format!(
                        "`{0}` is a block; reference its output as `{0}` or `{0}.{o}`",
                        b.name
                    ),
                    outs => format!(
                        "`{}` is a block; reference one of its outputs: {}",
                        b.name,
                        or_list(
                            &outs
                                .iter()
                                .map(|(o, _)| format!("`{}.{o}`", b.name))
                                .collect::<Vec<_>>()
                        )
                    ),
                });
            } else if self.scope.contains_key(&func.name) {
                d = d.note(format!("`{}` is a value, not a function", func.name));
            }
            self.err(d);
            // Still check arguments for errors.
            for a in args {
                if !matches!(a.value.kind, ExprKind::Stops(_)) {
                    self.expr(&a.value);
                }
            }
            return TExpr::error(span);
        }
        // Overloads: choose the first candidate whose first parameter accepts the first argument.
        let b: &'static Builtin = if cands.len() == 1 {
            cands[0]
        } else {
            let first = args.first().map(|a| self.peek_type(&a.value));
            cands
                .iter()
                .copied()
                .find(|b| match (b.params.first(), first) {
                    (Some(p), Some(Some(t))) => kind_accepts(p.kind, t),
                    _ => false,
                })
                .unwrap_or(cands[cands.len() - 1])
        };
        self.bind(b, func, args, span)
    }

    /// Type of an expression without reporting diagnostics (for overload resolution).
    fn peek_type(&mut self, e: &Expr) -> Option<Type> {
        let n = self.diags.len();
        let t = self.expr(e);
        self.diags.truncate(n);
        if t.is_error() { None } else { Some(t.ty) }
    }

    fn bind(&mut self, b: &'static Builtin, func: &Ident, args: &[Arg], span: Span) -> TExpr {
        let np = b.params.len();
        let mut slots: Vec<Option<&Arg>> = vec![None; np];
        let mut ok = true;
        let mut seen_named = false;
        let mut pos = 0;
        for a in args {
            match &a.name {
                None => {
                    if seen_named {
                        self.err(
                            Diagnostic::error(
                                "E0210",
                                "positional argument after a named argument",
                            )
                            .at(a.value.span, "move this before the named arguments"),
                        );
                        ok = false;
                        continue;
                    }
                    if pos >= np {
                        self.err(
                            Diagnostic::error(
                                "E0206",
                                format!("too many arguments for `{}`", b.name),
                            )
                            .at(a.value.span, "unexpected argument")
                            .note(format!("signature: {}", b.signature())),
                        );
                        ok = false;
                        continue;
                    }
                    slots[pos] = Some(a);
                    pos += 1;
                }
                Some(n) => {
                    seen_named = true;
                    match b.params.iter().position(|p| p.name == n.name) {
                        Some(i) => {
                            if slots[i].is_some() {
                                self.err(
                                    Diagnostic::error(
                                        "E0205",
                                        format!("argument `{}` given twice", n.name),
                                    )
                                    .at(n.span, "duplicate argument"),
                                );
                                ok = false;
                            } else {
                                slots[i] = Some(a);
                            }
                        }
                        None => {
                            let mut d = Diagnostic::error(
                                "E0203",
                                format!("unknown argument `{}` for `{}`", n.name, b.name),
                            );
                            d = match suggest(&n.name, b.params.iter().map(|p| p.name)) {
                                Some(s) => d.at(n.span, format!("did you mean `{s}`?")),
                                None => d
                                    .at(n.span, "unknown argument")
                                    .note(format!("signature: {}", b.signature())),
                            };
                            self.err(d);
                            ok = false;
                        }
                    }
                }
            }
        }
        for (i, p) in b.params.iter().enumerate() {
            if slots[i].is_none() && matches!(p.default, Dflt::Required) {
                self.err(
                    Diagnostic::error(
                        "E0204",
                        format!("missing argument `{}` for `{}`", p.name, b.name),
                    )
                    .at(func.span.to(span), format!("`{}` is required", p.name))
                    .note(format!("signature: {}", b.signature())),
                );
                ok = false;
            }
        }
        // Type each argument.
        let mut targs: Vec<Option<TArg>> = Vec::with_capacity(np);
        let mut t: Option<Type> = None;
        let mut generic_spans: Vec<(Span, Type)> = Vec::new();
        for (i, p) in b.params.iter().enumerate() {
            let targ = match slots[i] {
                Some(a) => self.arg(b, p, &a.value),
                None => match p.default {
                    Dflt::Required => None,
                    Dflt::Num(v) => Some(TArg::Expr(TExpr::number(
                        v,
                        if p.kind == Kind::ConstInt {
                            Type::Int
                        } else {
                            Type::Float
                        },
                        span,
                    ))),
                    Dflt::Uv => Some(TArg::Expr(TExpr {
                        ty: Type::Vec2,
                        kind: TKind::Uv,
                        span,
                        konst: None,
                    })),
                    Dflt::Enum(s) => Some(TArg::Enum(s, span)),
                },
            };
            if matches!(p.kind, Kind::Generic | Kind::Field)
                && let Some(TArg::Expr(e)) = &targ
                && !e.is_error()
            {
                generic_spans.push((e.span, e.ty));
                t = match t {
                    None => Some(e.ty),
                    Some(prev) => {
                        match unify(prev, e.ty) {
                            Some(u) => Some(u),
                            None => {
                                let mut d = Diagnostic::error(
                                    "E0301",
                                    format!(
                                        "mismatched types for `{}`: `{prev}` and `{}`",
                                        b.name, e.ty
                                    ),
                                )
                                .at(e.span, format!("this is `{}`", e.ty));
                                if let Some(&(s0, t0)) = generic_spans.first() {
                                    d = d.with(s0, format!("this is `{t0}`"));
                                }
                                self.err(d.note("these arguments must have the same type (a scalar is broadcast)"));
                                ok = false;
                                Some(prev)
                            }
                        }
                    }
                };
            }
            if targ.is_none() || matches!(&targ, Some(TArg::Expr(e)) if e.is_error()) {
                ok = false;
            }
            targs.push(targ);
        }
        if !ok {
            return TExpr::error(span);
        }
        let t = t.unwrap_or(Type::Float);
        let args: Vec<TArg> = targs.into_iter().map(|a| a.unwrap()).collect();
        let ty = match b.ret {
            Ret::Fixed(ty) => ty,
            Ret::Generic => {
                if t == Type::Int {
                    Type::Float
                } else {
                    t
                }
            }
            Ret::Value => match t {
                Type::Int | Type::Sdf => Type::Float,
                other => other,
            },
            Ret::Stops => args
                .iter()
                .find_map(|a| match a {
                    TArg::Stops(s) => s.iter().map(|(_, v)| v.ty).try_fold(Type::Int, unify),
                    _ => None,
                })
                .map(|t| {
                    if matches!(t, Type::Int | Type::Sdf) {
                        Type::Float
                    } else {
                        t
                    }
                })
                .unwrap_or(Type::Float),
        };
        TExpr {
            ty,
            kind: TKind::Call(Box::new(TCall {
                builtin: b,
                args,
                t,
                span,
            })),
            span,
            konst: None,
        }
    }

    fn arg(&mut self, b: &'static Builtin, p: &builtins::Param, e: &Expr) -> Option<TArg> {
        match p.kind {
            Kind::Enum(options) => {
                if let ExprKind::Name(id) = &e.kind
                    && let Some(&o) = options.iter().find(|o| **o == id.name)
                {
                    return Some(TArg::Enum(o, e.span));
                }
                let found = match &e.kind {
                    ExprKind::Name(id) => format!("`{}`", id.name),
                    _ => "an expression".to_string(),
                };
                let mut d = Diagnostic::error(
                    "E0212",
                    format!("invalid value {found} for `{}` of `{}`", p.name, b.name),
                );
                let sug = match &e.kind {
                    ExprKind::Name(id) => suggest(&id.name, options.iter().copied()),
                    _ => None,
                };
                d = match sug {
                    Some(s) => d.at(e.span, format!("did you mean `{s}`?")),
                    None => d.at(e.span, format!("expected one of: {}", options.join(", "))),
                };
                self.err(d);
                None
            }
            Kind::Stops => {
                let ExprKind::Stops(stops) = &e.kind else {
                    self.err(
                        Diagnostic::error(
                            "E0306",
                            format!("`{}` of `{}` expects a gradient", p.name, b.name),
                        )
                        .at(e.span, "expected `[t0: value0, t1: value1, ...]`"),
                    );
                    return None;
                };
                let mut out = Vec::new();
                let mut vt: Option<Type> = None;
                let mut ok = true;
                for (pos, val) in stops {
                    let pt = self.expr(pos);
                    let vtx = self.expr(val);
                    if pt.is_error() || vtx.is_error() {
                        ok = false;
                        continue;
                    }
                    if !pt.ty.is_scalar() {
                        self.err(
                            Diagnostic::error(
                                "E0301",
                                format!("gradient positions must be `float`, found `{}`", pt.ty),
                            )
                            .at(pt.span, ""),
                        );
                        ok = false;
                    }
                    vt = match vt {
                        None => Some(vtx.ty),
                        Some(prev) => match unify(prev, vtx.ty) {
                            Some(u) => Some(u),
                            None => {
                                self.err(
                                    Diagnostic::error("E0301", format!("gradient values have mismatched types `{prev}` and `{}`", vtx.ty))
                                        .at(vtx.span, ""),
                                );
                                ok = false;
                                Some(prev)
                            }
                        },
                    };
                    out.push((pt, vtx));
                }
                if let (Some(a), Some(b)) = (out.first(), out.get(1))
                    && let (Some(x), Some(y)) = (a.0.konst, b.0.konst)
                    && y < x
                {
                    self.diags.push(
                        Diagnostic::warning("W0004", "gradient stops should be in ascending order")
                            .at(e.span, "positions decrease here"),
                    );
                }
                if ok { Some(TArg::Stops(out)) } else { None }
            }
            _ => {
                if let ExprKind::Stops(_) = e.kind {
                    self.err(
                        Diagnostic::error(
                            "E0306",
                            format!("`{}` of `{}` does not take a gradient", p.name, b.name),
                        )
                        .at(e.span, "not allowed here"),
                    );
                    return None;
                }
                let t = self.expr(e);
                if t.is_error() {
                    return Some(TArg::Expr(t));
                }
                if !kind_accepts(p.kind, t.ty) {
                    let expected = kind_name(p.kind);
                    let mut d = Diagnostic::error(
                        "E0301",
                        format!(
                            "expected `{expected}` for `{}` of `{}`, found `{}`",
                            p.name, b.name, t.ty
                        ),
                    )
                    .at(t.span, format!("this is `{}`", t.ty));
                    if matches!(p.kind, Kind::Sdf | Kind::SdfField) && t.ty.is_scalar() {
                        d = d.note("use `as_sdf(x)` to treat a number as a distance");
                    }
                    self.err(d);
                    return Some(TArg::Expr(TExpr::error(t.span)));
                }
                match p.kind {
                    Kind::ConstInt | Kind::ConstFloat => match t.konst {
                        Some(v) if p.kind == Kind::ConstFloat || is_integral(v) => {}
                        Some(v) => {
                            self.err(
                                Diagnostic::error(
                                    "E0304",
                                    format!(
                                        "`{}` of `{}` must be an integer, found {v}",
                                        p.name, b.name
                                    ),
                                )
                                .at(t.span, "not an integer"),
                            );
                            return Some(TArg::Expr(TExpr::error(t.span)));
                        }
                        None => {
                            self.err(
                                Diagnostic::error(
                                    "E0303",
                                    format!(
                                        "`{}` of `{}` must be a compile-time constant",
                                        p.name, b.name
                                    ),
                                )
                                .at(t.span, "this varies over the texture"),
                            );
                            return Some(TArg::Expr(TExpr::error(t.span)));
                        }
                    },
                    Kind::Freq if self.tile && t.konst.is_none() => {
                        self.err(
                            Diagnostic::error("E0303", format!("`{}` of `{}` must be a compile-time constant when tiling", p.name, b.name))
                                .at(t.span, "this varies over the texture")
                                .note("tileable noise needs an integer frequency; add `set tile = false` to allow varying frequencies"),
                        );
                        return Some(TArg::Expr(TExpr::error(t.span)));
                    }
                    _ => {}
                }
                Some(TArg::Expr(t))
            }
        }
    }
}

/// "`a`", "`a` or `b`", "`a`, `b` or `c`".
/// The single bare name in `preview(name)`, if the attribute has that form.
fn preview_arg(a: &Attr) -> Option<&Ident> {
    match a.args.as_slice() {
        [
            AttrArg::Expr(Expr {
                kind: ExprKind::Name(id),
                ..
            }),
        ] => Some(id),
        _ => None,
    }
}

fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

fn kind_accepts(k: Kind, t: Type) -> bool {
    use Type::*;
    match k {
        Kind::Float | Kind::FloatField | Kind::Freq | Kind::ConstFloat => t.is_scalar(),
        Kind::ConstInt => matches!(t, Int | Float),
        Kind::Vec2 => matches!(t, Int | Float | Vec2),
        Kind::Vec3 => matches!(t, Int | Float | Vec3),
        Kind::Vec4 | Kind::Color => matches!(t, Int | Float | Vec4 | Color),
        Kind::Sdf | Kind::SdfField => t == Sdf,
        Kind::Generic | Kind::Field => true,
        Kind::Enum(_) | Kind::Stops => false,
    }
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Float | Kind::Freq | Kind::ConstFloat | Kind::FloatField => "float",
        Kind::ConstInt => "int",
        Kind::Vec2 => "vec2",
        Kind::Vec3 => "vec3",
        Kind::Vec4 => "vec4",
        Kind::Color => "color",
        Kind::Sdf | Kind::SdfField => "sdf",
        Kind::Generic | Kind::Field => "T",
        Kind::Enum(_) => "enum",
        Kind::Stops => "stops",
    }
}
