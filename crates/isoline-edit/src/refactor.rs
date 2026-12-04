//! Node refactorings as pure text transforms (docs/guides/editor.md).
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
//! - **rename** (#17): the definition and every top-level reference (every
//!   call, for a `fn`); refused for a taken, keyword, builtin or swizzle
//!   name, or when a scratch compile gains errors. The canvas, the code
//!   pane's F2 (#172) and the LSP all rename through it, finding the name
//!   under a cursor with [`symbol_at`].
//! - **duplicate** (#17): a copy with a fresh name (`mask2`) and a `#[pos]`
//!   two grid cells away, right after the original.
//! - **delete** (#17): the item with its attribute lines; inputs wired to it
//!   revert by the #11 disconnect rules, other references become literals.
//!   (`#[collapsed]` is toggled with [`crate::placement::set_flag`].)
//!
//! Promote and inline must leave the compiled IR unchanged; that is checked
//! on a scratch compile, and the edit is refused if it would not. Every
//! function returns the whole new text, which the app records as one undo
//! step; if the file was `fmt`-clean it is formatted afterwards.
//!
//! References are found syntactically: top-level names are unique (E0207)
//! and a block body is a closed scope (docs/reference/language.md), so a top-level reference is
//! any matching name in a top-level value, a param range or a block input
//! binding, and never one inside a body. Names in an enum argument position
//! (`basis=perlin`) are enum values, not references.

use std::collections::{HashMap, HashSet};

