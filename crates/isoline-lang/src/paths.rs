//! File paths in graph source (#99, docs/design/compiler.md): which string
//! arguments are paths, and the pure path arithmetic the editor and the CLI
//! share to write them relative to the graph or absolute.
//!
//! Paths are handled as text, the same on every host: `\` and `/` both
//! separate, Windows drive letters (`C:/…`) and UNC shares
//! (`//server/share/…`) are roots, as is a Unix `/`. Written paths always
//! use `/`. Drive letters and UNC names compare without case; the rest of a
//! path compares as written. `.` and `..` are folded lexically (no symlinks
//! are followed).
//!
//! - [`relative`]: a path from a folder, with `..` as needed; `None` across
//!   volumes (another drive or share), where a path can only be absolute.
//! - [`absolute`]: a written path resolved against a folder.
//! - [`rebase`]: a relative path rewritten for another folder (Save As).
//! - [`written`]: how a picked file is written in a graph: relative to a
//!   saved graph's folder (absolute on another volume), absolute for an
//!   unsaved graph.
//! - [`path_args`], [`convert_all`], [`rebase_all`]: the same over every
//!   path argument of a source, edited by span.

use crate::ast::{Expr, ExprKind, File, Stmt, StmtKind, TailKind};
use crate::builtins::{self, Kind};
use crate::diag::Span;

/// The root of an absolute path.
#[derive(Clone, Debug)]
enum Root {
    /// `C:`, stored upper-case.
    Drive(char),
    /// `//server/share`.
    Unc(String, String),
    /// `/`.
    Unix,
}

impl Root {
    fn same(&self, other: &Root) -> bool {
        match (self, other) {
            (Root::Drive(a), Root::Drive(b)) => a == b,
            (Root::Unc(s, h), Root::Unc(t, i)) => {
                s.eq_ignore_ascii_case(t) && h.eq_ignore_ascii_case(i)
            }
            (Root::Unix, Root::Unix) => true,
            _ => false,
        }
    }

    /// Whether names under this root compare without case (Windows).
    fn folds_case(&self) -> bool {
        !matches!(self, Root::Unix)
    }
}

/// A path split into its root (`None` when relative) and its folded parts.
#[derive(Clone, Debug)]
struct Split {
    root: Option<Root>,
    parts: Vec<String>,
}

fn split(s: &str) -> Split {
    let s = s.replace('\\', "/");
    // Windows verbatim prefixes: `\\?\C:\…`, `\\?\UNC\server\share\…`.
    let s = match s.strip_prefix("//?/").or_else(|| s.strip_prefix("//./")) {
        Some(rest) => match rest.strip_prefix("UNC/") {
            Some(unc) => format!("//{unc}"),
            None => rest.to_string(),
        },
        None => s,
    };
    let b = s.as_bytes();
    let (root, rest): (Option<Root>, &str) = if s.starts_with("//") && !s.starts_with("///") {
        let mut it = s[2..].splitn(3, '/');
        let server = it.next().unwrap_or("").to_string();
        let share = it.next().unwrap_or("").to_string();
        (Some(Root::Unc(server, share)), it.next().unwrap_or(""))
    } else if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        (
            Some(Root::Drive(b[0].to_ascii_uppercase() as char)),
            &s[2..],
        )
    } else if let Some(rest) = s.strip_prefix('/') {
        (Some(Root::Unix), rest)
    } else {
        (None, &s[..])
    };
    let mut parts: Vec<String> = Vec::new();
    for p in rest.split('/') {
        match p {
            "" | "." => {}
            ".." => match parts.last() {
                Some(l) if l != ".." => {
                    parts.pop();
                }
                // Nothing above a root.
                _ if root.is_some() => {}
                _ => parts.push("..".into()),
            },
            p => parts.push(p.to_string()),
        }
    }
    Split { root, parts }
}

fn join(s: &Split) -> String {
    let rest = s.parts.join("/");
    match &s.root {
        Some(Root::Drive(d)) => format!("{d}:/{rest}"),
        Some(Root::Unc(server, share)) if rest.is_empty() => format!("//{server}/{share}"),
        Some(Root::Unc(server, share)) => format!("//{server}/{share}/{rest}"),
        Some(Root::Unix) => format!("/{rest}"),
        None if rest.is_empty() => ".".into(),
        None => rest,
    }
}

/// `path` with `/` separators and `.` / `..` folded (`a\.\b\..\c.png` →
/// `a/c.png`, `c:\x` → `C:/x`).
pub fn normalise(path: &str) -> String {
    join(&split(path))
}

