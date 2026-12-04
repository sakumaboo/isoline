//! Call nodes and expression nodes (#85, docs/guides/editor.md): the
//! signatures their rows come from, and the text edits that wire, unplug and
//! set one row.
//!
//! A **call node** is a `let` whose value is one builtin or `fn` call:
//! `let h = mix(cells, 1.0, add)`, or a single pipe, `x |> smoothstep(0.0,
//! 0.6)`, whose receiver is the first argument. It has one input row per
//! parameter of the callee ([`params`]), in signature order. Each row is
//! bound to one argument ([`bind`]) or to none (the parameter's default).
//!
//! - **set** a row ([`set_arg`]): its argument's value is rewritten by span;
//!   an omitted argument is added as a named one (`freq=8`), after the last
//!   argument (`f(a)` → `f(a, freq=8)`, `x |> fill` → `x |> fill(w=0.1)`).
//! - **remove** a row's argument ([`set_arg`] with `None`): it is cut with
//!   its comma; a positional argument after it becomes named, so every other
//!   argument keeps its parameter (`f(a, b, c)` without `b` → `f(a,
//!   c=c)`). A piped value can't be removed.
//! - **connect** a source into a row ([`connect`]): set it to the source's
//!   name, hoisting the source above the node when it is defined after it
//!   ([`crate::ports::hoist`]); [`try_connect`] also checks the edit.
//! - **disconnect** a row ([`revert`], [`disconnect`]), by the #11 rules: the
//!   literal the wire replaced this session, else a param's value, else the
//!   parameter's default (the argument is removed), else the zero of its
//!   type.
//!
//! An **expression node** is any other `let`. It has one input row per term
//! of its value, in source order ([`terms`], #179): each use of a name (`a`,
//! `b.out`; `x * x` has two rows, #180), and each literal operand of its
//! operator tree ([`operands`], #94). Connecting a source into a row
//! replaces only that term ([`connect_term`]); unwiring a name row turns
//! only that use into a literal ([`crate::refactor::unplug_one`]): the one
//! a wire into it replaced, else the zero of its type. A widget edit
//! rewrites a literal ([`set_term`]). No edit moves or merges other rows.
//!
//! Every function returns the whole new text, formatted when the old text
//! was `fmt`-clean ([`crate::ports::finish`]); the app records it as one
//! undo step.

use isoline_core::Type;
use isoline_lang::Compiled;
use isoline_lang::ast::{Arg, CallStyle, Expr, ExprKind, File, Stmt, StmtKind};
use isoline_lang::builtins::{self, Dflt, Kind};

use crate::ports::{Rewrite, Source, finish};
use crate::wiring::Edit;

/// A parameter of a call node's callee.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    /// `None` for a generic (`T`) parameter, an enum or gradient stops.
    pub ty: Option<Type>,
    /// The default as source text (`4`, `uv`, `perlin`); `None` when the
    /// parameter is required.
    pub default: Option<String>,
    /// An enum parameter's choices (`perlin`, `value`, …).
    pub options: &'static [&'static str],
    /// A path parameter's file extensions (#99).
    pub exts: Option<&'static [&'static str]>,
    /// A required shape (or field) input's expression placeholder
    /// ([`crate::palette::stand_in`]): an argument with exactly this text
    /// is an empty port (#191).
    pub placeholder: Option<&'static str>,
}

/// The type a builtin parameter of kind `k` shows on its port.
fn kind_type(k: Kind) -> Option<Type> {
    Some(match k {
        Kind::Float | Kind::ConstFloat | Kind::Freq | Kind::FloatField => Type::Float,
        Kind::Vec2 => Type::Vec2,
        Kind::Vec3 => Type::Vec3,
        Kind::Vec4 => Type::Vec4,
        Kind::Color => Type::Color,
        Kind::Sdf | Kind::SdfField => Type::Sdf,
        Kind::ConstInt => Type::Int,
        Kind::Generic
        | Kind::Field
        | Kind::Enum(_)
        | Kind::Stops
        | Kind::Path(_)
        | Kind::HexStr => {
            return None;
        }
    })
}

fn builtin_params(b: &builtins::Builtin) -> Vec<Param> {
    b.params
        .iter()
        .map(|p| Param {
            name: p.name.to_string(),
            ty: kind_type(p.kind),
            default: match p.default {
                Dflt::Required => None,
                Dflt::Num(v) => Some(crate::palette::number(v, p.kind)),
                Dflt::Uv => Some("uv".into()),
                Dflt::Enum(s) => Some(s.into()),
            },
            options: match p.kind {
                Kind::Enum(o) => o,
                _ => &[],
            },
            exts: match p.kind {
                Kind::Path(e) => Some(e),
                _ => None,
            },
            placeholder: match p.default {
                Dflt::Required => crate::palette::stand_in(p.kind),
                _ => None,
            },
        })
        .collect()
}

/// The parameters of `func` as called with `args`: a `fn` of `file` (parsed
/// from `src`), else the first overload of the builtin that the arguments
/// fit, all required parameters given (else the first they bind to at all).
/// `None` for an unknown function or arguments that fit no overload.
pub fn params(file: &File, src: &str, func: &str, args: &[Arg]) -> Option<Vec<Param>> {
    if let Some(f) = file
        .stmts
        .iter()
        .find(|s| s.kind == StmtKind::Fn && s.name.name == func)
    {
        let def = f.func.as_deref()?;
        let ps: Vec<Param> = def
            .params
            .iter()
            .map(|p| Param {
                name: p.name.name.clone(),
                ty: p.ty.as_ref().and_then(|t| Type::from_name(&t.name)),
                default: p
                    .default
                    .as_ref()
                    .and_then(|d| src.get(d.span.range()))
                    .map(|t| t.trim().to_string()),
                options: &[],
                exts: None,
                // `fn_args` gives a required `sdf` parameter the shape
                // placeholder too.
                placeholder: (p.default.is_none()
                    && p.ty.as_ref().and_then(|t| Type::from_name(&t.name)) == Some(Type::Sdf))
                .then_some(crate::palette::SDF_PLACEHOLDER),
            })
            .collect();
        return bind(&ps, args).map(|_| ps);
    }
    let fits: Vec<Vec<Param>> = builtins::lookup(func)
        .into_iter()
        .map(builtin_params)
        .filter(|ps| bind(ps, args).is_some())
        .collect();
    let complete = fits.iter().position(|ps| {
        let b = bind(ps, args).unwrap_or_default();
        ps.iter()
            .zip(&b)
            .all(|(p, a)| p.default.is_some() || a.is_some())
    });
    let i = complete.unwrap_or(0);
    fits.into_iter().nth(i)
}

/// Which argument each parameter takes, by index into `args`: positional
/// arguments fill the parameters in order, named ones by name. `None` when
/// the arguments don't fit (too many, an unknown or repeated name).
pub fn bind(params: &[Param], args: &[Arg]) -> Option<Vec<Option<usize>>> {
    let mut slots = vec![None; params.len()];
    let mut next = 0;
    for (a, arg) in args.iter().enumerate() {
        let k = match &arg.name {
            Some(n) => params.iter().position(|p| p.name == n.name)?,
            None => {
                let k = next;
                next += 1;
                k
            }
        };
        let slot = slots.get_mut(k)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(a);
    }
    Some(slots)
}

/// The call a call node is built from: the value of a `let` when it is one
/// plain call or a single pipe. A pipe chain (`a |> f |> g`) and a method
/// call are expressions.
pub fn call_of(s: &Stmt) -> Option<&Expr> {
    if s.kind != StmtKind::Let {
        return None;
    }
    let ExprKind::Call { args, style, .. } = &s.value.kind else {
        return None;
    };
    match style {
        CallStyle::Plain => Some(&s.value),
        CallStyle::Pipe { .. } => {
            let piped = matches!(
                &args.first()?.value.kind,
                ExprKind::Call {
                    style: CallStyle::Pipe { .. },
                    ..
                }
            );
            (!piped).then_some(&s.value)
        }
        CallStyle::Method { .. } => None,
    }
}

/// A call, its parameters and which argument each takes.
pub type Bound<'a> = (&'a Expr, Vec<Param>, Vec<Option<usize>>);

/// The call of the call node at statement `stmt`, its parameters and which
/// argument each takes.
pub fn call_at<'a>(text: &str, file: &'a File, stmt: usize) -> Result<Bound<'a>, String> {
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    let call = call_of(s).ok_or_else(|| format!("`{}` is not a call", s.name.name))?;
    let ExprKind::Call { func, args, .. } = &call.kind else {
        unreachable!()
    };
    let ps = params(file, text, &func.name, args)
        .ok_or_else(|| format!("`{}`: unknown call", s.name.name))?;
    let slots = bind(&ps, args).ok_or("the arguments don't fit")?;
    Ok((call, ps, slots))
}

