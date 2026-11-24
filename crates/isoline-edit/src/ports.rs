//! Per-port wiring of block inputs (docs/guides/editor.md, #11), as text edits
//! to the block header.
//!
//! - **connect** `src → block.input`: the input's binding is rewritten by span
//!   (`soft: float = 0.004` → `soft: float = noise`), or ` = src` is inserted
//!   when the input has no binding. `src` is written `a.b` for an output of a
//!   block with several outputs, and as a bare name otherwise. If `src` is
//!   defined after the block, its statement (with its attribute lines, and
//!   recursively everything it needs) moves to just above the block, so the
//!   file stays define-before-use (docs/reference/language.md; [`hoist`]); when the wire would
//!   close a cycle, the connection is refused.
//! - **disconnect** `block.input`: the binding reverts to a literal
//!   ([`default_for`]).
//! - **compatibility**: an edit is applied to a scratch copy, which is
//!   checked; it is refused if the block gains an error ([`check_edit`]).
//!   So the rule is exactly the checker's, implicit conversions included.
//!
//! Each function returns the whole new text; the app records it as one undo
//! step. If the file was `fmt`-clean before the edit it is formatted after
//! it, so canvas edits never leave a formatted file unformatted.
//!
//! Plain `let` and `out` nodes keep the rules in [`crate::wiring`]
//! (docs/guides/editor.md, "Wire").

use std::collections::HashMap;

use isoline_core::Type;
use isoline_lang::ast::{BlockInput, ExprKind, File, Stmt, StmtKind};
use isoline_lang::{Compiled, Span};

/// A source output: a top-level name (a param, `let`, block or `uv`), plus the
/// output for `block.output`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub name: String,
    pub output: Option<String>,
}

impl Source {
    /// How the source is written in a binding: `name` or `name.output`.
    pub fn text(&self) -> String {
        match &self.output {
            Some(o) => format!("{}.{o}", self.name),
            None => self.name.clone(),
        }
    }
}

/// The source for output `out` of graph node `i`: `a.b` for an output of a
/// block with several outputs, else the bare name.
pub fn source(nodes: &[crate::graph::Node], i: usize, out: usize) -> Source {
    let n = &nodes[i];
    Source {
        name: n.name.clone(),
        output: (n.is_block() && n.outputs.len() > 1)
            .then(|| n.outputs.get(out).map(|p| p.name.clone()))
            .flatten(),
    }
}

/// The result of a wiring edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Rewrite {
    pub text: String,
    /// The statement moved above the target block to keep define-before-use.
    pub moved: Option<String>,
    /// The literal the connection replaced (`0.004`), so a later disconnect
    /// can put it back.
    pub replaced: Option<String>,
}

/// Top-level names and the statement defining each (the first one; `out`
/// and `set` define no name).
fn defs(file: &File) -> HashMap<&str, usize> {
    let mut m = HashMap::new();
    for (i, s) in file.stmts.iter().enumerate() {
        if !matches!(s.kind, StmtKind::Out | StmtKind::Set) {
            m.entry(s.name.name.as_str()).or_insert(i);
        }
    }
    m
}

/// The top-level names a statement reads: a block's input bindings (its
/// body is a closed scope), otherwise its value and a param's range. Calls
/// count too, wherever they are (a body or a `fn` included), as `fn`s must
/// stay above their callers; [`deps`] keeps only those that name a `fn`.
fn reads(s: &Stmt) -> (Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut calls = Vec::new();
    let mut walk = |e: &isoline_lang::ast::Expr, values: bool| {
        e.walk(&mut |x| match &x.kind {
            ExprKind::Name(id) if values => names.push(id.name.clone()),
            ExprKind::Call { func, .. } => calls.push(func.name.clone()),
            _ => {}
        })
    };
    fn body<'s>(
        lets: &'s [Stmt],
        tail: &'s isoline_lang::ast::Tail,
    ) -> Vec<&'s isoline_lang::ast::Expr> {
        let mut v: Vec<&isoline_lang::ast::Expr> = lets.iter().map(|l| &l.value).collect();
        match &tail.kind {
            isoline_lang::ast::TailKind::Expr(e) => v.push(e),
            isoline_lang::ast::TailKind::Named(es) => v.extend(es.iter().map(|e| &e.value)),
            isoline_lang::ast::TailKind::Error => {}
        }
        v
    }
    match (&s.block, &s.func) {
        (Some(b), _) => {
            for e in b.inputs.iter().filter_map(|i| i.binding.as_ref()) {
                walk(e, true);
            }
            for e in body(&b.lets, &b.tail) {
                walk(e, false);
            }
        }
        (None, Some(f)) => {
            for e in f.params.iter().filter_map(|p| p.default.as_ref()) {
                walk(e, false);
            }
            for e in body(&f.lets, &f.tail) {
                walk(e, false);
            }
        }
        (None, None) => {
            walk(&s.value, true);
            if let Some((lo, hi)) = &s.range {
                walk(lo, true);
                walk(hi, true);
            }
        }
    }
    (names, calls)
}

