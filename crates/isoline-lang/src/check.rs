//! Name resolution and type checking: AST → typed tree.
//!
//! Params and settings are compile-time constants and are folded here; every
//! `int` expression must constant-fold. A param stays visible in the tree as
//! [`TKind::Param`] (with its folded value), so lowering can either fold it or
//! load it from a uniform slot (docs/design/compiler.md). Builtin calls are bound
//! against their signatures (positional + named arguments, defaults filled in).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use isoline_core::{Addr, ColorSpace, ImageData, Res, Type};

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
    /// A number the checker made: a builtin's default argument, `pi`,
    /// `true`. Always compiled in.
    Number(f64),
    /// A number written in the source, identified by its span. The GPU's
    /// program loads it from a uniform slot unless it is structural
    /// (docs/design/compiler.md, "Uniform slots"), so editing it keeps the
    /// pipeline; the canonical program folds it like any number.
    Literal(f64),
    Color([f32; 4]),
    /// A use of param `index` (into [`Checked::params`]), with its value: one
    /// number per component. A scalar use also carries it as `konst`.
    Param {
        index: usize,
        value: Vec<f64>,
    },
    Uv,
    Texel,
    Let(usize),
    /// A read of pass `index` (into [`Checked::passes`]) at the current
    /// coordinate (docs/design/passes.md).
    Pass(usize),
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
    /// A string argument (`image`'s path) before it is resolved.
    Path(String, Span),
    /// An image input: an index into [`Checked::images`].
    Image(usize),
    /// `hex`'s colour literal (#98), already read: linear RGBA.
    Hex([f32; 4], Span),
}

/// An image input read by `image()` (docs/design/compiler.md).
#[derive(Clone, Debug)]
pub struct CheckedImage {
    /// The path as written.
    pub text: String,
    /// The file it names: relative to the graph's folder (or as written
    /// when absolute, or when the graph has no folder).
    pub path: PathBuf,
    /// The colour space asked for (`None`: the file's own).
    pub space: Option<ColorSpace>,
    /// The string literal.
    pub span: Span,
    /// The decoded image; `None` when it could not be read (an error) or
    /// when checking without reading images ([`check`]).
    pub data: Option<Arc<ImageData>>,
}

/// How the checker reads image inputs: the folder that relative paths start
/// from and the loader. See [`crate::Images`].
#[derive(Clone, Copy)]
pub struct ImageEnv<'a> {
    pub dir: Option<&'a Path>,
    pub loader: Option<&'a dyn isoline_core::ImageLoader>,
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
    /// The param's value shapes the program (docs/design/compiler.md): it reaches
    /// an argument that must be a constant (`octaves`, `freq`, `seed`, …), a
    /// setting, or the value of another structural param. Changing it
    /// rebuilds the GPU pipeline; changing any other param only rewrites the
    /// uniform buffer. Set by lowering, so `false` when the graph has errors.
    pub structural: bool,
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

/// A `block` item, for the editor (docs/reference/language.md). Spans index the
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

