//! Copy, cut and paste of canvas nodes (#105, docs/design/editor.md). The
//! clipboard holds plain isoline text: the copied statements with their
//! attributes (`#[pos]`, `#[uv]` instances, `#[preview]`, …), so it pastes
//! into the code pane or any editor as well.
//!
//! Pasting ([`paste`]) is a pipeline of small pure steps:
//!
//! 1. [`parse_clip`]: the clipboard must parse as statements;
//! 2. [`rename`]: a name the target file already has gets a fresh one, and
//!    the references among the pasted statements follow it; a `fn` the
//!    target already has, word for word, is not pasted twice;
//! 3. [`offset`]: every `#[pos]` moves by one offset, so the group's top-left
//!    corner lands at the cursor and its layout is kept (`#[uv]` offsets are
//!    relative to their node and need nothing);
//! 4. [`insertion`]: the group goes after the last definition it uses, else
//!    at the end;
//! 5. [`unwire`]: a reference to a name the target does not have becomes the
//!    parameter's default or a typed placeholder, so the result compiles.

use std::collections::{HashMap, HashSet};

use isoline_lang::ast::{CallStyle, Expr, ExprKind, File, Stmt, StmtKind};
use isoline_lang::builtins::{self, Dflt, Param};
use isoline_lang::lexer::{Tok, lex};
use isoline_lang::parser::parse;
use isoline_lang::{Compiled, Span};

use crate::ports::{line_end, line_start};
use crate::refactor::{Ctx, refs, wrap};
use crate::wiring::{Edit, apply};

/// What a paste of text that is not statements says.
pub const NOT_ISOLINE: &str = "clipboard isn't isoline";

/// The text of statement `s` with its attribute lines, whole lines.
fn chunk<'a>(text: &'a str, s: &Stmt) -> &'a str {
    let from = line_start(text, s.full_span().start as usize);
    let to = line_end(text, s.span.end as usize);
    text[from..to].trim_end_matches(['\r', '\n'])
}

/// The `fn`s of `file` that the statements `stmts` call, directly or through
/// other `fn`s, as statement indices.
fn called_fns(text: &str, file: &File, stmts: &[usize]) -> Vec<usize> {
    let fns: HashMap<&str, usize> = file
        .stmts
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == StmtKind::Fn)
        .map(|(i, s)| (s.name.name.as_str(), i))
        .collect();
    let mut found: Vec<usize> = Vec::new();
    let mut todo: Vec<usize> = stmts.to_vec();
    while let Some(i) = todo.pop() {
        let Some(s) = file.stmts.get(i) else {
            continue;
        };
        let body = &text[s.span.range()];
        for t in lex(body).tokens {
            if t.tok != Tok::Ident {
                continue;
            }
            if let Some(&f) = fns.get(&body[t.span.range()])
                && f != i
                && !found.contains(&f)
                && !stmts.contains(&f)
            {
                found.push(f);
                todo.push(f);
            }
        }
    }
    found
}

/// The clipboard text for the statements `items` of `text` (#105), each
/// with its node's top-left corner: the statements in source order, with
/// their attributes, plus the `fn`s they call. A statement without a
/// `#[pos]` gets one at its corner, so the layout pastes as it looks.
/// `None` when nothing can be copied.
pub fn serialise(text: &str, file: &File, items: &[(usize, (i64, i64))]) -> Option<String> {
    let mut idx: Vec<usize> = items
        .iter()
        .map(|(i, _)| *i)
        .filter(|&i| file.stmts.get(i).is_some_and(|s| s.kind != StmtKind::Set))
        .collect();
    idx.extend(called_fns(text, file, &idx));
    idx.sort_unstable();
    idx.dedup();
    if idx.is_empty() {
        return None;
    }
    let out: String = idx
        .iter()
        .map(|&i| format!("{}\n", chunk(text, &file.stmts[i])))
        .collect::<Vec<_>>()
        .join("\n");
    let parsed = parse(&out).file;
    let moves: Vec<(usize, i64, i64)> = idx
        .iter()
        .enumerate()
        .filter(|(_, i)| crate::placement::read_pos(&file.stmts[**i]).is_none())
        .filter_map(|(j, i)| {
            let at = items.iter().find(|(k, _)| k == i)?.1;
            (file.stmts[*i].kind != StmtKind::Fn).then_some((j, at.0, at.1))
        })
        .collect();
    Some(crate::placement::set_positions(&out, &parsed, &moves))
}

