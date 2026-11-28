//! Quick expressions in the add-node palette (#87, docs/guides/editor.md):
//! type a formula such as `(_ + 7) / 4` or `fbm(_, 5, 7)` and the palette's
//! top entry inserts it as a `let`.
//!
//! - **Mode** ([`is_expr`]): a query with a standalone `_`, an operator
//!   (`+ - * / %`) or a parenthesis is an expression; anything else stays a
//!   fuzzy search, so `fbm` and `smooth_union` still find their builtins.
//! - **`_` is the source** ([`holes`], [`substitute`]): opened from an output
//!   port, every `_` becomes that output's reference (`add`, or `name.out`
//!   for an output of a block with several).
//! - **Omitted `_`** ([`normalize`]): a query with no `_` that starts with a
//!   binary operator (`*3+2`, `/ 4`, `- 0.5`, also `|> fbm(5, 7)`) has `_` put
//!   in front: `_*3+2`. A leading `-` is binary here; negating the source is
//!   `-_`.
//! - **Without a source** each `_` becomes a placeholder literal of the type
//!   its position needs ([`guesses`]): the parameter's type for a call
//!   argument (`vec2(0.0, 0.0)` for `fbm`'s `p`), else `0.0`; when that doesn't
//!   compile, the checker decides among `0.0`, `vec2(0.0, 0.0)`, `vec3(0.0, 0.0, 0.0)` and a
//!   colour. The first placeholder is selected after inserting.
//! - **Naming** ([`base`]): a single call is named after its function
//!   (`fbm_1`, through [`palette::unique_name`]); anything else `expr`,
//!   `expr_1`, ….
//! - **Insertion** ([`insert`]): `let NAME = EXPR` with `#[pos]`, after the
//!   source's definition and every top-level name the expression reads, as
//!   the palette places nodes. It is refused unless the new statement
//!   compiles, and its type is the live check ([`preview`]).
//!
//! `_` never reaches the language: it is palette-only syntax, substituted
//! before anything is inserted.

use std::ops::Range;

use isoline_core::Type;
use isoline_lang::ast::{Expr, ExprKind, File, StmtKind};

use crate::palette::{self, From};

/// The binary operators a query may start with to put the source first.
const OPS: [char; 5] = ['+', '-', '*', '/', '%'];
/// The name of anything but a single call.
pub const BASE: &str = "expr";
/// Hole `i` is parsed as the identifier `__quick{i}`, the scratch statement
/// as `let __quick = …`.
const HOLE: &str = "__quick";
/// The placeholders the checker chooses among when the guess fails.
const FALLBACK: [&str; 4] = ["0.0", "vec2(0.0, 0.0)", "vec3(0.0, 0.0, 0.0)", "#808080"];

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The byte offsets of each standalone `_` in `q` (one not part of a longer
/// identifier or number, so `smooth_union` has none).
pub fn holes(q: &str) -> Vec<usize> {
    let b = q.as_bytes();
    (0..b.len())
        .filter(|&i| {
            b[i] == b'_'
                && (i == 0 || !ident_byte(b[i - 1]))
                && b.get(i + 1).is_none_or(|&c| !ident_byte(c))
        })
        .collect()
}

/// Whether `query` is a quick expression rather than a fuzzy search: it has
/// a standalone `_`, an operator or a parenthesis.
pub fn is_expr(query: &str) -> bool {
    !holes(query).is_empty()
        || query
            .chars()
            .any(|c| OPS.contains(&c) || c == '(' || c == ')')
}

/// The expression `query` stands for, trimmed: one with no `_` that starts
/// with a binary operator or `|>` gets `_` in front (`*3+2` → `_*3+2`).
pub fn normalize(query: &str) -> String {
    let t = query.trim();
    let leading = t.starts_with(OPS) || t.starts_with("|>");
    if leading && holes(t).is_empty() {
        format!("_{t}")
    } else {
        t.to_string()
    }
}

/// `expr` with hole `i` replaced by `with[i]` (the last one for any after
/// it), and the byte range each replacement took.
pub fn substitute_at<S: AsRef<str>>(expr: &str, with: &[S]) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(expr.len());
    let mut at = Vec::new();
    let mut last = 0;
    for (i, h) in holes(expr).into_iter().enumerate() {
        out.push_str(&expr[last..h]);
        let w = with.get(i).or(with.last()).map_or("_", |s| s.as_ref());
        at.push(out.len()..out.len() + w.len());
        out.push_str(w);
        last = h + 1;
    }
    out.push_str(&expr[last..]);
    (out, at)
}