/// Where argument `a` starts: at its name when it is named.
fn arg_start(a: &Arg) -> usize {
    a.name.as_ref().map_or(a.value.span.start, |n| n.span.start) as usize
}

/// The edits that set the argument of parameter `slot` of `call` to `value`,
/// or remove it (`None`). `params` and `slots` are [`params`] and [`bind`]
/// for the call.
pub fn arg_edits(
    text: &str,
    call: &Expr,
    params: &[Param],
    slots: &[Option<usize>],
    slot: usize,
    value: Option<&str>,
) -> Result<Vec<Edit>, String> {
    let ExprKind::Call { func, args, style } = &call.kind else {
        return Err("not a call".into());
    };
    let p = params.get(slot).ok_or("no such argument")?;
    let piped = matches!(style, CallStyle::Pipe { .. });
    // The arguments written inside the parentheses.
    let first = usize::from(piped);
    let listed = args.len().saturating_sub(first);
    match (slots.get(slot).copied().flatten(), value) {
        (Some(a), Some(v)) => Ok(vec![(args[a].value.span.range(), v.to_string())]),
        (None, Some(v)) => {
            let named = format!("{}={v}", p.name);
            let end = call.span.end as usize;
            Ok(vec![match style {
                CallStyle::Pipe { parens: false } => (end..end, format!("({named})")),
                _ if listed > 0 => {
                    let at = args[args.len() - 1].value.span.end as usize;
                    (at..at, format!(", {named}"))
                }
                _ => {
                    if text.as_bytes().get(end.wrapping_sub(1)) != Some(&b')') {
                        return Err(format!("can't add an argument to `{}`", func.name));
                    }
                    (end - 1..end - 1, named)
                }
            }])
        }
        (Some(a), None) => {
            if piped && a == 0 {
                return Err(format!("{}: the piped value can't be removed", p.name));
            }
            // The parameter each argument takes, to name the positional
            // ones after the removed one.
            let param_of = |j: usize| slots.iter().position(|&s| s == Some(j));
            let rename = |j: usize| match (&args[j].name, param_of(j)) {
                (None, Some(k)) => format!("{}=", params[k].name),
                _ => String::new(),
            };
            let mut edits = Vec::new();
            let after: Vec<usize> = (a + 1..args.len()).collect();
            if a > first {
                // `, value`: from the end of the argument before it.
                let from = args[a - 1].value.span.end as usize;
                edits.push((from..args[a].value.span.end as usize, String::new()));
                for &j in &after {
                    let at = arg_start(&args[j]);
                    let r = rename(j);
                    if !r.is_empty() {
                        edits.push((at..at, r));
                    }
                }
            } else if let Some(&next) = after.first() {
                // `value, `: up to the next argument, which may need a name.
                edits.push((arg_start(&args[a])..arg_start(&args[next]), rename(next)));
                for &j in &after[1..] {
                    let at = arg_start(&args[j]);
                    let r = rename(j);
                    if !r.is_empty() {
                        edits.push((at..at, r));
                    }
                }
            } else if piped {
                // The only listed argument of a pipe: drop the parentheses.
                edits.push((
                    func.span.end as usize..call.span.end as usize,
                    String::new(),
                ));
            } else {
                edits.push((
                    arg_start(&args[a])..args[a].value.span.end as usize,
                    String::new(),
                ));
            }
            Ok(edits)
        }
        (None, None) => Ok(Vec::new()),
    }
}

/// Set (or, with `None`, remove) the argument of row `slot` of the call node
/// at statement `stmt` of `file`, parsed from `text`.
pub fn set_arg(
    text: &str,
    file: &File,
    stmt: usize,
    slot: usize,
    value: Option<&str>,
) -> Result<String, String> {
    let (call, ps, slots) = call_at(text, file, stmt)?;
    let edits = arg_edits(text, call, &ps, &slots, slot, value)?;
    Ok(finish(text, edits))
}

/// Whether `a` and `b` are the same literal: equal text, or equal numbers
/// (`4` and `4.0`).
fn same_literal(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    a == b
        || matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(x), Ok(y)) if x == y)
        || matches!(
            (crate::literal::Hex::parse(a), crate::literal::Hex::parse(b)),
            (Some(x), Some(y)) if x.rgba == y.rgba
        )
}

/// A value widget on row `slot` changed to `lit`: the argument is written,
/// as a named argument when it was omitted, or removed when `lit` is the
/// parameter's default again (#85).
pub fn set_value(
    text: &str,
    file: &File,
    stmt: usize,
    slot: usize,
    lit: &str,
) -> Result<String, String> {
    let (call, ps, slots) = call_at(text, file, stmt)?;
    let p = ps.get(slot).ok_or("no such argument")?;
    let piped = matches!(
        call.kind,
        ExprKind::Call {
            style: CallStyle::Pipe { .. },
            ..
        }
    );
    let removable = !(piped && slots[slot] == Some(0));
    let value = match &p.default {
        Some(d) if removable && same_literal(d, lit) => None,
        _ => Some(lit),
    };
    let edits = arg_edits(text, call, &ps, &slots, slot, value)?;
    Ok(finish(text, edits))
}

/// Wire `src` into row `slot` of the call node at statement `to`: its
/// argument becomes `src`'s name. A source defined after the node moves up
/// above it ([`crate::ports::hoist`]).
pub fn connect(
    text: &str,
    file: &File,
    src: &Source,
    to: usize,
    slot: usize,
) -> Result<Rewrite, String> {
    let (call, ps, slots) = call_at(text, file, to)?;
    let p = ps.get(slot).ok_or("no such argument")?;
    let label = format!("{}.{}", file.stmts[to].name.name, p.name);
    let with = src.text();
    let current = slots[slot].map(|a| {
        let ExprKind::Call { args, .. } = &call.kind else {
            unreachable!()
        };
        &args[a].value
    });
    if current.and_then(|v| text.get(v.span.range())) == Some(with.as_str()) {
        return Err(format!("{label} already takes {with}"));
    }
    let replaced = current
        .filter(|v| crate::ports::is_literal(v))
        .map(|v| text[v.span.range()].to_string());
    let mut edits = arg_edits(text, call, &ps, &slots, slot, Some(&with))?;
    let moved = hoist(text, file, &src.name, to, &mut edits)?;
    Ok(Rewrite {
        text: finish(text, edits),
        moved,
        replaced,
    })
}

/// Hoist the statement defining `name` above statement `to` when it comes
/// after it, adding the edits; what moved, if anything.
fn hoist(
    text: &str,
    file: &File,
    name: &str,
    to: usize,
    edits: &mut Vec<Edit>,
) -> Result<Option<String>, String> {
    let implicit = crate::graph::IMPLICIT.iter().any(|(n, _)| *n == name);
    let from = file
        .stmts
        .iter()
        .position(|s| !matches!(s.kind, StmtKind::Out | StmtKind::Set) && s.name.name == name);
    match from {
        None if implicit => Ok(None),
        None => Err(format!("`{name}` is not defined")),
        Some(i) if i == to => Err(format!("can't connect `{name}` to itself")),
        Some(i) if i > to => {
            let h = crate::ports::hoist(text, file, i, to)?;
            edits.extend(h.edits);
            Ok(Some(h.moved.join(", ")))
        }
        Some(_) => Ok(None),
    }
}

/// [`connect`], then [`crate::ports::check_stmt_edit`]: the edit for a drop
/// on a call row, or why it is refused.
pub fn try_connect(
    text: &str,
    compiled: &Compiled,
    src: &Source,
    to: usize,
    slot: usize,
    types: (Option<Type>, Option<Type>),
) -> Result<Rewrite, String> {
    let r = connect(text, &compiled.file, src, to, slot)?;
    let s = &compiled.file.stmts[to];
    crate::ports::check_stmt_edit(compiled, &r.text, &s.name.name, s.kind)
        .map_err(|why| refusal(src, types, &why))?;
    Ok(r)
}

fn refusal(src: &Source, types: (Option<Type>, Option<Type>), why: &str) -> String {
    match types {
        (Some(a), Some(b)) => format!("can't connect {a} → {b}"),
        _ => format!("can't connect {}: {why}", src.text()),
    }
}

/// What a disconnected call row reverts to.
#[derive(Clone, Debug, PartialEq)]
pub enum Revert {
    /// This literal.
    Literal(String),
    /// The argument is removed: the parameter's default applies.
    Default,
}

