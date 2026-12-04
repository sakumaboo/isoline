//! F2 in the code pane (#172): rename the name under the code cursor, a
//! `param`, `let`, `block`, `out` or `fn` (at its definition or at any
//! reference), and every reference to it.
//!
//! The field opens over the name, prefilled and selected. Enter renames
//! through the same [`refactor::rename`] as the canvas's F2 and the LSP's
//! `textDocument/rename`, so all three accept, refuse and rewrite alike; the
//! app applies it as one undo step. Esc cancels. The functions here are
//! pure; the app draws the field.

use isoline_lang::Compiled;
use isoline_lang::ast::StmtKind;

use crate::refactor;

/// The rename field open in the code pane.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeRename {
    /// The statement being renamed.
    pub stmt: usize,
    /// Its name when the field opened.
    pub name: String,
    /// The byte offset in the file of the occurrence the cursor was on: the
    /// field is drawn there.
    pub at: usize,
    /// The code cursor when the field opened, as a byte offset.
    pub cursor: usize,
    /// The new name being typed.
    pub buf: String,
    /// Focus the field and select its text on the next frame.
    pub fresh: bool,
    /// The pane was in INSERT: it goes back to INSERT when the field closes.
    pub insert: bool,
}

/// Every span F2 rewrites for statement `stmt`: its name and every
/// reference, in file order.
pub fn spans(text: &str, compiled: &Compiled, stmt: usize) -> Vec<(usize, usize)> {
    let file = &compiled.file;
    let mut v: Vec<(usize, usize)> = std::iter::once(file.stmts[stmt].name.span)
        .chain(refactor::references_of(file, text, stmt))
        .map(|s| (s.start as usize, s.end as usize))
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The start of the identifier around byte `at`, or `at` itself.
fn word_start(text: &str, at: usize) -> usize {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text[..at.min(text.len())]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| ident(c))
        .last()
        .map_or(at, |(i, _)| i)
}

/// Open the field on the name at byte `cursor`, or say why not.
pub fn start(
    text: &str,
    compiled: &Compiled,
    cursor: usize,
    insert: bool,
) -> Result<CodeRename, String> {
    let file = &compiled.file;
    let refuse = || "nothing to rename here: put the cursor on a param, let, block, out or fn name";
    let stmt = refactor::symbol_at(file, text, cursor).ok_or_else(refuse)?;
    let s = &file.stmts[stmt];
    if s.kind == StmtKind::Set || s.name.name.is_empty() {
        return Err(refuse().into());
    }
    let at = spans(text, compiled, stmt)
        .into_iter()
        .find(|&(a, b)| a <= cursor && cursor <= b)
        .map_or_else(|| word_start(text, cursor), |(a, _)| a);
    Ok(CodeRename {
        stmt,
        name: s.name.name.clone(),
        at,
        cursor,
        buf: s.name.name.clone(),
        fresh: true,
        insert,
    })
}