/// Whether `path` starts at a root: a drive (`C:/`), a UNC share
/// (`//server/share`) or `/`.
pub fn is_absolute(path: &str) -> bool {
    split(path).root.is_some()
}

/// Whether two absolute paths are on the same volume (drive, share or Unix
/// root). `false` when either is relative.
pub fn same_volume(a: &str, b: &str) -> bool {
    match (split(a).root, split(b).root) {
        (Some(x), Some(y)) => x.same(&y),
        _ => false,
    }
}

/// `path` resolved against the folder `dir` (an absolute path): itself,
/// normalised, when already absolute.
pub fn absolute(path: &str, dir: &str) -> String {
    let p = split(path);
    if p.root.is_some() {
        return join(&p);
    }
    let mut d = split(dir);
    for part in p.parts {
        if part == ".." {
            if d.parts.pop().is_none() && d.root.is_none() {
                d.parts.push(part);
            }
        } else {
            d.parts.push(part);
        }
    }
    join(&d)
}

/// The absolute `path` from the folder `dir`, with `..` as needed
/// (`C:/art/rock.png` from `C:/graphs` → `../art/rock.png`). `None` when
/// either is relative or they are on different volumes.
pub fn relative(path: &str, dir: &str) -> Option<String> {
    let (p, d) = (split(path), split(dir));
    let (pr, dr) = (p.root.as_ref()?, d.root.as_ref()?);
    if !pr.same(dr) {
        return None;
    }
    let eq = |a: &String, b: &String| {
        if pr.folds_case() {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    };
    let common = p
        .parts
        .iter()
        .zip(&d.parts)
        .take_while(|(a, b)| eq(a, b))
        .count();
    let mut parts: Vec<String> = vec!["..".into(); d.parts.len() - common];
    parts.extend(p.parts[common..].iter().cloned());
    Some(join(&Split { root: None, parts }))
}

/// A relative `path` written for a graph moved from `old_dir` to `new_dir`,
/// so it still names the same file: relative again, or absolute when the
/// file is on another volume than `new_dir`. `None` when nothing changes
/// (an absolute path, or the same text).
pub fn rebase(path: &str, old_dir: &str, new_dir: &str) -> Option<String> {
    if is_absolute(path) {
        return None;
    }
    let abs = absolute(path, old_dir);
    let new = relative(&abs, new_dir).unwrap_or(abs);
    (new != path).then_some(new)
}

/// How a picked or dropped file (`chosen`, absolute) is written in a graph
/// whose folder is `graph_dir`: relative to it, or absolute when it is on
/// another volume; absolute for an unsaved graph (`None`).
pub fn written(chosen: &str, graph_dir: Option<&str>) -> String {
    graph_dir
        .and_then(|d| relative(chosen, d))
        .unwrap_or_else(|| normalise(chosen))
}

/// The folder a graph file is in, absolute (resolved against the current
/// directory when `graph` is relative).
pub fn graph_dir(graph: &std::path::Path) -> Option<String> {
    let abs = std::path::absolute(graph).ok()?;
    Some(normalise(&abs.parent()?.to_string_lossy()))
}

/// The current directory, where an unsaved graph's relative paths start.
pub fn current_dir() -> Option<String> {
    std::env::current_dir()
        .ok()
        .map(|d| normalise(&d.to_string_lossy()))
}

// ---- path arguments in source ---------------------------------------------

/// A string argument of a path parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct PathArg {
    /// The literal, quotes included.
    pub span: Span,
    /// Its text, unescaped.
    pub text: String,
    /// The parameter's file extensions (`png`, `exr`).
    pub exts: &'static [&'static str],
}

/// `text` as a string literal: quoted, `"` and `\` escaped.
pub fn literal(text: &str) -> String {
    let mut s = String::from('"');
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s
}

/// The path parameter (its extensions) `arg` of a call to `func` binds to:
/// a named argument by name, a positional one by position, in any overload.
fn path_param(func: &str, index: usize, name: Option<&str>) -> Option<&'static [&'static str]> {
    builtins::lookup(func).into_iter().find_map(|b| {
        let p = match name {
            Some(n) => b.params.iter().find(|p| p.name == n),
            None => b.params.get(index),
        }?;
        match p.kind {
            Kind::Path(exts) => Some(exts),
            _ => None,
        }
    })
}

fn collect(e: &Expr, fns: &[&str], out: &mut Vec<PathArg>) {
    e.walk(&mut |e| {
        let ExprKind::Call { func, args, .. } = &e.kind else {
            return;
        };
        if fns.contains(&func.name.as_str()) {
            return;
        }
        for (i, a) in args.iter().enumerate() {
            if let ExprKind::Str(s) = &a.value.kind
                && let Some(exts) =
                    path_param(&func.name, i, a.name.as_ref().map(|n| n.name.as_str()))
            {
                out.push(PathArg {
                    span: a.value.span,
                    text: s.clone(),
                    exts,
                });
            }
        }
    });
}