/// `expr` with hole `i` replaced by `with[i]` ([`substitute_at`]).
pub fn substitute<S: AsRef<str>>(expr: &str, with: &[S]) -> String {
    substitute_at(expr, with).0
}

/// `expr` parsed as the value of a scratch `let`, its holes written as
/// `__quick0`, `__quick1`, …. `None` when it doesn't parse.
fn parse(expr: &str) -> Option<isoline_lang::ast::Stmt> {
    let n = holes(expr).len();
    let names: Vec<String> = (0..n).map(|i| format!("{HOLE}{i}")).collect();
    let src = format!("let {HOLE} = {}\n", substitute(expr, &names));
    let parsed = isoline_lang::parser::parse(&src);
    if parsed.diagnostics.iter().any(|d| d.is_error()) {
        return None;
    }
    parsed.file.stmts.into_iter().next()
}

/// The hole `e` is (through parentheses), if any.
fn hole_index(e: &Expr) -> Option<usize> {
    match &e.kind {
        ExprKind::Paren(e) => hole_index(e),
        ExprKind::Name(id) => id.name.strip_prefix(HOLE)?.parse().ok(),
        _ => None,
    }
}

/// A literal standing in for a value of parameter `p`.
fn placeholder(p: &crate::args::Param) -> String {
    if let Some(o) = p.options.first() {
        return (*o).to_string();
    }
    match p.ty {
        Some(Type::Int) => "1",
        Some(Type::Vec2) => "vec2(0.0, 0.0)",
        Some(Type::Vec3) => "vec3(0.0, 0.0, 0.0)",
        Some(Type::Vec4) => "vec4(0.0, 0.0, 0.0, 0.0)",
        Some(Type::Color) => "#808080",
        Some(Type::Sdf) => "as_sdf(0.0)",
        _ => "0.0",
    }
    .to_string()
}

/// The placeholder guessed for each hole of `expr`: a call argument gets one
/// of its parameter's type (a builtin's, or a `fn` of `file`, parsed from
/// `src`), anything else `0.0`.
pub fn guesses(file: &File, src: &str, expr: &str) -> Vec<String> {
    let mut out = vec!["0.0".to_string(); holes(expr).len()];
    let Some(s) = parse(expr) else {
        return out;
    };
    s.value.walk(&mut |e| {
        let ExprKind::Call { func, args, .. } = &e.kind else {
            return;
        };
        let Some(ps) = crate::args::params(file, src, &func.name, args) else {
            return;
        };
        let Some(bound) = crate::args::bind(&ps, args) else {
            return;
        };
        for (p, slot) in ps.iter().zip(bound) {
            if let Some(i) = slot.and_then(|a| hole_index(&args[a].value))
                && let Some(o) = out.get_mut(i)
            {
                *o = placeholder(p);
            }
        }
    });
    out
}

/// The name base for `expr`: the function of a single call (`fbm(_, 5, 7)`
/// or `_ |> fbm(5, 7)`), else [`BASE`].
pub fn base(expr: &str) -> String {
    parse(expr)
        .as_ref()
        .and_then(crate::args::call_of)
        .and_then(|c| match &c.kind {
            ExprKind::Call { func, .. } => Some(func.name.clone()),
            _ => None,
        })
        .unwrap_or_else(|| BASE.to_string())
}

/// The top-level names `expr` reads or calls (not its holes).
fn names(expr: &str) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(s) = parse(expr) {
        s.value.walk(&mut |e| match &e.kind {
            ExprKind::Name(id) if !id.name.starts_with(HOLE) => v.push(id.name.clone()),
            ExprKind::Call { func, .. } => v.push(func.name.clone()),
            _ => {}
        });
    }
    v
}