/// The clipboard as statements, or [`NOT_ISOLINE`].
pub fn parse_clip(clip: &str) -> Result<File, String> {
    let p = parse(clip);
    if p.diagnostics.iter().any(|d| d.is_error())
        || !p.file.errors.is_empty()
        || p.file.stmts.is_empty()
    {
        return Err(NOT_ISOLINE.into());
    }
    if p.file.stmts.iter().any(|s| s.kind == StmtKind::Set) {
        return Err("a `set` can't be pasted onto the canvas".into());
    }
    Ok(p.file)
}

/// The result of [`rename`].
#[derive(Clone, Debug, PartialEq)]
pub struct Renamed {
    pub text: String,
    /// Each renamed name, old and new.
    pub renamed: Vec<(String, String)>,
}

/// A name for pasted `name`: itself unless the target or the paste already
/// has it, else a fresh `name2`, `name3`, … (`fbm2` gives `fbm3`).
fn fresh(target: &File, name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(name) && !target.stmts.iter().any(|s| s.name.name == name) {
        return name.to_string();
    }
    let ok = |n: &str| crate::palette::free(target, n) && !taken.contains(n);
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let base = if trimmed.is_empty() { name } else { trimmed };
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|n| ok(n))
        .unwrap_or_default()
}

/// Rename the statements of `clip` (its text, parsed as `file`) whose names
/// the target (`text`, parsed as `target`) already has, and every reference
/// among them to match, so the pasted group stays wired to itself. A `let`
/// and an `out` of one name keep sharing it. A `fn` the target has with the
/// same text is dropped (the paste calls the target's); one with other text
/// is renamed with its calls.
pub fn rename(clip: &str, file: &File, text: &str, target: &File) -> Renamed {
    let mut taken: HashSet<String> = HashSet::new();
    let mut map: HashMap<String, String> = HashMap::new();
    let mut fns: HashMap<String, String> = HashMap::new();
    let mut drop: Vec<usize> = Vec::new();
    for (i, s) in file.stmts.iter().enumerate() {
        let name = &s.name.name;
        if s.kind == StmtKind::Fn {
            let same = target
                .stmts
                .iter()
                .find(|t| t.kind == StmtKind::Fn && t.name.name == *name)
                .and_then(|t| text.get(t.span.range()));
            if same == Some(&clip[s.span.range()]) {
                drop.push(i);
                taken.insert(name.clone());
                continue;
            }
            let new = fresh(target, name, &taken);
            taken.insert(new.clone());
            if new != *name {
                fns.insert(name.clone(), new);
            }
            continue;
        }
        if map.contains_key(name) {
            continue;
        }
        let new = fresh(target, name, &taken);
        taken.insert(new.clone());
        map.insert(name.clone(), new);
    }
    let mut edits: Vec<Edit> = Vec::new();
    let mut renamed = Vec::new();
    for (old, new) in &map {
        if old == new {
            continue;
        }
        renamed.push((old.clone(), new.clone()));
        for s in file
            .stmts
            .iter()
            .filter(|s| s.name.name == *old && s.kind != StmtKind::Fn)
        {
            edits.push((s.name.span.range(), new.clone()));
        }
        // References to it: only a defined value is referred to.
        if crate::refactor::def_of(file, old).is_some() {
            for r in refs(file, old) {
                edits.push((r.name.range(), new.clone()));
            }
        }
    }
    // A renamed `fn`: its name wherever it appears (definition and calls).
    for t in lex(clip).tokens {
        if t.tok == Tok::Ident
            && let Some(new) = fns.get(&clip[t.span.range()])
        {
            edits.push((t.span.range(), new.clone()));
        }
    }
    for (old, new) in &fns {
        renamed.push((old.clone(), new.clone()));
    }
    for &i in &drop {
        let s = &file.stmts[i];
        let from = line_start(clip, s.full_span().start as usize);
        let to = line_end(clip, s.span.end as usize);
        edits.push((from..to, String::new()));
    }
    renamed.sort();
    Renamed {
        // A dropped first `fn` leaves its blank line.
        text: apply(clip, edits)
            .trim_start_matches(['\r', '\n'])
            .to_string(),
        renamed,
    }
}

