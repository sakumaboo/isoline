//! Node refactorings as pure text transforms (docs/DESIGN.md §14.3).
//!
//! - **promote** (#16): wrap a plain `let` in a block. Its inputs are the
//!   let's free names, each bound to that name (`block h(mask = mask) -> h:
//!   float { … }`); a `t.coast` selection becomes an input `t_coast = t.coast`.
//!   The output keeps the let's name, so every user of it is unchanged (a
//!   single-output block is referenced bare). Attributes stay where they are.
//! - **inline** (#16): the reverse, for a block whose body has no `let`s and
//!   one output: `let name = <tail>`, with each input replaced by its binding
//!   (parenthesised where precedence needs it). Users of `name.out` become
//!   `name`.
//!
//! Both must leave the compiled IR unchanged; that is checked on a scratch
//! compile, and the edit is refused if it would not. Every function returns
//! the whole new text, which the app records as one undo step; if the file
//! was `fmt`-clean it is formatted afterwards.
//!
//! References are found syntactically: top-level names are unique (E0207)
//! and a block body is a closed scope (§5.7.3), so a top-level reference is
//! any matching name in a top-level value, a param range or a block input
//! binding, and never one inside a body. Names in an enum argument position
//! (`basis=perlin`) are enum values, not references.

use std::collections::{HashMap, HashSet};

use isoline_core::Type;
use isoline_lang::ast::{
    Arg, CallStyle, Expr, ExprKind, File, Stmt, StmtKind, TailKind, is_swizzle,
};
use isoline_lang::builtins::{self, Kind};
use isoline_lang::{Compiled, Options, Span};

use crate::wiring::{Edit, apply};

/// Where a reference sits, for parenthesising what replaces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctx {
    /// Anything fits: a call argument, a whole value, inside parentheses.
    Free,
    /// An operand of a binary operator, a negation or the left of `|>`.
    Operand,
    /// Before `.`: a swizzle's base or a method receiver.
    Postfix,
}

/// One reference to a top-level name.
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    /// The statement it is in.
    pub stmt: usize,
    /// The name itself.
    pub name: Span,
    /// For `name.output`: the output and the span of the whole selection.
    pub output: Option<(String, Span)>,
    /// The context of the whole reference.
    pub ctx: Ctx,
}

impl Ref {
    /// The whole reference: `name`, or `name.output`.
    pub fn span(&self) -> Span {
        self.output.as_ref().map_or(self.name, |o| o.1)
    }
}

/// Whether argument `j` of a call to `func` is an enum value `value`.
fn is_enum_arg(func: &str, args: &[Arg], j: usize, value: &str) -> bool {
    builtins::lookup(func).iter().any(|b| {
        let p = match &args[j].name {
            Some(n) => b.params.iter().find(|p| p.name == n.name),
            None => b.params.get(j),
        };
        matches!(p, Some(p) if matches!(p.kind, Kind::Enum(opts) if opts.contains(&value)))
    })
}

/// Every reference to `name` in `e` (in context `ctx`). `outputs` are the
/// outputs of `name` when it is a block, so `name.out` is one reference.
fn walk(
    e: &Expr,
    ctx: Ctx,
    name: &str,
    outputs: &[String],
    f: &mut dyn FnMut(Span, Option<(String, Span)>, Ctx),
) {
    match &e.kind {
        ExprKind::Name(id) => {
            if id.name == name {
                f(id.span, None, ctx);
            }
        }
        ExprKind::Call { func, args, style } => {
            if matches!(style, CallStyle::Method { parens: false })
                && args.len() == 1
                && let ExprKind::Name(r) = &args[0].value.kind
                && r.name == name
                && outputs.contains(&func.name)
            {
                f(r.span, Some((func.name.clone(), e.span)), ctx);
                return;
            }
            for (j, a) in args.iter().enumerate() {
                if let ExprKind::Name(id) = &a.value.kind
                    && is_enum_arg(&func.name, args, j, &id.name)
                {
                    continue;
                }
                let c = match (style, j) {
                    (CallStyle::Method { .. }, 0) => Ctx::Postfix,
                    (CallStyle::Pipe { .. }, 0) => Ctx::Operand,
                    _ => Ctx::Free,
                };
                walk(&a.value, c, name, outputs, f);
            }
        }
        ExprKind::Neg(x) => walk(x, Ctx::Operand, name, outputs, f),
        ExprKind::Paren(x) => walk(x, Ctx::Free, name, outputs, f),
        ExprKind::Swizzle { base, .. } => walk(base, Ctx::Postfix, name, outputs, f),
        ExprKind::Binary { lhs, rhs, .. } => {
            walk(lhs, Ctx::Operand, name, outputs, f);
            walk(rhs, Ctx::Operand, name, outputs, f);
        }
        ExprKind::Stops(s) => {
            for (a, b) in s {
                walk(a, Ctx::Free, name, outputs, f);
                walk(b, Ctx::Free, name, outputs, f);
            }
        }
        _ => {}
    }
}

