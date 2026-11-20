//! Graph-pane wiring edits (docs/DESIGN.md §14.3), applied as text edits.
//!
//! These are the rules for plain `let` and `out` nodes (open question 31);
//! block inputs are wired per port by [`crate::ports`].
//!
//! - **connect A → B**: B's *source input* is rewritten to `A` (written
//!   `a.b` for an output of a block with several outputs). The source input
//!   is found by following first operands down from B's value: a call's first
//!   argument (so the start of a `|>` chain), a binary operator's left side, a
//!   swizzle's base, a parenthesised or negated expression, until a name or
//!   literal is reached. `let h = cells |> smoothstep(0, 1)` connected from
//!   `n` becomes `let h = n |> smoothstep(0, 1)`. If A is defined after B,
//!   A moves up above B with what it needs ([`crate::ports::hoist`]); a
//!   cycle is refused.
//! - **bypass A in B**: every reference to `A` inside B is replaced by A's own
//!   source input (or, for a param, its literal value), as if A were removed
//!   from between its input and B.
//!
//! Both return the edits; the caller applies them and recompiles, and the
//! checker reports anything that no longer type-checks.

use std::ops::Range;

use isoline_lang::ast::{Expr, ExprKind, File, Stmt, StmtKind};

pub type Edit = (Range<usize>, String);

/// The leaf that feeds `e`, following first operands.
pub fn source_input(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Call { args, .. } if !args.is_empty() => source_input(&args[0].value),
        ExprKind::Binary { lhs, .. } => source_input(lhs),
        ExprKind::Neg(x) | ExprKind::Paren(x) => source_input(x),
        ExprKind::Swizzle { base, .. } => source_input(base),
        _ => e,
    }
}

fn find<'a>(file: &'a File, name: &str) -> Option<(usize, &'a Stmt)> {
    file.stmts
        .iter()
        .enumerate()
        .find(|(_, s)| s.name.name == name && matches!(s.kind, StmtKind::Let | StmtKind::Param))
}

/// Make `from` (a `let`, `param` or block name) the source input of
/// statement `to`, written as `with` (`from`, or `from.output`). When `from`
/// is defined after `to`, it moves up with what it needs
/// ([`crate::ports::hoist`]); the second value names what moved.
pub fn connect(
    text: &str,
    file: &File,
    from: &str,
    with: &str,
    to: usize,
) -> Result<(Vec<Edit>, Option<String>), String> {
    let target = file.stmts.get(to).ok_or("no such statement")?;
    if target.kind == StmtKind::Param || target.kind == StmtKind::Set {
        return Err(format!(
            "`{}` is a {}; its value must be a constant",
            target.name.name,
            target.kind.keyword()
        ));
    }
    let leaf = source_input(&target.value);
    if let ExprKind::Name(id) = &leaf.kind
        && id.name == with
    {
        return Err(format!("`{}` already takes `{with}`", target.name.name));
    }
    let mut edits = vec![(leaf.span.range(), with.to_string())];
    let mut moved = None;
    if !crate::graph::IMPLICIT.iter().any(|(n, _)| *n == from) {
        let (i, _) = file
            .stmts
            .iter()
            .enumerate()
            .find(|(_, s)| {
                s.name.name == from
                    && matches!(s.kind, StmtKind::Let | StmtKind::Param | StmtKind::Block)
            })
            .ok_or_else(|| format!("`{from}` is not a let, param or block"))?;
        if i == to {
            return Err(format!("can't connect `{from}` to itself"));
        }
        let h = crate::ports::hoist(text, file, i, to)?;
        if !h.moved.is_empty() {
            moved = Some(h.moved.join(", "));
        }
        edits.extend(h.edits);
    }
    Ok((edits, moved))
}

/// Replace references to `node` inside statement `inside` by `node`'s input.
pub fn bypass(src: &str, file: &File, node: &str, inside: usize) -> Result<Vec<Edit>, String> {
    let target = file.stmts.get(inside).ok_or("no such statement")?;
    if node == "uv" {
        return Err("`uv` has no input to bypass to".into());
    }
    let (_, def) = find(file, node).ok_or_else(|| format!("`{node}` is not a let or param"))?;
    let replacement = if def.kind == StmtKind::Param {
        src[def.value.span.range()].to_string()
    } else {
        let leaf = source_input(&def.value);
        let text = src[leaf.span.range()].to_string();
        if matches!(
            leaf.kind,
            ExprKind::Name(_) | ExprKind::Number { .. } | ExprKind::Color(_)
        ) {
            text
        } else {
            format!("({text})")
        }
    };
    let mut edits = Vec::new();
    target.value.walk(&mut |e| {
        if let ExprKind::Name(id) = &e.kind
            && id.name == node
        {
            edits.push((e.span.range(), replacement.clone()));
        }
    });
    if edits.is_empty() {
        return Err(format!("`{}` does not use `{node}`", target.name.name));
    }
    Ok(edits)
}