/// The statements statement `i` reads directly.
fn deps(file: &File, defs: &HashMap<&str, usize>, i: usize) -> Vec<usize> {
    let (names, calls) = reads(&file.stmts[i]);
    let called = calls
        .iter()
        .filter_map(|n| defs.get(n.as_str()).copied())
        .filter(|&j| file.stmts[j].kind == StmtKind::Fn);
    let mut d: Vec<usize> = names
        .iter()
        .filter_map(|n| defs.get(n.as_str()).copied())
        .chain(called)
        .filter(|&j| j != i)
        .collect();
    d.sort_unstable();
    d.dedup();
    d
}

/// Whether statement `i` reads `target`, directly or through other statements.
fn depends_on(file: &File, defs: &HashMap<&str, usize>, i: usize, target: usize) -> bool {
    let mut seen = vec![false; file.stmts.len()];
    let mut stack = vec![i];
    while let Some(j) = stack.pop() {
        if j == target {
            return true;
        }
        if std::mem::replace(&mut seen[j], true) {
            continue;
        }
        stack.extend(deps(file, defs, j));
    }
    false
}

pub fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

/// Just past the newline ending the line that contains `at`.
pub fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |n| at + n + 1)
}

pub fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Input `input` of the block at statement `to`.
fn block_input(file: &File, to: usize, input: usize) -> Result<(&Stmt, &BlockInput), String> {
    let s = file.stmts.get(to).ok_or("no such statement")?;
    let b = s
        .block
        .as_deref()
        .ok_or_else(|| format!("`{}` is not a block", s.name.name))?;
    let inp = b.inputs.get(input).ok_or("no such input")?;
    Ok((s, inp))
}

/// A literal widget binding (docs/reference/language.md): a number, a negated number, a colour,
/// `true` or `false`.
pub fn is_literal(e: &isoline_lang::ast::Expr) -> bool {
    match &e.kind {
        ExprKind::Number { .. } | ExprKind::Color(_) => true,
        ExprKind::Neg(x) => matches!(x.kind, ExprKind::Number { .. }),
        ExprKind::Name(id) => id.name == "true" || id.name == "false",
        _ => false,
    }
}

/// `text` after `edits`; if `text` was `fmt`-clean, the result is formatted
/// too (a no-op for the edited lines when they are already canonical).
pub fn finish(text: &str, edits: Vec<crate::wiring::Edit>) -> String {
    let new = crate::wiring::apply(text, edits);
    let was_clean = isoline_lang::fmt::format(text).is_ok_and(|f| f == text);
    match isoline_lang::fmt::format(&new) {
        Ok(f) if was_clean => f,
        _ => new,
    }
}