/// References to `name` in `e`, as [`Ref`]s of statement `stmt`.
fn refs_in(e: &Expr, stmt: usize, name: &str, outputs: &[String], out: &mut Vec<Ref>) {
    walk(e, Ctx::Free, name, outputs, &mut |span, output, ctx| {
        out.push(Ref {
            stmt,
            name: span,
            output,
            ctx,
        })
    });
}

/// The statement defining top-level name `name` (a param, `let` or block).
pub fn def_of(file: &File, name: &str) -> Option<usize> {
    file.stmts.iter().position(|s| {
        s.name.name == name && matches!(s.kind, StmtKind::Param | StmtKind::Let | StmtKind::Block)
    })
}

/// The outputs of block `name` (empty when it is not a block).
fn outputs_of(file: &File, name: &str) -> Vec<String> {
    def_of(file, name)
        .and_then(|i| file.stmts[i].block.as_deref())
        .map(|b| b.outputs.iter().map(|o| o.name.name.clone()).collect())
        .unwrap_or_default()
}

/// The top-level expressions of statement `s`: a block's input bindings,
/// otherwise its value and a param's range.
fn top_exprs(s: &Stmt) -> Vec<&Expr> {
    match &s.block {
        Some(b) => b.inputs.iter().filter_map(|i| i.binding.as_ref()).collect(),
        None => {
            let mut v = vec![&s.value];
            if let Some((lo, hi)) = &s.range {
                v.push(lo);
                v.push(hi);
            }
            v
        }
    }
}

/// Every top-level reference to `name` (bare, `name.out`, in bindings).
pub fn refs(file: &File, name: &str) -> Vec<Ref> {
    let outputs = outputs_of(file, name);
    let mut out = Vec::new();
    for (i, s) in file.stmts.iter().enumerate() {
        for e in top_exprs(s) {
            refs_in(e, i, name, &outputs, &mut out);
        }
    }
    out
}

/// `text` as an expression, if it parses as one.
fn expr_of(text: &str) -> Option<Expr> {
    let p = isoline_lang::parser::parse(&format!("let tmp = {text}\n"));
    if p.diagnostics.iter().any(|d| d.is_error()) {
        return None;
    }
    p.file.stmts.into_iter().next().map(|s| s.value)
}

/// `text` (an expression), parenthesised if it would bind differently in
/// context `ctx`.
pub fn wrap(text: &str, ctx: Ctx) -> String {
    let atomic = ctx == Ctx::Free
        || match expr_of(text).map(|e| e.kind) {
            Some(
                ExprKind::Name(_)
                | ExprKind::Paren(_)
                | ExprKind::Swizzle { .. }
                | ExprKind::Stops(_)
                | ExprKind::Call {
                    style: CallStyle::Plain | CallStyle::Method { .. },
                    ..
                },
            ) => true,
            Some(ExprKind::Number { .. } | ExprKind::Color(_)) => ctx == Ctx::Operand,
            _ => false,
        };
    if atomic {
        text.to_string()
    } else {
        format!("({text})")
    }
}

/// `after` (an edit of `before`), formatted if `before` was `fmt`-clean.
pub fn tidy(before: &str, after: String) -> String {
    let was_clean = isoline_lang::fmt::format(before).is_ok_and(|f| f == before);
    match isoline_lang::fmt::format(&after) {
        Ok(f) if was_clean => f,
        _ => after,
    }
}

fn scratch_options() -> Options {
    Options {
        width: 16,
        height: 16,
        ..Options::default()
    }
}

/// Compile a scratch copy.
pub fn compile(text: &str) -> Compiled {
    isoline_lang::compile(text, &scratch_options())
}

/// The IR of `text`, or its first error.
fn ir(text: &str) -> Result<String, String> {
    let c = compile(text);
    if let Some(d) = c.diagnostics.iter().find(|d| d.is_error()) {
        return Err(d.message.clone());
    }
    Ok(c.program.map(|p| p.to_string()).unwrap_or_default())
}

