//! Node positions persisted in the source as `#[pos(x, y)]` (DESIGN §5.7.1).
//!
//! Pure text helpers: reading a statement's position, snapping to the canvas
//! grid, and rewriting the source so a set of statements carry new
//! positions, as one edit.

use isoline_lang::ast::{AttrArg, ExprKind, File, Stmt};

/// The canvas grid pitch at 100% zoom, in canvas units. Moved nodes snap to it.
pub const GRID: f32 = 20.0;

/// The statement's `#[pos(x, y)]`, if it is well formed: two number literals,
/// each possibly negated. When `pos` is given twice the last one wins
/// (W0007); a malformed one is ignored (W0006).
pub fn read_pos(stmt: &Stmt) -> Option<(f64, f64)> {
    let attr = stmt.attrs.iter().rev().find(|a| a.name.name == "pos")?;
    let [x, y] = attr.args.as_slice() else {
        return None;
    };
    Some((number(x)?, number(y)?))
}

fn number(arg: &AttrArg) -> Option<f64> {
    let AttrArg::Expr(e) = arg else {
        return None;
    };
    match &e.kind {
        ExprKind::Number { value, .. } => Some(*value),
        ExprKind::Neg(inner) => match inner.kind {
            ExprKind::Number { value, .. } => Some(-value),
            _ => None,
        },
        _ => None,
    }
}

/// `v` rounded to the nearest grid line, as an integer.
pub fn snap(v: f32) -> i64 {
    ((v / GRID).round() * GRID) as i64
}