/// Wire `src` into input `input` of the block at statement `to`.
pub fn connect(
    text: &str,
    file: &File,
    src: &Source,
    to: usize,
    input: usize,
) -> Result<Rewrite, String> {
    let (target, inp) = block_input(file, to, input)?;
    let label = format!("{}.{}", target.name.name, inp.name.name);
    let defs = defs(file);
    let implicit = crate::graph::IMPLICIT.iter().any(|(n, _)| *n == src.name);
    let from = match defs.get(src.name.as_str()) {
        Some(&i) => Some(i),
        None if implicit => None,
        None => return Err(format!("`{}` is not defined", src.name)),
    };
    if let Some(i) = from
        && depends_on(file, &defs, i, to)
    {
        return Err(format!(
            "can't connect {} → {label}: it would create a cycle",
            src.text()
        ));
    }
    let with = src.text();
    let mut edits = Vec::new();
    let mut replaced = None;
    match &inp.binding {
        Some(b) => {
            if text.get(b.span.range()) == Some(with.as_str()) {
                return Err(format!("{label} already takes {with}"));
            }
            if is_literal(b) {
                replaced = Some(text[b.span.range()].to_string());
            }
            edits.push((b.span.range(), with.clone()));
        }
        None => {
            let end = inp.span.end as usize;
            edits.push((end..end, format!(" = {with}")));
        }
    }
    let mut moved = None;
    if let Some(i) = from
        && i > to
    {
        let h = hoist(text, file, i, to)?;
        edits.extend(h.edits);
        moved = Some(h.moved.join(", "));
    }
    Ok(Rewrite {
        text: finish(text, edits),
        moved,
        replaced,
    })
}

/// The edits that move a definition up, and what moved ([`hoist`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Hoist {
    pub edits: Vec<crate::wiring::Edit>,
    /// The names of the moved statements, in file order.
    pub moved: Vec<String>,
}

/// Move statement `src` to just above statement `before`, so that `before`
/// may read it (define-before-use, docs/reference/language.md): `src` goes with its attribute
/// lines, and so does, recursively, every statement it reads that is
/// defined after `before`. The moved statements keep their order. Nothing
/// moves when `src` is already above `before`.
///
/// Refused when `src` reads `before`, directly or not: the wire would close
/// a cycle.
pub fn hoist(text: &str, file: &File, src: usize, before: usize) -> Result<Hoist, String> {
    let (Some(s), Some(target)) = (file.stmts.get(src), file.stmts.get(before)) else {
        return Err("no such statement".into());
    };
    if src < before {
        return Ok(Hoist {
            edits: Vec::new(),
            moved: Vec::new(),
        });
    }
    let defs = defs(file);
    if depends_on(file, &defs, src, before) {
        return Err(format!(
            "can't move `{}` above `{}`: it would create a cycle",
            s.name.name, target.name.name
        ));
    }
    // `src` and everything it needs that is defined after `before`.
    let mut set = vec![src];
    let mut stack = vec![src];
    while let Some(j) = stack.pop() {
        for d in deps(file, &defs, j) {
            if d > before && !set.contains(&d) {
                set.push(d);
                stack.push(d);
            }
        }
    }
    set.sort_unstable();
    let nl = newline(text);
    let mut edits = Vec::new();
    let mut block = String::new();
    for &j in &set {
        let st = &file.stmts[j];
        let from = line_start(text, st.full_span().start as usize);
        let to = line_end(text, st.span.end as usize);
        block.push_str(&text[from..to]);
        if !block.ends_with('\n') {
            block.push_str(nl);
        }
        edits.push((from..to, String::new()));
    }
    let at = line_start(text, target.full_span().start as usize);
    edits.push((at..at, block));
    Ok(Hoist {
        edits,
        moved: set
            .iter()
            .map(|&j| file.stmts[j].name.name.clone())
            .collect(),
    })
}

/// The literal a disconnected input of type `ty` reverts to: the type's zero
/// value, except `sdf`, which reverts to an empty shape. `None` when the type
/// is unknown.
pub fn zero(ty: Option<Type>) -> Option<&'static str> {
    Some(match ty? {
        Type::Float => "0.0",
        Type::Int => "0",
        Type::Vec2 => "vec2(0.0, 0.0)",
        Type::Vec3 => "vec3(0.0, 0.0, 0.0)",
        Type::Vec4 => "vec4(0.0, 0.0, 0.0, 0.0)",
        Type::Color => "#000000",
        Type::Sdf => "as_sdf(1.0)",
    })
}