/// How far to move every pasted `#[pos]` so the group's top-left corner
/// lands on `at` (snapped to the grid). `None` when nothing has a `#[pos]`.
pub fn offset(file: &File, at: (f32, f32)) -> Option<(i64, i64)> {
    let corners: Vec<(f64, f64)> = file
        .stmts
        .iter()
        .filter_map(crate::placement::read_pos)
        .collect();
    let x = corners.iter().map(|c| c.0).reduce(f64::min)?;
    let y = corners.iter().map(|c| c.1).reduce(f64::min)?;
    Some((
        crate::placement::snap(at.0) - x.round() as i64,
        crate::placement::snap(at.1) - y.round() as i64,
    ))
}

/// `clip` (parsed as `file`) with every `#[pos]` moved by `by`.
fn shifted(clip: &str, file: &File, by: (i64, i64)) -> String {
    let moves: Vec<(usize, i64, i64)> = file
        .stmts
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let (x, y) = crate::placement::read_pos(s)?;
            Some((i, x.round() as i64 + by.0, y.round() as i64 + by.1))
        })
        .collect();
    crate::placement::set_positions(clip, file, &moves)
}

/// Where in `text` (parsed as `target`) the statements of `file` go: just
/// after the last statement of the target they use (a value or a `fn`),
/// else at the end. A byte offset at a line start (or the end).
pub fn insertion(text: &str, target: &File, file: &File, clip: &str) -> usize {
    let idents: HashSet<&str> = lex(clip)
        .tokens
        .iter()
        .filter(|t| t.tok == Tok::Ident)
        .map(|t| &clip[t.span.range()])
        .collect();
    let defined: HashSet<&str> = file
        .stmts
        .iter()
        .filter(|s| s.kind != StmtKind::Out)
        .map(|s| s.name.name.as_str())
        .collect();
    let last = target
        .stmts
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            let n = s.name.name.as_str();
            if defined.contains(n) {
                return false;
            }
            match s.kind {
                StmtKind::Fn => idents.contains(n),
                StmtKind::Param | StmtKind::Let | StmtKind::Block => !refs(file, n).is_empty(),
                _ => false,
            }
        })
        .map(|(i, _)| i)
        .max();
    match last {
        Some(i) => line_end(text, target.stmts[i].span.end as usize),
        None => text.len(),
    }
}

