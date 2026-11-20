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
//!   `n` becomes `let h = n |> smoothstep(0, 1)`.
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
/// statement `to`, written as `with` (`from`, or `from.output`).
pub fn connect(file: &File, from: &str, with: &str, to: usize) -> Result<Vec<Edit>, String> {
    let target = file.stmts.get(to).ok_or("no such statement")?;
    if target.kind == StmtKind::Param || target.kind == StmtKind::Set {
        return Err(format!(
            "`{}` is a {}; its value must be a constant",
            target.name.name,
            target.kind.keyword()
        ));
    }
    if crate::graph::IMPLICIT.iter().any(|(n, _)| *n == from) {
        // Implicit values are always available.
    } else {
        let (i, _) = file
            .stmts
            .iter()
            .enumerate()
            .find(|(_, s)| {
                s.name.name == from
                    && matches!(s.kind, StmtKind::Let | StmtKind::Param | StmtKind::Block)
            })
            .ok_or_else(|| format!("`{from}` is not a let, param or block"))?;
        if i >= to {
            return Err(format!(
                "`{from}` is defined after `{}`; move it up first",
                target.name.name
            ));
        }
    }
    let leaf = source_input(&target.value);
    if let ExprKind::Name(id) = &leaf.kind
        && id.name == with
    {
        return Err(format!("`{}` already takes `{with}`", target.name.name));
    }
    Ok(vec![(leaf.span.range(), with.to_string())])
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
        let e = connect(&file, "n", "n", idx(&file, "h")).unwrap();
        let out = apply(SRC, e);
        assert!(
            out.contains("let h = n |> smoothstep(0.0, 0.6) |> invert\n"),
            "{out}"
        );
        // Through parens, binary operators and swizzles.
        let e = connect(&file, "n", "n", idx(&file, "m")).unwrap();
        assert!(apply(SRC, e).contains("let m = (n * 2.0).x\n"));
        // The first argument of a plain call.
        let e = connect(&file, "k", "k", idx(&file, "cells")).unwrap();
        assert!(apply(SRC, e).contains("let cells = worley(k, freq=4)\n"));
        assert!(
            isoline_lang::compile(
                &apply(SRC, connect(&file, "n", "n", idx(&file, "h")).unwrap()),
                &Default::default()
            )
            .program
            .is_some()
        );
    }

    #[test]
    fn connect_rejects_bad_targets() {
        let file = isoline_lang::parser::parse(SRC).file;
        assert!(
            connect(&file, "h", "h", idx(&file, "n"))
                .unwrap_err()
                .contains("defined after")
        );
        assert!(
            connect(&file, "n", "n", idx(&file, "k"))
                .unwrap_err()
                .contains("constant")
        );
        assert!(
            connect(&file, "cells", "cells", idx(&file, "h"))
                .unwrap_err()
                .contains("already")
        );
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
        let e = connect(&file, "t", "t.coast", idx(&file, "m")).unwrap();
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