fn tail(t: &crate::ast::Tail) -> Vec<&Expr> {
    match &t.kind {
        TailKind::Expr(e) => vec![e],
        TailKind::Named(es) => es.iter().map(|e| &e.value).collect(),
        TailKind::Error => Vec::new(),
    }
}

fn stmt_exprs(s: &Stmt) -> Vec<&Expr> {
    let mut v: Vec<&Expr> = vec![&s.value];
    if let Some((lo, hi)) = &s.range {
        v.push(lo);
        v.push(hi);
    }
    if let Some(b) = &s.block {
        v.extend(b.inputs.iter().filter_map(|i| i.binding.as_ref()));
        v.extend(b.lets.iter().map(|l| &l.value));
        v.extend(tail(&b.tail));
    }
    if let Some(f) = &s.func {
        v.extend(f.lets.iter().map(|l| &l.value));
        v.extend(tail(&f.tail));
    }
    v
}

/// Every path argument in `file`, in source order. A `fn` of the file
/// shadows a builtin of its name.
pub fn path_args(file: &File) -> Vec<PathArg> {
    let fns: Vec<&str> = file
        .stmts
        .iter()
        .filter(|s| s.kind == StmtKind::Fn)
        .map(|s| s.name.name.as_str())
        .collect();
    let mut out = Vec::new();
    for s in &file.stmts {
        for e in stmt_exprs(s) {
            collect(e, &fns, &mut out);
        }
    }
    out.sort_by_key(|p| p.span.start);
    out.dedup_by_key(|p| p.span.start);
    out
}

/// Which way [`convert`] writes a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Relative,
    Absolute,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Relative => "relative",
            Mode::Absolute => "absolute",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "relative" | "rel" => Some(Mode::Relative),
            "absolute" | "abs" => Some(Mode::Absolute),
            _ => None,
        }
    }
}

/// `path` written the `mode` way for a graph in `dir`; `None` when it is
/// already written so, or can't be (relative across volumes).
pub fn convert(path: &str, mode: Mode, dir: &str) -> Option<String> {
    let new = match mode {
        Mode::Absolute if !is_absolute(path) => absolute(path, dir),
        Mode::Relative if is_absolute(path) => relative(path, dir)?,
        _ => return None,
    };
    (new != path).then_some(new)
}

/// `src` with each path argument's literal replaced by `f(text)` where it
/// gives one, and how many changed.
fn rewrite(src: &str, mut f: impl FnMut(&str) -> Option<String>) -> (String, usize) {
    let file = crate::parser::parse(src).file;
    let mut out = src.to_string();
    let mut n = 0;
    for p in path_args(&file).iter().rev() {
        if let Some(new) = f(&p.text) {
            out.replace_range(p.span.range(), &literal(&new));
            n += 1;
        }
    }
    (out, n)
}

/// Every path argument of `src` written the `mode` way for a graph in
/// `dir`, and how many changed. Paths that can't be (relative across
/// volumes) are left.
pub fn convert_all(src: &str, mode: Mode, dir: &str) -> (String, usize) {
    rewrite(src, |t| convert(t, mode, dir))
}