/// What row `slot` of the call node at statement `to` reverts to when its
/// wire is removed (#11's rules, #85): `recorded` (the literal the wire
/// replaced this session), else a param's value when the wire comes from a
/// param, else the parameter's default, else the zero of `ty`, else `0.0`.
pub fn revert(
    text: &str,
    file: &File,
    to: usize,
    slot: usize,
    ty: Option<Type>,
    recorded: Option<&str>,
) -> Result<Revert, String> {
    if let Some(r) = recorded {
        return Ok(Revert::Literal(r.to_string()));
    }
    let (call, ps, slots) = call_at(text, file, to)?;
    let ExprKind::Call { args, style, .. } = &call.kind else {
        unreachable!()
    };
    let arg = slots[slot].map(|a| &args[a].value);
    if let Some(ExprKind::Name(id)) = arg.map(|v| &v.kind)
        && let Some(p) = file.stmts[..to]
            .iter()
            .find(|s| s.kind == StmtKind::Param && s.name.name == id.name)
    {
        return Ok(Revert::Literal(
            text[p.value.span.range()].trim().to_string(),
        ));
    }
    let piped = matches!(style, CallStyle::Pipe { .. }) && slots[slot] == Some(0);
    match &ps[slot].default {
        Some(_) if !piped => Ok(Revert::Default),
        Some(d) => Ok(Revert::Literal(d.clone())),
        None => Ok(Revert::Literal(
            crate::ports::zero(ty.or(ps[slot].ty))
                .unwrap_or("0.0")
                .to_string(),
        )),
    }
}

/// Remove the wire into row `slot` of the call node at statement `to`: its
/// argument becomes `revert`'s literal, or is removed.
pub fn disconnect(
    text: &str,
    file: &File,
    to: usize,
    slot: usize,
    revert: &Revert,
) -> Result<String, String> {
    match revert {
        Revert::Literal(l) => set_arg(text, file, to, slot, Some(l)),
        Revert::Default => set_arg(text, file, to, slot, None),
    }
}

/// The span of the argument of row `slot` of the call node at `stmt`, if it
/// has one.
pub fn arg_span(text: &str, file: &File, stmt: usize, slot: usize) -> Option<isoline_lang::Span> {
    let (call, _, slots) = call_at(text, file, stmt).ok()?;
    let ExprKind::Call { args, .. } = &call.kind else {
        return None;
    };
    Some(args[slots.get(slot).copied()??].value.span)
}

// ---- expression nodes -----------------------------------------------------

/// One input row of an expression node (#179, #180): a use of a name, or a
/// literal operand. Two uses of one name are two rows.
#[derive(Clone, Copy, Debug)]
pub enum Term<'a> {
    /// A reference to `name`, or to `name.output` when the name's block
    /// lists that output; `at` is the whole reference.
    Read {
        name: &'a str,
        output: Option<&'a str>,
        at: isoline_lang::Span,
    },
    /// Literal operand `k` ([`operands`]).
    Lit(usize, Operand<'a>),
}

impl Term<'_> {
    /// Where the row's text starts, for source order.
    fn start(&self) -> usize {
        match self {
            Term::Read { at, .. } => at.start as usize,
            Term::Lit(_, op) => op.neg.unwrap_or(op.lit.span).start as usize,
        }
    }
}

/// The rows of expression `e`, in source order (#179): every reference it
/// reads (`outputs(block)` lists the outputs `block.output` may name) and
/// every literal operand of its operator tree ([`operands`]), left to
/// right. Each use is its own row, so `x * x` has two (#180).
pub fn terms<'a>(e: &'a Expr, outputs: &dyn Fn(&str) -> Vec<String>) -> Vec<Term<'a>> {
    /// `tree` is `Some` inside the operator tree, holding the span of a
    /// unary minus directly around `e`.
    fn walk<'a>(
        e: &'a Expr,
        tree: Option<Option<isoline_lang::Span>>,
        outputs: &dyn Fn(&str) -> Vec<String>,
        out: &mut Vec<Term<'a>>,
        lits: &mut usize,
    ) {
        let inner = tree.map(|_| None);
        match &e.kind {
            _ if tree.is_some() && is_operand_literal(e) => {
                let neg = tree.flatten();
                out.push(Term::Lit(*lits, Operand { lit: e, neg }));
                *lits += 1;
            }
            ExprKind::Name(id) => out.push(Term::Read {
                name: &id.name,
                output: None,
                at: e.span,
            }),
            ExprKind::Call {
                func,
                args,
                style: CallStyle::Method { parens: false },
            } if args.len() == 1
                && matches!(&args[0].value.kind, ExprKind::Name(r)
                    if outputs(&r.name).contains(&func.name)) =>
            {
                let ExprKind::Name(r) = &args[0].value.kind else {
                    unreachable!()
                };
                out.push(Term::Read {
                    name: &r.name,
                    output: Some(&func.name),
                    at: e.span,
                });
            }
            ExprKind::Call { args, .. } => {
                for a in args {
                    walk(&a.value, None, outputs, out, lits);
                }
            }
            ExprKind::Neg(x) => walk(x, tree.map(|_| Some(e.span)), outputs, out, lits),
            ExprKind::Paren(x) => walk(x, inner, outputs, out, lits),
            ExprKind::Swizzle { base, .. } => walk(base, None, outputs, out, lits),
            ExprKind::Binary { lhs, rhs, .. } => {
                walk(lhs, inner, outputs, out, lits);
                walk(rhs, inner, outputs, out, lits);
            }
            ExprKind::Stops(s) => {
                for (a, b) in s {
                    walk(a, None, outputs, out, lits);
                    walk(b, None, outputs, out, lits);
                }
            }
            _ => {}
        }
    }
    let (mut out, mut lits) = (Vec::new(), 0);
    walk(e, Some(None), outputs, &mut out, &mut lits);
    out.sort_by_key(Term::start);
    out
}

/// The rows of the expression `let` at statement `stmt` ([`terms`]).
pub fn terms_at(file: &File, stmt: usize) -> Result<Vec<Term<'_>>, String> {
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    if s.kind != StmtKind::Let || call_of(s).is_some() {
        return Err(format!("`{}` is not an expression node", s.name.name));
    }
    Ok(terms(&s.value, &|b| crate::refactor::outputs_of(file, b)))
}

/// Row `at` of the expression `let` at statement `stmt`.
fn term_at(file: &File, stmt: usize, at: usize) -> Result<Term<'_>, String> {
    terms_at(file, stmt)?
        .get(at)
        .copied()
        .ok_or_else(|| "no such input".to_string())
}

/// Wire `src` into row `at` of the expression node at statement `to`
/// (#180): only that use of a name, or that literal operand
/// ([`connect_operand`]), becomes `src`. Every other row keeps its text, so
/// the rows keep their order.
pub fn connect_term(
    text: &str,
    file: &File,
    src: &Source,
    to: usize,
    at: usize,
) -> Result<Rewrite, String> {
    let s = file.stmts.get(to).ok_or("no such statement")?;
    let (name, output, span) = match term_at(file, to, at)? {
        Term::Lit(k, _) => return connect_operand(text, file, src, to, k),
        Term::Read { name, output, at } => (name, output, at),
    };
    let read = output.map_or(name.to_string(), |o| format!("{name}.{o}"));
    let with = src.text();
    if with == read {
        return Err(format!("{}.{read} already takes {with}", s.name.name));
    }
    let r = crate::refactor::refs(file, name)
        .into_iter()
        .find(|r| r.stmt == to && span.start <= r.name.start && r.span().end <= span.end)
        .ok_or_else(|| format!("`{}` does not read {read}", s.name.name))?;
    let mut edits: Vec<Edit> = vec![(r.span().range(), crate::refactor::wrap(&with, r.ctx))];
    let moved = hoist(text, file, &src.name, to, &mut edits)?;
    Ok(Rewrite {
        text: finish(text, edits),
        moved,
        replaced: None,
    })
}

/// A value widget on row `at` of the expression node at `stmt` changed to
/// `lit`: its literal operand is rewritten ([`set_operand`]). A wired row
/// has no value.
pub fn set_term(
    text: &str,
    file: &File,
    stmt: usize,
    at: usize,
    lit: &str,
) -> Result<String, String> {
    match term_at(file, stmt, at)? {
        Term::Lit(k, _) => set_operand(text, file, stmt, k, lit),
        Term::Read { .. } => Err("a wired row has no value".into()),
    }
}

// ---- literal operands of expression nodes (#94) ---------------------------

/// A literal operand of an expression's operator tree: the literal, and the
/// span of the unary minus directly around it (`-0.5`), if any.
#[derive(Clone, Copy, Debug)]
pub struct Operand<'a> {
    pub lit: &'a Expr,
    pub neg: Option<isoline_lang::Span>,
}