/// Where the reference at `at` sits in `e` (context `ctx`): the span to
/// replace (a whole `name.output`), its context, and the builtin parameter
/// it fills when it is a whole call argument.
fn locate(e: &Expr, ctx: Ctx, at: Span) -> Option<(Span, Ctx, Option<&'static Param>)> {
    match &e.kind {
        ExprKind::Name(id) if id.span == at => Some((at, ctx, None)),
        ExprKind::Call { func, args, style } => {
            if matches!(style, CallStyle::Method { parens: false })
                && args.len() == 1
                && matches!(&args[0].value.kind, ExprKind::Name(id) if id.span == at)
                && builtins::lookup(&func.name).is_empty()
            {
                return Some((e.span, ctx, None));
            }
            for (j, a) in args.iter().enumerate() {
                let c = match (style, j) {
                    (CallStyle::Method { .. }, 0) => Ctx::Postfix,
                    (CallStyle::Pipe { .. }, 0) => Ctx::Operand,
                    _ => Ctx::Free,
                };
                if matches!(&a.value.kind, ExprKind::Name(id) if id.span == at) {
                    let param = builtins::lookup(&func.name)
                        .first()
                        .and_then(|b| match &a.name {
                            Some(n) => b.params.iter().find(|p| p.name == n.name),
                            None => b.params.get(j),
                        });
                    return Some((at, c, param));
                }
                if let Some(found) = locate(&a.value, c, at) {
                    return Some(found);
                }
            }
            None
        }
        ExprKind::Neg(x) => locate(x, Ctx::Operand, at),
        ExprKind::Paren(x) => locate(x, Ctx::Free, at),
        ExprKind::Swizzle { base, .. } => locate(base, Ctx::Postfix, at),
        ExprKind::Binary { lhs, rhs, .. } => {
            locate(lhs, Ctx::Operand, at).or_else(|| locate(rhs, Ctx::Operand, at))
        }
        ExprKind::Stops(s) => s
            .iter()
            .find_map(|(a, b)| locate(a, Ctx::Free, at).or_else(|| locate(b, Ctx::Free, at))),
        _ => None,
    }
}

/// The top-level expressions of `s`: a block's input bindings, else its
/// value and a param's range.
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

/// What may stand in for an unknown reference, best first: the parameter's
/// default (or its typed placeholder), then a zero of each type.
fn candidates(param: Option<&Param>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if let Some(p) = param {
        v.push(match p.default {
            Dflt::Required => crate::palette::placeholder(p.kind),
            Dflt::Num(x) => crate::palette::number(x, p.kind),
            Dflt::Uv => "uv".into(),
            Dflt::Enum(s) => s.into(),
        });
    }
    v.extend(
        [
            "0.0",
            "vec2(0.0, 0.0)",
            "vec3(0.0, 0.0, 0.0)",
            "vec4(0.0, 0.0, 0.0, 0.0)",
            "#000000",
            "as_sdf(1.0)",
            "0",
        ]
        .map(String::from),
    );
    v
}

/// The unknown-name errors (E0201) of `c` inside statements `range`.
fn unknown(c: &Compiled, range: std::ops::Range<usize>) -> Option<(usize, Span)> {
    c.diagnostics.iter().find_map(|d| {
        if d.code != "E0201" {
            return None;
        }
        let at = d.primary.as_ref()?.span;
        let i = range.clone().find(|&i| {
            let s = &c.file.stmts[i];
            s.span.start <= at.start && at.end <= s.span.end
        })?;
        Some((i, at))
    })
}