/// Every relative path argument of `src` rebased from `old_dir` to
/// `new_dir` ([`rebase`]), and how many changed.
pub fn rebase_all(src: &str, old_dir: &str, new_dir: &str) -> (String, usize) {
    rewrite(src, |t| rebase(t, old_dir, new_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalising() {
        assert_eq!(normalise(r"art\.\stone\..\rock.png"), "art/rock.png");
        assert_eq!(normalise(r"c:\Art\rock.png"), "C:/Art/rock.png");
        assert_eq!(normalise("C:/a/../../b"), "C:/b");
        assert_eq!(
            normalise(r"\\Server\Share\art\x.exr"),
            "//Server/Share/art/x.exr"
        );
        assert_eq!(normalise(r"\\?\C:\a\b.png"), "C:/a/b.png");
        assert_eq!(normalise(r"\\?\UNC\srv\sh\b.png"), "//srv/sh/b.png");
        assert_eq!(normalise("/home/me//a/./b.png"), "/home/me/a/b.png");
        assert_eq!(normalise("../../x.png"), "../../x.png");
        assert_eq!(normalise("a/.."), ".");
    }

    #[test]
    fn absolute_and_volumes() {
        assert!(is_absolute("C:/x") && is_absolute(r"d:\x") && is_absolute("//s/h/x"));
        assert!(is_absolute("/x") && !is_absolute("x/y.png") && !is_absolute("../y"));
        assert!(same_volume("C:/a", "c:/b") && !same_volume("C:/a", "D:/a"));
        assert!(same_volume("//S/H/a", "//s/h/b") && !same_volume("//s/h/a", "//s/g/a"));
        assert!(!same_volume("C:/a", "//s/h/a") && !same_volume("a", "C:/a"));
        assert_eq!(absolute("../art/rock.png", "C:/g/sub"), "C:/g/art/rock.png");
        assert_eq!(absolute(r"art\rock.png", "//s/h/g"), "//s/h/g/art/rock.png");
        assert_eq!(absolute("D:/x.png", "C:/g"), "D:/x.png");
        assert_eq!(absolute("../../../x.png", "C:/g"), "C:/x.png");
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative("C:/art/rock.png", "C:/graphs").as_deref(),
            Some("../art/rock.png")
        );
        assert_eq!(relative("C:/g/a/b.png", "C:/g").as_deref(), Some("a/b.png"));
        // Drive letters and Windows names fold case.
        assert_eq!(relative("c:/G/A/b.png", "C:/g").as_deref(), Some("A/b.png"));
        // Unix names do not.
        assert_eq!(relative("/G/b.png", "/g").as_deref(), Some("../G/b.png"));
        assert_eq!(
            relative("//s/h/art/x.exr", "//S/H/g").as_deref(),
            Some("../art/x.exr")
        );
        assert_eq!(relative("D:/x.png", "C:/g"), None);
        assert_eq!(relative("//s/h/x.png", "C:/g"), None);
        assert_eq!(relative("x.png", "C:/g"), None);
    }

    #[test]
    fn rebasing_and_writing() {
        // Save As from C:/g to C:/g/out: the file stays the same.
        assert_eq!(
            rebase("art/rock.png", "C:/g", "C:/g/out").as_deref(),
            Some("../art/rock.png")
        );
        assert_eq!(rebase("rock.png", "C:/g", "C:/g").as_deref(), None);
        // To another drive: absolute.
        assert_eq!(
            rebase("rock.png", "C:/g", "D:/h").as_deref(),
            Some("C:/g/rock.png")
        );
        assert_eq!(rebase("C:/x.png", "C:/g", "D:/h"), None);
        assert_eq!(written(r"C:\g\art\rock.png", Some("C:/g")), "art/rock.png");
        assert_eq!(written(r"D:\rock.png", Some("C:/g")), "D:/rock.png");
        assert_eq!(written(r"C:\g\rock.png", None), "C:/g/rock.png");
        assert_eq!(
            convert("rock.png", Mode::Absolute, "C:/g").as_deref(),
            Some("C:/g/rock.png")
        );
        assert_eq!(
            convert("C:/g/rock.png", Mode::Relative, "C:/g").as_deref(),
            Some("rock.png")
        );
        assert_eq!(convert("D:/rock.png", Mode::Relative, "C:/g"), None);
        assert_eq!(convert("rock.png", Mode::Relative, "C:/g"), None);
    }

    const SRC: &str = "\
fn image2(x: float) -> float = x

block b(c: color = image(\"in/b.png\", space=linear)) -> (o: color) {
    let t = image(path=\"t.exr\")
    (o: c * t)
}

let a = image(\"C:/g/a.png\", uv)
let n = image2(1.0)
out o = a
";

    #[test]
    fn finding_path_arguments() {
        let f = crate::parser::parse(SRC).file;
        let args = path_args(&f);
        let texts: Vec<&str> = args.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(texts, ["in/b.png", "t.exr", "C:/g/a.png"]);
        assert_eq!(&SRC[args[0].span.range()], "\"in/b.png\"");
        assert_eq!(args[0].exts, ["png", "exr"]);
    }

    #[test]
    fn converting_a_source() {
        let (abs, n) = convert_all(SRC, Mode::Absolute, "C:/g");
        assert_eq!(n, 2);
        assert!(abs.contains("image(\"C:/g/in/b.png\", space=linear)"));
        assert!(abs.contains("image(path=\"C:/g/t.exr\")"));
        let (rel, n) = convert_all(&abs, Mode::Relative, "C:/g");
        assert_eq!(n, 3);
        assert!(rel.contains("image(\"a.png\", uv)"), "{rel}");
        let (back, n) = rebase_all(&rel, "C:/g", "C:/g/sub");
        assert_eq!(n, 3);
        assert!(back.contains("image(\"../in/b.png\""), "{back}");
        assert_eq!(literal(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