/// `text` with statement `stmt` of `file` (parsed from `text`) at `(x, y)`
/// for every entry of `moves`, as one string:
///
/// - an existing `pos` attribute is replaced in place (the last one, which is
///   the one that counts);
/// - otherwise, if the statement has attributes, `pos(x, y)` is added to the
///   front of its first group;
/// - otherwise a `#[pos(x, y)]` line is inserted above the statement, with the
///   same indentation.
pub fn set_positions(text: &str, file: &File, moves: &[(usize, i64, i64)]) -> String {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    for &(i, x, y) in moves {
        let Some(s) = file.stmts.get(i) else {
            continue;
        };
        let pos = format!("pos({x}, {y})");
        if let Some(a) = s.attrs.iter().rev().find(|a| a.name.name == "pos") {
            edits.push((a.span.start as usize, a.span.end as usize, pos));
        } else if let Some(g) = s.attr_groups.first() {
            // Just after `#[`.
            let at = g.start as usize + 2;
            edits.push((at, at, format!("{pos}, ")));
        } else {
            let start = s.span.start as usize;
            let line = text[..start].rfind('\n').map_or(0, |n| n + 1);
            let indent: String = text[line..start]
                .chars()
                .take_while(|c| c.is_whitespace())
                .collect();
            edits.push((start, start, format!("#[{pos}]{newline}{indent}")));
        }
    }
    // Apply back to front so earlier offsets stay valid.
    edits.sort_by_key(|e| std::cmp::Reverse((e.0, e.1)));
    edits.dedup_by_key(|e| (e.0, e.1));
    let mut out = text.to_string();
    for (start, end, with) in edits {
        out.replace_range(start..end, &with);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_lang::parser::parse;

    /// Move statement `i` of `src` to `(x, y)`, check that the result parses,
    /// carries that position, keeps every other statement's position, and
    /// formats idempotently.
    fn moved(src: &str, i: usize, x: i64, y: i64) -> String {
        let before = parse(src);
        assert!(before.diagnostics.is_empty(), "{:?}", before.diagnostics);
        let out = set_positions(src, &before.file, &[(i, x, y)]);
        let after = parse(&out);
        assert!(
            after.diagnostics.is_empty(),
            "{out}\n{:?}",
            after.diagnostics
        );
        assert_eq!(after.file.stmts.len(), before.file.stmts.len());
        for (j, (a, b)) in before.file.stmts.iter().zip(&after.file.stmts).enumerate() {
            assert_eq!(a.name.name, b.name.name);
            if j == i {
                assert_eq!(read_pos(b), Some((x as f64, y as f64)), "{out}");
            } else {
                assert_eq!(read_pos(a), read_pos(b), "{out}");
            }
        }
        let f1 = isoline_lang::fmt::format(&out).expect("formats");
        let f2 = isoline_lang::fmt::format(&f1).expect("formats");
        assert_eq!(f1, f2, "fmt is not idempotent on\n{out}");
        assert_eq!(
            read_pos(&parse(&f1).file.stmts[i]),
            Some((x as f64, y as f64))
        );
        out
    }

    #[test]
    fn inserts_a_line_above_a_bare_statement() {
        let out = moved("param k = 2\nlet a = k * 2\nout a = a\n", 1, 40, -60);
        assert_eq!(
            out,
            "param k = 2\n#[pos(40, -60)]\nlet a = k * 2\nout a = a\n"
        );
        // The first statement, with a CRLF file.
        let out = moved("let a = 1\r\nout a = a\r\n", 0, 0, 20);
        assert_eq!(out, "#[pos(0, 20)]\r\nlet a = 1\r\nout a = a\r\n");
    }

    #[test]
    fn keeps_the_statement_indentation() {
        let out = moved("let a = 1\n    let b = a\nout b = b\n", 1, 20, 20);
        assert_eq!(
            out,
            "let a = 1\n    #[pos(20, 20)]\n    let b = a\nout b = b\n"
        );
    }

    #[test]
    fn adds_to_the_first_group_of_other_attributes() {
        let out = moved("#[preview]\nlet a = 1\nout a = a\n", 0, 100, 200);
        assert_eq!(out, "#[pos(100, 200), preview]\nlet a = 1\nout a = a\n");
        let out = moved(
            "#[doc(\"x\")]\n#[preview, collapsed]\nlet a = 1\nout a = a\n",
            0,
            -20,
            0,
        );
        assert_eq!(
            out,
            "#[pos(-20, 0), doc(\"x\")]\n#[preview, collapsed]\nlet a = 1\nout a = a\n"
        );
    }

    #[test]
    fn replaces_an_existing_pos_in_place() {
        let out = moved(
            "#[preview, pos(1.5, -2)]\nlet a = 1\nout a = a // c\n",
            0,
            60,
            80,
        );
        assert_eq!(out, "#[preview, pos(60, 80)]\nlet a = 1\nout a = a // c\n");
        // Stacked groups: the pos in the second group is the one replaced.
        let out = moved(
            "#[doc(\"d\")]\n#[pos(0, 0), preview]\nlet a = 1\nout a = a\n",
            0,
            20,
            40,
        );
        assert_eq!(
            out,
            "#[doc(\"d\")]\n#[pos(20, 40), preview]\nlet a = 1\nout a = a\n"
        );
        // A malformed pos is replaced by a good one.
        let out = moved("#[pos(1)]\nlet a = 1\nout a = a\n", 0, 20, 20);
        assert_eq!(out, "#[pos(20, 20)]\nlet a = 1\nout a = a\n");
    }

    #[test]
    fn several_moves_are_one_edit() {
        let src = "param k = 2\n#[preview]\nlet a = k\n#[pos(0, 0)]\nout a = a\n";
        let p = parse(src);
        let out = set_positions(src, &p.file, &[(0, 20, 40), (1, 60, 80), (2, 100, 120)]);
        assert_eq!(
            out,
            "#[pos(20, 40)]\nparam k = 2\n#[pos(60, 80), preview]\nlet a = k\n#[pos(100, 120)]\nout a = a\n"
        );
        let q = parse(&out);
        assert!(q.diagnostics.is_empty());
        let got: Vec<_> = q.file.stmts.iter().map(read_pos).collect();
        assert_eq!(
            got,
            [Some((20.0, 40.0)), Some((60.0, 80.0)), Some((100.0, 120.0))]
        );
        assert_eq!(set_positions(src, &p.file, &[]), src);
    }

    #[test]
    fn reads_only_well_formed_positions() {
        let p = parse(
            "#[pos(320, -120)]\nlet a = 1\n#[pos(1, 2), pos(3, 4)]\nlet b = 1\n\
             #[pos(1)]\nlet c = 1\n#[pos(\"x\", 2)]\nlet d = 1\n#[pos(a, 2)]\nlet e = 1\n\
             #[pos]\nlet f = 1\nlet g = 1",
        );
        let got: Vec<_> = p.file.stmts.iter().map(read_pos).collect();
        assert_eq!(
            got,
            [
                Some((320.0, -120.0)),
                Some((3.0, 4.0)),
                None,
                None,
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn snapping_rounds_to_the_grid() {
        assert_eq!(GRID, 20.0);
        assert_eq!(snap(0.0), 0);
        assert_eq!(snap(9.9), 0);
        assert_eq!(snap(10.1), 20);
        assert_eq!(snap(171.0), 180);
        assert_eq!(snap(-9.0), 0);
        assert_eq!(snap(-11.0), -20);
        assert_eq!(snap(-171.0), -180);
    }
}