/// A `pass` item (docs/design/passes.md), with its settings resolved.
#[derive(Clone, Debug)]
pub struct CheckedPass {
    pub name: String,
    /// The stored type: the value's (`int` is stored as `float`).
    pub ty: Type,
    /// Evaluated with `uv` (and `texel`) bound to the pass's own grid.
    pub value: TExpr,
    pub res: Res,
    pub addr: Addr,
    /// The item, from `pass` (attributes not included).
    pub span: Span,
    /// Index of the item in [`File::stmts`].
    pub stmt: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Checked {
    pub lets: Vec<TExpr>,
    /// Every `pass` item whose value varies over `uv`, in source order. A
    /// constant one is a plain let (W0009).
    pub passes: Vec<CheckedPass>,
    pub let_names: Vec<String>,
    pub outputs: Vec<CheckedOutput>,
    pub params: Vec<ParamInfo>,
    /// For each param, the params its value is computed from.
    pub param_deps: Vec<Vec<usize>>,
    /// Params that a setting (`set seed = …`) is computed from.
    pub setting_params: Vec<usize>,
    pub blocks: Vec<BlockInfo>,
    /// The type of each top-level `let`, as `(statement index, type)` in
    /// source order. A `let` whose value has an error is left out.
    pub let_types: Vec<(usize, Type)>,
    /// Every distinct image input (by file and colour space), in the order
    /// first read, including the ones that could not be read.
    pub images: Vec<CheckedImage>,
    pub tile: bool,
    pub seed: i64,
}

/// Add every param that `e` uses, directly or through lets (into `lets`),
/// to `out`. `memo` caches each let's params across calls.
pub fn param_refs(
    e: &TExpr,
    lets: &[TExpr],
    memo: &mut HashMap<usize, Vec<usize>>,
    out: &mut BTreeSet<usize>,
) {
    match &e.kind {
        TKind::Param { index, .. } => {
            out.insert(*index);
        }
        TKind::Let(i) => {
            if !memo.contains_key(i) {
                let mut own = BTreeSet::new();
                if let Some(l) = lets.get(*i) {
                    param_refs(l, lets, memo, &mut own);
                }
                memo.insert(*i, own.into_iter().collect());
            }
            out.extend(memo[i].iter().copied());
        }
        TKind::Cast(a) | TKind::Neg(a) | TKind::Swizzle(a, _) => param_refs(a, lets, memo, out),
        TKind::Arith(_, a, b) => {
            param_refs(a, lets, memo, out);
            param_refs(b, lets, memo, out);
        }
        TKind::Call(c) => {
            for a in &c.args {
                match a {
                    TArg::Expr(x) => param_refs(x, lets, memo, out),
                    TArg::Stops(stops) => {
                        for (t, v) in stops {
                            param_refs(t, lets, memo, out);
                            param_refs(v, lets, memo, out);
                        }
                    }
                    TArg::Enum(..) | TArg::Path(..) | TArg::Image(_) | TArg::Hex(..) => {}
                }
            }
        }
        // A pass is never a constant, so the params inside it do not reach
        // its readers' constants.
        TKind::Number(_)
        | TKind::Literal(_)
        | TKind::Color(_)
        | TKind::Uv
        | TKind::Texel
        | TKind::Pass(_)
        | TKind::Error => {}
    }
}

/// A block as seen by later statements: its outputs by name.
#[derive(Clone, Debug)]
struct BlockScope {
    name: String,
    outputs: Vec<(String, Binding)>,
}

/// Set while checking a block or `fn` body (the closed scope, docs/reference/language.md).
struct BodyCtx {
    block: String,
    /// The body is a `fn`'s (for messages).
    is_fn: bool,
    /// The top-level scope, restored after the body.
    outer: HashMap<String, Def>,
    /// Every body `let`, for "used before it is defined".
    lets: HashMap<String, Span>,
}

#[derive(Clone, Debug)]
enum Binding {
    Param {
        index: usize,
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
    /// A `fn` (its definition is in `Checker::fns`). Not a value (E0211).
    Fn,
    /// A `pass` item: index into `Checked::passes`.
    Pass { idx: usize, ty: Type },
}

/// A checked `fn` definition (docs/reference/language.md).
struct FnScope<'a> {
    name: String,
    stmt: usize,
    def: &'a FnDef,
    /// Each parameter's declared type (`None` if missing or unknown).
    params: Vec<Option<Type>>,
    ret: Option<Type>,
    /// The definition has errors: calls are silently errors.
    poisoned: bool,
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
    /// Every `fn` checked so far, in source order.
    fns: Vec<FnScope<'a>>,
    /// `fn` name → index into `fns`, for the ones checked so far.
    fn_names: HashMap<String, usize>,
    /// Every `fn` in the file: name → statement index.
    fn_stmts: HashMap<String, usize>,
    /// Non-zero while checking a `fn` definition (not a call): parameters
    /// are not constant, so constness errors are left to the calls (docs/reference/language.md).
    defining: usize,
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
    /// How to read image inputs; `None` to leave them unread.
    images: Option<ImageEnv<'a>>,
}

/// Check a parsed file. `overrides` replace param values (e.g. from
/// `--param`): one number per component, see [`ParamInfo::value`]. Image
/// inputs are not read (for tools that only need names and types): their
/// [`CheckedImage::data`] is `None` and a missing file is not an error. Use
/// [`check_with_images`] to read them.
pub fn check<'a>(
    file: &'a File,
    overrides: &'a [(String, Vec<f64>)],
) -> (Checked, Vec<Diagnostic>) {
    check_inner(file, overrides, None)
}

/// [`check`], reading every image input through `images`: a file that
/// cannot be read is E0227 on its path (and so is any image when `images`
/// has no loader).
pub fn check_with_images<'a>(
    file: &'a File,
    overrides: &'a [(String, Vec<f64>)],
    images: ImageEnv<'a>,
) -> (Checked, Vec<Diagnostic>) {
    check_inner(file, overrides, Some(images))
}