impl Operand<'_> {
    /// Whether the row's value carries the unary minus: a number directly
    /// under one (`a + -0.4` shows `-0.4`, #171). Other literals (a colour,
    /// a `vec2(…)`) never do, and wiring always replaces the literal alone.
    pub fn signed(&self) -> bool {
        self.neg.is_some() && matches!(self.lit.kind, ExprKind::Number { .. })
    }

    /// The span the row's value covers: the minus and the number when
    /// [`Operand::signed`], else the literal.
    pub fn value_span(&self) -> isoline_lang::Span {
        match self.neg {
            Some(n) if self.signed() => n,
            _ => self.lit.span,
        }
    }
}

/// Whether `e` is a literal an operand row shows: a number, a colour, or a
/// `vec2`/`vec3`/`vec4` call whose arguments are all positional numbers
/// (signed or not).
pub fn is_operand_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number { .. } | ExprKind::Color(_) => true,
        ExprKind::Call {
            func,
            args,
            style: CallStyle::Plain,
        } => {
            matches!(func.name.as_str(), "vec2" | "vec3" | "vec4")
                && !args.is_empty()
                && args.iter().all(|a| {
                    a.name.is_none()
                        && match &a.value.kind {
                            ExprKind::Number { .. } => true,
                            ExprKind::Neg(x) => matches!(x.kind, ExprKind::Number { .. }),
                            _ => false,
                        }
                })
        }
        _ => false,
    }
}

/// The literal operands of `e`'s operator tree, in source order (#94,
/// docs/guides/editor.md): the walk goes through binary operators, unary
/// minus and parentheses, and a literal ([`is_operand_literal`]) it reaches
/// is an operand (under a unary minus, the literal with the minus span:
/// `-0.0` has the operand `0.0`, whose row reads `-0.0`,
/// [`Operand::value_span`]). Anything else ends the walk: names, calls (and pipes and
/// methods), swizzles and gradient stops, so the `5` in `fbm(p, 5) * 2.0`
/// is not an operand.
pub fn operands(e: &Expr) -> Vec<Operand<'_>> {
    fn walk<'a>(e: &'a Expr, neg: Option<isoline_lang::Span>, out: &mut Vec<Operand<'a>>) {
        match &e.kind {
            _ if is_operand_literal(e) => out.push(Operand { lit: e, neg }),
            ExprKind::Neg(x) => walk(x, Some(e.span), out),
            ExprKind::Paren(x) => walk(x, None, out),
            ExprKind::Binary { lhs, rhs, .. } => {
                walk(lhs, None, out);
                walk(rhs, None, out);
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(e, None, &mut out);
    out
}

/// The label of an expression node's row `k` by its place (#187): `#1`
/// first, `#2` second, …. A literal row is labelled so, and any row may be
/// named so (`graph wire x expr.#2`). A name never starts with `#`, so the
/// label never matches a name the node reads (`b = a - 0.4` has rows `a`
/// and `#2`), and it reads as a place, not a reference.
pub fn operand_label(k: usize) -> String {
    format!("#{}", k + 1)
}

/// The type an operand row shows for `lit`.
pub fn operand_type(lit: &Expr) -> Option<Type> {
    match &lit.kind {
        ExprKind::Number { is_int: true, .. } => Some(Type::Int),
        ExprKind::Number { .. } => Some(Type::Float),
        ExprKind::Color(_) => Some(Type::Color),
        ExprKind::Call { func, .. } => Type::from_name(&func.name),
        _ => None,
    }
}

/// Operand `k` of the `let` at statement `stmt`.
fn operand_at(file: &File, stmt: usize, k: usize) -> Result<Operand<'_>, String> {
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    if s.kind != StmtKind::Let || call_of(s).is_some() {
        return Err(format!("`{}` is not an expression node", s.name.name));
    }
    operands(&s.value)
        .get(k)
        .copied()
        .ok_or_else(|| "no such operand".to_string())
}

/// The edit that writes `with` in place of operand `op`'s value
/// ([`Operand::value_span`]). The rule is the same on every drag frame
/// (#171): the operator and the sign stay where they are written, so `a - 0.4`
/// dragged to `-0.1` is `a - -0.1`, and the row then reads `-0.1`, the value
/// it wrote. Nothing is folded into the operator (`a - -0.1` never becomes
/// `a + 0.1`), so a drag across zero changes only the literal's sign.
fn operand_edit(op: &Operand<'_>, with: &str) -> Edit {
    (op.value_span().range(), with.trim().to_string())
}

/// A value widget on operand row `k` of the expression node at `stmt`
/// changed to `lit`: the literal is rewritten in place.
pub fn set_operand(
    text: &str,
    file: &File,
    stmt: usize,
    k: usize,
    lit: &str,
) -> Result<String, String> {
    let op = operand_at(file, stmt, k)?;
    Ok(finish(text, vec![operand_edit(&op, lit)]))
}

/// Wire `src` into operand row `k` of the expression node at statement `to`:
/// the literal becomes `src`'s name (`-0.0` → `-uv`). The literal replaced
/// is returned, for unwiring to put back.
pub fn connect_operand(
    text: &str,
    file: &File,
    src: &Source,
    to: usize,
    k: usize,
) -> Result<Rewrite, String> {
    let op = operand_at(file, to, k)?;
    let replaced = text[op.lit.span.range()].trim().to_string();
    let mut edits = vec![(op.lit.span.range(), src.text())];
    let moved = hoist(text, file, &src.name, to, &mut edits)?;
    Ok(Rewrite {
        text: finish(text, edits),
        moved,
        replaced: Some(replaced),
    })
}

// ---- rows of any node -------------------------------------------------------

/// An input row of a node with rows, for wiring (#11, #85).
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// Input `k` of a block.
    Block(usize),
    /// Row `k` of a call node: parameter `k` of its function.
    Arg(usize),
    /// Row `k` of an expression node: term `k` of its value in source order
    /// ([`terms`]), a use of a name or a literal operand (#179, #180).
    Expr(usize),
}

/// What input `input` of graph node `n` is, if it is a row.
pub fn row(n: &crate::graph::Node, input: usize) -> Option<Row> {
    use crate::graph::Form;
    match &n.form {
        Form::Block if input < n.inputs.len() => Some(Row::Block(input)),
        Form::Call { .. } if input < n.inputs.len() => Some(Row::Arg(input)),
        Form::Expr(rows) => rows.get(input).copied().map(Row::Expr),
        _ => None,
    }
}

/// Wire `src` into row `row` of the node at statement `to`, checked: the
/// edit, or why it is refused.
pub fn try_connect_row(
    text: &str,
    compiled: &Compiled,
    src: &Source,
    to: usize,
    row: &Row,
    types: (Option<Type>, Option<Type>),
) -> Result<Rewrite, String> {
    match row {
        Row::Block(k) => crate::ports::try_connect(text, compiled, src, to, *k, types),
        Row::Arg(k) => try_connect(text, compiled, src, to, *k, types),
        Row::Expr(at) => {
            let r = connect_term(text, &compiled.file, src, to, *at)?;
            let s = &compiled.file.stmts[to];
            crate::ports::check_stmt_edit(compiled, &r.text, &s.name.name, s.kind)
                .map_err(|why| refusal(src, types, &why))?;
            Ok(r)
        }
    }
}

/// Remove the wire from `src` into row `row` of the node at statement
/// `stmt` (#11, #56, #85): a block input or a call argument reverts (to
/// `recorded`, a param's value, the parameter's default or the zero of
/// `ty`); in an argument's expression chip or an expression node, the
/// references to `src` become a literal (`recorded`, in an expression node,
/// #94). Returns the new text and what the row now reads, for the status
/// line.
pub fn disconnect_row(
    text: &str,
    compiled: &Compiled,
    stmt: usize,
    row: &Row,
    src: &Source,
    ty: Option<Type>,
    recorded: Option<&str>,
) -> Result<(String, String), String> {
    let file = &compiled.file;
    match row {
        Row::Block(k) => {
            let default = crate::ports::default_for(text, file, stmt, *k, ty, recorded);
            let note = default
                .as_ref()
                .map_or_else(|| "now unconnected".to_string(), |d| format!("= {d}"));
            let t = crate::ports::disconnect(text, file, stmt, *k, default.as_deref())?;
            Ok((t, note))
        }
        Row::Arg(k) => {
            let span = arg_span(text, file, stmt, *k);
            let whole = span.and_then(|s| text.get(s.range())) == Some(src.text().as_str());
            if let Some(s) = span.filter(|_| !whole) {
                let u = crate::refactor::unplug_in(
                    text,
                    compiled,
                    stmt,
                    &src.name,
                    src.output.as_deref(),
                    Some(s),
                )?;
                return Ok((u.text, format!("= {}", u.literal)));
            }
            let r = revert(text, file, stmt, *k, ty, recorded)?;
            let note = match &r {
                Revert::Literal(l) => format!("= {l}"),
                Revert::Default => "default".to_string(),
            };
            Ok((disconnect(text, file, stmt, *k, &r)?, note))
        }
        // An expression row (#180): that one use becomes the literal a wire
        // into the row replaced this session (#94), else the zero of the
        // source's type. The other rows, even other uses of the same name,
        // are untouched.
        Row::Expr(at) => match term_at(file, stmt, *at)? {
            Term::Read { name, output, at } => {
                let u =
                    crate::refactor::unplug_one(text, compiled, stmt, name, output, at, recorded)?;
                Ok((u.text, format!("= {}", u.literal)))
            }
            Term::Lit(..) => Err("a value row has no wire".into()),
        },
    }
}