/// Apply non-overlapping edits to `text`.
pub fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = text.to_string();
    for (r, s) in edits {
        out.replace_range(r, &s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "\
param k = 3
let n = fbm(uv, freq=k)
let cells = worley(uv, freq=4)
let h = cells |> smoothstep(0.0, 0.6) |> invert
let m = (h * 2.0).x
out o = h
";

    fn idx(file: &File, name: &str) -> usize {
        file.stmts.iter().position(|s| s.name.name == name).unwrap()
    }

    #[test]
    fn connect_rewrites_the_source_input() {
        let file = isoline_lang::parser::parse(SRC).file;
        let c = |from: &str, with: &str, to: &str| connect(SRC, &file, from, with, idx(&file, to));
        let (e, moved) = c("n", "n", "h").unwrap();
        assert_eq!(moved, None);
        let out = apply(SRC, e);
        assert!(
            out.contains("let h = n |> smoothstep(0.0, 0.6) |> invert\n"),
            "{out}"
        );
        // Through parens, binary operators and swizzles.
        let (e, _) = c("n", "n", "m").unwrap();
        assert!(apply(SRC, e).contains("let m = (n * 2.0).x\n"));
        // The first argument of a plain call.
        let (e, _) = c("k", "k", "cells").unwrap();
        assert!(apply(SRC, e).contains("let cells = worley(k, freq=4)\n"));
        let out = apply(SRC, c("n", "n", "h").unwrap().0);
        assert!(
            isoline_lang::compile(&out, &Default::default())
                .program
                .is_some()
        );
    }

    #[test]
    fn connect_rejects_bad_targets() {
        let file = isoline_lang::parser::parse(SRC).file;
        let c = |from: &str, to: &str| connect(SRC, &file, from, from, idx(&file, to));
        // `m` reads `h`: wiring `m` into `h` would close a cycle.
        assert!(c("m", "h").unwrap_err().contains("cycle"));
        assert!(c("n", "k").unwrap_err().contains("constant"));
        assert!(c("cells", "h").unwrap_err().contains("already"));
        assert!(c("h", "h").unwrap_err().contains("itself"));
    }

    #[test]
    fn connect_moves_a_later_source_up() {
        // `h` (and `cells`, which it reads) move above `n`; `uv` and `k`
        // stay. A formatted file stays formatted.
        let src = isoline_lang::fmt::format(SRC).unwrap();
        let file = isoline_lang::parser::parse(&src).file;
        let (e, moved) = connect(&src, &file, "h", "h", idx(&file, "n")).unwrap();
        assert_eq!(moved.as_deref(), Some("cells, h"));
        let out = crate::ports::finish(&src, e);
        assert_eq!(
            out,
            "\
param k   = 3
let cells = worley(uv, freq=4)
let h     = cells |> smoothstep(0.0, 0.6) |> invert
let n     = fbm(h, freq=k)
let m     = (h * 2.0).x
out o     = h
"
        );
        let file = isoline_lang::parser::parse(&out).file;
        assert_eq!(idx(&file, "h") + 1, idx(&file, "n"));
        assert_eq!(isoline_lang::fmt::format(&out).unwrap(), out);
        // A source that type-checks there compiles, too.
        let src = "let a = perlin(uv, freq=2)\nout o = a\nlet b = a * 0.5\n";
        let file = isoline_lang::parser::parse(src).file;
        let (e, _) = connect(src, &file, "b", "b", 1).unwrap();
        let out = crate::ports::finish(src, e);
        assert_eq!(
            out,
            "let a = perlin(uv, freq=2)\nlet b = a * 0.5\nout o = b\n"
        );
        assert!(!isoline_lang::compile(&out, &Default::default()).has_errors());
    }

    #[test]
    fn connect_takes_block_outputs() {
        let src = "block t(f: int = 4) -> (height: float, coast: float) {
    let h = ridged(uv, freq=f)
    (height: h, coast: h * 0.5)
}
let m = 0.5 * 2.0
out o = m
";
        let file = isoline_lang::parser::parse(src).file;
        let (e, _) = connect(src, &file, "t", "t.coast", idx(&file, "m")).unwrap();
        let out = apply(src, e);
        assert!(
            out.contains(
                "let m = t.coast * 2.0
"
            ),
            "{out}"
        );
        assert!(!isoline_lang::compile(&out, &Default::default()).has_errors());
    }

    #[test]
    fn bypass_routes_around_a_node() {
        let file = isoline_lang::parser::parse(SRC).file;
        let out = apply(SRC, bypass(SRC, &file, "h", idx(&file, "o")).unwrap());
        assert!(out.contains("out o = cells\n"), "{out}");
        let out = apply(SRC, bypass(SRC, &file, "k", idx(&file, "n")).unwrap());
        assert!(out.contains("let n = fbm(uv, freq=3)\n"), "{out}");
        assert!(bypass(SRC, &file, "n", idx(&file, "o")).is_err());
    }
}