use isoline_core::Type;
use isoline_lang::ast::{
    Arg, CallStyle, Expr, ExprKind, File, Stmt, StmtKind, TailKind, is_swizzle,
};
use isoline_lang::builtins::{self, Kind};
use isoline_lang::lexer::{Tok, lex};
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
pub(crate) fn outputs_of(file: &File, name: &str) -> Vec<String> {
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
        // Refactors compare IR: an image path need not be read for that.
        images: isoline_lang::Images::stub(),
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

/// `compiled` with types filled in, when its compile stopped at a parse
/// error (#49): the recovered statements are checked for their types, and
/// the checker's diagnostics (cascades of the parse error) are dropped.
/// `None` when the compile already ran the checker.
fn typed(text: &str, compiled: &Compiled) -> Option<Compiled> {
    let parse_error = isoline_lang::parser::parse(text)
        .diagnostics
        .iter()
        .any(|d| d.is_error());
    if !parse_error {
        return None;
    }
    let (c, _) = isoline_lang::check::check(&compiled.file, &[]);
    Some(Compiled {
        file: compiled.file.clone(),
        program: None,
        gpu_program: None,
        staged: None,
        gpu_staged: None,
        diagnostics: compiled.diagnostics.clone(),
        params: c.params,
        structural_literals: Vec::new(),
        outputs: c.outputs.into_iter().map(|o| (o.name, o.ty)).collect(),
        blocks: c.blocks,
        let_types: c.let_types,
        images: c.images,
        tile: c.tile,
        seed: c.seed,
    })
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

/// Whether `s` is an identifier.
fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// The statement named at byte `at` of `text` (#17, #172): the one whose
/// name is there, or the one a reference there names (a `fn` call, a param,
/// `let` or block). A `set` has no name to rename.
pub fn symbol_at(file: &File, text: &str, at: usize) -> Option<usize> {
    file.stmts
        .iter()
        .position(|s| {
            s.kind != StmtKind::Set
                && !s.name.name.is_empty()
                && s.name.span.start as usize <= at
                && at <= s.name.span.end as usize
        })
        .or_else(|| crate::help::definition(file, text, at))
}

/// The calls of `fn` `name` (`name(…)`, `x.name`, `x |> name`), outside
/// attributes, by token.
pub fn fn_calls(file: &File, text: &str, name: &str) -> Vec<Span> {
    let toks = lex(text).tokens;
    let in_attr = |sp: Span| {
        file.stmts
            .iter()
            .flat_map(|s| s.attr_groups.iter())
            .any(|g| g.start <= sp.start && sp.end <= g.end)
    };
    toks.iter()
        .enumerate()
        .filter(|(k, t)| {
            t.tok == Tok::Ident
                && text.get(t.span.range()) == Some(name)
                && (toks.get(k + 1).is_some_and(|n| n.tok == Tok::LParen)
                    || k.checked_sub(1)
                        .is_some_and(|j| matches!(toks[j].tok, Tok::Dot | Tok::Pipe)))
                && !in_attr(t.span)
        })
        .map(|(_, t)| t.span)
        .collect()
}

/// Every reference to statement `i`, its definition not included.
pub fn references_of(file: &File, text: &str, i: usize) -> Vec<Span> {
    let s = &file.stmts[i];
    match s.kind {
        StmtKind::Fn => fn_calls(file, text, &s.name.name)
            .into_iter()
            .filter(|sp| *sp != s.name.span)
            .collect(),
        // An `out` is not referenced; a `set` has no name to refer to.
        StmtKind::Out | StmtKind::Set => Vec::new(),
        _ => refs(file, &s.name.name)
            .into_iter()
            .map(|r| r.name)
            .collect(),
    }
}

/// Rename the item at statement `stmt` to `new` (#17): its definition and
/// every top-level reference to it (bare, `name.out`, in input bindings; for
/// a `fn`, every call). Names inside block bodies are a closed scope, so an
/// input or body `let` that shares the old name is left alone. An `out` has
/// no references. The checker has the last word: the edit is refused if a
/// scratch compile has more errors than before.
pub fn rename(text: &str, compiled: &Compiled, stmt: usize, new: &str) -> Result<String, String> {
    let file = &compiled.file;
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    let old = &s.name.name;
    if s.kind == StmtKind::Set {
        return Err("a `set` can't be renamed".into());
    }
    if new == old {
        return Err(format!("`{old}` already has that name"));
    }
    let why = if !is_ident(new) {
        Some("is not a valid name")
    } else if crate::palette::KEYWORDS.contains(&new) {
        Some("is a keyword")
    } else if crate::palette::RESERVED.contains(&new) {
        Some("is a builtin value")
    } else if !builtins::lookup(new).is_empty() {
        Some("is a builtin function")
    } else if is_swizzle(new) {
        Some("reads as a swizzle")
    } else {
        None
    };
    if let Some(why) = why {
        return Err(format!("can't rename to `{new}`: it {why}"));
    }
    // `out`s have their own namespace (`out height = height`).
    let is_out = s.kind == StmtKind::Out;
    let clash = file.stmts.iter().enumerate().any(|(i, t)| {
        i != stmt
            && t.kind != StmtKind::Set
            && t.name.name == new
            && (t.kind == StmtKind::Out) == is_out
    });
    if clash {
        return Err(format!("can't rename to `{new}`: it is already defined"));
    }
    let mut edits: Vec<Edit> = vec![(s.name.span.range(), new.to_string())];
    for r in references_of(file, text, stmt) {
        edits.push((r.range(), new.to_string()));
    }
    let out = tidy(text, apply(text, edits));
    let before = compile(text).error_count();
    let after = compile(&out);
    if after.error_count() > before {
        let first = after
            .diagnostics
            .iter()
            .find(|d| d.is_error())
            .map_or(String::new(), |d| d.message.clone());
        return Err(format!("can't rename to `{new}`: {first}"));
    }
    Ok(out)
}

/// The result of [`duplicate`].
#[derive(Clone, Debug, PartialEq)]
pub struct Duplicated {
    pub text: String,
    /// The copies' names, in the order given.
    pub names: Vec<String>,
}

/// How far a copy is moved from its original: two grid cells each way.
pub const COPY_OFFSET: i64 = 2 * crate::placement::GRID as i64;

/// A fresh name for a copy of `name`: `name2`, `name3`, … (`fbm2` gives
/// `fbm3`), free in `file` and not in `taken`.
fn copy_name(file: &File, name: &str, taken: &HashSet<String>) -> String {
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let base = if trimmed.is_empty() { name } else { trimmed };
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| crate::palette::free(file, n) && !taken.contains(n))
        .unwrap_or_default()
}

/// Duplicate each statement of `items` (#17), given with its node's current
/// top-left corner for statements without a `#[pos]`. Each copy gets a fresh
/// name and a `#[pos]` offset by [`COPY_OFFSET`], and goes right after its
/// original, attribute lines included.
pub fn duplicate(
    text: &str,
    file: &File,
    items: &[(usize, Option<(i64, i64)>)],
) -> Result<Duplicated, String> {
    let nl = crate::ports::newline(text);
    let mut edits: Vec<Edit> = Vec::new();
    let mut taken = HashSet::new();
    let mut placed = Vec::new();
    let mut names = Vec::new();
    let mut done = HashSet::new();
    for &(i, at) in items {
        if !done.insert(i) {
            continue;
        }
        let s = file.stmts.get(i).ok_or("no such statement")?;
        if s.kind == StmtKind::Set {
            return Err("a `set` can't be duplicated".into());
        }
        let name = copy_name(file, &s.name.name, &taken);
        taken.insert(name.clone());
        let from = crate::ports::line_start(text, s.full_span().start as usize);
        let to = crate::ports::line_end(text, s.span.end as usize);
        let mut chunk = text[from..to].to_string();
        let n = s.name.span.range();
        chunk.replace_range(n.start - from..n.end - from, &name);
        if !text[..to].ends_with('\n') {
            chunk.insert_str(0, nl);
        }
        edits.push((to..to, chunk));
        let pos = crate::placement::read_pos(s)
            .map(|(x, y)| (x.round() as i64, y.round() as i64))
            .or(at);
        placed.push((name.clone(), s.kind, pos));
        names.push(name);
    }
    let mid = apply(text, edits);
    let parsed = isoline_lang::parser::parse(&mid).file;
    let moves: Vec<(usize, i64, i64)> = placed
        .iter()
        .filter_map(|(name, kind, pos)| {
            let (x, y) = (*pos)?;
            let j = parsed
                .stmts
                .iter()
                .position(|s| s.name.name == *name && s.kind == *kind)?;
            Some((j, x + COPY_OFFSET, y + COPY_OFFSET))
        })
        .collect();
    let out = crate::placement::set_positions(&mid, &parsed, &moves);
    Ok(Duplicated {
        text: tidy(text, out),
        names,
    })
}

/// The result of [`delete`].
#[derive(Clone, Debug, PartialEq)]
pub struct Deleted {
    pub text: String,
    /// The deleted items' names.
    pub names: Vec<String>,
    /// What was reset, e.g. `mask.d = as_sdf(1.0)` or `height (mask → 0.0)`.
    pub reset: Vec<String>,
}

/// Delete the statements `stmts` (#17), each with its attribute lines and a
/// blank line after it. Every block input wired to a deleted item reverts to
/// its default by the disconnect rules of #11 ([`crate::ports::default_for`];
/// `recorded(block, input)` is the literal a connection replaced this
/// session); any other reference, in a plain `let`, `out`, param or a
/// binding expression, becomes a literal of the deleted item's type (a
/// param's own value).
pub fn delete(
    text: &str,
    compiled: &Compiled,
    stmts: &[usize],
    recorded: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<Deleted, String> {
    // After a parse error the compile stopped before the checker: type the
    // recovered statements here, so the resets get the right literals (#49).
    let typed_view;
    let compiled = match typed(text, compiled) {
        Some(c) => {
            typed_view = c;
            &typed_view
        }
        None => compiled,
    };
    let file = &compiled.file;
    let mut dead: Vec<usize> = stmts.to_vec();
    dead.sort_unstable();
    dead.dedup();
    if dead.is_empty() {
        return Err("nothing to delete".into());
    }
    let mut removals: Vec<std::ops::Range<usize>> = Vec::new();
    let mut names = Vec::new();
    for &i in &dead {
        // An index past the statements is an error node (#49): its text goes.
        let span = match crate::graph::item(file, i).ok_or("no such statement")? {
            crate::graph::Item::Stmt(s) if s.kind == StmtKind::Set => {
                return Err("a `set` can't be deleted from the canvas".into());
            }
            crate::graph::Item::Stmt(s) => {
                names.push(s.name.name.clone());
                s.full_span()
            }
            crate::graph::Item::Error(e) => {
                names.push(crate::graph::broken_name(e));
                e.span
            }
        };
        let from = crate::ports::line_start(text, span.start as usize);
        let mut to = crate::ports::line_end(text, span.end as usize);
        // A blank line after it goes too.
        if to < text.len() {
            let next = crate::ports::line_end(text, to);
            if text[to..next].trim().is_empty() {
                to = next;
            }
        }
        removals.push(from..to);
    }
    // Merge overlapping removals.
    removals.sort_by_key(|r| r.start);
    let mut edits: Vec<Edit> = Vec::new();
    for r in removals {
        match edits.last_mut() {
            Some((last, _)) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => edits.push((r, String::new())),
        }
    }
    let mut reset: Vec<String> = Vec::new();
    for &d in &dead {
        // What the deleted item defined: its name, kind and, for a param, its
        // value. An error node defines the name the parser recovered, if any;
        // a broken param's value is unusable, so it resets like a `let`.
        let (x, kind, value) = match crate::graph::item(file, d) {
            Some(crate::graph::Item::Stmt(s)) => (
                s.name.name.clone(),
                s.kind,
                (s.kind == StmtKind::Param).then(|| text[s.value.span.range()].trim().to_string()),
            ),
            Some(crate::graph::Item::Error(e)) => match (&e.name, e.kind) {
                (Some(n), Some(k @ (StmtKind::Let | StmtKind::Param | StmtKind::Block))) => {
                    (n.name.clone(), k, None)
                }
                _ => continue,
            },
            None => continue,
        };
        if kind == StmtKind::Out {
            continue;
        }
        let x = &x;
        for r in refs(file, x) {
            if dead.contains(&r.stmt) {
                continue;
            }
            let lit = if let Some(v) = &value {
                v.clone()
            } else {
                let output = r.output.as_ref().map(|o| o.0.as_str());
                crate::ports::zero(type_of(compiled, x, output))
                    .unwrap_or("0.0")
                    .to_string()
            };
            let t = &file.stmts[r.stmt];
            let input = t.block.as_deref().and_then(|b| {
                b.inputs.iter().enumerate().find(|(_, inp)| {
                    inp.binding
                        .as_ref()
                        .is_some_and(|e| e.span.start <= r.name.start && r.name.end <= e.span.end)
                })
            });
            let note = match input {
                // A wire: the #11 disconnect default.
                Some((k, inp)) if inp.binding.as_ref().is_some_and(|e| e.span == r.span()) => {
                    let ty = compiled
                        .blocks
                        .iter()
                        .find(|b| b.stmt == r.stmt)
                        .and_then(|b| b.inputs.get(k)?.ty);
                    let rec = recorded(&t.name.name, &inp.name.name);
                    let v = crate::ports::default_for(text, file, r.stmt, k, ty, rec.as_deref())
                        .unwrap_or(lit);
                    edits.push((r.span().range(), v.clone()));
                    format!("{}.{} = {v}", t.name.name, inp.name.name)
                }
                Some((_, inp)) => {
                    edits.push((r.span().range(), wrap(&lit, r.ctx)));
                    format!("{}.{} ({x} → {lit})", t.name.name, inp.name.name)
                }
                None => {
                    edits.push((r.span().range(), wrap(&lit, r.ctx)));
                    let who = match t.kind {
                        StmtKind::Out => format!("out {}", t.name.name),
                        _ => t.name.name.clone(),
                    };
                    format!("{who} ({x} → {lit})")
                }
            };
            if !reset.contains(&note) {
                reset.push(note);
            }
        }
    }
    Ok(Deleted {
        text: tidy(text, apply(text, edits)),
        names,
        reset,
    })
}

/// The result of [`unplug`].
#[derive(Clone, Debug, PartialEq)]
pub struct Unplugged {
    pub text: String,
    /// The literal that replaced the reference.
    pub literal: String,
}

/// Unplug the wire from `name` (or `name.output`; with no output, any
/// reference to `name`) into the plain `let`, `out` or `param` at statement
/// `stmt` (#56): every reference to it there
/// becomes a literal of its type, by the rule [`delete`] uses for plain
/// references (a param's own value, else the zero of the type).
pub fn unplug(
    text: &str,
    compiled: &Compiled,
    stmt: usize,
    name: &str,
    output: Option<&str>,
) -> Result<Unplugged, String> {
    unplug_in(text, compiled, stmt, name, output, None)
}

/// [`unplug`], only for the references inside `within` (a call argument's
/// expression chip, #85) when it is given.
pub fn unplug_in(
    text: &str,
    compiled: &Compiled,
    stmt: usize,
    name: &str,
    output: Option<&str>,
    within: Option<Span>,
) -> Result<Unplugged, String> {
    unplug_with(text, compiled, stmt, name, output, within, None)
}

/// [`unplug`] for the one reference at `at` (an expression node's row,
/// #180), with `literal` in its place when given (#94: the literal a wire
/// into that row replaced).
pub fn unplug_one(
    text: &str,
    compiled: &Compiled,
    stmt: usize,
    name: &str,
    output: Option<&str>,
    at: Span,
    literal: Option<&str>,
) -> Result<Unplugged, String> {
    unplug_with(text, compiled, stmt, name, output, Some(at), literal)
}

fn unplug_with(
    text: &str,
    compiled: &Compiled,
    stmt: usize,
    name: &str,
    output: Option<&str>,
    within: Option<Span>,
    with: Option<&str>,
) -> Result<Unplugged, String> {
    let typed_view;
    let compiled = match typed(text, compiled) {
        Some(c) => {
            typed_view = c;
            &typed_view
        }
        None => compiled,
    };
    let file = &compiled.file;
    let s = file.stmts.get(stmt).ok_or("no such statement")?;
    if s.block.is_some() {
        return Err(format!(
            "`{}` is a block: disconnect its input",
            s.name.name
        ));
    }
    let def = def_of(file, name);
    let literal = match (with, def.map(|d| &file.stmts[d])) {
        (Some(w), _) => w.to_string(),
        (None, Some(p)) if p.kind == StmtKind::Param => {
            text[p.value.span.range()].trim().to_string()
        }
        _ => {
            let ty = match def {
                Some(_) => type_of(compiled, name, output),
                None => crate::graph::IMPLICIT
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, t)| *t),
            };
            crate::ports::zero(ty).unwrap_or("0.0").to_string()
        }
    };
    let edits: Vec<Edit> = refs(file, name)
        .into_iter()
        .filter(|r| {
            r.stmt == stmt
                && output.is_none_or(|o| r.output.as_ref().is_some_and(|(x, _)| x == o))
                && within.is_none_or(|w| w.start <= r.name.start && r.span().end <= w.end)
        })
        .map(|r| (r.span().range(), wrap(&literal, r.ctx)))
        .collect();
    if edits.is_empty() {
        let what = output.map_or(name.to_string(), |o| format!("{name}.{o}"));
        return Err(format!("{what} is not wired into {}", s.name.name));
    }
    Ok(Unplugged {
        text: tidy(text, apply(text, edits)),
        literal,
    })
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

    // ---- #17: rename, duplicate, delete, collapse ----

    /// The result compiles without errors and formats idempotently.
    fn clean(after: &str) {
        let c = compile(after);
        assert!(!c.has_errors(), "{after}\n{:?}", c.diagnostics);
        let f1 = isoline_lang::fmt::format(after).expect("formats");
        let f2 = isoline_lang::fmt::format(&f1).expect("formats");
        assert_eq!(f1, f2, "fmt is not idempotent on\n{after}");
    }

    fn renamed(src: &str, name: &str, to: &str) -> Result<String, String> {
        let c = compile(src);
        rename(src, &c, stmt(&c.file, name), to)
    }

    #[test]
    fn example_is_fmt_clean() {
        assert_eq!(isoline_lang::fmt::format(BRICKS).unwrap(), BRICKS);
    }

    #[test]
    fn rename_updates_every_reference() {
        let out = renamed(BRICKS, "mask", "m2").unwrap();
        sound(BRICKS, &out);
        assert!(out.contains("block m2(d: sdf = shape, soft: float = 0.004) -> m: float {"));
        assert!(out.contains("let height = m2 * (0.85"), "{out}");
        assert!(out.contains("pack(r=1.0 - 0.3 * (1.0 - m2), g=mix(0.9, 0.6, m2), b=0.0)"));
        // Only the header comment still says `mask`.
        assert_eq!(out.matches("mask").count(), 1, "{out}");
        // A wire in a binding.
        let out = renamed(BRICKS, "shape", "sh").unwrap();
        sound(BRICKS, &out);
        assert!(out.contains("block mask(d: sdf = sh, soft"), "{out}");
    }

    #[test]
    fn rename_follows_selections_and_respects_shadowing() {
        let src = "param f = 4
block t(f: int = f) -> (height: float, coast: float) {
    let h = ridged(uv, freq=f)
    (height: h, coast: h * 0.5)
}
let w = t.coast + t.height.at(uv * 2.0) + f
out o = w
";
        let out = renamed(src, "t", "terr").unwrap();
        sound(src, &out);
        assert!(
            out.contains("let w = terr.coast + terr.height.at(uv * 2.0) + f\n"),
            "{out}"
        );
        // The input `f` and the body's `f` are the block's own: only the
        // binding and the top-level use follow the param.
        let out = renamed(src, "f", "freq4").unwrap();
        sound(src, &out);
        assert!(out.contains("param freq4 = 4\n"), "{out}");
        assert!(out.contains("block t(f: int = freq4) -> "), "{out}");
        assert!(out.contains("    let h = ridged(uv, freq=f)\n"), "{out}");
        assert!(out.contains("+ freq4\n"), "{out}");
        // An `out` has its own namespace; renaming it touches nothing else.
        let out = renamed(BRICKS, "height", "hgt").unwrap();
        assert!(out.contains("let hgt = mask"), "{out}");
        assert!(out.contains("out height = hgt\n"), "{out}");
        let c = compile(BRICKS);
        let o = c
            .file
            .stmts
            .iter()
            .position(|s| s.kind == StmtKind::Out && s.name.name == "height")
            .unwrap();
        let out = rename(BRICKS, &c, o, "hh").unwrap();
        assert!(out.contains("out hh = height\n"), "{out}");
        assert!(out.contains("let height = mask"), "{out}");
    }

    /// The statement F2 renames with the cursor at each `|` (#172).
    #[test]
    fn symbol_at_finds_definitions_and_references() {
        let src = "param f = 4
fn ring(p: vec2, r: float) -> sdf = circle(p, r)
block t(f: int = f) -> (height: float, coast: float) {
    let h = ridged(uv, freq=f)
    (height: h, coast: h * 0.5)
}
let w = t.coast + ring(uv, 0.3) |> fill
out o = w
";
        let c = compile(src);
        let f = &c.file;
        let at = |needle: &str, k: usize| src.find(needle).unwrap() + k;
        let name = |i: Option<usize>| i.map(|i| f.stmts[i].name.name.as_str());
        // On a definition, at either end of its name.
        assert_eq!(name(symbol_at(f, src, at("param f", 6))), Some("f"));
        assert_eq!(name(symbol_at(f, src, at("fn ring", 7))), Some("ring"));
        assert_eq!(name(symbol_at(f, src, at("block t", 6))), Some("t"));
        assert_eq!(name(symbol_at(f, src, at("let w", 4))), Some("w"));
        assert_eq!(name(symbol_at(f, src, at("out o", 4))), Some("o"));
        // On a reference: a binding, a selection, a call, a value.
        assert_eq!(name(symbol_at(f, src, at("= f)", 2))), Some("f"));
        assert_eq!(name(symbol_at(f, src, at("t.coast", 0))), Some("t"));
        assert_eq!(name(symbol_at(f, src, at("ring(uv", 2))), Some("ring"));
        assert_eq!(name(symbol_at(f, src, at("o = w", 4))), Some("w"));
        // Not on a name of this file: a builtin, a number, a keyword.
        assert_eq!(symbol_at(f, src, at("ridged", 1)), None);
        assert_eq!(symbol_at(f, src, at("0.3", 1)), None);
    }

    #[test]
    fn rename_a_fn_renames_its_calls() {
        let src = "fn ring(p: vec2, r: float) -> sdf = circle(p, r)
let one = ring(uv, 0.3) |> fill
let two = uv |> ring(0.2) |> fill
out o = one + two
";
        let out = renamed(src, "ring", "disc").unwrap();
        assert_eq!(out, src.replace("ring", "disc"));
        clean(&out);
        let e = renamed(src, "ring", "two").unwrap_err();
        assert!(e.contains("already defined"), "{e}");
        let e = renamed(src, "ring", "circle").unwrap_err();
        assert!(e.contains("builtin function"), "{e}");
    }

    #[test]
    fn rename_refusals() {
        for (to, why) in [
            ("shape", "already defined"),
            ("fbm", "builtin function"),
            ("uv", "builtin value"),
            ("xy", "swizzle"),
            ("let", "keyword"),
            ("2a", "not a valid name"),
            ("mask", "already has"),
        ] {
            let e = renamed(BRICKS, "mask", to).unwrap_err();
            assert!(e.contains(why), "{to}: {e}");
        }
    }

    #[test]
    fn duplicate_names_and_offsets() {
        let c = compile(BRICKS);
        let m = stmt(&c.file, "mask");
        let d = duplicate(BRICKS, &c.file, &[(m, None)]).unwrap();
        assert_eq!(d.names, ["mask2"]);
        clean(&d.text);
        assert!(
            d.text.contains(
                "}\n\n#[pos(640, 120), preview]\nblock mask2(d: sdf = shape, soft: float = 0.004) -> m: float {\n    d |> fill(soft=soft)\n}\n\n#[pos(880, 80)]\nlet height"
            ),
            "{}",
            d.text
        );
        // Again: mask3; a numbered name counts on (fbm2 gives fbm3).
        let c2 = compile(&d.text);
        let d2 = duplicate(&d.text, &c2.file, &[(stmt(&c2.file, "mask"), None)]).unwrap();
        assert_eq!(d2.names, ["mask3"]);
        let src = "let fbm2 = 0.5\nlet k = 1.0\nout o = fbm2\n";
        let c = compile(src);
        // Without a `#[pos]`, the copy is offset from where the node is drawn.
        let d = duplicate(src, &c.file, &[(0, Some((100, 60))), (1, Some((0, 0)))]).unwrap();
        assert_eq!(d.names, ["fbm3", "k2"]);
        assert_eq!(
            d.text,
            "let fbm2 = 0.5\n#[pos(140, 100)]\nlet fbm3 = 0.5\nlet k = 1.0\n#[pos(40, 40)]\nlet k2 = 1.0\nout o = fbm2\n"
        );
        clean(&d.text);
    }

    fn deleted(src: &str, names: &[&str]) -> Deleted {
        let c = compile(src);
        let stmts: Vec<usize> = names.iter().map(|n| stmt(&c.file, n)).collect();
        delete(src, &c, &stmts, &|_, _| None).unwrap()
    }

    #[test]
    fn delete_resets_wired_inputs() {
        let d = deleted(BRICKS, &["shape"]);
        clean(&d.text);
        assert_eq!(d.reset, ["mask.d = as_sdf(1.0)"]);
        assert!(
            d.text.contains("block mask(d: sdf = as_sdf(1.0), soft"),
            "{}",
            d.text
        );
        assert!(!d.text.contains("Chipped"), "attribute lines go too");
        assert!(!d.text.contains("\n\n\n"));
        // A param wire reverts to the param's value (#11).
        let d = deleted(BRICKS, &["rows"]);
        clean(&d.text);
        assert_eq!(d.reset, ["shape.rows = 8"]);
        assert!(!d.text.contains("#[pos(40, 0)]"));
        // A literal recorded when the wire was made comes back.
        let c = compile(BRICKS);
        let d = delete(BRICKS, &c, &[stmt(&c.file, "shape")], &|b, i| {
            (b == "mask" && i == "d").then(|| "as_sdf(0.25)".to_string())
        })
        .unwrap();
        assert_eq!(d.reset, ["mask.d = as_sdf(0.25)"]);
    }

    #[test]
    fn unplug_replaces_references_in_one_plain_statement() {
        let c = compile(BRICKS);
        // A block's (single) output into a plain `let`: only that statement
        // changes, and `out orm` still reads `mask`.
        let u = unplug(BRICKS, &c, stmt(&c.file, "height"), "mask", None).unwrap();
        clean(&u.text);
        assert_eq!(u.literal, "0.0");
        assert!(u.text.contains("let height = 0.0 * (0.85"), "{}", u.text);
        assert!(u.text.contains("mix(0.9, 0.6, mask)"), "{}", u.text);
        // Every reference in the statement goes: `orm` reads `mask` twice.
        let orm = c
            .file
            .stmts
            .iter()
            .position(|s| s.kind == StmtKind::Out && s.name.name == "orm")
            .unwrap();
        let u = unplug(BRICKS, &c, orm, "mask", None).unwrap();
        clean(&u.text);
        assert!(
            u.text
                .contains("pack(r=1.0 - 0.3 * (1.0 - 0.0), g=mix(0.9, 0.6, 0.0), b=0.0)"),
            "{}",
            u.text
        );
        // An implicit value reverts to its type's zero; a param to its value.
        let src = "param k = 0.5\nlet a = fbm(uv, freq=4) * k\nout o = a\n";
        let c = compile(src);
        let u = unplug(src, &c, 1, "uv", None).unwrap();
        assert_eq!(
            u.text,
            "param k = 0.5\nlet a = fbm(vec2(0.0, 0.0), freq=4) * k\nout o = a\n"
        );
        let u = unplug(src, &c, 1, "k", None).unwrap();
        assert_eq!(
            u.text,
            "param k = 0.5\nlet a = fbm(uv, freq=4) * 0.5\nout o = a\n"
        );
        assert!(!compile(&u.text).has_errors());
        // `out o = a`: an `out` is unplugged the same way.
        let u = unplug(src, &c, 2, "a", None).unwrap();
        assert!(u.text.ends_with("out o = 0.0\n"), "{}", u.text);
        // Refusals: not wired there, or a block (use its input instead).
        assert!(unplug(src, &c, 2, "k", None).is_err());
        let c = compile(BRICKS);
        assert!(unplug(BRICKS, &c, stmt(&c.file, "mask"), "shape", None).is_err());
    }

    #[test]
    fn delete_resets_plain_references_and_handles_several() {
        let d = deleted(BRICKS, &["mask"]);
        clean(&d.text);
        assert_eq!(
            d.reset,
            ["height (mask \u{2192} 0.0)", "out orm (mask \u{2192} 0.0)"]
        );
        assert!(d.text.contains("let height = 0.0 * (0.85"), "{}", d.text);
        assert!(!d.text.contains("preview"), "{}", d.text);
        let d = deleted(BRICKS, &["mask", "height"]);
        clean(&d.text);
        assert_eq!(d.names, ["mask", "height"]);
        assert!(d.text.contains("out height = 0.0\n"), "{}", d.text);
        assert!(
            d.text.contains("normal_from_height(0.0, strength=3.0)"),
            "{}",
            d.text
        );
        assert!(!d.text.contains("#[pos(880, 80)]"));
        // References in postfix position are parenthesised as needed.
        let d = deleted("let a = uv\nlet q = a.x + a.at(uv)\nout o = q\n", &["a"]);
        assert_eq!(
            d.text,
            "let q = vec2(0.0, 0.0).x + vec2(0.0, 0.0).at(uv)\nout o = q\n"
        );
        clean(&d.text);
        // Deleting every `out` is allowed (no outputs is only a warning).
        let c = compile(BRICKS);
        let outs: Vec<usize> = (0..c.file.stmts.len())
            .filter(|&i| c.file.stmts[i].kind == StmtKind::Out)
            .collect();
        let d = delete(BRICKS, &c, &outs, &|_, _| None).unwrap();
        assert!(!compile(&d.text).has_errors());
    }

    #[test]
    fn collapse_toggles_the_attribute() {
        let c = compile(BRICKS);
        let m = stmt(&c.file, "mask");
        let on = crate::placement::set_flag(BRICKS, &c.file, m, "collapsed", true);
        assert!(on.contains("#[pos(600, 80), preview, collapsed]\nblock mask("));
        clean(&on);
        let g = crate::graph::build(&on, &compile(&on));
        assert!(g.nodes.iter().any(|n| n.name == "mask" && n.collapsed));
        let off = crate::placement::set_flag(&on, &compile(&on).file, m, "collapsed", false);
        assert_eq!(off, BRICKS);
    }

    #[test]
    fn delete_works_through_a_parse_error() {
        // #49: an error node is deleted with its attributes and the blank line
        // after it; a healthy node is deleted while another is broken.
        let src = "let a = 1\n\n#[pos(20, 40)]\nlet b = (2 +\n\nlet c = a\nout o = c\n";
        let c = compile(src);
        let n = c.file.stmts.len();
        assert_eq!(c.file.errors.len(), 1);
        let none = |_: &str, _: &str| None;
        let d = delete(src, &c, &[n], &none).unwrap();
        assert_eq!(d.text, "let a = 1\n\nlet c = a\nout o = c\n");
        assert_eq!(d.names, ["b"]);
        assert!(!compile(&d.text).has_errors());
        let d = delete(src, &c, &[stmt(&c.file, "a")], &none).unwrap();
        assert_eq!(d.names, ["a"]);
        assert!(
            d.text
                .starts_with("#[pos(20, 40)]\nlet b = (2 +\n\nlet c = 0\n"),
            "{}",
            d.text
        );
        // Renaming a healthy node through a parse error.
        let r = rename(src, &c, stmt(&c.file, "c"), "k").unwrap();
        assert!(r.ends_with("let k = a\nout o = k\n"), "{r}");
        assert!(delete(src, &c, &[n + 1], &none).is_err());
    }

    #[test]
    fn deleting_an_error_node_resets_what_referred_to_it() {
        // #49: a broken `let b` whose name was recovered: its references are
        // reset like a normal delete's, so the result compiles.
        let src = "let a = 2.0\nlet b = (a +\nblock m(d: float = b) -> m {\n    d * 2.0\n}\nlet c = b * a\nout o = c\nout p = m\n";
        let c = compile(src);
        let n = c.file.stmts.len();
        let none = |_: &str, _: &str| None;
        let d = delete(src, &c, &[n], &none).unwrap();
        assert_eq!(d.names, ["b"]);
        assert!(d.text.contains("block m(d: float = 0.0)"), "{}", d.text);
        assert!(d.text.contains("let c = 0.0 * a"), "{}", d.text);
        assert_eq!(d.reset.len(), 2, "{:?}", d.reset);
        let after = compile(&d.text);
        assert!(!after.has_errors(), "{}\n{:?}", d.text, after.diagnostics);
        // No name recovered: nothing to reset.
        let src = "3 + +\nlet a = 2\nout o = a\n";
        let c = compile(src);
        let d = delete(src, &c, &[c.file.stmts.len()], &none).unwrap();
        assert_eq!(d.text, "let a = 2\nout o = a\n");
        assert!(d.reset.is_empty());
    }
}