/// Refuse `after` unless it compiles to the same IR as `before`.
fn same_ir(before: &str, after: &str, what: &str) -> Result<(), String> {
    let a = ir(before).map_err(|e| format!("fix the errors first ({e})"))?;
    let b = ir(after).map_err(|e| format!("can't {what}: {e}"))?;
    if a != b {
        return Err(format!("can't {what}: it would change the result"));
    }
    Ok(())
}

/// Whether `name` may name a block output (E0218).
fn output_name_ok(name: &str) -> bool {
    !is_swizzle(name)
        && !crate::palette::RESERVED.contains(&name)
        && builtins::lookup(name).is_empty()
}

fn type_suffix(ty: Option<Type>) -> String {
    ty.map(|t| format!(": {t}")).unwrap_or_default()
}

/// The checker's type for top-level name `name` (or its output `output`).
fn type_of(compiled: &Compiled, name: &str, output: Option<&str>) -> Option<Type> {
    let file = &compiled.file;
    let d = def_of(file, name)?;
    match file.stmts[d].kind {
        StmtKind::Param => compiled
            .params
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.ty),
        StmtKind::Let => compiled
            .let_types
            .iter()
            .find(|(i, _)| *i == d)
            .map(|t| t.1),
        StmtKind::Block => {
            let b = compiled.blocks.iter().find(|b| b.stmt == d)?;
            match output {
                Some(o) => b.outputs.iter().find(|p| p.name == o)?.ty,
                None => b.outputs.first()?.ty,
            }
        }
        _ => None,
    }
}

/// Wrap the plain `let` at statement `stmt` in a block (#16).
pub fn promote(text: &str, compiled: &Compiled, stmt: usize) -> Result<String, String> {
    let file = &compiled.file;
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    let name = &s.name.name;
    if s.kind != StmtKind::Let {
        return Err(format!(
            "`{name}` is a {}; only a plain let can be promoted",
            s.kind.keyword()
        ));
    }
    if !output_name_ok(name) {
        return Err(format!(
            "`{name}` can't name a block output; rename it first"
        ));
    }
    // The let's free names, in first-use order.
    let mut seen = Vec::new();
    s.value.walk(&mut |e| {
        if let ExprKind::Name(id) = &e.kind
            && !seen.contains(&id.name)
            && def_of(file, &id.name).is_some_and(|d| d < stmt)
        {
            seen.push(id.name.clone());
        }
    });
    let value_start = s.value.span.start as usize;
    let mut taken: HashSet<String> = seen.iter().cloned().collect();
    let mut inputs: Vec<String> = Vec::new();
    let mut body_edits: Vec<Edit> = Vec::new();
    for free in &seen {
        let mut found = Vec::new();
        refs_in(&s.value, stmt, free, &outputs_of(file, free), &mut found);
        if found.is_empty() {
            continue; // Only enum values.
        }
        if found.iter().any(|r| r.output.is_none()) {
            let ty = type_suffix(type_of(compiled, free, None));
            inputs.push(format!("{free}{ty} = {free}"));
        }
        // One input per selected output: `t_coast = t.coast`.
        let mut selected: HashMap<String, String> = HashMap::new();
        for r in &found {
            let Some((o, span)) = &r.output else { continue };
            let input = selected
                .entry(o.clone())
                .or_insert_with(|| {
                    let base = format!("{free}_{o}");
                    let fresh = (1..)
                        .map(|n| {
                            if n == 1 {
                                base.clone()
                            } else {
                                format!("{base}{n}")
                            }
                        })
                        .find(|n| !taken.contains(n) && builtins::lookup(n).is_empty())
                        .unwrap_or_default();
                    taken.insert(fresh.clone());
                    let ty = type_suffix(type_of(compiled, free, Some(o)));
                    inputs.push(format!("{fresh}{ty} = {free}.{o}"));
                    fresh
                })
                .clone();
            let r = span.range();
            body_edits.push((r.start - value_start..r.end - value_start, input));
        }
    }
    let body = apply(&text[s.value.span.range()], body_edits);
    let out_ty = type_suffix(
        compiled
            .let_types
            .iter()
            .find(|(i, _)| *i == stmt)
            .map(|t| t.1),
    );
    let nl = crate::ports::newline(text);
    let block = format!(
        "block {name}({}) -> {name}{out_ty} {{{nl}    {body}{nl}}}",
        inputs.join(", ")
    );
    let new = tidy(text, apply(text, vec![(s.span.range(), block)]));
    same_ir(text, &new, &format!("promote `{name}`"))?;
    Ok(new)
}