/// What input `input` of the block at statement `to` reverts to when its
/// wire is removed, in order of preference:
///
/// 1. `recorded`: the literal a connection replaced this session;
/// 2. for a wire from a param, the param's value (`rows: int = rows` →
///    `rows: int = 8`);
/// 3. the zero value of the input's type ([`zero`]).
///
/// `None` when none applies (an untyped input), and the binding is removed.
pub fn default_for(
    text: &str,
    file: &File,
    to: usize,
    input: usize,
    ty: Option<Type>,
    recorded: Option<&str>,
) -> Option<String> {
    if let Some(r) = recorded {
        return Some(r.to_string());
    }
    let (_, inp) = block_input(file, to, input).ok()?;
    if let Some(ExprKind::Name(id)) = inp.binding.as_ref().map(|b| &b.kind)
        && let Some(&i) = defs(file).get(id.name.as_str())
        && i < to
        && file.stmts[i].kind == StmtKind::Param
    {
        return Some(text[file.stmts[i].value.span.range()].trim().to_string());
    }
    zero(ty).map(str::to_string)
}

/// Remove the wire into input `input` of the block at statement `to`: its
/// binding becomes `default` or, without one, is removed (leaving the input
/// unconnected, E0220).
pub fn disconnect(
    text: &str,
    file: &File,
    to: usize,
    input: usize,
    default: Option<&str>,
) -> Result<String, String> {
    let (target, inp) = block_input(file, to, input)?;
    let b = inp
        .binding
        .as_ref()
        .ok_or_else(|| format!("{}.{} is not connected", target.name.name, inp.name.name))?;
    let edit = match default {
        Some(d) => (b.span.range(), d.to_string()),
        None => {
            let from = inp.ty.as_ref().map_or(inp.name.span, |t| t.span).end as usize;
            (from..b.span.end as usize, String::new())
        }
    };
    Ok(finish(text, vec![edit]))
}

/// Error diagnostics whose primary span lies in `span`.
pub fn errors_in(diags: &[isoline_lang::Diagnostic], span: Span) -> Vec<&isoline_lang::Diagnostic> {
    diags
        .iter()
        .filter(|d| d.is_error())
        .filter(|d| {
            d.primary
                .as_ref()
                .is_some_and(|l| span.start <= l.span.start && l.span.end <= span.end)
        })
        .collect()
}

/// The statement of kind `kind` called `name`.
fn stmt_named<'a>(file: &'a File, name: &str, kind: StmtKind) -> Option<&'a Stmt> {
    file.stmts
        .iter()
        .find(|s| s.kind == kind && s.name.name == name)
}

/// Check `new` (an edit of the text `old` was compiled from) the way the
/// compiler would, and refuse it with the first new error if block `block`
/// has more errors than before.
pub fn check_edit(old: &Compiled, new: &str, block: &str) -> Result<(), String> {
    check_stmt_edit(old, new, block, StmtKind::Block)
}

/// [`check_edit`] for any statement: `name` of kind `kind` (a block, or a
/// call or expression node's `let`, #85).
pub fn check_stmt_edit(
    old: &Compiled,
    new: &str,
    name: &str,
    kind: StmtKind,
) -> Result<(), String> {
    let parsed = isoline_lang::parser::parse(new);
    if let Some(d) = parsed.diagnostics.iter().find(|d| d.is_error()) {
        return Err(d.message.clone());
    }
    let (_, diags) = isoline_lang::check::check(&parsed.file, &[]);
    let span = |f: &File| stmt_named(f, name, kind).map_or(Span::default(), |s| s.span);
    let before = errors_in(&old.diagnostics, span(&old.file)).len();
    let after = errors_in(&diags, span(&parsed.file));
    if after.len() > before {
        return Err(after[0].message.clone());
    }
    Ok(())
}

/// [`connect`], then [`check_edit`]: the edit for a drop, or why it is
/// refused. `types` are the source's and the input's types, for the message
/// ("can't connect vec2 → sdf").
pub fn try_connect(
    text: &str,
    compiled: &Compiled,
    src: &Source,
    to: usize,
    input: usize,
    types: (Option<Type>, Option<Type>),
) -> Result<Rewrite, String> {
    let r = connect(text, &compiled.file, src, to, input)?;
    let block = &compiled.file.stmts[to].name.name;
    check_edit(compiled, &r.text, block).map_err(|why| match types {
        (Some(a), Some(b)) => format!("can't connect {a} → {b}"),
        _ => format!("can't connect {}: {why}", src.text()),
    })?;
    Ok(r)
}

