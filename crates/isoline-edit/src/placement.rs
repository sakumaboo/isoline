//! Node positions persisted in the source as `#[pos(x, y)]` (docs/reference/language.md).
//!
//! Pure text helpers: reading a statement's position, snapping to the canvas
//! grid, and rewriting the source so a set of statements carry new
//! positions, as one edit.

use isoline_lang::ast::{Attr, AttrArg, ExprKind, File, Stmt};
use isoline_lang::diag::Span;
use isoline_lang::parser::parse;

/// The canvas grid pitch at 100% zoom, in canvas units. Moved nodes snap to it.
pub const GRID: f32 = 20.0;

/// The statement's `#[pos(x, y)]`, if it is well formed: two number literals,
/// each possibly negated. When `pos` is given twice the last one wins
/// (W0007); a malformed one is ignored (W0006).
pub fn read_pos(stmt: &Stmt) -> Option<(f64, f64)> {
    read_pos_attrs(&stmt.attrs)
}

/// [`read_pos`] on a list of attributes (an error item's, #49).
pub fn read_pos_attrs(attrs: &[Attr]) -> Option<(f64, f64)> {
    let attr = attrs.iter().rev().find(|a| a.name.name == "pos")?;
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
///
/// An index past the statements is an error item (`file.errors[i - len]`,
/// #49), placed the same way; one whose attributes did not parse is left
/// alone.
pub fn set_positions(text: &str, file: &File, moves: &[(usize, i64, i64)]) -> String {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    for &(i, x, y) in moves {
        let (attrs, groups, span): (&[Attr], &[Span], Span) = match file.stmts.get(i) {
            Some(s) => (&s.attrs, &s.attr_groups, s.span),
            None => match file.errors.get(i - file.stmts.len()) {
                // Broken attributes: the `#[` is the error itself.
                Some(e) if e.attr_groups.is_empty() && text[e.span.range()].starts_with("#[") => {
                    continue;
                }
                Some(e) => (&e.attrs, &e.attr_groups, e.span),
                None => continue,
            },
        };
        let pos = format!("pos({x}, {y})");
        if let Some(a) = attrs.iter().rev().find(|a| a.name.name == "pos") {
            edits.push((a.span.start as usize, a.span.end as usize, pos));
        } else if let Some(g) = groups.first() {
            // Just after `#[`.
            let at = g.start as usize + 2;
            edits.push((at, at, format!("{pos}, ")));
        } else {
            let start = span.start as usize;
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

/// `text` with the argument-less attribute `name` (e.g. `preview`) turned on
/// or off on statement `stmt` of `file` (parsed from `text`), as one string.
///
/// Turning it on does nothing if the statement already has it; otherwise it
/// is added to the end of the first `#[...]` group, or on a new `#[name]` line
/// above the statement (as [`set_positions`] does for `pos`). Turning it off
/// removes every occurrence (with arguments, if it has any), dropping a group
/// (and its line, when it is alone on it) that is left empty.
pub fn set_flag(text: &str, file: &File, stmt: usize, name: &str, on: bool) -> String {
    let Some(s) = file.stmts.get(stmt) else {
        return text.to_string();
    };
    let has = s.attrs.iter().any(|a| a.name.name == name);
    let mut out = text.to_string();
    if on {
        if has {
            return out;
        }
        if let Some(g) = s.attr_groups.first() {
            // Just before the `]`.
            let close = g.end as usize - 1;
            let inner = text[g.start as usize + 2..close].trim_end();
            let sep = if inner.is_empty() || inner.ends_with(',') {
                ""
            } else {
                ", "
            };
            let at = g.start as usize + 2 + inner.len();
            out.replace_range(at..at, &format!("{sep}{name}"));
        } else {
            let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let start = s.span.start as usize;
            let line = text[..start].rfind('\n').map_or(0, |n| n + 1);
            let indent: String = text[line..start]
                .chars()
                .take_while(|c| c.is_whitespace())
                .collect();
            out.replace_range(start..start, &format!("#[{name}]{newline}{indent}"));
        }
        return out;
    }
    // Back to front so earlier offsets stay valid; `limit` keeps a removal
    // from overlapping the one after it (two groups on one line).
    let mut limit = text.len();
    for g in s.attr_groups.iter().rev() {
        let (gs, ge) = (g.start as usize, g.end as usize);
        let inside: Vec<_> = s
            .attrs
            .iter()
            .filter(|a| a.span.start as usize >= gs && a.span.end as usize <= ge)
            .collect();
        if !inside.iter().any(|a| a.name.name == name) {
            continue;
        }
        let kept: Vec<&str> = inside
            .iter()
            .filter(|a| a.name.name != name)
            .map(|a| &text[a.span.range()])
            .collect();
        if !kept.is_empty() {
            out.replace_range(gs..ge, &format!("#[{}]", kept.join(", ")));
            limit = gs;
            continue;
        }
        let line = text[..gs].rfind('\n').map_or(0, |n| n + 1);
        let eol = text[ge..].find('\n').map_or(text.len(), |n| ge + n + 1);
        let before = text[line..gs].trim().is_empty();
        let after = text[ge..eol].trim().is_empty();
        let range = if before && after {
            line..eol
        } else if after {
            // Trailing on its line: take the spaces before it instead.
            gs - (text[line..gs].len() - text[line..gs].trim_end().len())..ge
        } else {
            gs..ge + (text[ge..eol].len() - text[ge..eol].trim_start().len())
        };
        let range = range.start..range.end.min(limit);
        limit = range.start;
        out.replace_range(range, "");
    }
    out
}

/// What a block's `preview` attribute should say (#14, #33).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewAttr {
    /// No `preview`.
    Off,
    /// `preview`, or `preview(output)` naming the output to show.
    On(Option<String>),
}

/// `text` with statement `stmt` of `file` (parsed from `text`) carrying
/// `preview` as `want` says, as one string. An existing `preview` is
/// rewritten in place; one given twice is replaced by a single one, added as
/// [`set_flag`] adds it. `Off` removes it as [`set_flag`] does.
pub fn set_preview(text: &str, file: &File, stmt: usize, want: &PreviewAttr) -> String {
    let arg = match want {
        PreviewAttr::Off => return set_flag(text, file, stmt, "preview", false),
        PreviewAttr::On(arg) => arg.as_deref(),
    };
    set_attr(text, file, stmt, "preview", Some(arg))
}

/// `text` with statement `stmt` of `file` (parsed from `text`) carrying
/// attribute `name` as `want` says, as one string: `None` removes it (as
/// [`set_flag`] does), `Some(None)` makes it bare (`preview`) and
/// `Some(Some(arg))` gives it one argument (`color(#ff0000)`). An existing
/// one is rewritten in place; one given twice is replaced by a single one,
/// added as [`set_flag`] adds it.
pub fn set_attr(
    text: &str,
    file: &File,
    stmt: usize,
    name: &str,
    want: Option<Option<&str>>,
) -> String {
    let Some(arg) = want else {
        return set_flag(text, file, stmt, name, false);
    };
    let Some(s) = file.stmts.get(stmt) else {
        return text.to_string();
    };
    let attr = match arg {
        Some(a) => format!("{name}({a})"),
        None => name.to_string(),
    };
    let found: Vec<_> = s.attrs.iter().filter(|a| a.name.name == name).collect();
    match found.as_slice() {
        // `set_flag` never finds `name(arg)` by name, so it always adds it.
        [] => set_flag(text, file, stmt, &attr, true),
        [one] => {
            let mut out = text.to_string();
            out.replace_range(one.span.range(), &attr);
            out
        }
        _ => {
            let off = set_flag(text, file, stmt, name, false);
            set_flag(&off, &parse(&off).file, stmt, &attr, true)
        }
    }
}

/// `text` as a string literal for an attribute argument: quoted, with `"`
/// and `\` escaped (the only escapes, docs/reference/language.md); line breaks become spaces.
pub fn string_literal(text: &str) -> String {
    let one: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    format!("\"{}\"", one.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `text` with statement `stmt`'s `#[doc]` set to `doc` (#40), or removed
/// when `doc` is blank.
pub fn set_doc(text: &str, file: &File, stmt: usize, doc: &str) -> String {
    let doc = doc.trim();
    let lit = string_literal(doc);
    let want = (!doc.is_empty()).then_some(Some(lit.as_str()));
    set_attr(text, file, stmt, "doc", want)
}

/// `text` with statement `stmt`'s `#[color]` set to `hex` (a colour
/// literal, #40), or removed for `None`.
pub fn set_color(text: &str, file: &File, stmt: usize, hex: Option<&str>) -> String {
    set_attr(text, file, stmt, "color", hex.map(Some))
}

/// `text` with `out` statement `stmt` exported or preview-only (#152):
/// exporting is the default, so `on` removes `#[export(false)]` and off
/// writes it.
pub fn set_export(text: &str, file: &File, stmt: usize, on: bool) -> String {
    set_attr(text, file, stmt, "export", (!on).then_some(Some("false")))
}

/// `text` with `out` statement `stmt`'s own size (#215): `#[size(N)]` for a
/// square, `#[size(W, H)]` otherwise, or removed for `None` (the bake size).
pub fn set_size(text: &str, file: &File, stmt: usize, size: Option<(u32, u32)>) -> String {
    let arg = size.map(isoline_lang::outputs::size_attr);
    set_attr(text, file, stmt, "size", arg.as_deref().map(Some))
}

/// The column step of the free-space search: about one node's width plus
/// the canvas's gap between layers.
const COLUMN: f64 = 280.0;
/// The gap kept around every node by [`free_spot`].
const MARGIN: f64 = 40.0;

/// A node's box on the canvas as `(x, y, w, h)`, estimated without the
/// editor's font: `#[pos]` where pinned, else the layered auto-layout's
/// column and stacking (one column per layer, nodes down it). Close enough
/// to keep a new node clear of the others; the editor moves an unpinned
/// node down past a pinned one anyway.
pub fn estimated_boxes(nodes: &[crate::graph::Node], file: &File) -> Vec<(f64, f64, f64, f64)> {
    let size = |n: &crate::graph::Node| {
        let w = (n.name.chars().count() as f64 * 8.0 + 120.0).max(160.0);
        let h = if n.collapsed || !n.has_rows() {
            32.0
        } else {
            30.0 + 20.0 * n.inputs.len().max(n.outputs.len()) as f64 + 6.0
        };
        (w, h)
    };
    let pin = |n: &crate::graph::Node| match crate::graph::item(file, n.stmt?)? {
        crate::graph::Item::Stmt(s) => read_pos(s),
        crate::graph::Item::Error(e) => read_pos_attrs(&e.attrs),
    };
    let layers = nodes.iter().map(|n| n.layer + 1).max().unwrap_or(0);
    let mut width = vec![0.0f64; layers];
    for n in nodes.iter().filter(|n| n.instance.is_none()) {
        width[n.layer] = width[n.layer].max(size(n).0);
    }
    let mut x = vec![0.0f64; layers];
    for l in 1..layers {
        x[l] = x[l - 1] + width[l - 1] + 72.0;
    }
    let mut y = vec![0.0f64; layers];
    nodes
        .iter()
        .map(|n| {
            let (w, h) = size(n);
            match pin(n) {
                Some((px, py)) => (px, py, w, h),
                None => {
                    let at = (x[n.layer], y[n.layer], w, h);
                    if n.instance.is_none() && n.transient.is_none() {
                        y[n.layer] += h + 40.0;
                    }
                    at
                }
            }
        })
        .collect()
}

/// Where to put a new node no one placed (`isoline graph add` without
/// `--at`, an agent's live add): right of node `near` (its source), else
/// right of every node, level with the top of the graph; then down, a grid
/// row at a time, until it clears every other node's box (#104). Snapped.
pub fn free_spot(nodes: &[crate::graph::Node], file: &File, near: Option<usize>) -> (i64, i64) {
    let boxes = estimated_boxes(nodes, file);
    let new = (200.0, 120.0);
    let (x, mut y) = match near.and_then(|i| boxes.get(i)) {
        Some(&(x, y, w, _)) => (x + w.max(COLUMN - MARGIN) + MARGIN, y),
        None if boxes.is_empty() => (0.0, 0.0),
        None => (
            boxes.iter().map(|b| b.0 + b.2).fold(f64::MIN, f64::max) + MARGIN * 2.0,
            boxes.iter().map(|b| b.1).fold(f64::MAX, f64::min),
        ),
    };
    let clear = |y: f64| {
        boxes.iter().all(|b| {
            x + new.0 + MARGIN <= b.0
                || b.0 + b.2 + MARGIN <= x
                || y + new.1 + MARGIN <= b.1
                || b.1 + b.3 + MARGIN <= y
        })
    };
    let mut tries = 0;
    while !clear(y) && tries < 1000 {
        y += GRID as f64;
        tries += 1;
    }
    (snap(x as f32), snap(y as f32))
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

    /// Toggle `preview` on statement `i` of `src`; check the result parses,
    /// has (or lacks) it, keeps every other attribute and statement, compiles
    /// to the same IR, is fmt-stable, and toggles back.
    fn flagged(src: &str, i: usize, on: bool) -> String {
        let before = parse(src);
        assert!(before.diagnostics.is_empty(), "{:?}", before.diagnostics);
        let out = set_flag(src, &before.file, i, "preview", on);
        let after = parse(&out);
        assert!(
            after.diagnostics.is_empty(),
            "{out}\n{:?}",
            after.diagnostics
        );
        assert_eq!(after.file.stmts.len(), before.file.stmts.len());
        let names = |s: &Stmt| -> Vec<String> {
            s.attrs
                .iter()
                .map(|a| a.name.name.clone())
                .filter(|n| n != "preview")
                .collect()
        };
        let has = |s: &Stmt| s.attrs.iter().any(|a| a.name.name == "preview");
        for (j, (a, b)) in before.file.stmts.iter().zip(&after.file.stmts).enumerate() {
            assert_eq!(a.name.name, b.name.name);
            assert_eq!(names(a), names(b), "{out}");
            if j == i {
                assert_eq!(has(b), on, "{out}");
            } else {
                assert_eq!(has(a), has(b), "{out}");
            }
        }
        let opts = isoline_lang::Options::default();
        let (c0, c1) = (
            isoline_lang::compile(src, &opts),
            isoline_lang::compile(&out, &opts),
        );
        assert!(!c1.has_errors(), "{out}");
        assert_eq!(c0.program, c1.program, "{out}");
        let f1 = isoline_lang::fmt::format(&out).expect("formats");
        assert_eq!(f1, out, "not fmt-stable");
        let back = set_flag(&out, &after.file, i, "preview", !on);
        assert_eq!(has(&parse(&back).file.stmts[i]), !on, "{back}");
        out
    }

    const B: &str = "block mask(d = uv.x) -> m: float {\n    d * 2\n}\n\nout o = mask\n";

    #[test]
    fn adds_preview_to_a_bare_block_on_its_own_line() {
        let out = flagged(B, 0, true);
        assert_eq!(out, format!("#[preview]\n{B}"));
        // Already there: unchanged.
        assert_eq!(set_flag(&out, &parse(&out).file, 0, "preview", true), out);
        // CRLF.
        let crlf = B.replace('\n', "\r\n");
        let p = parse(&crlf);
        let out = set_flag(&crlf, &p.file, 0, "preview", true);
        assert_eq!(out, format!("#[preview]\r\n{crlf}"));
    }

    #[test]
    fn adds_preview_to_the_end_of_the_first_group() {
        let src = format!("#[pos(600, 80)]\n{B}");
        assert_eq!(
            flagged(&src, 0, true),
            format!("#[pos(600, 80), preview]\n{B}")
        );
        let src = format!("#[pos(0, 0), doc(\"d\")]\n#[collapsed]\n{B}");
        assert_eq!(
            flagged(&src, 0, true),
            format!("#[pos(0, 0), doc(\"d\"), preview]\n#[collapsed]\n{B}")
        );
    }

    #[test]
    fn removes_preview_from_a_group_or_drops_the_group() {
        let src = format!("#[pos(600, 80), preview]\n{B}");
        assert_eq!(flagged(&src, 0, false), format!("#[pos(600, 80)]\n{B}"));
        let src = format!("#[preview, pos(600, 80)]\n{B}");
        assert_eq!(flagged(&src, 0, false), format!("#[pos(600, 80)]\n{B}"));
        // The only attribute: its line goes.
        let src = format!("#[preview]\n{B}");
        assert_eq!(flagged(&src, 0, false), B);
        // Stacked groups: only the one holding `preview` changes.
        let src = format!("#[pos(0, 0)]\n#[preview]\n#[doc(\"d\")]\n{B}");
        assert_eq!(
            flagged(&src, 0, false),
            format!("#[pos(0, 0)]\n#[doc(\"d\")]\n{B}")
        );
        let src = format!("#[pos(0, 0)]\n#[collapsed, preview]\n{B}");
        assert_eq!(
            flagged(&src, 0, false),
            format!("#[pos(0, 0)]\n#[collapsed]\n{B}")
        );
        // Given twice (W0007), in two groups: both go.
        let src = format!("#[preview, pos(0, 0)]\n#[preview]\n{B}");
        assert_eq!(flagged(&src, 0, false), format!("#[pos(0, 0)]\n{B}"));
        // CRLF line removal.
        let crlf = B.replace('\n', "\r\n");
        let src = format!("#[preview]\r\n{crlf}");
        let p = parse(&src);
        assert_eq!(set_flag(&src, &p.file, 0, "preview", false), crlf);
        // Not there: unchanged.
        assert_eq!(set_flag(B, &parse(B).file, 0, "preview", false), B);
    }

    #[test]
    fn toggles_the_example_blocks() {
        let src = include_str!("../../../examples/bricks_blocks.isoline");
        let p = parse(src);
        let at = |name: &str| p.file.stmts.iter().position(|s| s.name.name == name);
        let off = flagged(src, at("mask").unwrap(), false);
        assert!(off.contains("#[pos(600, 80)]\nblock mask"), "{off}");
        let on = flagged(src, at("shape").unwrap(), true);
        assert!(
            on.contains("#[pos(320, 80), doc(\"Chipped brick distance field\"), preview]"),
            "{on}"
        );
    }

    /// Set `preview` on statement `i` of `src` to `want`; check the result
    /// parses with exactly that attribute, keeps the IR, and is fmt-stable.
    fn previewed(src: &str, i: usize, want: PreviewAttr) -> String {
        let out = set_preview(src, &parse(src).file, i, &want);
        let after = parse(&out);
        assert!(
            after.diagnostics.is_empty(),
            "{out}
{:?}",
            after.diagnostics
        );
        let got: Vec<String> = after.file.stmts[i]
            .attrs
            .iter()
            .filter(|a| a.name.name == "preview")
            .map(|a| out[a.span.range()].to_string())
            .collect();
        let expect: Vec<String> = match &want {
            PreviewAttr::Off => vec![],
            PreviewAttr::On(None) => vec!["preview".into()],
            PreviewAttr::On(Some(o)) => vec![format!("preview({o})")],
        };
        assert_eq!(got, expect, "{out}");
        let opts = isoline_lang::Options::default();
        let c = isoline_lang::compile(&out, &opts);
        assert!(
            c.diagnostics.is_empty(),
            "{out}
{:?}",
            c.diagnostics
        );
        assert_eq!(c.program, isoline_lang::compile(src, &opts).program);
        let f = isoline_lang::fmt::format(&out).expect("formats");
        assert_eq!(f, out, "not fmt-stable");
        out
    }

    const TWO: &str = "block two() -> (lo: float, hi: float) {
    (lo: uv.x, hi: uv.y)
}

out o = two.lo
";

    #[test]
    fn chooses_the_previewed_output() {
        let on = |o: &str| PreviewAttr::On(Some(o.into()));
        // Add the argument.
        let src = format!(
            "#[pos(0, 0), preview]
{TWO}"
        );
        let out = previewed(&src, 0, on("hi"));
        assert_eq!(
            out,
            format!(
                "#[pos(0, 0), preview(hi)]
{TWO}"
            )
        );
        // Change it.
        let out = previewed(&out, 0, on("lo"));
        assert_eq!(
            out,
            format!(
                "#[pos(0, 0), preview(lo)]
{TWO}"
            )
        );
        // Remove it (the first output is plain `preview`).
        let out = previewed(&out, 0, PreviewAttr::On(None));
        assert_eq!(out, src);
        // From nothing, and off again.
        let out = previewed(TWO, 0, on("hi"));
        assert_eq!(
            out,
            format!(
                "#[preview(hi)]
{TWO}"
            )
        );
        assert_eq!(previewed(&out, 0, PreviewAttr::Off), TWO);
        // Given twice: one is left.
        let src = format!(
            "#[preview, pos(0, 0)]
#[preview(lo)]
{TWO}"
        );
        let out = previewed(&src, 0, on("hi"));
        assert_eq!(
            out,
            format!(
                "#[pos(0, 0), preview(hi)]
{TWO}"
            )
        );
        // Already as wanted: unchanged.
        assert_eq!(previewed(&out, 0, on("hi")), out);
    }

    #[test]
    fn error_items_are_placed_like_statements() {
        // #49: an error node's index is past the statements.
        let src = "let a = 1\nlet b = (2 +\n#[pos(0, 0), preview]\nlet c = 3 3\n#[pos(1, ]\nlet d = 4 4\nout o = a\n";
        let p = parse(src);
        assert_eq!(p.file.errors.len(), 4, "{:?}", p.file.errors);
        let n = p.file.stmts.len();
        let out = set_positions(
            src,
            &p.file,
            &[(n, 20, 40), (n + 1, -20, 60), (n + 2, 5, 5)],
        );
        assert!(out.contains("#[pos(20, 40)]\nlet b = (2 +"), "{out}");
        assert!(
            out.contains("#[pos(-20, 60), preview]\nlet c = 3 3"),
            "{out}"
        );
        // Broken attributes are the error: left alone.
        assert!(out.contains("#[pos(1, ]\n"), "{out}");
        let after = parse(&out);
        assert_eq!(
            read_pos_attrs(&after.file.errors[0].attrs),
            Some((20.0, 40.0))
        );
        assert_eq!(
            read_pos_attrs(&after.file.errors[1].attrs),
            Some((-20.0, 60.0))
        );
        // Out of range: nothing.
        assert_eq!(set_positions(src, &p.file, &[(n + 9, 1, 1)]), src);
    }

    #[test]
    fn export_and_size_attributes_are_set_and_cleared() {
        use isoline_lang::outputs::of_stmt;
        let src = "#[pos(0, 0)]\nout o = uv.x\nout p = uv.y\n";
        let file = parse(src).file;
        // Preview-only writes `export(false)`; exported removes it again.
        let off = set_export(src, &file, 0, false);
        assert_eq!(
            off,
            "#[pos(0, 0), export(false)]\nout o = uv.x\nout p = uv.y\n"
        );
        assert!(!of_stmt(&parse(&off).file.stmts[0]).export);
        assert_eq!(set_export(&off, &parse(&off).file, 0, true), src);
        // Exporting an output that already is changes nothing.
        assert_eq!(set_export(src, &file, 0, true), src);
        // A size: square as one number, then rewritten in place.
        let sized = set_size(src, &file, 1, Some((512, 512)));
        assert_eq!(
            sized,
            "#[pos(0, 0)]\nout o = uv.x\n#[size(512)]\nout p = uv.y\n"
        );
        let wide = set_size(&sized, &parse(&sized).file, 1, Some((2048, 1024)));
        assert_eq!(
            wide,
            "#[pos(0, 0)]\nout o = uv.x\n#[size(2048, 1024)]\nout p = uv.y\n"
        );
        let p = parse(&wide);
        assert_eq!(of_stmt(&p.file.stmts[1]).size, Some((2048, 1024)));
        assert_eq!(set_size(&wide, &p.file, 1, None), src);
        // Both compile without warnings.
        let both = set_export(&wide, &p.file, 1, false);
        assert_eq!(
            both,
            "#[pos(0, 0)]\nout o = uv.x\n#[size(2048, 1024), export(false)]\nout p = uv.y\n"
        );
        let c = crate::doc::compile_at(&both, 16);
        assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
    }

    #[test]
    fn doc_and_color_attributes_are_set_and_cleared() {
        let src = "#[pos(0, 0)]\nlet a = uv.x\nout o = a\n";
        let file = parse(src).file;
        // Added to the first group, then rewritten in place.
        let out = set_color(src, &file, 0, Some("#5f87af"));
        assert_eq!(
            out,
            "#[pos(0, 0), color(#5f87af)]\nlet a = uv.x\nout o = a\n"
        );
        let out = set_color(&out, &parse(&out).file, 0, Some("#fff"));
        assert_eq!(out, "#[pos(0, 0), color(#fff)]\nlet a = uv.x\nout o = a\n");
        let out = set_color(&out, &parse(&out).file, 0, None);
        assert_eq!(out, src);
        // A doc on a bare statement gets its own line; quotes and
        // backslashes are escaped, line breaks become spaces.
        let out = set_doc(src, &file, 1, " Say \"hi\"\nC:\\x ");
        assert_eq!(
            out,
            "#[pos(0, 0)]\nlet a = uv.x\n#[doc(\"Say \\\"hi\\\" C:\\\\x\")]\nout o = a\n"
        );
        let p = parse(&out);
        assert!(!p.diagnostics.iter().any(|d| d.is_error()), "{out}");
        assert_eq!(
            crate::graph::doc_attr(&p.file.stmts[1]).as_deref(),
            Some("Say \"hi\" C:\\x")
        );
        // A blank doc removes it, with its line.
        assert_eq!(set_doc(&out, &p.file, 1, "  "), src);
        // Both on one statement, and both compile without warnings.
        let both = set_doc(src, &file, 0, "x");
        let both = set_color(&both, &parse(&both).file, 0, Some("#ff000080"));
        assert_eq!(
            both,
            "#[pos(0, 0), doc(\"x\"), color(#ff000080)]\nlet a = uv.x\nout o = a\n"
        );
        let c = crate::doc::compile_at(&both, 16);
        assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
    }
    #[test]
    fn free_spots_clear_every_node() {
        let g = |src: &str| {
            let c = isoline_lang::compile(src, &isoline_lang::Options::default());
            let graph = crate::graph::build(src, &c);
            (graph, c)
        };
        // Nothing placed: right of the auto-laid-out graph, not at the origin.
        let (gr, c) = g("param k = 2
let a = k * 2
out a = a
");
        let at = free_spot(&gr.nodes, &c.file, None);
        assert!(at.0 > 0, "{at:?}");
        let boxes = estimated_boxes(&gr.nodes, &c.file);
        for b in &boxes {
            assert!(
                (at.0 as f64) >= b.0 + b.2 || (at.1 as f64) >= b.1 + b.3,
                "{at:?} overlaps {b:?}"
            );
        }
        // Near a source: to its right, moved down past a pinned node there.
        let src = "#[pos(0, 0)]
param k = 2
#[pos(280, 0)]
let a = k * 2
out a = a
";
        let (gr, c) = g(src);
        let k = gr.nodes.iter().position(|n| n.name == "k").unwrap();
        let at = free_spot(&gr.nodes, &c.file, Some(k));
        assert_eq!(at.0, 280);
        assert!(at.1 >= 60, "{at:?}");
        assert_eq!(at.0 % GRID as i64, 0);
        assert_eq!(at.1 % GRID as i64, 0);
        // Two adds in a row don't land on the same spot.
        let t = set_positions(src, &c.file, &[]);
        let t = format!(
            "{t}#[pos({}, {})]
let b = 1
",
            at.0, at.1
        );
        let (gr2, c2) = g(&t);
        let k2 = gr2.nodes.iter().position(|n| n.name == "k").unwrap();
        assert_ne!(free_spot(&gr2.nodes, &c2.file, Some(k2)), at);
    }
}