/// Move the wire from `src` off row `old.1` of the node at statement
/// `old.0` onto row `row` of the node at statement `to`, as one rewrite:
/// connect ([`try_connect_row`]), then disconnect the old row
/// ([`disconnect_row`]; `old_ty` and `recorded` are for it).
#[allow(clippy::too_many_arguments)]
pub fn rewire_row(
    text: &str,
    compiled: &Compiled,
    src: &Source,
    old: (usize, &Row),
    to: usize,
    row: &Row,
    types: (Option<Type>, Option<Type>),
    (old_ty, recorded): (Option<Type>, Option<&str>),
) -> Result<Rewrite, String> {
    if let (Row::Block(a), Row::Block(b)) = (old.1, row) {
        let old = (old.0, *a);
        return crate::ports::rewire(text, compiled, src, old, to, *b, types, (old_ty, recorded));
    }
    if old.0 == to && old.1 == row {
        return Err("the wire is already there".into());
    }
    let was = compiled.file.stmts.get(old.0).ok_or("no such statement")?;
    let (name, kind) = (was.name.name.clone(), was.kind);
    let r = try_connect_row(text, compiled, src, to, row, types)?;
    // Connecting may have moved statements: find the old one by name.
    let c = crate::refactor::compile(&r.text);
    let at = c
        .file
        .stmts
        .iter()
        .position(|s| s.kind == kind && s.name.name == name)
        .ok_or("the old node is gone")?;
    let (t, _) = disconnect_row(&r.text, &c, at, old.1, src, old_ty, recorded)?;
    Ok(Rewrite {
        text: t,
        moved: r.moved,
        replaced: r.replaced,
    })
}

// ---- the expression palette -------------------------------------------------

