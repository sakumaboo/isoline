//! Passes on the canvas (docs/design/passes.md, #79): what a node shows about
//! passes, and the "materialise as pass" / "make plain let" toggle.
//!
//! - [`multipass_calls`]: the multi-pass builtins a statement calls (the
//!   node's multi-pass badge, [`badge_tip`]). Keyed off the builtin registry
//!   ([`isoline_lang::builtins::Category::Pass`]), so new operators get the
//!   mark without changes here.
//! - [`subtitle`]: a `pass` item's `pass 512² wrap` / `pass auto clamp`.
//! - [`materialise`] / [`make_plain`]: swap `let` and `pass` (one text
//!   edit, one undo step). Unlike promote and inline the IR changes, so the
//!   result is only checked to compile.

use isoline_lang::Compiled;
use isoline_lang::ast::{ExprKind, Stmt, StmtKind, TailKind};
use isoline_lang::builtins::{self, Category};

use crate::refactor::{compile, tidy};

/// Is `name` a multi-pass builtin (`blur`, `distance_transform`, the erosion
/// builtins)?
pub fn is_multipass(name: &str) -> bool {
    builtins::lookup(name)
        .iter()
        .any(|b| b.category == Category::Pass)
}

/// The multi-pass builtins that statement `s` calls, each once, in source
/// order: in its value, or in a block's `let`s and output.
pub fn multipass_calls(s: &Stmt) -> Vec<String> {
    let mut exprs = vec![&s.value];
    if let Some(b) = &s.block {
        exprs.extend(b.lets.iter().map(|l| &l.value));
        match &b.tail.kind {
            TailKind::Expr(e) => exprs.push(e),
            TailKind::Named(es) => exprs.extend(es.iter().map(|e| &e.value)),
            TailKind::Error => {}
        }
    }
    let mut found: Vec<String> = Vec::new();
    for e in exprs {
        e.walk(&mut |e| {
            if let ExprKind::Call { func, .. } = &e.kind
                && is_multipass(&func.name)
                && !found.contains(&func.name)
            {
                found.push(func.name.clone());
            }
        });
    }
    found
}

/// The subtitle of `pass` item `s`: `pass RES ADDR`, with `RES` as written
/// (`512²`, `auto`, or a param's name) and `ADDR` the setting or, without
/// one, the default (`wrap` when the graph tiles, docs/design/passes.md).
pub fn subtitle(text: &str, s: &Stmt, tile: bool) -> String {
    let settings = s.pass.as_deref();
    let setting = |name: &str| {
        settings
            .and_then(|p| p.get(name))
            .and_then(|p| text.get(p.value.span.range()))
            .map(str::trim)
    };
    let res = match setting("res") {
        None | Some("auto") => "auto".to_string(),
        Some(r) if r.parse::<u32>().is_ok() => format!("{r}²"),
        Some(r) => r.to_string(),
    };
    let addr = setting("addr").unwrap_or(if tile { "wrap" } else { "clamp" });
    format!("pass {res} {addr}")
}

/// The grid multi-pass builtin `name` runs on outside a `pass` item
/// (docs/guides/passes.md): erosion on a fixed 512², the others at the bake
/// size.
fn own_grid(name: &str) -> &'static str {
    if name.starts_with("erod") || name.starts_with("erosion") {
        "512²"
    } else {
        "the bake size"
    }
}