/// Unwire the pasted statements `range` of `text` from names the file does
/// not have (#105): each such reference becomes the first of
/// [`candidates`] that removes the error. Returns the text and the names.
pub fn unwire(text: &str, range: std::ops::Range<usize>) -> Result<(String, Vec<String>), String> {
    let mut out = text.to_string();
    let mut names: Vec<String> = Vec::new();
    for _ in 0..64 {
        let c = crate::refactor::compile(&out);
        let Some((i, at)) = unknown(&c, range.clone()) else {
            return Ok((out, names));
        };
        let name = out[at.range()].to_string();
        let s = &c.file.stmts[i];
        let (span, ctx, param) = top_exprs(s)
            .into_iter()
            .find_map(|e| locate(e, Ctx::Free, at))
            .ok_or_else(|| format!("can't unwire `{name}`"))?;
        let before = c.error_count();
        let fixed = candidates(param).into_iter().find_map(|lit| {
            let t = apply(&out, vec![(span.range(), wrap(&lit, ctx))]);
            (crate::refactor::compile(&t).error_count() < before).then_some(t)
        });
        out = fixed.ok_or_else(|| format!("can't unwire `{name}`"))?;
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Err("too many inputs to unwire".into())
}

/// The result of [`paste`].
#[derive(Clone, Debug, PartialEq)]
pub struct Pasted {
    pub text: String,
    /// The pasted statements, by name and kind, to select (fns excluded).
    pub nodes: Vec<(String, StmtKind)>,
    /// Names the target does not have, whose references were unwired.
    pub unwired: Vec<String>,
}

/// Paste `clip` into `text` (#105) with the group's top-left corner at `at`
/// (canvas units): renamed where names clash, placed at the cursor, after
/// what it uses, and unwired from names the file lacks. The result compiles
/// with no more errors than `text` had, or nothing is pasted.
pub fn paste(text: &str, clip: &str, at: (f32, f32)) -> Result<Pasted, String> {
    let file = parse_clip(clip)?;
    let target = parse(text).file;
    let r = rename(clip, &file, text, &target);
    let file = parse(&r.text).file;
    let moved = match offset(&file, at) {
        Some(by) => shifted(&r.text, &file, by),
        None => r.text.clone(),
    };
    let file = parse(&moved).file;
    let body = moved.trim_matches(['\r', '\n']).to_string();
    let off = insertion(text, &target, &file, &moved);
    let nl = crate::ports::newline(text);
    let mut chunk = String::new();
    if off > 0 && !text[..off].ends_with('\n') {
        chunk.push_str(nl);
    }
    if off > 0 {
        chunk.push_str(nl);
    }
    chunk.push_str(&body);
    chunk.push_str(nl);
    if off < text.len() {
        chunk.push_str(nl);
    }
    let joined = apply(text, vec![(off..off, chunk)]);
    let first = target
        .stmts
        .iter()
        .filter(|s| (s.span.start as usize) < off)
        .count();
    let (out, unwired) = unwire(&joined, first..first + file.stmts.len())?;
    let before = crate::refactor::compile(text).error_count();
    let c = crate::refactor::compile(&out);
    if c.error_count() > before {
        let first = c
            .diagnostics
            .iter()
            .find(|d| d.is_error())
            .map_or(String::new(), |d| d.message.clone());
        return Err(format!("can't paste: {first}"));
    }
    Ok(Pasted {
        text: crate::refactor::tidy(text, out),
        nodes: file
            .stmts
            .iter()
            .filter(|s| s.kind != StmtKind::Fn)
            .map(|s| (s.name.name.clone(), s.kind))
            .collect(),
        unwired,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "\
param k = 4 in 1..16

fn half(x: float) -> float = x * 0.5

#[pos(200, 0), uv(-160, 0)]
let a = fbm(uv, freq=k)

#[pos(400, 40)]
let b = half(a) * 2.0

#[pos(600, 0)]
out o = b
";

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn sound(text: &str) {
        let c = crate::refactor::compile(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(
            isoline_lang::fmt::format(text).as_deref(),
            Ok(text),
            "not fmt-stable"
        );
    }

    fn stmt(file: &File, name: &str, kind: StmtKind) -> usize {
        file.stmts
            .iter()
            .position(|s| s.name.name == name && s.kind == kind)
            .unwrap()
    }

    fn copied(src: &str, names: &[(&str, StmtKind)]) -> String {
        let f = parse(src).file;
        let items: Vec<(usize, (i64, i64))> = names
            .iter()
            .map(|(n, k)| (stmt(&f, n, *k), (20, 20)))
            .collect();
        serialise(src, &f, &items).unwrap()
    }

    #[test]
    fn serialising_a_selection() {
        sound(SRC);
        let clip = copied(SRC, &[("b", StmtKind::Let), ("a", StmtKind::Let)]);
        // Source order, attributes kept, and the `fn` it calls.
        assert_eq!(
            clip,
            "fn half(x: float) -> float = x * 0.5\n\n#[pos(200, 0), uv(-160, 0)]\nlet a = fbm(uv, freq=k)\n\n#[pos(400, 40)]\nlet b = half(a) * 2.0\n"
        );
        // A node without `#[pos]` gets its corner.
        let clip = copied("let n = uv.x\nout o = n\n", &[("n", StmtKind::Let)]);
        assert_eq!(clip, "#[pos(20, 20)]\nlet n = uv.x\n");
        assert!(serialise(SRC, &parse(SRC).file, &[]).is_none());
    }

    #[test]
    fn parsing_the_clipboard() {
        assert!(parse_clip("let a = 1.0\n").is_ok());
        for bad in ["hello world", "", "let a = (", "fbm(uv)"] {
            assert_eq!(parse_clip(bad).unwrap_err(), NOT_ISOLINE, "{bad:?}");
        }
    }

    #[test]
    fn the_offset_puts_the_corner_at_the_cursor() {
        let f =
            parse("#[pos(200, 40)]\nlet a = 1.0\n#[pos(400, 0)]\nlet b = 2.0\nlet c = 3.0\n").file;
        // The cursor snaps to the grid: (60, 120).
        assert_eq!(offset(&f, (61.0, 118.0)), Some((-140, 120)));
        assert_eq!(offset(&parse("let a = 1.0\n").file, (0.0, 0.0)), None);
    }

    #[test]
    fn renaming_rewrites_internal_references() {
        let clip = copied(SRC, &[("a", StmtKind::Let), ("b", StmtKind::Let)]);
        let f = parse(&clip).file;
        let r = rename(&clip, &f, SRC, &parse(SRC).file);
        // `half` is the same function: not pasted twice.
        assert_eq!(
            r.text,
            "#[pos(200, 0), uv(-160, 0)]\nlet a2 = fbm(uv, freq=k)\n\n#[pos(400, 40)]\nlet b2 = half(a2) * 2.0\n"
        );
        assert_eq!(
            r.renamed,
            [("a".into(), "a2".into()), ("b".into(), "b2".into())]
        );
        // A `fn` with other text is renamed with its calls.
        let other = "fn half(x: float) -> float = x * 0.25\nout o = 1.0\n";
        let r = rename(&clip, &f, other, &parse(other).file);
        assert!(
            r.text
                .starts_with("fn half2(x: float) -> float = x * 0.5\n"),
            "{}",
            r.text
        );
        assert!(r.text.contains("let b = half2(a) * 2.0"), "{}", r.text);
    }

    #[test]
    fn paste_into_the_same_file() {
        let clip = copied(SRC, &[("a", StmtKind::Let), ("b", StmtKind::Let)]);
        let p = paste(SRC, &clip, (200.0, 300.0)).unwrap();
        sound(&p.text);
        // Wired to itself and to the file's `k`; the layout kept at the
        // cursor; the uv instance as it was.
        assert!(
            p.text.contains(
                "#[pos(200, 300), uv(-160, 0)]\nlet a2 = fbm(uv, freq=k)\n\n#[pos(400, 340)]\nlet b2 = half(a2) * 2.0\n"
            ),
            "{}",
            p.text
        );
        assert!(p.unwired.is_empty());
        assert_eq!(
            p.nodes,
            [("a2".into(), StmtKind::Let), ("b2".into(), StmtKind::Let)]
        );
        // After what it uses (`k`, `half`): right after `half`, before `a`.
        let at = |s: &str| p.text.find(s).unwrap();
        assert!(at("fn half") < at("let a2") && at("let a2") < at("let a = "));
        // Again: new names again.
        let q = paste(&p.text, &clip, (0.0, 0.0)).unwrap();
        sound(&q.text);
        assert!(q.text.contains("let a3 = ") && q.text.contains("let b3 = half(a3)"));
    }

    #[test]
    fn paste_into_an_empty_file_unwires_what_it_lacks() {
        let clip = copied(SRC, &[("a", StmtKind::Let), ("b", StmtKind::Let)]);
        let p = paste("", &clip, (0.0, 0.0)).unwrap();
        sound(&p.text);
        // `half` comes along; `k` does not exist: `freq` gets its default.
        assert!(
            p.text.starts_with("fn half(x: float) -> float = x * 0.5\n"),
            "{}",
            p.text
        );
        assert!(p.text.contains("let a = fbm(uv, freq=4)\n"), "{}", p.text);
        assert_eq!(p.unwired, ["k"]);
        // Only `b`: `a` is gone, and becomes a placeholder of `half`'s type.
        let clip = copied(SRC, &[("b", StmtKind::Let)]);
        let p = paste("", &clip, (0.0, 0.0)).unwrap();
        sound(&p.text);
        assert!(p.text.contains("let b = half(0.0) * 2.0\n"), "{}", p.text);
        assert_eq!(p.unwired, ["a"]);
    }

    #[test]
    fn paste_into_another_file() {
        // The other file has an `a` (kept: the paste is wired to it) and a
        // `b` (the pasted `b` is renamed).
        let other =
            "#[pos(0, 0)]\nlet a = perlin(uv)\n\n#[pos(0, 200)]\nlet b = a * 3.0\n\nout q = b\n";
        let clip = copied(SRC, &[("b", StmtKind::Let), ("o", StmtKind::Out)]);
        let p = paste(other, &clip, (300.0, 0.0)).unwrap();
        sound(&p.text);
        assert!(p.text.contains("let b2 = half(a) * 2.0\n"), "{}", p.text);
        assert!(p.text.contains("out o = b2\n"), "{}", p.text);
        assert!(p.unwired.is_empty());
        // Goes after `a`, the last thing it uses.
        let at = |s: &str| p.text.find(s).unwrap();
        assert!(at("let a =") < at("let b2") && at("let b2") < at("let b = a"));
    }

    #[test]
    fn blocks_and_their_outputs() {
        let src = "\
#[pos(0, 0)]
block t(f: float = 2.0) -> (h: float, c: float) {
    let n = fbm(uv, freq=8) * f
    (h: n, c: 1.0 - n)
}

#[pos(200, 0)]
let m = t.h * t.c

out o = m
";
        sound(src);
        let clip = copied(src, &[("t", StmtKind::Block), ("m", StmtKind::Let)]);
        let p = paste(src, &clip, (0.0, 300.0)).unwrap();
        sound(&p.text);
        assert!(p.text.contains("block t2(f: float = 2.0)"), "{}", p.text);
        assert!(p.text.contains("let m2 = t2.h * t2.c\n"), "{}", p.text);
        // Without the block, `t.h` is unwired whole.
        let clip = copied(src, &[("m", StmtKind::Let)]);
        let p = paste("", &clip, (0.0, 0.0)).unwrap();
        sound(&p.text);
        assert!(p.text.contains("let m = 0.0 * 0.0\n"), "{}", p.text);
        assert_eq!(p.unwired, ["t"]);
    }

    #[test]
    fn not_isoline_changes_nothing() {
        assert_eq!(paste(SRC, "hello", (0.0, 0.0)).unwrap_err(), NOT_ISOLINE);
    }

    #[test]
    fn insertion_point() {
        let target = parse(SRC).file;
        let at = |clip: &str| insertion(SRC, &target, &parse(clip).file, clip);
        // Nothing used: the end.
        assert_eq!(at("let z = 1.0\n"), SRC.len());
        // Right after `k`'s line.
        assert_eq!(
            at("let z = k * 2.0\n"),
            SRC.find("\n\nfn half").unwrap() + 1
        );
        // After `b`, the last thing it uses.
        assert_eq!(
            at("let z = a + b\n"),
            SRC.find("\n\n#[pos(600").unwrap() + 1
        );
    }
}