/// A quick expression, inserted.
#[derive(Clone, Debug, PartialEq)]
pub struct Quick {
    pub text: String,
    /// The new `let`'s name.
    pub name: String,
    /// Its type, as the checker found it.
    pub ty: Option<Type>,
    /// The statement as inserted (`let expr = add * 3 + 2`).
    pub stmt: String,
    /// The first placeholder's byte range in `text`, when there was no
    /// source to put in the holes.
    pub select: Option<Range<usize>>,
}

/// The new statement named `name` in `text`, parsed: its span, value span
/// and type.
fn find(text: &str, name: &str) -> Option<(Range<usize>, Range<usize>, Option<Type>)> {
    let parsed = isoline_lang::parser::parse(text);
    let i = parsed
        .file
        .stmts
        .iter()
        .position(|s| s.name.name == name && s.kind == StmtKind::Let)?;
    let (checked, _) = isoline_lang::check::check(&parsed.file, &[]);
    let ty = checked
        .let_types
        .iter()
        .find(|(s, _)| *s == i)
        .map(|&(_, t)| t);
    let s = &parsed.file.stmts[i];
    Some((s.span.range(), s.value.span.range(), ty))
}

/// Insert quick expression `query` into `text` (whose parse is `file`) at
/// canvas position `at` (snapped), its holes filled from `from` or with
/// placeholders. `Err` holds the first diagnostic of the new statement.
pub fn insert(
    text: &str,
    file: &File,
    query: &str,
    at: (i64, i64),
    from: Option<&From>,
) -> Result<Quick, String> {
    let expr = normalize(query);
    if expr.is_empty() {
        return Err("type an expression".into());
    }
    let n = holes(&expr).len();
    let name = palette::unique_name(file, &base(&expr));
    // After the source and everything the expression reads.
    let after = names(&expr)
        .iter()
        .map(|id| palette::defining(file, id))
        .fold(
            from.and_then(|f| palette::defining(file, &f.src.name)),
            Ord::max,
        );
    let fills: Vec<Vec<String>> = match from {
        Some(f) => vec![vec![f.src.text(); n]],
        None => {
            let mut v = vec![guesses(file, text, &expr)];
            if n > 0 {
                for c in FALLBACK {
                    let u = vec![c.to_string(); n];
                    if !v.contains(&u) {
                        v.push(u);
                    }
                }
            }
            v
        }
    };
    let mut first_error = None;
    for fill in &fills {
        let (value, spots) = substitute_at(&expr, fill);
        let body = format!("let {name} = {value}");
        let new = palette::place(text, file, &body, at, after);
        if let Some(e) = palette::errors_of(&new, &name, StmtKind::Let)
            .into_iter()
            .next()
        {
            first_error.get_or_insert(e);
            continue;
        }
        let Some((span, vspan, ty)) = find(&new, &name) else {
            continue;
        };
        // The first placeholder: the same occurrence of its text in the
        // (possibly reformatted) value.
        let select = match (from, spots.first(), fill.first()) {
            (None, Some(r), Some(p)) => {
                let k = value[..r.start].matches(p.as_str()).count();
                new[vspan.clone()]
                    .match_indices(p.as_str())
                    .nth(k)
                    .map(|(o, _)| vspan.start + o..vspan.start + o + p.len())
            }
            _ => None,
        };
        return Ok(Quick {
            stmt: new[span].to_string(),
            text: new,
            name,
            ty,
            select,
        });
    }
    Err(first_error.unwrap_or_else(|| "it does not compile".into()))
}

/// The live check of a quick expression, shown on the palette's top entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    /// The query it was computed for.
    pub query: String,
    /// The statement and its type (`let expr = add / 4`, `float`), or the
    /// first diagnostic.
    pub result: Result<(String, String), String>,
}