fn check_inner<'a>(
    file: &'a File,
    overrides: &'a [(String, Vec<f64>)],
    images: Option<ImageEnv<'a>>,
) -> (Checked, Vec<Diagnostic>) {
    let mut c = Checker {
        images,
        diags: Vec::new(),
        fns: Vec::new(),
        fn_names: HashMap::new(),
        fn_stmts: HashMap::new(),
        defining: 0,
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
        if matches!(
            s.kind,
            StmtKind::Param | StmtKind::Let | StmtKind::Block | StmtKind::Fn | StmtKind::Pass
        ) {
            c.all_defs
                .entry(s.name.name.clone())
                .or_insert((i, s.name.span));
        }
        if s.kind == StmtKind::Fn {
            c.fn_stmts.entry(s.name.name.clone()).or_insert(i);
        }
    }
    // Phase 1: functions, params and settings (constants; may only reference
    // earlier params and functions).
    for (i, s) in file.stmts.iter().enumerate() {
        c.current = i;
        match s.kind {
            StmtKind::Param => c.param(s),
            StmtKind::Set => c.setting(s),
            StmtKind::Fn => c.fn_stmt(s, i),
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
            StmtKind::Let => c.let_stmt(s, Some(i)),
            StmtKind::Pass => c.pass_stmt(s, i),
            StmtKind::Fn => {
                c.define(&s.name, Binding::Fn);
            }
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
        TKind::Number(x) | TKind::Literal(x) => vec![*x],
        TKind::Color(c) => c.iter().map(|&x| f64::from(x)).collect(),
        TKind::Param { value, .. } => value.clone(),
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
        self.const_value_refs(e, what, &mut BTreeSet::new())
    }

    /// [`Self::const_value`], also adding the params it uses to `refs`.
    fn const_value_refs(
        &mut self,
        e: &Expr,
        what: &str,
        refs: &mut BTreeSet<usize>,
    ) -> Option<(f64, Type)> {
        let t = self.expr(e);
        if t.is_error() {
            return None;
        }
        param_refs(&t, &self.out.lets, &mut HashMap::new(), refs);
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
        let index = self.out.params.len();
        let binding = Binding::Param {
            index,
            value: value.clone(),
            ty,
        };
        if self.define(&s.name, binding) {
            let mut refs = BTreeSet::new();
            param_refs(&e, &self.out.lets, &mut HashMap::new(), &mut refs);
            self.out.param_deps.push(refs.into_iter().collect());
            self.out.params.push(ParamInfo {
                name: s.name.name.clone(),
                ty,
                value,
                default,
                range,
                value_span: s.value.span,
                stmt_span: s.span,
                structural: false,
            });
        }
    }

    fn setting(&mut self, s: &Stmt) {
        let mut refs = BTreeSet::new();
        let Some((v, _)) = self.const_value_refs(&s.value, "a setting", &mut refs) else {
            return;
        };
        self.out.setting_params.extend(refs);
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

    /// A `let`; its type is recorded in `let_types` under statement `record`.
    fn let_stmt(&mut self, s: &Stmt, record: Option<usize>) {
        let errors = self.diags.iter().filter(|d| d.is_error()).count();
        let mut e = self.expr(&s.value);
        if let Some(t) = &s.ty {
            e = self.annotate(e, t);
        }
        if let Some(i) = record
            && self.diags.iter().filter(|d| d.is_error()).count() == errors
        {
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

    /// A `pass` item (docs/design/passes.md): checked like a `let`, plus its
    /// settings. Its value sees the same scope as a `let` there; lowering
    /// binds `uv` and `texel` to the pass's grid.
    fn pass_stmt(&mut self, s: &Stmt, i: usize) {
        let errors = self.error_count();
        let mut e = self.expr(&s.value);
        if let Some(t) = &s.ty {
            e = self.annotate(e, t);
        }
        if e.ty == Type::Int {
            e = cast(e, Type::Float);
        }
        let settings = self.pass_settings(s);
        let ok = self.error_count() == errors && !e.is_error();
        if ok {
            self.out.let_types.push((i, e.ty));
        }
        let constant = ok && fold_const(&e).is_some();
        if constant {
            self.diags.push(
                Diagnostic::warning("W0009", format!("pass `{}` is constant", s.name.name))
                    .at(s.value.span, "this does not depend on `uv`")
                    .note(
                        "it compiles to the constant; a pass stores a field that varies over `uv`",
                    )
                    .note(format!("use `let {}` instead", s.name.name)),
            );
        }
        let (res, addr) = match settings {
            Some(st) if ok && !constant => st,
            // An error, or a constant: a plain let (no cascade, no pass).
            _ => {
                let binding = Binding::Let {
                    idx: self.out.lets.len(),
                    ty: e.ty,
                    konst: e.konst,
                };
                if self.define(&s.name, binding) {
                    self.out.lets.push(e);
                    self.out.let_names.push(s.name.name.clone());
                }
                return;
            }
        };
        let binding = Binding::Pass {
            idx: self.out.passes.len(),
            ty: e.ty,
        };
        if self.define(&s.name, binding) {
            self.out.passes.push(CheckedPass {
                name: s.name.name.clone(),
                ty: e.ty,
                value: e,
                res,
                addr,
                span: s.span,
                stmt: i,
            });
        }
    }

    /// A `pass` item's `with` settings, with the defaults filled in: `res`
    /// is `auto` and `addr` follows `tile` (docs/design/passes.md). `None` after an error.
    fn pass_settings(&mut self, s: &Stmt) -> Option<(Res, Addr)> {
        let mut res = Res::Auto;
        let mut addr = None;
        let mut ok = true;
        let mut seen: HashMap<&str, Span> = HashMap::new();
        let settings = s.pass.as_deref().map_or(&[][..], |p| &p.settings[..]);
        for st in settings {
            let n = st.name.name.as_str();
            if let Some(&first) = seen.get(n) {
                self.err(
                    Diagnostic::error("E0226", format!("setting `{n}` is given twice"))
                        .at(st.name.span, "given again here")
                        .with(first, "first given here"),
                );
                ok = false;
                continue;
            }
            seen.insert(n, st.name.span);
            let word = match &st.value.kind {
                ExprKind::Name(id) => Some(id.name.as_str()),
                _ => None,
            };
            match n {
                "res" if word == Some("auto") => res = Res::Auto,
                "res" => match self.pass_res(st) {
                    Some(r) => res = Res::Fixed(r),
                    None => ok = false,
                },
                "addr" => match word {
                    Some("wrap") => addr = Some((Addr::Wrap, st.value.span)),
                    Some("clamp") => addr = Some((Addr::Clamp, st.value.span)),
                    _ => {
                        let mut d = Diagnostic::error("E0310", "`addr` must be `wrap` or `clamp`")
                            .at(st.value.span, "not an addressing mode");
                        match word.and_then(|w| suggest(w, ["wrap", "clamp"])) {
                            Some(sug) => {
                                d.primary.as_mut().unwrap().message =
                                    format!("did you mean `{sug}`?");
                            }
                            None => {
                                d = d.note(
                                    "`wrap` repeats the pass past its edges; `clamp` extends its border texels",
                                );
                            }
                        }
                        self.err(d);
                        ok = false;
                    }
                },
                other => {
                    let mut d = Diagnostic::error(
                        "E0225",
                        format!("unknown setting `{other}` for pass `{}`", s.name.name),
                    )
                    .at(st.name.span, "not a pass setting");
                    d = match suggest(other, ["res", "addr"]) {
                        Some(sug) => d.note(format!("did you mean `{sug}`?")),
                        None => d.note("pass settings are `res` and `addr`"),
                    };
                    self.err(d);
                    ok = false;
                }
            }
        }
        let addr = match addr {
            Some((Addr::Clamp, span)) if self.tile => {
                self.diags.push(
                    Diagnostic::warning(
                        "W0008",
                        format!(
                            "pass `{}` uses clamp addressing in a tiled graph; the output may not tile",
                            s.name.name
                        ),
                    )
                    .at(span, "clamp addressing")
                    .note("use `addr=wrap`, or `set tile = false` if the graph does not tile"),
                );
                Addr::Clamp
            }
            Some((a, _)) => a,
            None if self.tile => Addr::Wrap,
            None => Addr::Clamp,
        };
        ok.then_some((res, addr))
    }

    /// A pass's `res`: a constant `int` in `16..=16384` (E0309). The params
    /// it uses are structural, like a setting's.
    fn pass_res(&mut self, st: &PassSetting) -> Option<u32> {
        let t = self.expr(&st.value);
        if t.is_error() {
            return None;
        }
        let mut refs = BTreeSet::new();
        param_refs(&t, &self.out.lets, &mut HashMap::new(), &mut refs);
        self.out.setting_params.extend(refs);
        let bad = |label: String| {
            Diagnostic::error("E0309", "`res` must be a constant `int` or `auto`")
                .at(st.value.span, label)
                .note("for example `res=512` for a 512² grid, or `res=auto` for the bake size")
        };
        let Some(v) = t.konst.filter(|_| t.ty.is_scalar()) else {
            let label = if t.ty.is_scalar() {
                "this depends on `uv`".to_string()
            } else {
                format!("this is `{}`", t.ty)
            };
            self.err(bad(label));
            return None;
        };
        if t.ty != Type::Int || !is_integral(v) {
            self.err(bad(format!("this is `{}`", t.ty)));
            return None;
        }
        if !(16.0..=16384.0).contains(&v) {
            self.err(
                Diagnostic::error("E0309", format!("`res` = {v} is out of range"))
                    .at(st.value.span, "not in 16..=16384")
                    .note("a pass grid is 16² to 16384²"),
            );
            return None;
        }
        Some(v as u32)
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

    /// A `block` item (docs/reference/language.md). Every input, body `let` and output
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
                self.declared_twice(&inp.name, first, &format!("block `{bname}`"));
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
            } else if self.fn_above(n) {
                Some(format!(
                    "`{bname}.{n}` would read as a call to the fn `{n}`"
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
                self.declared_twice(&o.name, first, &format!("block `{bname}`"));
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
            is_fn: false,
            outer,
            lets,
        });
        for (name, binding) in inputs {
            self.define(&name, binding);
        }
        for l in &b.lets {
            self.let_stmt(l, Some(i));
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

    /// Is `name` a `fn` defined above the statement being checked?
    fn fn_above(&self, name: &str) -> bool {
        self.fn_names
            .get(name)
            .is_some_and(|&fi| self.fns[fi].stmt < self.current)
    }

    fn error_count(&self) -> usize {
        self.diags.iter().filter(|d| d.is_error()).count()
    }

    /// A `fn` item (docs/reference/language.md): its header, then its body once, with
    /// every parameter a non-constant value of its declared type. A `fn` with
    /// errors is poisoned: its calls are silently errors.
    fn fn_stmt(&mut self, s: &'a Stmt, i: usize) {
        let def: &'a FnDef = s
            .func
            .as_deref()
            .expect("a fn statement carries its definition");
        let fname = s.name.name.clone();
        let errors = self.error_count();
        let builtin = !builtins::lookup(&fname).is_empty();
        if builtin {
            self.err(
                Diagnostic::error(
                    "E0222",
                    format!("`{fname}` is a builtin; a fn cannot take its name"),
                )
                .at(s.name.span, "choose another name"),
            );
        }
        let mut params = Vec::new();
        let mut seen: HashMap<&str, Span> = HashMap::new();
        for p in &def.params {
            let n = p.name.name.as_str();
            let ty = match &p.ty {
                Some(t) => self.resolve_type(t),
                None => {
                    self.err(
                        Diagnostic::error(
                            "E0221",
                            format!("parameter `{n}` of fn `{fname}` needs a type"),
                        )
                        .at(p.name.span, "add `: TYPE`")
                        .note(format!("fn parameters are typed: `{n}: float`")),
                    );
                    None
                }
            };
            if let Some(&first) = seen.get(n) {
                self.declared_twice(&p.name, first, &format!("fn `{fname}`"));
            } else {
                seen.insert(n, p.name.span);
            }
            if !builtins::lookup(n).is_empty() {
                self.err(
                    Diagnostic::error(
                        "E0207",
                        format!("`{n}` is a builtin name and cannot be redefined"),
                    )
                    .at(p.name.span, "choose another name"),
                );
            }
            params.push(ty);
        }
        let ret = self.resolve_type(&def.ret);
        let fi = self.fns.len();
        self.fns.push(FnScope {
            name: fname.clone(),
            stmt: i,
            def,
            params,
            ret,
            poisoned: false,
        });
        self.defining += 1;
        self.fn_body(fi, None, s.name.span);
        self.defining -= 1;
        self.fns[fi].poisoned = self.error_count() > errors;
        // Calls resolve from here on (params, phase 1, may call earlier
        // `fn`s); the name is defined in source order in phase 2.
        if !builtin {
            self.fn_names.entry(fname).or_insert(fi);
        }
    }

    /// Check `fn` `fi`'s body in its closed scope (docs/reference/language.md) and return its
    /// result, coerced to the return type and spanning `span`. `args` has one
    /// entry per parameter for a call (`None` takes the default); `None`
    /// checks the definition instead, with placeholder parameters.
    fn fn_body(&mut self, fi: usize, mut args: Option<Vec<Option<TExpr>>>, span: Span) -> TExpr {
        let def = self.fns[fi].def;
        let fname = self.fns[fi].name.clone();
        let types = self.fns[fi].params.clone();
        let ret = self.fns[fi].ret;
        let is_def = args.is_none();

        let outer_scope = std::mem::take(&mut self.scope);
        let mut lets = HashMap::new();
        for l in &def.lets {
            lets.entry(l.name.name.clone()).or_insert(l.name.span);
        }
        let outer_body = self.body.replace(BodyCtx {
            block: fname.clone(),
            is_fn: true,
            outer: HashMap::new(),
            lets,
        });
        let outer_current = std::mem::replace(&mut self.current, self.fns[fi].stmt);

        for (k, p) in def.params.iter().enumerate() {
            let given = args.as_mut().and_then(|a| a[k].take());
            let value = match (given, &p.default) {
                (Some(v), _) => Some(v),
                // A default is checked in the fn's scope, after the
                // parameters before it.
                (None, Some(d)) => {
                    let e = self.expr(d);
                    Some(match (&p.ty, types[k]) {
                        (Some(t), Some(ty)) => self.coerce(e, ty, t),
                        _ => e,
                    })
                }
                (None, None) => None,
            };
            let lname = format!("{fname}({})", p.name.name);
            let binding = match (is_def, value, types[k]) {
                // The definition: a value of the declared type, not constant.
                (true, _, Some(ty)) => self.push_let(
                    TExpr {
                        ty,
                        kind: TKind::Error,
                        span: p.span,
                        konst: None,
                    },
                    lname,
                ),
                (false, Some(e), _) if !e.is_error() => self.push_let(e, lname),
                _ => Binding::Poisoned,
            };
            // A repeated parameter (E0219) is bound once.
            if !self.scope.contains_key(&p.name.name) {
                self.define(&p.name, binding);
            }
        }
        for l in &def.lets {
            self.let_stmt(l, None);
            if let Some(body) = &mut self.body {
                body.lets.remove(&l.name.name);
            }
        }
        let result = match &def.tail.kind {
            TailKind::Expr(e) => self.expr(e),
            TailKind::Named(_) => {
                self.err(
                    Diagnostic::error("E0224", format!("fn `{fname}` returns one value"))
                        .at(
                            def.tail.span,
                            "a named tail is for blocks with several outputs",
                        )
                        .note("end the body with one expression"),
                );
                TExpr::error(def.tail.span)
            }
            TailKind::Error => TExpr::error(def.tail.span),
        };
        let result = match ret {
            Some(ty) => self.coerce(result, ty, &def.ret),
            None => TExpr::error(span),
        };

        self.body = outer_body;
        self.scope = outer_scope;
        self.current = outer_current;
        TExpr { span, ..result }
    }

    /// A call to `fn` `fi` (docs/reference/language.md): bind and type the arguments in the
    /// caller's scope, then inline the body.
    fn call_fn(&mut self, fi: usize, func: &Ident, args: &[Arg], span: Span) -> TExpr {
        let def = self.fns[fi].def;
        let fname = self.fns[fi].name.clone();
        let names: Vec<&str> = def.params.iter().map(|p| p.name.name.as_str()).collect();
        let required: Vec<bool> = def.params.iter().map(|p| p.default.is_none()).collect();
        let sig = fn_signature(&fname, def);
        let (slots, mut ok) = self.slots(&fname, &names, &required, &sig, func, args, span);
        let mut values: Vec<Option<TExpr>> = Vec::with_capacity(names.len());
        for (k, p) in def.params.iter().enumerate() {
            let Some(a) = slots[k] else {
                values.push(None);
                continue;
            };
            if let ExprKind::Stops(_) = a.value.kind {
                self.err(
                    Diagnostic::error(
                        "E0306",
                        format!("`{}` of `{fname}` does not take a gradient", p.name.name),
                    )
                    .at(a.value.span, "not allowed here"),
                );
                ok = false;
                values.push(None);
                continue;
            }
            let t = self.expr(&a.value);
            let value = match self.fns[fi].params[k] {
                _ if t.is_error() => None,
                Some(ty) if assignable(t.ty, ty) => Some(cast(t, ty)),
                Some(ty) => {
                    let mut d = Diagnostic::error(
                        "E0301",
                        format!(
                            "expected `{ty}` for `{}` of `{fname}`, found `{}`",
                            p.name.name, t.ty
                        ),
                    )
                    .at(t.span, format!("this is `{}`", t.ty));
                    if let Some(pt) = &p.ty {
                        d = d.with(pt.span, "parameter declared here");
                    }
                    if ty == Type::Sdf && t.ty.is_scalar() {
                        d = d.note("use `as_sdf(x)` to treat a number as a distance");
                    }
                    self.err(d);
                    None
                }
                None => None,
            };
            ok &= value.is_some();
            values.push(value);
        }
        if !ok || self.fns[fi].poisoned {
            return TExpr::error(span);
        }
        // Errors that depend on these arguments (E0303, E0304) point into the
        // body; say which call they come from.
        let n = self.diags.len();
        let result = self.fn_body(fi, Some(values), span);
        let new: Vec<Diagnostic> = self
            .diags
            .drain(n..)
            .map(|d| d.with(span, format!("in this call to `{fname}`")))
            .collect();
        self.diags.extend(new);
        result
    }

    /// E0219: two inputs or two outputs of one block (or two parameters of
    /// one `fn`) share a name. `owner` is "block `B`" or "fn `f`".
    fn declared_twice(&mut self, name: &Ident, first: Span, owner: &str) {
        self.err(
            Diagnostic::error(
                "E0219",
                format!("`{}` is declared twice in {owner}", name.name),
            )
            .at(name.span, "declared again here")
            .with(first, "first declared here"),
        );
    }

    /// Is an input's binding a wire (docs/reference/language.md): a top-level name or `block.output`?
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
    /// (docs/reference/language.md).
    fn attributes(&mut self, s: &Stmt) {
        const KNOWN: [&str; 11] = [
            "pos",
            "preview",
            "collapsed",
            "color",
            "doc",
            "uv",
            "texel",
            "pi",
            "tau",
            "export",
            "size",
        ];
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
                        .note("known attributes: `pos`, `preview`, `collapsed`, `color`, `doc`, `uv`, `texel`, `pi`, `tau`, `export`, `size`"),
                );
                continue;
            }
            let args = &a.args;
            let (ok, expects) = match n {
                // `uv(dx, dy)` and `texel(dx, dy)`: an own node of the implicit
                // value, offset from the statement's (#94); `pi(dx, dy)` and
                // `tau(dx, dy)` of a constant (#177).
                "pos" | "uv" | "texel" | "pi" | "tau" => (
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
                // An `out`'s export settings (#152, #215).
                "export" => (
                    crate::outputs::export_arg(a).is_some(),
                    "no arguments, `true` or `false`",
                ),
                "size" => (
                    crate::outputs::size_arg(a).is_some(),
                    "one or two whole numbers in 1..=16384",
                ),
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
                Binding::Fn => self.fn_value(id),
                b => self.use_binding(b, span),
            };
        }
        if self.fn_stmts.contains_key(&id.name) {
            return self.fn_value(id);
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
                let d = if body.is_fn {
                    Diagnostic::error(
                        "E0214",
                        format!("`{}` is not visible inside fn `{b}`", id.name),
                    )
                    .at(span, "defined outside this fn")
                    .with(def_span, "defined here")
                    .note("a fn body sees only its parameters, builtins, earlier fns and `uv`, `texel`, `pi`, `tau`")
                    .note(format!("add a parameter: `fn {b}(…, {}: TYPE)`", id.name))
                } else {
                    Diagnostic::error(
                        "E0214",
                        format!("`{}` is not visible inside block `{b}`", id.name),
                    )
                    .at(span, "defined outside this block")
                    .with(def_span, "defined here")
                    .note("a block body sees only its inputs, builtins and `uv`, `texel`, `pi`, `tau`")
                    .note(format!("add an input: `block {b}(…, {0} = {0})`", id.name))
                };
                self.err(d);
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
            Binding::Param { index, value, ty } => TExpr {
                ty,
                konst: ty.is_scalar().then(|| value[0]),
                kind: TKind::Param { index, value },
                span,
            },
            Binding::Let { idx, ty, konst } => TExpr {
                ty,
                kind: TKind::Let(idx),
                span,
                konst,
            },
            Binding::Pass { idx, ty } => TExpr {
                ty,
                kind: TKind::Pass(idx),
                span,
                konst: None,
            },
            Binding::Block(bi) => self.bare_block(bi, span),
            // Handled by the callers, which have the name.
            Binding::Fn => TExpr::error(span),
        }
    }

    /// E0211: a `fn`'s name used as a value.
    fn fn_value(&mut self, id: &Ident) -> TExpr {
        self.err(
            Diagnostic::error("E0211", format!("`{}` is a function, not a value", id.name))
                .at(id.span, "call it with arguments")
                .note(format!(
                    "for example `{0}(uv)`, or pipe into it: `x |> {0}`",
                    id.name
                )),
        );
        TExpr::error(id.span)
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
        if !builtins::lookup(&func.name).is_empty() || self.fn_above(&func.name) {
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
            ExprKind::Number { value, is_int } => TExpr {
                ty: if *is_int { Type::Int } else { Type::Float },
                kind: TKind::Literal(*value),
                span,
                konst: Some(*value),
            },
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
            ExprKind::Str(_) => {
                self.err(
                    Diagnostic::error("E0311", "a string is not a value")
                        .at(span, "expected a number, a vector or a colour")
                        .note("strings are only file paths, as in `image(\"rock.png\")`"),
                );
                TExpr::error(span)
            }
            ExprKind::Error => TExpr::error(span),
        }
    }

    /// Resolve and read the image of a `image()` call (docs/design/compiler.md):
    /// its index into [`Checked::images`], or `None` after an error.
    fn image(&mut self, text: &str, span: Span, space: Option<ColorSpace>) -> Option<usize> {
        let env = self.images;
        let written = Path::new(text);
        let path = match env.and_then(|e| e.dir) {
            Some(dir) if written.is_relative() => dir.join(written),
            _ => written.to_path_buf(),
        };
        if let Some(i) = self
            .out
            .images
            .iter()
            .position(|im| im.path == path && im.space == space)
        {
            // A file that failed was reported at its first read; later reads
            // are errors without a second message.
            let read = env.is_none() || self.out.images[i].data.is_some();
            return read.then_some(i);
        }
        let i = self.out.images.len();
        let mut image = CheckedImage {
            text: text.to_string(),
            path,
            space,
            span,
            data: None,
        };
        let Some(env) = env else {
            self.out.images.push(image);
            return Some(i);
        };
        let result = match env.loader {
            Some(_) if text.is_empty() => Err("an empty path".to_string()),
            Some(l) => l.load(&image.path, space),
            None => Err("image inputs are not available here".to_string()),
        };
        match result {
            Ok(data) => {
                // Named as written, for `isoline ir` and messages.
                let mut d = (*data).clone();
                d.name = text.to_string();
                image.data = Some(Arc::new(d));
                self.out.images.push(image);
                Some(i)
            }
            Err(msg) => {
                let mut d =
                    Diagnostic::error("E0227", format!("cannot read image `{text}`")).at(span, msg);
                if written.is_relative()
                    && let Some(dir) = env.dir
                {
                    d = d.note(format!(
                        "relative paths start at the graph's folder, {}",
                        dir.display()
                    ));
                }
                self.err(d.note("image() reads PNG (8 or 16 bits) and OpenEXR files"));
                self.out.images.push(image);
                None
            }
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
        if let Some(&fi) = self.fn_names.get(&func.name)
            && self.fns[fi].stmt < self.current
        {
            return self.call_fn(fi, func, args, span);
        }
        if let Some(&at) = self.fn_stmts.get(&func.name) {
            // A `fn` not checked yet: this one (recursion) or a later one.
            let d = if at == self.current {
                Diagnostic::error("E0223", format!("fn `{}` cannot call itself", func.name))
                    .at(func.span, "recursive call")
                    .note("a fn is inlined at each call, so recursion would never end")
            } else if at > self.current {
                let def = self.all_defs.get(&func.name).map_or(func.span, |d| d.1);
                Diagnostic::error(
                    "E0201",
                    format!("`{}` is used before it is defined", func.name),
                )
                .at(func.span, "used here")
                .with(def, "defined later here")
                .note("names must be defined before they are used")
            } else {
                // An earlier `fn` that failed to register (E0207/E0222):
                // already reported.
                return self.check_args_only(args, span);
            };
            self.err(d);
            return self.check_args_only(args, span);
        }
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
            return self.check_args_only(args, span);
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

    /// Still check a failed call's arguments for errors.
    fn check_args_only(&mut self, args: &[Arg], span: Span) -> TExpr {
        for a in args {
            if !matches!(a.value.kind, ExprKind::Stops(_)) {
                self.expr(&a.value);
            }
        }
        TExpr::error(span)
    }

    /// Type of an expression without reporting diagnostics (for overload resolution).
    fn peek_type(&mut self, e: &Expr) -> Option<Type> {
        let n = self.diags.len();
        let t = self.expr(e);
        self.diags.truncate(n);
        if t.is_error() { None } else { Some(t.ty) }
    }

    /// Bind `args` to the parameters `names` of function `fname` (positional,
    /// then named), reporting E0203–E0206 and E0210. `required[i]` says
    /// whether parameter `i` has no default. Returns one slot per parameter
    /// and whether binding succeeded.
    #[allow(clippy::too_many_arguments)]
    fn slots<'e>(
        &mut self,
        fname: &str,
        names: &[&str],
        required: &[bool],
        signature: &str,
        func: &Ident,
        args: &'e [Arg],
        span: Span,
    ) -> (Vec<Option<&'e Arg>>, bool) {
        let np = names.len();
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
                                format!("too many arguments for `{}`", fname),
                            )
                            .at(a.value.span, "unexpected argument")
                            .note(format!("signature: {}", signature)),
                        );
                        ok = false;
                        continue;
                    }
                    slots[pos] = Some(a);
                    pos += 1;
                }
                Some(n) => {
                    seen_named = true;
                    match names.iter().position(|p| *p == n.name) {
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
                                format!("unknown argument `{}` for `{}`", n.name, fname),
                            );
                            d = match suggest(&n.name, names.iter().copied()) {
                                Some(s) => d.at(n.span, format!("did you mean `{s}`?")),
                                None => d
                                    .at(n.span, "unknown argument")
                                    .note(format!("signature: {}", signature)),
                            };
                            self.err(d);
                            ok = false;
                        }
                    }
                }
            }
        }
        for (i, p) in names.iter().enumerate() {
            if slots[i].is_none() && required[i] {
                self.err(
                    Diagnostic::error("E0204", format!("missing argument `{}` for `{}`", p, fname))
                        .at(func.span.to(span), format!("`{p}` is required"))
                        .note(format!("signature: {}", signature)),
                );
                ok = false;
            }
        }
        (slots, ok)
    }

    fn bind(&mut self, b: &'static Builtin, func: &Ident, args: &[Arg], span: Span) -> TExpr {
        let np = b.params.len();
        let names: Vec<&str> = b.params.iter().map(|p| p.name).collect();
        let required: Vec<bool> = b
            .params
            .iter()
            .map(|p| matches!(p.default, Dflt::Required))
            .collect();
        let sig = b.signature();
        let (slots, mut ok) = self.slots(b.name, &names, &required, &sig, func, args, span);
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
        let mut args: Vec<TArg> = targs.into_iter().map(|a| a.unwrap()).collect();
        // A path argument names an image input: read it now, so a missing
        // file is reported on its string.
        if let Some(k) = args.iter().position(|a| matches!(a, TArg::Path(..))) {
            let space = b
                .params
                .iter()
                .position(|p| p.name == "space")
                .and_then(|s| match args[s] {
                    TArg::Enum("srgb", _) => Some(ColorSpace::Srgb),
                    TArg::Enum("linear", _) => Some(ColorSpace::Linear),
                    _ => None,
                });
            let TArg::Path(text, pspan) = &args[k] else {
                unreachable!()
            };
            match self.image(&text.clone(), *pspan, space) {
                Some(i) => args[k] = TArg::Image(i),
                None => return TExpr::error(span),
            }
        }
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
        match (p.kind, &e.kind) {
            (Kind::Path(_), ExprKind::Str(s)) => return Some(TArg::Path(s.clone(), e.span)),
            (Kind::HexStr, ExprKind::Str(s)) => {
                return match crate::lexer::parse_color(s.trim()) {
                    Some(c) => {
                        let lin = [
                            crate::lexer::srgb_to_linear(c[0]),
                            crate::lexer::srgb_to_linear(c[1]),
                            crate::lexer::srgb_to_linear(c[2]),
                            c[3],
                        ];
                        Some(TArg::Hex(lin, e.span))
                    }
                    None => {
                        self.err(
                            Diagnostic::error(
                                "E0311",
                                format!("`{}` of `{}` is not a colour", p.name, b.name),
                            )
                            .at(e.span, "expected a colour literal, such as \"#ff8800\""),
                        );
                        None
                    }
                };
            }
            (Kind::HexStr, _) => {
                self.err(
                    Diagnostic::error(
                        "E0311",
                        format!("`{}` of `{}` must be a string", p.name, b.name),
                    )
                    .at(
                        e.span,
                        "expected a colour literal string, such as \"#ff8800\"",
                    ),
                );
                return None;
            }
            (Kind::Path(_), _) => {
                self.err(
                    Diagnostic::error(
                        "E0311",
                        format!("`{}` of `{}` must be a string", p.name, b.name),
                    )
                    .at(e.span, "expected a file path, such as \"rock.png\""),
                );
                return None;
            }
            (_, ExprKind::Str(_)) => {
                self.err(
                    Diagnostic::error(
                        "E0311",
                        format!(
                            "expected `{}` for `{}` of `{}`, found a string",
                            kind_name(p.kind),
                            p.name,
                            b.name
                        ),
                    )
                    .at(e.span, "a string is not a value"),
                );
                return None;
            }
            _ => {}
        }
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
                    // In a `fn` definition, parameters are not constant yet:
                    // each call checks constness against its arguments (docs/reference/language.md).
                    Kind::ConstInt | Kind::ConstFloat | Kind::Freq
                        if self.defining > 0 && t.konst.is_none() => {}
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

/// `fn ring(p: vec2, r: float, w: float = 0.01) -> sdf`, for notes. A
/// default that is not a literal or a name is shown as `…`.
pub fn fn_signature(name: &str, def: &FnDef) -> String {
    let lit = |e: &Expr| match &e.kind {
        ExprKind::Number { value, is_int } => Some(number_text(*value, *is_int)),
        ExprKind::Neg(x) => match &x.kind {
            ExprKind::Number { value, is_int } => {
                Some(format!("-{}", number_text(*value, *is_int)))
            }
            _ => None,
        },
        ExprKind::Name(id) => Some(id.name.clone()),
        _ => None,
    };
    let params: Vec<String> = def
        .params
        .iter()
        .map(|p| {
            let mut s = p.name.name.clone();
            if let Some(t) = &p.ty {
                s += &format!(": {}", t.name);
            }
            if let Some(d) = &p.default {
                s += &format!(" = {}", lit(d).unwrap_or_else(|| "…".into()));
            }
            s
        })
        .collect();
    format!("fn {name}({}) -> {}", params.join(", "), def.ret.name)
}

fn number_text(v: f64, is_int: bool) -> String {
    let s = format!("{v}");
    if is_int || s.contains(['.', 'e', 'i', 'N']) {
        s
    } else {
        s + ".0"
    }
}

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
        Kind::Enum(_) | Kind::Stops | Kind::Path(_) | Kind::HexStr => false,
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
        Kind::Path(_) | Kind::HexStr => "string",
    }
}