/// Move a wire from one block input to another: the input `old` (statement,
/// input) is fed by `src`; connect `src` into input `input` of block `to`
/// ([`try_connect`]) and revert `old` by the #11 rules ([`default_for`],
/// [`disconnect`]), as one rewrite. `old_ty` and `recorded` are what
/// [`default_for`] takes for the old input.
#[allow(clippy::too_many_arguments)]
pub fn rewire(
    text: &str,
    compiled: &Compiled,
    src: &Source,
    old: (usize, usize),
    to: usize,
    input: usize,
    types: (Option<Type>, Option<Type>),
    (old_ty, recorded): (Option<Type>, Option<&str>),
) -> Result<Rewrite, String> {
    if old == (to, input) {
        return Err("the wire is already there".into());
    }
    let file = &compiled.file;
    let block = &file.stmts.get(old.0).ok_or("no such statement")?.name.name;
    let default = default_for(text, file, old.0, old.1, old_ty, recorded);
    let r = try_connect(text, compiled, src, to, input, types)?;
    // Connecting may have moved statements; the old block keeps its name.
    let parsed = isoline_lang::parser::parse(&r.text).file;
    let at = parsed
        .stmts
        .iter()
        .position(|s| s.kind == StmtKind::Block && &s.name.name == block)
        .ok_or("no such block")?;
    let text = disconnect(&r.text, &parsed, at, old.1, default.as_deref())?;
    Ok(Rewrite { text, ..r })
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_lang::{Options, compile};

    fn compiled(src: &str) -> Compiled {
        compile(
            src,
            &Options {
                width: 16,
                height: 16,
                ..Options::default()
            },
        )
    }

    fn stmt(file: &File, name: &str) -> usize {
        file.stmts
            .iter()
            .position(|s| s.name.name == name && s.kind != StmtKind::Out)
            .unwrap_or_else(|| panic!("no statement {name}"))
    }

    fn input(file: &File, block: &str, name: &str) -> usize {
        file.stmts[stmt(file, block)]
            .block
            .as_ref()
            .unwrap()
            .inputs
            .iter()
            .position(|i| i.name.name == name)
            .unwrap()
    }

    fn src(name: &str) -> Source {
        Source {
            name: name.into(),
            output: None,
        }
    }

    /// The text compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(
            isoline_lang::fmt::format(text).unwrap(),
            text,
            "not fmt-clean"
        );
    }

    fn example() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap()
    }

    /// `ex` with an extra statement at the end.
    fn example_with(extra: &str) -> String {
        let t = example() + extra;
        isoline_lang::fmt::format(&t).unwrap()
    }

    /// Connect `from` into `block.inp` of `text`, through the full check.
    fn wire(text: &str, from: Source, block: &str, inp: &str) -> Result<Rewrite, String> {
        let c = compiled(text);
        let to = stmt(&c.file, block);
        let k = input(&c.file, block, inp);
        try_connect(text, &c, &from, to, k, (None, None))
    }

    #[test]
    fn example_is_fmt_clean() {
        clean(&example());
    }

    #[test]
    fn connect_rewrites_a_binding() {
        let t = example_with("\n#[pos(320, 400)]\nparam grain = 0.01\n");
        // `grain` is defined after `mask`, so it moves up; a param reads nothing.
        let r = wire(&t, src("gap"), "mask", "soft").unwrap();
        assert!(
            r.text
                .contains("block mask(d: sdf = shape, soft: float = gap) -> m: float {")
        );
        assert_eq!(r.moved, None);
        assert_eq!(r.replaced.as_deref(), Some("0.004"));
        clean(&r.text);
        // Only the binding changed.
        assert_eq!(
            r.text.replace("soft: float = gap", "soft: float = 0.004"),
            t
        );
    }

    #[test]
    fn connect_inserts_a_missing_binding() {
        let t = example().replace("soft: float = 0.004", "soft: float");
        let c = compiled(&t);
        assert!(c.has_errors(), "E0220");
        let to = stmt(&c.file, "mask");
        let r = connect(&t, &c.file, &src("gap"), to, 1).unwrap();
        assert!(r.text.contains("soft: float = gap)"), "{}", r.text);
        assert_eq!(r.replaced, None);
        clean(&r.text);
        // An untyped input without a binding: ` = src` after the name.
        let t = example().replace("soft: float = 0.004", "soft");
        let c = compiled(&t);
        let r = connect(&t, &c.file, &src("gap"), stmt(&c.file, "mask"), 1).unwrap();
        assert!(
            r.text.contains("(d: sdf = shape, soft = gap)"),
            "{}",
            r.text
        );
        clean(&r.text);
    }

    const MULTI: &str = "\
param sea = 0.45