/// Check quick expression `query` against `text`, as [`insert`] would add it.
pub fn preview(text: &str, query: &str, from: Option<&From>) -> Preview {
    let file = isoline_lang::parser::parse(text).file;
    let result = insert(text, &file, query, (0, 0), from).map(|q| {
        let ty = q.ty.map_or_else(|| "?".to_string(), |t| t.to_string());
        (q.stmt, ty)
    });
    Preview {
        query: query.to_string(),
        result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Source;

    fn compiled(src: &str) -> isoline_lang::Compiled {
        crate::doc::compile_at(src, 16)
    }

    /// Compiles without errors and `fmt` leaves it unchanged.
    fn clean(text: &str) {
        let c = compiled(text);
        assert!(!c.has_errors(), "{text}\n{:?}", c.diagnostics);
        assert_eq!(isoline_lang::fmt::format(text).unwrap(), text);
    }

    fn src(name: &str, output: Option<&str>, ty: Type) -> From {
        From {
            src: Source {
                name: name.into(),
                output: output.map(Into::into),
            },
            ty: Some(ty),
        }
    }

    const T: &str = "let add = uv.x + uv.y\n\nout o = add\n";

    fn ins(t: &str, q: &str, from: Option<&From>) -> Quick {
        let file = compiled(t).file;
        let r = insert(t, &file, q, (40, 200), from).unwrap_or_else(|e| panic!("{q}: {e}"));
        clean(&r.text);
        assert!(r.text.contains("#[pos(40, 200)]\n"), "{}", r.text);
        r
    }

    #[test]
    fn mode_detection() {
        for q in [
            "(_ + 7) / 4",
            "_ * _",
            "*3+2",
            "/ 4",
            "- 0.5",
            "fbm(_, 5, 7)",
            "_",
            "_ |> fbm(5, 7)",
            "sin(uv.x)",
        ] {
            assert!(is_expr(q), "{q}");
        }
        for q in [
            "",
            "fbm",
            "smooth_union",
            "grad map",
            "param fl",
            "x_",
            "_x",
            "0.5",
        ] {
            assert!(!is_expr(q), "{q}");
        }
        assert_eq!(holes("_ * _"), vec![0, 4]);
        assert_eq!(holes("smooth_union(_, a_b)"), vec![13]);
        assert!(holes("1_000 + __x").is_empty());
    }

    #[test]
    fn a_leading_operator_puts_the_source_first() {
        assert_eq!(normalize("*3+2"), "_*3+2");
        assert_eq!(normalize("  / 4 "), "_/ 4");
        assert_eq!(normalize("- 0.5"), "_- 0.5");
        assert_eq!(normalize("|> fbm(5, 7)"), "_|> fbm(5, 7)");
        assert_eq!(normalize("% 1.0"), "_% 1.0");
        // With a `_` already there, or a non-operator start, nothing moves.
        assert_eq!(normalize("-_"), "-_");
        assert_eq!(normalize("- _ * 2"), "- _ * 2");
        assert_eq!(normalize("(_ + 7) / 4"), "(_ + 7) / 4");
        assert_eq!(normalize("fbm(uv)"), "fbm(uv)");
    }

    #[test]
    fn substitution() {
        assert_eq!(substitute("(_ + 7) / 4", &["add"]), "(add + 7) / 4");
        assert_eq!(substitute("_ * _", &["add"]), "add * add");
        assert_eq!(substitute("_ * _", &["a", "b"]), "a * b");
        assert_eq!(substitute("_ + a_b", &["mask.out"]), "mask.out + a_b");
        assert_eq!(substitute("1 + 2", &["x"]), "1 + 2");
        let (s, at) = substitute_at("_ + _", &["0.0", "vec2(0.0, 0.0)"]);
        assert_eq!(s, "0.0 + vec2(0.0, 0.0)");
        assert_eq!(at, vec![0..3, 6..20]);
    }

    #[test]
    fn with_a_source_every_hole_is_the_source() {
        let add = src("add", None, Type::Float);
        let r = ins(T, "(_ + 7) / 4", Some(&add));
        assert_eq!(r.name, "expr");
        assert_eq!(r.stmt, "let expr = (add + 7) / 4");
        assert_eq!(r.ty, Some(Type::Float));
        assert_eq!(r.select, None);
        // Right after the source's definition.
        assert!(
            r.text.starts_with(
                "let add = uv.x + uv.y\n\n#[pos(40, 200)]\nlet expr = (add + 7) / 4\n"
            ),
            "{}",
            r.text
        );
        assert_eq!(ins(T, "_ * _", Some(&add)).stmt, "let expr = add * add");
        // An omitted `_`: the source goes first.
        assert_eq!(ins(T, "*3+2", Some(&add)).stmt, "let expr = add * 3 + 2");
        assert_eq!(ins(T, "- 0.5", Some(&add)).stmt, "let expr = add - 0.5");
        assert_eq!(ins(T, "-_", Some(&add)).stmt, "let expr = -add");
        // A second one gets a fresh name.
        let r = ins(T, "_ / 4", Some(&add));
        let r2 = ins(&r.text, "_ / 2", Some(&add));
        assert_eq!(r2.name, "expr_1");
    }

    #[test]
    fn a_block_output_is_written_name_dot_output() {
        let t = "block split(v: float = 0.0) -> (lo: float, hi: float) {\n    (lo: v, hi: 1.0 - v)\n}\n\nout o = split.lo\n";
        let hi = src("split", Some("hi"), Type::Float);
        let r = ins(t, "_ * 2", Some(&hi));
        assert_eq!(r.stmt, "let expr = split.hi * 2");
        assert!(
            r.text.find("let expr").unwrap() > r.text.find("block split").unwrap(),
            "after the block"
        );
    }

    #[test]
    fn a_single_call_is_named_after_its_function() {
        let add = src("add", None, Type::Float);
        let r = ins(T, "fbm(_, 5, 7)", Some(&add));
        assert_eq!(r.name, "fbm_1");
        assert_eq!(r.stmt, "let fbm_1 = fbm(add, 5, 7)");
        let r = ins(T, "_ |> fbm(5, 7)", Some(&add));
        assert_eq!(r.name, "fbm_1");
        assert_eq!(r.stmt, "let fbm_1 = add |> fbm(5, 7)");
        // The same call node with `p` wired (#85).
        let c = compiled(&r.text);
        let i = c.file.stmts.iter().position(|s| s.name.name == "fbm_1");
        let (_, ps, bound) = crate::args::call_at(&r.text, &c.file, i.unwrap()).unwrap();
        assert_eq!(ps[0].name, "p");
        assert!(bound[0].is_some());
        // A call inside more is an expression.
        assert_eq!(ins(T, "fbm(_, 5, 7) * 2", Some(&add)).name, "expr");
        assert_eq!(base("min(_, 1)"), "min");
        assert_eq!(base("(_ + 1)"), "expr");
        assert_eq!(base("_.x"), "expr");
    }

    #[test]
    fn placeholders_take_the_type_their_position_needs() {
        let file = compiled(T).file;
        let g = |e: &str| guesses(&file, T, e);
        assert_eq!(g("_ + 1"), ["0.0"]);
        assert_eq!(g("fbm(_, 5, 7)"), ["vec2(0.0, 0.0)"]);
        assert_eq!(g("_ |> fbm(5, 7)"), ["vec2(0.0, 0.0)"]);
        assert_eq!(g("mix(_, 1.0, _)"), ["0.0", "0.0"]);
        assert_eq!(g("fbm(uv, freq=_)"), ["0.0"]);
        // Without a source: the guess, else what the checker takes.
        let r = ins(T, "(_ + 7) / 4", None);
        assert_eq!(r.stmt, "let expr = (0.0 + 7) / 4");
        let r = ins(T, "fbm(_, 5, 7)", None);
        assert_eq!(r.stmt, "let fbm_1 = fbm(vec2(0.0, 0.0), 5, 7)");
        let r = ins(T, "_.y * 2", None);
        assert_eq!(r.ty, Some(Type::Float));
        assert!(
            r.stmt.starts_with("let expr = vec2(0.0, 0.0).y"),
            "{}",
            r.stmt
        );
        // A `fn` of the file: its parameter's type.
        let t = "fn f(p: vec3, k: float) -> float = p.x * k\n\nout o = 1\n";
        let file = compiled(t).file;
        assert_eq!(guesses(&file, t, "f(_, _)"), ["vec3(0.0, 0.0, 0.0)", "0.0"]);
        let r = ins(t, "f(_, 2)", None);
        assert_eq!(r.stmt, "let f_1 = f(vec3(0.0, 0.0, 0.0), 2)");
        assert!(r.text.find("let f_1").unwrap() > r.text.find("fn f").unwrap());
    }

    #[test]
    fn the_first_placeholder_is_selected() {
        let r = ins(T, "*3+2", None);
        assert_eq!(r.stmt, "let expr = 0.0 * 3 + 2");
        let sel = r.select.clone().unwrap();
        assert_eq!(&r.text[sel.clone()], "0.0");
        assert!(r.text[..sel.start].ends_with("let expr = "));
        // The right occurrence when the text repeats.
        let r = ins(T, "0.0 + _", None);
        let sel = r.select.unwrap();
        assert_eq!(&r.text[sel.clone()], "0.0");
        assert!(r.text[..sel.start].ends_with("0.0 + "), "{}", r.text);
        let r = ins(T, "fbm(_, 5, 7)", None);
        assert_eq!(&r.text[r.select.unwrap()], "vec2(0.0, 0.0)");
        // No holes: nothing to select.
        assert_eq!(ins(T, "sin(uv.x) * 2", None).select, None);
    }

    #[test]
    fn broken_text_is_never_inserted() {
        let file = compiled(T).file;
        let add = src("add", None, Type::Float);
        for q in ["(_ + ", "_ + nope", "fbm(_, _, _, _, _, _, _)", "  "] {
            let e = insert(T, &file, q, (0, 0), Some(&add));
            assert!(e.is_err(), "{q}: {e:?}");
        }
        let e = insert(T, &file, "_ + nope", (0, 0), Some(&add)).unwrap_err();
        assert!(e.contains("nope"), "{e}");
        // The live check says so too, or gives the type.
        let p = preview(T, "_ + nope", Some(&add));
        assert!(p.result.is_err());
        let p = preview(T, "_ * 2", Some(&src("uv", None, Type::Vec2)));
        assert_eq!(
            p.result,
            Ok(("let expr = uv * 2".to_string(), "vec2".to_string()))
        );
        assert_eq!(p.query, "_ * 2");
    }

    #[test]
    fn reads_go_before_the_new_statement() {
        let t = "let add = uv.x\n\nlet gap = 0.25\n\nout o = add\n";
        let add = src("add", None, Type::Float);
        let r = ins(t, "_ * gap", Some(&add));
        assert!(
            r.text.find("let expr").unwrap() > r.text.find("let gap").unwrap(),
            "{}",
            r.text
        );
    }

    #[test]
    fn an_identifier_named_underscore_is_untouched() {
        // `_` is palette syntax: a file's own `_` is not read by the query
        // unless the source is it.
        let t = "let _ = 2.0\n\nlet add = uv.x\n\nout o = add + _\n";
        let add = src("add", None, Type::Float);
        let r = ins(t, "_ + 1", Some(&add));
        assert_eq!(r.stmt, "let expr = add + 1");
        assert!(r.text.contains("let _ = 2.0"));
    }

    #[test]
    fn inserts_on_an_example_compile_and_are_fmt_stable() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples");
        let t = std::fs::read_to_string(format!("{dir}/bricks_blocks.isoline")).unwrap();
        let mask = src("mask", None, Type::Float);
        for q in [
            "(_ + 7) / 4",
            "_ * _",
            "*3+2",
            "/ 4",
            "- 0.5",
            "fbm(_, 5, 7)",
            "_ |> fbm(5, 7)",
            "smoothstep(0.2, 0.8, _)",
        ] {
            for from in [Some(&mask), None] {
                let r = ins(&t, q, from);
                let f = isoline_lang::fmt::format(&r.text).unwrap();
                assert_eq!(isoline_lang::fmt::format(&f).unwrap(), f);
            }
        }
    }
}