/// Replace the block at statement `stmt` by a plain `let` (#16).
pub fn inline(text: &str, compiled: &Compiled, stmt: usize) -> Result<String, String> {
    let file = &compiled.file;
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    let name = &s.name.name;
    let b = s
        .block
        .as_deref()
        .ok_or_else(|| format!("`{name}` is not a block"))?;
    let only = "only a block whose body is a single expression can be inlined";
    if !b.lets.is_empty() {
        return Err(format!("`{name}` has lets in its body; {only}"));
    }
    if b.outputs.len() != 1 {
        return Err(format!(
            "`{name}` has {} outputs; only a single-output block can be inlined",
            b.outputs.len()
        ));
    }
    let tail = match &b.tail.kind {
        TailKind::Expr(e) => e,
        TailKind::Named(entries) if entries.len() == 1 => &entries[0].value,
        _ => return Err(format!("`{name}` has no single output expression; {only}")),
    };
    let tail_start = tail.span.start as usize;
    let mut edits: Vec<Edit> = Vec::new();
    for inp in &b.inputs {
        let binding = inp.binding.as_ref().ok_or_else(|| {
            format!(
                "input `{}` of `{name}` is not connected; wire it first",
                inp.name.name
            )
        })?;
        let mut with = text[binding.span.range()].trim().to_string();
        // `soft: float = 1` must stay a float once the annotation is gone.
        if inp.ty.as_ref().is_some_and(|t| t.name == "float")
            && matches!(binding.kind, ExprKind::Number { is_int: true, .. })
        {
            with.push_str(".0");
        }
        let mut found = Vec::new();
        refs_in(tail, stmt, &inp.name.name, &[], &mut found);
        for r in found {
            let span = r.span().range();
            edits.push((
                span.start - tail_start..span.end - tail_start,
                wrap(&with, r.ctx),
            ));
        }
    }
    let value = apply(&text[tail.span.range()], edits);
    let ty = b.outputs[0]
        .ty
        .as_ref()
        .map(|t| format!(": {}", t.name))
        .unwrap_or_default();
    let mut edits: Vec<Edit> = vec![(s.span.range(), format!("let {name}{ty} = {value}"))];
    // Users of `name.out` now take `name`.
    for r in refs(file, name) {
        if r.output.is_some() {
            edits.push((r.span().range(), name.clone()));
        }
    }
    // `preview(out)` names an output the let no longer has.
    for a in &s.attrs {
        if a.name.name == "preview" && !a.args.is_empty() {
            edits.push((a.span.range(), "preview".into()));
        }
    }
    let new = tidy(text, apply(text, edits));
    same_ir(text, &new, &format!("inline `{name}`"))?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const BRICKS: &str = include_str!("../../../examples/bricks_blocks.isoline");

    pub(crate) fn stmt(file: &File, name: &str) -> usize {
        file.stmts
            .iter()
            .position(|s| s.name.name == name && s.kind != StmtKind::Out)
            .unwrap_or_else(|| panic!("no statement {name}"))
    }

    /// The result compiles without errors, to the same IR as `before`, and
    /// formats idempotently.
    pub(crate) fn sound(before: &str, after: &str) {
        let c = compile(after);
        assert!(!c.has_errors(), "{after}\n{:?}", c.diagnostics);
        assert_eq!(
            ir(before).unwrap(),
            ir(after).unwrap(),
            "IR changed:\n{after}"
        );
        let f1 = isoline_lang::fmt::format(after).expect("formats");
        let f2 = isoline_lang::fmt::format(&f1).expect("formats");
        assert_eq!(f1, f2, "fmt is not idempotent on\n{after}");
    }

    fn promoted(src: &str, name: &str) -> String {
        let c = compile(src);
        let out = promote(src, &c, stmt(&c.file, name)).unwrap();
        sound(src, &out);
        out
    }

    fn inlined(src: &str, name: &str) -> String {
        let c = compile(src);
        let out = inline(src, &c, stmt(&c.file, name)).unwrap();
        sound(src, &out);
        out
    }

    #[test]
    fn promotes_and_inlines_bricks_height() {
        let out = promoted(BRICKS, "height");
        assert!(
            out.contains(
                "#[pos(880, 80)]\nblock height(mask: float = mask) -> height: float {\n    mask * (0.85 + 0.15 * perlin(uv, freq=24))\n}\n"
            ),
            "{out}"
        );
        // Users are unchanged.
        assert!(out.contains("out normal = normal_from_height(height, strength=3.0)"));
        let back = inlined(&out, "height");
        assert!(
            back.contains(
                "#[pos(880, 80)]\nlet height: float = mask * (0.85 + 0.15 * perlin(uv, freq=24))\n"
            ),
            "{back}"
        );
    }

    #[test]
    fn inlines_bricks_mask_and_promotes_it_back() {
        let out = inlined(BRICKS, "mask");
        assert!(
            out.contains("#[pos(600, 80), preview]\nlet mask: float = shape |> fill(soft=0.004)\n"),
            "{out}"
        );
        let back = promoted(&out, "mask");
        assert!(
            back.contains(
                "block mask(shape: sdf = shape) -> mask: float {\n    shape |> fill(soft=0.004)\n}"
            ),
            "{back}"
        );
    }

    #[test]
    fn promote_passes_constants_and_selections_through_ports() {
        let src = "param rows: int = 8
block t(f: int = 4) -> (height: float, coast: float) {
    let h = ridged(uv, freq=f)
    (height: h, coast: h * 0.5)
}
let brk = bricks(uv, rows=rows, cols=4) |> fill(soft=0.01)
let m = t.coast * brk + t.height.at(uv * 2.0) - fbm(uv, basis=perlin)
out o = m
";
        let out = promoted(src, "brk");
        assert!(
            out.contains("block brk(rows: int = rows) -> brk: float {"),
            "{out}"
        );
        let out = promoted(src, "m");
        assert!(
            out.contains(
                "block m(t_coast: float = t.coast, t_height: float = t.height, brk: float = brk) -> m: float {\n    t_coast * brk + t_height.at(uv * 2.0) - fbm(uv, basis=perlin)\n}"
            ),
            "{out}"
        );
        // No free names at all.
        let out = promoted("let k = 0.5\nout o = k\n", "k");
        assert!(out.contains("block k() -> k: float {\n    0.5\n}"), "{out}");
    }

    #[test]
    fn inline_parenthesises_and_rewrites_selections() {
        let src = "param x = 0.5
block k(a = x + 1.0, n: float = 2, p = uv) -> v: float {
    a * n + p.x - -a
}
let q = k.v * 2.0
out o = k.v
";
        let out = inlined(src, "k");
        assert!(
            out.contains("let k: float = (x + 1.0) * 2.0 + uv.x - -(x + 1.0)\n"),
            "{out}"
        );
        assert!(out.contains("let q = k * 2.0\n"), "{out}");
        assert!(out.contains("out o = k\n"), "{out}");
    }

    #[test]
    fn refusals() {
        let c = compile(BRICKS);
        let f = &c.file;
        let e = inline(BRICKS, &c, stmt(f, "shape")).unwrap_err();
        assert!(e.contains("has lets in its body"), "{e}");
        let e = promote(BRICKS, &c, stmt(f, "mask")).unwrap_err();
        assert!(e.contains("only a plain let"), "{e}");
        let e = inline(BRICKS, &c, stmt(f, "height")).unwrap_err();
        assert!(e.contains("not a block"), "{e}");
        let two = "block t(f: int = 4) -> (a1: float, b1: float) {
    (a1: ridged(uv, freq=f), b1: 0.5)
}
out o = t.a1
";
        let c = compile(two);
        let e = inline(two, &c, 0).unwrap_err();
        assert!(e.contains("2 outputs"), "{e}");
    }

    #[test]
    fn wrap_follows_precedence() {
        assert_eq!(wrap("a + b", Ctx::Free), "a + b");
        assert_eq!(wrap("a + b", Ctx::Operand), "(a + b)");
        assert_eq!(wrap("0.5", Ctx::Operand), "0.5");
        assert_eq!(wrap("0.5", Ctx::Postfix), "(0.5)");
        assert_eq!(wrap("-1", Ctx::Operand), "(-1)");
        assert_eq!(wrap("vec2(0.0, 0.0)", Ctx::Postfix), "vec2(0.0, 0.0)");
        assert_eq!(wrap("x |> f", Ctx::Postfix), "(x |> f)");
    }
}