/// The code cursor after a rename to `new`, given the renamed [`spans`]
/// `before` it: on the same occurrence of the name, at the same place in it
/// (clamped to its new length). A cursor that was on none of them keeps its
/// place relative to the renamed spans before it.
pub fn cursor_after(
    before: &[(usize, usize)],
    new: &str,
    new_c: &Compiled,
    stmt: usize,
    cursor: usize,
) -> usize {
    let after = match new_c.file.stmts.get(stmt) {
        Some(_) => spans(new, new_c, stmt),
        None => Vec::new(),
    };
    let clamp = |at: usize| crate::history::clamp_cursor(new, at);
    if before.len() != after.len() {
        return clamp(cursor);
    }
    // The occurrence the cursor is on: the same one after.
    if let Some(k) = before.iter().position(|&(a, b)| a <= cursor && cursor <= b) {
        let (a, _) = before[k];
        let (na, nb) = after[k];
        return clamp((na + (cursor - a)).min(nb));
    }
    // Elsewhere: shifted by how much the spans before it grew or shrank.
    let k = before.iter().take_while(|&&(_, b)| b <= cursor).count();
    let grown = |v: &[(usize, usize)]| v[..k].iter().map(|(a, b)| b - a).sum::<usize>();
    clamp(cursor + grown(&after) - grown(before))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "param f = 4
fn ring(p: vec2, r: float) -> sdf = circle(p, r)
block t(f: int = f) -> (height: float, coast: float) {
    let h = ridged(uv, freq=f)
    (height: h, coast: h * 0.5)
}
let w = t.coast + ring(uv, 0.3) |> fill
out o = w
";

    fn at(needle: &str, k: usize) -> usize {
        SRC.find(needle).unwrap() + k
    }

    fn compiled(src: &str) -> Compiled {
        refactor::compile(src)
    }

    /// F2 on each kind of name, at a definition or a reference, opens the
    /// field prefilled with that name, over the occurrence under the cursor.
    #[test]
    fn f2_opens_on_definitions_and_references() {
        let c = compiled(SRC);
        // (text, cursor offset in it, the name, where the name starts in it)
        for (needle, k, name, from) in [
            ("param f", 6, "f", 6),
            ("fn ring", 5, "ring", 3),
            ("block t", 7, "t", 6),
            ("let w", 5, "w", 4),
            ("out o", 4, "o", 4),
            ("ring(uv", 2, "ring", 0),
            ("t.coast", 1, "t", 0),
            ("= f)", 3, "f", 2),
            ("o = w", 4, "w", 4),
        ] {
            let r = start(SRC, &c, at(needle, k), false).unwrap();
            assert_eq!(c.file.stmts[r.stmt].name.name, name, "{needle}");
            assert_eq!((r.name.as_str(), r.buf.as_str()), (name, name));
            assert!(r.fresh && !r.insert);
            assert_eq!(r.at, at(needle, from), "{needle}");
        }
        // Not a name of this file: a builtin, a number, a keyword.
        for (needle, k) in [("ridged", 2), ("0.3", 1), ("param", 2)] {
            let e = start(SRC, &c, at(needle, k), true).unwrap_err();
            assert!(e.starts_with("nothing to rename"), "{needle}: {e}");
        }
    }

    /// Enter: the same rename as the canvas and the LSP, and the cursor
    /// stays on the occurrence it was on.
    #[test]
    fn rename_keeps_the_cursor_on_its_occurrence() {
        let c = compiled(SRC);
        let cursor = at("ring(uv", 2);
        let r = start(SRC, &c, cursor, true).unwrap();
        let new = refactor::rename(SRC, &c, r.stmt, "disc").unwrap();
        assert_eq!(new, SRC.replace("ring", "disc"));
        let nc = compiled(&new);
        let to = cursor_after(&spans(SRC, &c, r.stmt), &new, &nc, r.stmt, cursor);
        assert_eq!(to, new.find("disc(uv").unwrap() + 2);
        // A longer name: the cursor after it moves with it.
        let cursor = at("out o", 0);
        let new = refactor::rename(SRC, &c, r.stmt, "a_longer_ring").unwrap();
        let nc = compiled(&new);
        assert_eq!(
            cursor_after(&spans(SRC, &c, r.stmt), &new, &nc, r.stmt, cursor),
            new.find("out o").unwrap()
        );
        // At the end of a name: still at its end.
        let cursor = at("block t", 7);
        let r = start(SRC, &c, cursor, false).unwrap();
        let new = refactor::rename(SRC, &c, r.stmt, "terrain").unwrap();
        let nc = compiled(&new);
        assert_eq!(
            cursor_after(&spans(SRC, &c, r.stmt), &new, &nc, r.stmt, cursor),
            new.find("block terrain").unwrap() + 7
        );
    }

    /// Bad and clashing names are refused with the canvas's messages.
    #[test]
    fn refusals_match_the_canvas() {
        let c = compiled(SRC);
        let r = start(SRC, &c, at("let w", 4), false).unwrap();
        for (to, why) in [
            ("t", "already defined"),
            ("fbm", "builtin function"),
            ("uv", "builtin value"),
            ("let", "keyword"),
            ("2x", "not a valid name"),
        ] {
            let e = refactor::rename(SRC, &c, r.stmt, to).unwrap_err();
            assert!(e.contains(why), "{to}: {e}");
        }
    }
}