block terrain(freq: int = 6, sea: float = sea) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

let disc = as_sdf(length(uv - 0.5) - 0.3)

block shade(h: float = 0.5, p = uv, d: sdf = disc) -> c: float {
    h * (d |> fill(soft=0.01)) + length(p) * 0.0
}

out o = shade
";

    #[test]
    fn connect_names_an_output_of_a_multi_output_block() {
        clean(MULTI);
        let from = Source {
            name: "terrain".into(),
            output: Some("coast".into()),
        };
        let r = wire(MULTI, from, "shade", "h").unwrap();
        assert!(
            r.text
                .contains("block shade(h: float = terrain.coast, p = uv"),
            "{}",
            r.text
        );
        clean(&r.text);
        // Connecting what is already there is refused.
        let r = wire(MULTI, src("uv"), "shade", "p");
        assert!(r.unwrap_err().contains("already takes uv"));
        // A typed input: `h: float` takes a float but not a vec2.
        assert!(wire(MULTI, src("uv"), "shade", "h").is_err());
        assert!(wire(MULTI, src("sea"), "shade", "h").is_ok());
    }

    #[test]
    fn compatibility_follows_the_checker() {
        let c = compiled(MULTI);
        let to = stmt(&c.file, "shade");
        let try_ = |from: Source, inp: usize, types| try_connect(MULTI, &c, &from, to, inp, types);
        // vec2 → sdf is refused, with the types in the message.
        let e = try_(src("uv"), 2, (Some(Type::Vec2), Some(Type::Sdf))).unwrap_err();
        assert_eq!(e, "can't connect vec2 → sdf");
        // Implicit conversions the checker allows: int → float, sdf → float.
        let shape = Source {
            name: "terrain".into(),
            output: Some("height".into()),
        };
        assert!(try_(shape, 0, (None, None)).is_ok());
        let t = MULTI.replace(
            "out o = shade",
            "let ring = as_sdf(length(uv - 0.5) - 0.2)\nout o = shade",
        );
        let t = isoline_lang::fmt::format(&t).unwrap();
        assert!(wire(&t, src("ring"), "shade", "h").is_ok(), "sdf → float");
        assert!(wire(&t, src("ring"), "shade", "d").is_ok());
        // An untyped input takes anything its body accepts: `length(p)`
        // works on a float too.
        assert!(wire(&t, src("sea"), "shade", "p").is_ok());
        // An unknown type gives the checker's message.
        let e = try_(src("uv"), 2, (None, None)).unwrap_err();
        assert!(e.starts_with("can't connect uv: "), "{e}");
    }

    #[test]
    fn a_later_source_moves_above_the_block_with_its_attributes() {
        let t = example_with(
            "\n#[pos(320, 400), doc(\"grain\")]\nlet grain = perlin(uv, freq=8) * 0.01\n",
        );
        let r = wire(&t, src("grain"), "mask", "soft").unwrap();
        assert_eq!(r.moved.as_deref(), Some("grain"));
        clean(&r.text);
        let c = compiled(&r.text);
        let (g, m) = (stmt(&c.file, "grain"), stmt(&c.file, "mask"));
        assert_eq!(g + 1, m, "{}", r.text);
        assert!(r.text.contains(
            "#[pos(320, 400), doc(\"grain\")]\nlet grain = perlin(uv, freq=8) * 0.01\n\n#[pos(600, 80), preview]\nblock mask(d: sdf = shape, soft: float = grain)"
        ), "{}", r.text);
        // The attributes moved with it: nothing is left at the end.
        assert_eq!(r.text.matches("pos(320, 400)").count(), 1);
        assert!(r.text.trim_end().ends_with("b=0.0)"), "{}", r.text);
    }

    #[test]
    fn a_later_source_moves_up_with_what_it_needs() {
        // `late` reads `height`, which reads `mask`: a cycle.
        let t = example_with(
            "
let late = height * 0.01
",
        );
        let e = wire(&t, src("late"), "mask", "soft").unwrap_err();
        assert!(e.contains("cycle"), "{e}");
        // `late` reads `extra`, also defined after `mask`: both move, in
        // order, and `gap` (defined before `mask`) stays where it is.
        let t = example_with(
            "
let extra = perlin(uv, freq=3) * gap

#[pos(40, 40)]
let late = extra * 0.01
",
        );
        let r = wire(&t, src("late"), "mask", "soft").unwrap();
        assert_eq!(r.moved.as_deref(), Some("extra, late"));
        clean(&r.text);
        let c = compiled(&r.text);
        let (e, l, m) = (
            stmt(&c.file, "extra"),
            stmt(&c.file, "late"),
            stmt(&c.file, "mask"),
        );
        assert_eq!((e + 1, l + 1), (l, m), "{}", r.text);
        assert!(
            r.text.contains(
                "#[pos(40, 40)]
let late = extra * 0.01
"
            ),
            "{}",
            r.text
        );
    }

    #[test]
    fn hoist_moves_a_definition_and_its_needs_up() {
        let t = "let a = perlin(uv, freq=2)

out o = a

let c = 0.5

// helper
#[pos(20, 40)]
let b = c * 2.0
";
        let file = isoline_lang::parser::parse(t).file;
        let (o, b) = (1, 3);
        let h = hoist(t, &file, b, o).unwrap();
        assert_eq!(h.moved, ["c", "b"]);
        let out = crate::wiring::apply(t, h.edits);
        assert_eq!(
            out,
            "let a = perlin(uv, freq=2)

let c = 0.5
#[pos(20, 40)]
let b = c * 2.0
out o = a


// helper
"
        );
        // Then `o` may read `b`; fmt tidies the blank lines.
        let wired = out.replace("out o = a", "out o = b");
        let f = isoline_lang::fmt::format(&wired).unwrap();
        assert!(!compiled(&f).has_errors(), "{f}");
        assert_eq!(isoline_lang::fmt::format(&f).unwrap(), f);
        // Already above: nothing moves. A cycle is refused.
        assert_eq!(hoist(t, &file, stmt(&file, "a"), o).unwrap().moved.len(), 0);
        let t = "let a = 1.0
let m = a * 2.0
let n = m + 1.0
";
        let file = isoline_lang::parser::parse(t).file;
        let e = hoist(t, &file, 2, 0).unwrap_err();
        assert!(e.contains("cycle"), "{e}");
    }

    #[test]
    fn rewire_moves_a_wire_to_another_input() {
        let t = example();
        let c = compiled(&t);
        let (shape, mask) = (stmt(&c.file, "shape"), stmt(&c.file, "mask"));
        // The wire `shape → mask.d` moves to `mask.soft`: `d` reverts to
        // an empty shape and `soft` takes `shape` (sdf → float).
        let r = rewire(
            &t,
            &c,
            &src("shape"),
            (mask, 0),
            mask,
            1,
            (None, None),
            (Some(Type::Sdf), None),
        )
        .unwrap();
        assert!(
            r.text
                .contains("block mask(d: sdf = as_sdf(1.0), soft: float = shape)"),
            "{}",
            r.text
        );
        assert_eq!(r.replaced.as_deref(), Some("0.004"));
        clean(&r.text);
        // Onto an input it can't feed: refused, nothing changes.
        assert!(
            rewire(
                &t,
                &c,
                &src("rows"),
                (shape, 0),
                mask,
                0,
                (Some(Type::Int), Some(Type::Sdf)),
                (Some(Type::Int), None),
            )
            .is_err()
        );
        assert!(
            rewire(
                &t,
                &c,
                &src("rows"),
                (shape, 0),
                shape,
                0,
                (None, None),
                (None, None)
            )
            .is_err()
        );
    }

    #[test]
    fn cycles_are_refused() {
        let t = example();
        // A block into itself, and a downstream node into its source.
        let e = wire(&t, src("mask"), "mask", "soft").unwrap_err();
        assert!(e.contains("cycle"), "{e}");
        let e = wire(&t, src("mask"), "shape", "gap").unwrap_err();
        assert!(e.contains("would create a cycle"), "{e}");
        let e = wire(&t, src("height"), "shape", "gap").unwrap_err();
        assert!(e.contains("cycle"), "{e}");
    }

    #[test]
    fn disconnect_reverts_to_a_default() {
        let t = example();
        let c = compiled(&t);
        let (shape, mask) = (stmt(&c.file, "shape"), stmt(&c.file, "mask"));
        // A wire from a param reverts to the param's value.
        let d = default_for(&t, &c.file, shape, 0, Some(Type::Int), None);
        assert_eq!(d.as_deref(), Some("8"));
        let out = disconnect(&t, &c.file, shape, 0, d.as_deref()).unwrap();
        assert!(
            out.contains("block shape(rows: int = 8, cols: int = cols"),
            "{out}"
        );
        clean(&out);
        // A wire from a block reverts to the zero value of the type.
        let d = default_for(&t, &c.file, mask, 0, Some(Type::Sdf), None);
        assert_eq!(d.as_deref(), Some("as_sdf(1.0)"));
        let out = disconnect(&t, &c.file, mask, 0, d.as_deref()).unwrap();
        assert!(
            out.contains("block mask(d: sdf = as_sdf(1.0), soft"),
            "{out}"
        );
        clean(&out);
        // A literal recorded by the connection wins.
        assert_eq!(
            default_for(&t, &c.file, mask, 1, Some(Type::Float), Some("0.004")).as_deref(),
            Some("0.004")
        );
        // No type and nothing recorded: the binding goes (E0220).
        assert_eq!(default_for(&t, &c.file, mask, 0, None, None), None);
        let out = disconnect(&t, &c.file, mask, 0, None).unwrap();
        assert!(out.contains("block mask(d: sdf, soft"), "{out}");
        assert!(compiled(&out).diagnostics.iter().any(|d| d.code == "E0220"));
        // Every type's zero value is a valid binding of that type.
        for ty in [
            Type::Float,
            Type::Int,
            Type::Vec2,
            Type::Vec3,
            Type::Vec4,
            Type::Color,
            Type::Sdf,
        ] {
            let z = zero(Some(ty)).unwrap();
            let t = format!("block b(x: {ty} = {z}) -> val {{\n    x\n}}\n\nout o = b\n");
            let t = t.replace(
                "out o = b",
                if ty == Type::Int {
                    "out o = b * 1.0"
                } else {
                    "out o = b"
                },
            );
            let c = compiled(&t);
            assert!(!c.has_errors(), "{ty}: {t}\n{:?}", c.diagnostics);
        }
    }

    #[test]
    fn connect_then_disconnect_round_trips() {
        let t = example();
        let r = wire(&t, src("gap"), "mask", "soft").unwrap();
        let c = compiled(&r.text);
        let mask = stmt(&c.file, "mask");
        let d = default_for(
            &r.text,
            &c.file,
            mask,
            1,
            Some(Type::Float),
            r.replaced.as_deref(),
        );
        // `gap` is a param, but the recorded literal comes first.
        assert_eq!(d.as_deref(), Some("0.004"));
        assert_eq!(
            disconnect(&r.text, &c.file, mask, 1, d.as_deref()).unwrap(),
            t
        );
    }

    #[test]
    fn unformatted_files_are_edited_in_place() {
        let t = example().replace("let height = mask", "let   height =   mask");
        let r = wire(&t, src("gap"), "mask", "soft").unwrap();
        assert!(r.text.contains("let   height =   mask"));
        assert_eq!(
            r.text.replace("soft: float = gap", "soft: float = 0.004"),
            t
        );
    }

    #[test]
    fn deps_include_the_fns_a_statement_calls() {
        // A hoisted statement must keep the fns it calls above it (#68).
        let src = "let a = 1\nfn f(x: float) -> float = x\nblock b(v = 1.0) -> o {\n    f(v)\n}\nlet c = f(a) + b\n";
        let file = isoline_lang::parser::parse(src).file;
        let d = defs(&file);
        assert_eq!(deps(&file, &d, 3), vec![0, 1, 2]);
        assert_eq!(deps(&file, &d, 2), vec![1]);
        // A block output called like a method is not a fn.
        let src = "block t() -> (h, k) {\n    (h: 1, k: 2)\n}\nlet h = 3\nlet c = t.h\n";
        let file = isoline_lang::parser::parse(src).file;
        let d = defs(&file);
        assert_eq!(deps(&file, &d, 2), vec![0]);
    }
}
