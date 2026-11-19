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
    pub ty: Type,
    /// Effective value (default or override).
    pub value: f64,
    /// Value written in the source.
    pub default: f64,
    pub range: Option<(f64, f64)>,
    /// Span of the value expression in the source (rewritten by the editor).
    pub value_span: Span,
    pub stmt_span: Span,
}

#[derive(Clone, Debug)]
pub struct CheckedOutput {
    pub name: String,
    pub ty: Type,
    pub value: TExpr,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct Checked {
    pub lets: Vec<TExpr>,
    pub let_names: Vec<String>,
    pub outputs: Vec<CheckedOutput>,
    pub params: Vec<ParamInfo>,
    pub tile: bool,
    pub seed: i64,
}

#[derive(Clone, Debug)]
enum Binding {
    Param {
        value: f64,
        ty: Type,
    },
    /// A definition that failed to check; uses are silently errors (no cascade).
    Poisoned,
    Let {
        idx: usize,
        ty: Type,
        konst: Option<f64>,
    },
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
    overrides: &'a [(String, f64)],
    /// Every param/let definition in the file: name → (statement index, span).
    all_defs: HashMap<String, (usize, Span)>,
}

/// Check a parsed file. `overrides` replace param values (e.g. from `--param`).
pub fn check(file: &File, overrides: &[(String, f64)]) -> (Checked, Vec<Diagnostic>) {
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
    };
    for (i, s) in file.stmts.iter().enumerate() {
        if matches!(s.kind, StmtKind::Param | StmtKind::Let) {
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
        let Some((default, inferred)) = self.const_value(&s.value, "a param value") else {
            return;
        };
        let mut ty = inferred;
        if let Some(t) = &s.ty {
            match self.resolve_type(t) {
                Some(Type::Int) => {
                    if !is_integral(default) {
                        self.err(
                            Diagnostic::error(
                                "E0304",
                                format!(
                                    "param `{}` is `int` but its value is not an integer",
                                    s.name.name
                                ),
                            )
                            .at(s.value.span, format!("this is {default}")),
                        );
                        return;
                    }
                    ty = Type::Int;
                }
                Some(Type::Float) => ty = Type::Float,
                Some(other) => {
                    self.err(
                        Diagnostic::error(
                            "E0301",
                            format!("params must be `int` or `float`, not `{other}`"),
                        )
                        .at(t.span, "unsupported param type"),
                    );
                    return;
                }
                None => return,
            }
        }
        let range = match &s.range {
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
        let mut value = default;
        if let Some((_, v)) = self.overrides.iter().rev().find(|(n, _)| *n == s.name.name) {
            if ty == Type::Int && !is_integral(*v) {
                self.err(
                    Diagnostic::error(
                        "E0304",
                        format!(
                            "param `{}` is `int` but the override `{v}` is not an integer",
                            s.name.name
                        ),
                    )
                    .at(s.name.span, "declared as int here"),
                );
            } else {
                value = *v;
            }
        }
        if let Some((lo, hi)) = range
            && (value < lo || value > hi)
        {
            self.diags.push(
                Diagnostic::warning(
                    "W0002",
                    format!(
                        "param `{}` = {value} is outside its range {lo}..{hi}",
                        s.name.name
                    ),
                )
                .at(s.name.span, "range declared here"),
            );
        }
        if self.define(&s.name, Binding::Param { value, ty }) {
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

    fn let_stmt(&mut self, s: &Stmt, _i: usize) {
        let mut e = self.expr(&s.value);
        if let Some(t) = &s.ty {
            e = self.annotate(e, t);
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
                Binding::Poisoned => TExpr::error(span),
                Binding::Param { value, ty } => TExpr::number(value, ty, span),
                Binding::Let { idx, ty, konst } => TExpr {
                    ty,
                    kind: TKind::Let(idx),
                    span,
                    konst,
                },
            };
        }
        if let Some(&(stmt, def_span)) = self.all_defs.get(&id.name)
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
            } else {
                d = d.note("run `isoline nodes` to list builtins");
            }
            if self.scope.contains_key(&func.name) {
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