/// The palette's expression presets (#85): name and the value they insert,
/// with `0.0` placeholders so it compiles.
pub const PRESETS: [(&str, &str); 10] = [
    ("expression", "0.0"),
    ("add", "0.0 + 0.0"),
    ("subtract", "0.0 - 0.0"),
    ("multiply", "0.0 * 0.0"),
    ("divide", "0.0 / 1.0"),
    ("mod", "0.0 % 1.0"),
    ("negate", "-0.0"),
    ("min", "min(0.0, 0.0)"),
    ("max", "max(0.0, 0.0)"),
    ("mix", "mix(0.0, 1.0, 0.5)"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refactor::compile;

    fn stmt(file: &File, name: &str) -> usize {
        file.stmts
            .iter()
            .position(|s| s.name.name == name && s.kind != StmtKind::Out)
            .unwrap()
    }

    /// `src` with the argument of row `slot` of `let name` set or removed.
    fn set(src: &str, name: &str, slot: usize, value: Option<&str>) -> String {
        let c = compile(src);
        set_arg(src, &c.file, stmt(&c.file, name), slot, value).unwrap()
    }

    /// The edit compiles cleanly and formats stably.
    fn sound(after: &str) {
        let c = compile(after);
        assert!(!c.has_errors(), "{after}\n{:?}", c.diagnostics);
        let f = isoline_lang::fmt::format(after).expect("formats");
        assert_eq!(f, after, "not fmt-stable");
    }

    const SRC: &str = "\
param k = 3
let cells = worley(uv, freq=4)
let add = fbm(uv)
let height = mix(cells, 1.0, add)
let soft = cells |> smoothstep(0.0, 0.6)
let ring = circle(uv - 0.5, 0.3)
let edge = ring |> fill
let chain = cells |> smoothstep(0.0, 0.6) |> invert
let n = fbm(uv, freq=k, octaves=3)
out o = height + soft + edge + chain + n
";

    #[test]
    fn source_is_fmt_clean() {
        sound(SRC);
    }

    #[test]
    fn signatures_and_binding() {
        let c = compile(SRC);
        let s = &c.file.stmts[stmt(&c.file, "n")];
        let ExprKind::Call { func, args, .. } = &call_of(s).unwrap().kind else {
            panic!()
        };
        let ps = params(&c.file, SRC, &func.name, args).unwrap();
        let names: Vec<&str> = ps.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(&names[..3], ["p", "freq", "octaves"]);
        assert_eq!(ps[0].default.as_deref(), Some("uv"));
        assert_eq!(ps[1].ty, Some(Type::Float));
        let b = bind(&ps, args).unwrap();
        assert_eq!(&b[..3], [Some(0), Some(1), Some(2)]);
        assert!(b[3..].iter().all(Option::is_none));
        // Pipes are calls whose first argument is the piped value; a chain
        // of pipes is not.
        assert!(call_of(&c.file.stmts[stmt(&c.file, "soft")]).is_some());
        assert!(call_of(&c.file.stmts[stmt(&c.file, "edge")]).is_some());
        assert!(call_of(&c.file.stmts[stmt(&c.file, "chain")]).is_none());
        // An enum parameter lists its choices.
        let ps = params(&c.file, SRC, "fbm", &[]).unwrap();
        let basis = ps.iter().find(|p| p.name == "basis").unwrap();
        assert!(basis.options.contains(&"perlin"));
        assert_eq!(basis.default.as_deref(), Some("perlin"));
    }

    /// #178: a shape's `center` row shows its default as a `vec2`, so the
    /// node has a vector widget for it; setting it adds it by name, and
    /// removing it leaves the shape at its origin.
    #[test]
    fn center_row_is_a_vec2_widget() {
        let src = "let c = circle(uv, 0.2)\nout o = c\n";
        let ps = params(&compile(src).file, src, "circle", &[]).unwrap();
        let center = ps.iter().find(|p| p.name == "center").unwrap();
        assert_eq!(center.ty, Some(Type::Vec2));
        assert_eq!(center.default.as_deref(), Some("vec2(0.0, 0.0)"));
        assert!(matches!(
            crate::literal::parse(center.default.as_deref().unwrap(), center.ty),
            Some(crate::literal::Lit::Vec(2, _))
        ));
        let moved = set(src, "c", 2, Some("vec2(0.5, 0.5)"));
        assert_eq!(
            moved,
            "let c = circle(uv, 0.2, center=vec2(0.5, 0.5))\nout o = c\n"
        );
        sound(&moved);
        assert_eq!(set(&moved, "c", 2, None), src);
        // `box`'s `size` shows as a vector too.
        let ps = params(&compile(src).file, src, "box", &[]).unwrap();
        assert_eq!(ps[1].default.as_deref(), Some("vec2(0.5, 0.5)"));
    }

    #[test]
    fn rewrite_positional_named_and_piped_arguments() {
        // A positional argument, in place.
        let t = set(SRC, "height", 1, Some("0.25"));
        assert!(t.contains("let height = mix(cells, 0.25, add)"), "{t}");
        sound(&t);
        // A named one.
        let t = set(SRC, "n", 1, Some("8"));
        assert!(t.contains("fbm(uv, freq=8, octaves=3)"), "{t}");
        sound(&t);
        // An omitted one is added by name.
        let t = set(SRC, "add", 1, Some("8"));
        assert!(t.contains("let add = fbm(uv, freq=8)"), "{t}");
        sound(&t);
        // Under a pipe the receiver is argument 0; the rest shift by one.
        let t = set(SRC, "soft", 2, Some("0.9"));
        assert!(t.contains("cells |> smoothstep(0.0, 0.9)"), "{t}");
        let t = set(SRC, "soft", 0, Some("add"));
        assert!(t.contains("add |> smoothstep(0.0, 0.6)"), "{t}");
        sound(&t);
        // A pipe without parentheses gets them.
        let c = compile(SRC);
        let i = stmt(&c.file, "edge");
        let (_, ps, _) = call_at(SRC, &c.file, i).unwrap();
        let w = ps.iter().position(|p| p.default.is_some()).unwrap();
        let t = set(SRC, "edge", w, Some("0.5"));
        assert!(
            t.contains(&format!("ring |> fill({}=0.5)", ps[w].name)),
            "{t}"
        );
        sound(&t);
    }

    #[test]
    fn removing_arguments_keeps_the_others_bound() {
        // A named argument goes with its comma.
        let t = set(SRC, "n", 2, None);
        assert!(t.contains("let n = fbm(uv, freq=k)\n"), "{t}");
        sound(&t);
        // A positional one in the middle: the ones after it get names.
        let src = "let a = fbm(uv, 8, 3)\nout o = a\n";
        let t = set(src, "a", 1, None);
        assert_eq!(t, "let a = fbm(uv, octaves=3)\nout o = a\n");
        sound(&t);
        // The first one.
        let t = set(src, "a", 0, None);
        assert_eq!(t, "let a = fbm(freq=8, octaves=3)\nout o = a\n");
        sound(&t);
        // The only listed argument of a pipe: its parentheses go too.
        let src = "let a = circle(uv)\nlet b = a |> fill(0.5)\nout o = b\n";
        let t = set(src, "b", 1, None);
        assert_eq!(t, "let a = circle(uv)\nlet b = a |> fill\nout o = b\n");
        sound(&t);
        // The piped value itself can't go.
        let c = compile(src);
        assert!(set_arg(src, &c.file, 1, 0, None).is_err());
        // Removing an omitted argument changes nothing.
        assert_eq!(set(SRC, "add", 1, None), SRC);
    }

    #[test]
    fn values_equal_to_the_default_remove_the_argument() {
        let c = compile(SRC);
        let i = stmt(&c.file, "n");
        // `freq` defaults to 4: setting it to 4.0 removes it.
        let t = set_value(SRC, &c.file, i, 1, "4.0").unwrap();
        assert!(t.contains("let n = fbm(uv, octaves=3)"), "{t}");
        sound(&t);
        // Anything else writes it; an omitted one is added by name.
        let t = set_value(SRC, &c.file, i, 1, "6").unwrap();
        assert!(t.contains("fbm(uv, freq=6, octaves=3)"), "{t}");
        let j = stmt(&c.file, "add");
        let t = set_value(SRC, &c.file, j, 1, "6").unwrap();
        assert!(t.contains("let add = fbm(uv, freq=6)"), "{t}");
        sound(&t);
        // An enum: the default removes it, another choice is written.
        let ps = params(&c.file, SRC, "fbm", &[]).unwrap();
        let basis = ps.iter().position(|p| p.name == "basis").unwrap();
        let t = set_value(SRC, &c.file, j, basis, "simplex").unwrap();
        assert!(t.contains("let add = fbm(uv, basis=simplex)"), "{t}");
        sound(&t);
        let c2 = compile(&t);
        let back = set_value(&t, &c2.file, j, basis, "perlin").unwrap();
        assert_eq!(back, SRC);
    }

    #[test]
    fn connect_and_disconnect_rows() {
        let c = compile(SRC);
        let h = stmt(&c.file, "height");
        let src = Source {
            name: "k".into(),
            output: None,
        };
        // Wiring a param into `b` replaces the literal and records it.
        let r = try_connect(SRC, &c, &src, h, 1, (None, None)).unwrap();
        assert!(r.text.contains("mix(cells, k, add)"), "{}", r.text);
        assert_eq!(r.replaced.as_deref(), Some("1.0"));
        sound(&r.text);
        // Unplugging puts the recorded literal back...
        let c2 = compile(&r.text);
        let rv = revert(&r.text, &c2.file, h, 1, None, Some("1.0")).unwrap();
        assert_eq!(rv, Revert::Literal("1.0".into()));
        assert_eq!(disconnect(&r.text, &c2.file, h, 1, &rv).unwrap(), SRC);
        // ...without a record, a param's value.
        let rv = revert(&r.text, &c2.file, h, 1, None, None).unwrap();
        assert_eq!(rv, Revert::Literal("3".into()));
        // An argument with a default is removed; a required one gets zero.
        let n = stmt(&c.file, "n");
        let rv = revert(SRC, &c.file, n, 2, None, None).unwrap();
        assert_eq!(rv, Revert::Default);
        let t = disconnect(SRC, &c.file, n, 2, &rv).unwrap();
        assert!(t.contains("let n = fbm(uv, freq=k)\n"), "{t}");
        let rv = revert(SRC, &c.file, h, 0, Some(Type::Float), None).unwrap();
        assert_eq!(rv, Revert::Literal("0.0".into()));
        let t = disconnect(SRC, &c.file, h, 0, &rv).unwrap();
        assert!(t.contains("mix(0.0, 1.0, add)"), "{t}");
        sound(&t);
        // Wiring into an omitted argument adds it by name.
        let a = stmt(&c.file, "add");
        let r = try_connect(SRC, &c, &src, a, 1, (None, None)).unwrap();
        assert!(r.text.contains("let add = fbm(uv, freq=k)"), "{}", r.text);
        sound(&r.text);
        // A source defined after the node moves above it.
        let late = Source {
            name: "soft".into(),
            output: None,
        };
        let r = try_connect(SRC, &c, &late, h, 1, (None, None)).unwrap();
        assert_eq!(r.moved.as_deref(), Some("soft"));
        sound(&r.text);
        // A wire that doesn't type-check is refused.
        let bad = "let a = fbm(uv)\nlet s = circle(uv, 0.3)\nout o = a\n";
        let c = compile(bad);
        let v = Source {
            name: "uv".into(),
            output: None,
        };
        assert!(try_connect(bad, &c, &v, 1, 1, (Some(Type::Vec2), Some(Type::Float))).is_err());
    }

    #[test]
    fn expression_reads_and_rows() {
        let src = "\
block b(x: float = 1.0) -> (o: float, p: float) {
    (o: x, p: x)
}

let a = fbm(uv)
let e = (a + b.o) * a - b.p
out o = e
";
        let c = compile(src);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let mut out = Vec::new();
        let outs = |n: &str| {
            if n == "b" {
                vec!["o".to_string(), "p".to_string()]
            } else {
                Vec::new()
            }
        };
        // One row per use, in source order: `a` twice (#180).
        for t in terms(&c.file.stmts[2].value, &outs) {
            match t {
                Term::Read { name, output, .. } => out.push((name, output)),
                Term::Lit(..) => panic!("no literal operands"),
            }
        }
        let want = [("a", None), ("b", Some("o")), ("a", None), ("b", Some("p"))];
        assert_eq!(out, want);
        // Connecting into the first `a` row replaces that `a` only.
        let k = Source {
            name: "uv".into(),
            output: None,
        };
        let r = connect_term(src, &c.file, &k, 2, 0).unwrap();
        assert!(
            r.text.contains("let e = (uv + b.o) * a - b.p"),
            "{}",
            r.text
        );
        let r = connect_term(src, &c.file, &k, 2, 2).unwrap();
        assert!(
            r.text.contains("let e = (a + b.o) * uv - b.p"),
            "{}",
            r.text
        );
        // Only `b.p` changes when its row is connected.
        let a = Source {
            name: "a".into(),
            output: None,
        };
        let r = connect_term(src, &c.file, &a, 2, 3).unwrap();
        assert!(r.text.contains("let e = (a + b.o) * a - a"), "{}", r.text);
        sound(&r.text);
        // A row already wired to the source is refused.
        assert!(connect_term(src, &c.file, &a, 2, 0).is_err());
    }

    /// The rows of the expression node `name` in `src`'s graph, as
    /// `label = value` for a value row and `label` for a wired one.
    fn rows_of(src: &str, name: &str) -> Vec<String> {
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        let n = g.nodes.iter().find(|n| n.name == name).unwrap();
        assert!(matches!(n.form, crate::graph::Form::Expr(_)), "{name}");
        n.inputs
            .iter()
            .map(|p| match &p.binding {
                crate::graph::Binding::Expr(v) => format!("{} = {v}", p.name),
                _ => p.name.clone(),
            })
            .collect()
    }

    const ORDER: &str = "\
let x = fbm(uv)
let y = fbm(uv * 2.0)
let lead = 1.0 - x
let trail = x - 1.0
let nested = x * (1.0 - y)
let twice = x * x
let call = mix(x, 1.0, 0.5) + 2.0 * y
let named = smoothstep(x, e1=1.0, e0=y) - y
out o = lead + trail + nested + twice + call + named
";

    #[test]
    fn rows_follow_source_order() {
        sound(ORDER);
        // #179: a literal before a reference is listed first.
        assert_eq!(rows_of(ORDER, "lead"), ["#1 = 1.0", "x"]);
        assert_eq!(rows_of(ORDER, "trail"), ["x", "#2 = 1.0"]);
        assert_eq!(rows_of(ORDER, "nested"), ["x", "#2 = 1.0", "y"]);
        // #180: two uses of one name are two rows, on load too.
        assert_eq!(rows_of(ORDER, "twice"), ["x", "x"]);
        // Literals inside a call are not rows; its references are, in place.
        assert_eq!(rows_of(ORDER, "call"), ["x", "#2 = 2.0", "y"]);
        assert_eq!(rows_of(ORDER, "named"), ["x", "y", "y"]);
        // Every row has its own edge, to its own input.
        let c = compile(ORDER);
        let g = crate::graph::build(ORDER, &c);
        let t = g.nodes.iter().position(|n| n.name == "twice").unwrap();
        let x = g.nodes.iter().position(|n| n.name == "x").unwrap();
        let mut into: Vec<(usize, usize)> = g
            .edges
            .iter()
            .filter(|e| e.to == t)
            .map(|e| (e.input, e.from))
            .collect();
        into.sort();
        assert_eq!(into, [(0, x), (1, x)]);
    }

    /// Apply wiring edit `w` to `src`, with `replaced` as the session's
    /// record, keeping what it records.
    fn wired(
        src: &str,
        w: crate::actions::Wire,
        replaced: &mut crate::actions::Replaced,
    ) -> String {
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        let r = crate::actions::wire(src, &c, &g, w, replaced).unwrap();
        replaced.extend(r.record);
        sound(&r.done.text);
        r.done.text
    }

    fn node(src: &str, name: &str) -> usize {
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        g.nodes.iter().position(|n| n.name == name).unwrap()
    }

    #[test]
    fn one_source_into_two_rows_and_back() {
        use crate::actions::{Replaced, Wire};
        let src = "let outline_1 = fbm(uv)\nlet expr = 1 - outline_1\nout o = expr\n";
        sound(src);
        assert_eq!(rows_of(src, "expr"), ["#1 = 1", "outline_1"]);
        let mut rec = Replaced::new();
        let (from, to) = (node(src, "outline_1"), node(src, "expr"));
        // #180: wiring the source into `a` too keeps two rows.
        let port = |input| Wire::Port {
            from,
            out: 0,
            to,
            input,
        };
        let both = wired(src, port(0), &mut rec);
        assert!(
            both.contains("let expr = outline_1 - outline_1\n"),
            "{both}"
        );
        assert_eq!(rows_of(&both, "expr"), ["outline_1", "outline_1"]);
        // Unwiring the first puts its literal back, leaving the second.
        let un = |input| Wire::Disconnect { node: to, input };
        let t = wired(&both, un(0), &mut rec.clone());
        assert_eq!(t, src);
        assert_eq!(rows_of(&t, "expr"), ["#1 = 1", "outline_1"]);
        // Unwiring the second leaves the first; with nothing recorded for
        // it, it becomes the zero of its type, in its place.
        let t = wired(&both, un(1), &mut rec.clone());
        assert!(t.contains("let expr = outline_1 - 0.0\n"), "{t}");
        assert_eq!(rows_of(&t, "expr"), ["outline_1", "#2 = 0.0"]);
        // Both, one after the other.
        let t = wired(&wired(&both, un(1), &mut rec.clone()), un(0), &mut rec);
        assert!(t.contains("let expr = 1 - 0.0\n"), "{t}");
        assert_eq!(rows_of(&t, "expr"), ["#1 = 1", "#2 = 0.0"]);
    }

    #[test]
    fn rows_keep_their_place_through_edits() {
        use crate::actions::{Replaced, Wire};
        let src = "\
let x = fbm(uv)
let y = fbm(uv * 3.0)
let e = 2.0 * x * (1.0 - x) + 0.5
out o = e
";
        sound(src);
        let rows = ["#1 = 2.0", "x", "#3 = 1.0", "x", "#5 = 0.5"];
        assert_eq!(rows_of(src, "e"), rows);
        let (y, e) = (node(src, "y"), node(src, "e"));
        // Wire `y` into each row in turn, then unwire it: only that row
        // changes, every row stays in its place, and the text comes back.
        for k in 0..rows.len() {
            let mut rec = Replaced::new();
            let w = Wire::Port {
                from: y,
                out: 0,
                to: e,
                input: k,
            };
            let on = wired(src, w, &mut rec);
            let mut want = rows.map(String::from).to_vec();
            want[k] = "y".into();
            assert_eq!(rows_of(&on, "e"), want, "{on}");
            let off = wired(&on, Wire::Disconnect { node: e, input: k }, &mut rec);
            if rows[k].contains('=') {
                assert_eq!(off, src, "row {k}");
            } else {
                // A name row unwired becomes a literal in its place.
                let mut want = rows.map(String::from).to_vec();
                want[k] = format!("{} = 0.0", operand_label(k));
                assert_eq!(rows_of(&off, "e"), want, "{off}");
            }
        }
        // A literal edit keeps the rows too.
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        let (_, t) = crate::actions::set_value(src, &c.file, &g.nodes[e], 2, "4.0").unwrap();
        let t = t.unwrap();
        assert!(t.contains("let e = 2.0 * x * (4.0 - x) + 0.5\n"), "{t}");
        assert_eq!(
            rows_of(&t, "e"),
            ["#1 = 2.0", "x", "#3 = 4.0", "x", "#5 = 0.5"]
        );
        // A wired row has no value to set.
        let (_, t) = crate::actions::set_value(src, &c.file, &g.nodes[e], 1, "4.0").unwrap();
        assert!(t.is_err());
        // Moving the wire from one `x` row onto a value row of the same
        // node: the value row is wired and the old row unwired, in place.
        let w = Wire::Move {
            node: e,
            input: 3,
            to: e,
            to_input: 0,
        };
        let t = wired(src, w, &mut Replaced::new());
        assert!(t.contains("let e = x * x * (1.0 - 0.0) + 0.5\n"), "{t}");
    }

    const OPS: &str = "\
let curl2 = curl(uv, freq=3)
let expr = vec2(1.0, 0.0) + vec2(0.0, 0.0)
let negate = -0.0
let multiply = curl2 * vec2(0.5, 0.5)
let mixed = fbm(uv, 5) * 2.0 - -(0.5 + #ff8800.r)
let tint = #ff8800 * 0.5
out o = expr.x + negate + multiply.y + mixed + tint.r
";

    fn ops_of(src: &str, name: &str) -> Vec<String> {
        let c = compile(src);
        let s = &c.file.stmts[stmt(&c.file, name)];
        operands(&s.value)
            .iter()
            .map(|o| src[o.lit.span.range()].to_string())
            .collect()
    }

    fn uv() -> Source {
        Source {
            name: "uv".into(),
            output: None,
        }
    }

    #[test]
    fn operands_of_the_operator_tree() {
        sound(OPS);
        assert_eq!(ops_of(OPS, "expr"), ["vec2(1.0, 0.0)", "vec2(0.0, 0.0)"]);
        // Under a unary minus, the literal itself; the row's value is the
        // number with its minus (#171).
        assert_eq!(ops_of(OPS, "negate"), ["0.0"]);
        {
            let c = compile(OPS);
            let value = |name: &str, k: usize| {
                let o = operands(&c.file.stmts[stmt(&c.file, name)].value)[k];
                OPS[o.value_span().range()].to_string()
            };
            assert_eq!(value("negate", 0), "-0.0");
            // A minus on something else is not part of a value.
            assert_eq!(value("mixed", 1), "0.5");
        }
        assert_eq!(ops_of(OPS, "multiply"), ["vec2(0.5, 0.5)"]);
        // Literals in a call (`5`) or under a swizzle (`#ff8800.r`) stay
        // hidden; those in parentheses do not.
        assert_eq!(ops_of(OPS, "mixed"), ["2.0", "0.5"]);
        assert_eq!(ops_of(OPS, "tint"), ["#ff8800", "0.5"]);
        let c = compile(OPS);
        let ty = |name: &str| {
            let s = &c.file.stmts[stmt(&c.file, name)];
            operands(&s.value)
                .iter()
                .map(|o| operand_type(o.lit))
                .collect::<Vec<_>>()
        };
        assert_eq!(ty("expr"), [Some(Type::Vec2); 2]);
        assert_eq!(ty("tint"), [Some(Type::Color), Some(Type::Float)]);
        assert_eq!(ty("mixed"), [Some(Type::Float); 2]);
        assert_eq!(ty("negate"), [Some(Type::Float)]);
        assert_eq!([0, 1, 2].map(operand_label), ["#1", "#2", "#3"]);
        assert_eq!(operand_label(27), "#28");
    }

    #[test]
    fn wiring_and_setting_operands() {
        let c = compile(OPS);
        // Wiring into an operand replaces that literal with the source.
        let r = connect_operand(OPS, &c.file, &uv(), stmt(&c.file, "expr"), 1).unwrap();
        assert!(
            r.text.contains("let expr = vec2(1.0, 0.0) + uv\n"),
            "{}",
            r.text
        );
        assert_eq!(r.replaced.as_deref(), Some("vec2(0.0, 0.0)"));
        sound(&r.text);
        // Under a unary minus the minus stays.
        let r = connect_operand(OPS, &c.file, &uv(), stmt(&c.file, "negate"), 0).unwrap();
        assert!(r.text.contains("let negate = -uv\n"), "{}", r.text);
        assert_eq!(r.replaced.as_deref(), Some("0.0"));
        sound(&r.text);
        // A source defined later moves up.
        let src = "let m = 0.5 * 2.0\nlet late = fbm(uv)\nout o = m\n";
        let c2 = compile(src);
        let late = Source {
            name: "late".into(),
            output: None,
        };
        let r = connect_operand(src, &c2.file, &late, 0, 1).unwrap();
        assert_eq!(
            r.text,
            "let late = fbm(uv)\nlet m = 0.5 * late\nout o = m\n"
        );
        assert!(r.moved.is_some());
        sound(&r.text);
        // A value edit rewrites the literal in place; a negative value under
        // a minus drops the minus instead of writing `--`.
        let t = set_operand(OPS, &c.file, stmt(&c.file, "mixed"), 0, "3.5").unwrap();
        assert!(
            t.contains("let mixed = fbm(uv, 5) * 3.5 - -(0.5 + #ff8800.r)"),
            "{t}"
        );
        sound(&t);
        let t = set_operand(OPS, &c.file, stmt(&c.file, "negate"), 0, "-0.25").unwrap();
        assert!(t.contains("let negate = -0.25\n"), "{t}");
        sound(&t);
        let t = set_operand(OPS, &c.file, stmt(&c.file, "negate"), 0, "0.25").unwrap();
        assert!(t.contains("let negate = 0.25\n"), "{t}");
        sound(&t);
        let multiply = stmt(&c.file, "multiply");
        let t = set_operand(OPS, &c.file, multiply, 0, "vec2(0.25, 1.0)").unwrap();
        assert!(t.contains("let multiply = curl2 * vec2(0.25, 1.0)"), "{t}");
        sound(&t);
        // Call nodes and missing operands are refused.
        assert!(set_operand(OPS, &c.file, stmt(&c.file, "curl2"), 0, "1.0").is_err());
        assert!(set_operand(OPS, &c.file, stmt(&c.file, "negate"), 1, "1.0").is_err());
    }

    #[test]
    fn operand_rows_wire_and_unwire_through_the_graph() {
        let c = compile(OPS);
        let g = crate::graph::build(OPS, &c);
        let n = g.nodes.iter().find(|n| n.name == "multiply").unwrap();
        // In source order: the name row, then the literal's row, labelled
        // by its place.
        let labels: Vec<&str> = n.inputs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(labels, ["curl2", "#2"]);
        assert_eq!(row(n, 1), Some(Row::Expr(1)));
        assert_eq!(n.inputs[1].ty, Some(Type::Vec2));
        assert_eq!(
            n.inputs[1].binding,
            crate::graph::Binding::Expr("vec2(0.5, 0.5)".into())
        );
        let e = g.nodes.iter().find(|n| n.name == "negate").unwrap();
        let labels: Vec<&str> = e.inputs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(labels, ["#1"]);
        // A colour operand is a row with a swatch, not a strip swatch.
        let t = g.nodes.iter().find(|n| n.name == "tint").unwrap();
        assert_eq!(t.inputs[0].ty, Some(Type::Color));
        assert!(t.swatches.is_empty());
        // Wire uv into `b`, then unwire it: the literal comes back.
        let to = stmt(&c.file, "multiply");
        let types = (Some(Type::Vec2), Some(Type::Vec2));
        let r = try_connect_row(OPS, &c, &uv(), to, &Row::Expr(1), types).unwrap();
        assert!(r.text.contains("let multiply = curl2 * uv\n"), "{}", r.text);
        sound(&r.text);
        let c2 = compile(&r.text);
        let back = Row::Expr(1);
        let lit = r.replaced.as_deref();
        let (t, note) = disconnect_row(&r.text, &c2, to, &back, &uv(), None, lit).unwrap();
        assert_eq!(t, OPS);
        assert_eq!(note, "= vec2(0.5, 0.5)");
        // With nothing recorded, the zero of the source's type.
        let (t, _) = disconnect_row(&r.text, &c2, to, &back, &uv(), None, None).unwrap();
        assert!(t.contains("let multiply = curl2 * vec2(0.0, 0.0)\n"), "{t}");
        sound(&t);
        // A value row has no wire to remove.
        assert!(disconnect_row(OPS, &c, to, &Row::Expr(1), &uv(), None, None).is_err());
    }

    #[test]
    fn presets_compile() {
        for (name, value) in PRESETS {
            let t = format!("let {name}1 = {value}\nout o = {name}1\n");
            let c = compile(&t);
            assert!(!c.has_errors(), "{t}\n{:?}", c.diagnostics);
        }
    }

    /// The value operand row `k` of `let name` shows, as the graph builds
    /// it, and the input it is.
    fn row_value(src: &str, name: &str, k: usize) -> (f64, usize) {
        let c = compile(src);
        let g = crate::graph::build(src, &c);
        let n = g.nodes.iter().find(|n| n.name == name).unwrap();
        let at = terms_at(&c.file, stmt(&c.file, name))
            .unwrap()
            .iter()
            .position(|t| matches!(t, Term::Lit(j, _) if *j == k))
            .unwrap();
        let input = (0..n.inputs.len())
            .find(|&i| row(n, i) == Some(Row::Expr(at)))
            .unwrap();
        let crate::graph::Binding::Expr(t) = &n.inputs[input].binding else {
            panic!("row {k} of {name} has no value");
        };
        match crate::literal::parse(t, Some(Type::Float)) {
            Some(crate::literal::Lit::Float(v)) => (v, input),
            other => panic!("{t}: {other:?}"),
        }
    }

    /// #171: a drag writes `start + step·frame` into the row on every frame,
    /// through the widget's path ([`crate::actions::set_value`]). Across
    /// zero, for `-` and `+` with the literal on either side, the row reads
    /// back what was written on every frame (so the value is monotonic), the
    /// operator is never rewritten, and every frame compiles `fmt`-clean.
    #[test]
    fn dragging_an_operand_across_zero_is_monotonic() {
        let cases = [
            ("a - 0.4", 0, "a - ", -0.1),
            ("a + 0.4", 0, "a + ", -0.1),
            ("a + -0.4", 0, "a + ", 0.1),
            ("a - -0.4", 0, "a - ", 0.1),
            ("0.4 - a", 0, " - a", -0.1),
            ("0.4 + a", 0, " + a", -0.1),
            ("-0.4 + a", 0, " + a", 0.1),
            ("-0.4 - a", 0, " - a", 0.1),
            ("a * 2.0 - 0.4", 1, "a * 2.0 - ", -0.1),
        ];
        for (value, k, op, step) in cases {
            let src = format!("let a = uv.x\nlet b = {value}\nout o = b\n");
            let (start, _) = row_value(&src, "b", k);
            let mut text = src.clone();
            let mut seen = Vec::new();
            for frame in 0..=8 {
                let v = start + step * f64::from(frame);
                let lit = format!("{v:.2}");
                let c = compile(&text);
                let g = crate::graph::build(&text, &c);
                let n = g.nodes.iter().find(|n| n.name == "b").unwrap();
                let (_, input) = row_value(&text, "b", k);
                let (_, r) = crate::actions::set_value(&text, &c.file, n, input, &lit).unwrap();
                text = r.unwrap();
                sound(&text);
                assert!(text.contains(op), "{value} frame {frame}:\n{text}");
                let (got, _) = row_value(&text, "b", k);
                assert!(
                    (got - v).abs() < 1e-9,
                    "{value} frame {frame}: wrote {lit}, read {got}\n{text}"
                );
                seen.push(got);
            }
            let rising = step > 0.0;
            assert!(
                seen.windows(2).all(|w| (w[1] > w[0]) == rising),
                "{value}: {seen:?}"
            );
            assert_ne!(seen[0].signum(), seen[8].signum(), "{value}: {seen:?}");
        }
        // The rule: the operator stays as written and the literal takes the
        // sign, never folded into the operator (`a + 0.1`).
        let mut text = "let a = uv.x\nlet b = a - 0.4\nout o = b\n".to_string();
        for (lit, want) in [
            ("-0.1", "a - -0.1"),
            ("-0.2", "a - -0.2"),
            ("0.3", "a - 0.3"),
        ] {
            let c = compile(&text);
            text = set_operand(&text, &c.file, 1, 0, lit).unwrap();
            assert!(text.contains(&format!("let b = {want}\n")), "{text}");
        }
    }
}