/// The tooltip of a node's multi-pass badge (#163): the multi-pass
/// builtins it calls and the grid they run on. `pass` is a `pass` item's
/// subtitle (`pass 128² wrap`, [`subtitle`]): its calls run on its grid.
pub fn badge_tip(calls: &[String], pass: Option<&str>) -> String {
    let names = calls
        .iter()
        .map(|c| format!("`{c}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut tip = format!("multi-pass: calls {names}, computed on a grid in several passes");
    match pass.and_then(|p| p.strip_prefix("pass ")) {
        Some(rest) => {
            let (res, addr) = rest.split_once(' ').unwrap_or((rest, ""));
            let res = if res == "auto" { "the bake size" } else { res };
            tip += &format!(
                "
materialised as a pass at {res}, {addr}"
            );
        }
        None => {
            for c in calls {
                tip += &format!(
                    "
`{c}` runs at {}",
                    own_grid(c)
                );
            }
        }
    }
    tip
}

/// The first error of `text`, if any.
fn first_error(text: &str) -> Option<String> {
    compile(text)
        .diagnostics
        .iter()
        .find(|d| d.is_error())
        .map(|d| d.message.clone())
}

/// Replace `stmt`'s keyword (`from`) by `to`, and drop `cut` (byte ranges
/// in `text`); refuse a result with errors.
fn swap(
    text: &str,
    s: &Stmt,
    from: &str,
    to: &str,
    cut: Option<std::ops::Range<usize>>,
    what: &str,
) -> Result<String, String> {
    let at = s.span.start as usize;
    if !text[at..].starts_with(from) {
        return Err(format!("can't {what}: no `{from}` keyword"));
    }
    if let Some(e) = first_error(text) {
        return Err(format!("fix the errors first ({e})"));
    }
    let mut new = String::with_capacity(text.len());
    new.push_str(&text[..at]);
    new.push_str(to);
    match cut {
        Some(c) => {
            new.push_str(&text[at + from.len()..c.start]);
            new.push_str(&text[c.end..]);
        }
        None => new.push_str(&text[at + from.len()..]),
    }
    if let Some(e) = first_error(&new) {
        return Err(format!("can't {what}: {e}"));
    }
    Ok(tidy(text, new))
}

/// Turn the top-level `let` at statement `stmt` into a `pass` item with the
/// default settings (`res=auto`, the graph's addressing): its value is
/// computed once on a grid and sampled (docs/design/passes.md).
pub fn materialise(text: &str, compiled: &Compiled, stmt: usize) -> Result<String, String> {
    let s = compiled.file.stmts.get(stmt).ok_or("no such statement")?;
    let name = &s.name.name;
    if s.kind != StmtKind::Let {
        return Err(format!(
            "`{name}` is a {}; only a `let` can be materialised as a pass",
            s.kind.keyword()
        ));
    }
    swap(
        text,
        s,
        "let",
        "pass",
        None,
        &format!("materialise `{name}`"),
    )
}

/// Turn the `pass` item at statement `stmt` back into a plain `let`,
/// dropping its `with` settings.
pub fn make_plain(text: &str, compiled: &Compiled, stmt: usize) -> Result<String, String> {
    let s = compiled.file.stmts.get(stmt).ok_or("no such statement")?;
    let name = &s.name.name;
    if s.kind != StmtKind::Pass {
        return Err(format!("`{name}` is a {}, not a pass", s.kind.keyword()));
    }
    // From the end of the value to the end of the last setting: the space
    // or line break before `with`, and the settings.
    let cut = s
        .pass
        .as_deref()
        .and_then(|p| {
            let end = p
                .settings
                .last()
                .map(|x| x.span.end)
                .or(p.with.map(|w| w.end))?;
            Some(s.value.span.end as usize..end as usize)
        })
        .filter(|c| c.start <= c.end);
    swap(
        text,
        s,
        "pass",
        "let",
        cut,
        &format!("make `{name}` a plain let"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stmt_of(c: &Compiled, name: &str) -> usize {
        c.file
            .stmts
            .iter()
            .position(|s| s.name.name == name)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn on(
        text: &str,
        name: &str,
        f: fn(&str, &Compiled, usize) -> Result<String, String>,
    ) -> Result<String, String> {
        let c = compile(text);
        f(text, &c, stmt_of(&c, name))
    }

    #[test]
    fn materialise_swaps_the_keyword_and_keeps_the_rest() {
        let src = "#[pos(10, 20), doc(\"soft\")]\nlet h: float = fbm(uv, freq=4)\nout o = h\n";
        let got = on(src, "h", materialise).unwrap();
        assert_eq!(
            got,
            "#[pos(10, 20), doc(\"soft\")]\npass h: float = fbm(uv, freq=4)\nout o = h\n"
        );
        let c = compile(&got);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        assert!(c.has_passes());
        // And back: the same text.
        assert_eq!(on(&got, "h", make_plain).unwrap(), src);
    }

    #[test]
    fn make_plain_drops_the_settings() {
        for (pass, plain) in [
            (
                "pass p = fbm(uv) with res=64, addr=clamp\nout o = p\n",
                "let p = fbm(uv)\nout o = p\n",
            ),
            (
                "pass p = fbm(uv) with res=64\nout o = p\n",
                "let p = fbm(uv)\nout o = p\n",
            ),
            (
                "pass p = fbm(uv)\nout o = p\n",
                "let p = fbm(uv)\nout o = p\n",
            ),
        ] {
            assert_eq!(on(pass, "p", make_plain).unwrap(), plain, "{pass}");
        }
    }

    #[test]
    fn refuses_other_kinds_errors_and_unpassable_values() {
        let src =
            "param k = 0.5 in 0.0..1.0\nlet count = 3\nlet h = fbm(uv)\nout o = h * k + count\n";
        assert!(
            on(src, "k", materialise)
                .unwrap_err()
                .contains("only a `let`")
        );
        assert!(on(src, "h", make_plain).unwrap_err().contains("not a pass"));
        // Whatever the checker says about the new pass is the answer: an
        // `int` is refused or kept, never left broken.
        match on(src, "count", materialise) {
            Ok(t) => assert!(!compile(&t).has_errors(), "{t}"),
            Err(e) => assert!(e.starts_with("can't materialise `count`: "), "{e}"),
        }
        // A graph with errors is left alone.
        let broken = "let h = fbm(uv)\nout o = h + nope\n";
        assert!(
            on(broken, "h", materialise)
                .unwrap_err()
                .starts_with("fix the errors first")
        );
    }

    #[test]
    fn badge_tips_say_what_runs_where() {
        let calls = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            badge_tip(&calls(&["erode_thermal"]), Some("pass 128² wrap")),
            "multi-pass: calls `erode_thermal`, computed on a grid in several passes
materialised as a pass at 128², wrap"
        );
        assert!(
            badge_tip(&calls(&["blur"]), Some("pass auto clamp"))
                .ends_with("as a pass at the bake size, clamp")
        );
        let t = badge_tip(&calls(&["blur", "erosion_flow"]), None);
        assert!(t.contains("calls `blur`, `erosion_flow`"), "{t}");
        assert!(t.contains("`blur` runs at the bake size"), "{t}");
        assert!(t.contains("`erosion_flow` runs at 512²"), "{t}");
    }

    #[test]
    fn subtitles_and_marks() {
        let src = "set tile = false
let h = fbm(uv)
pass a = h with res=512
pass b = h with res=auto, addr=wrap
pass c = h
block soft(x: float = h) -> (m: float) {
    let d = distance_transform(x)
    (m: blur(x, 0.01) + d)
}
let both = blur(h, 0.02) + blur(h, 0.03) + distance_transform(h)
out o = a + b + c + soft.m + both
";
        let c = compile(src);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let s = |n: &str| &c.file.stmts[stmt_of(&c, n)];
        assert_eq!(subtitle(src, s("a"), c.tile), "pass 512² clamp");
        assert_eq!(subtitle(src, s("b"), c.tile), "pass auto wrap");
        assert_eq!(subtitle(src, s("c"), c.tile), "pass auto clamp");
        assert_eq!(subtitle(src, s("c"), true), "pass auto wrap");
        assert!(multipass_calls(s("h")).is_empty());
        assert_eq!(multipass_calls(s("soft")), ["distance_transform", "blur"]);
        assert_eq!(multipass_calls(s("both")), ["blur", "distance_transform"]);
        assert!(is_multipass("blur") && !is_multipass("fbm") && !is_multipass("nope"));
        // From the registry: the erosion builtins (#78) are marked too.
        for e in [
            "erode_thermal",
            "erode_hydraulic",
            "erosion_flow",
            "erosion_deposit",
        ] {
            assert!(is_multipass(e), "{e}");
        }
    }
}
