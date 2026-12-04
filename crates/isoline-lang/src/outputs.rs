//! Per-output export settings (#152, #215), read from an `out`'s attributes:
//!
//! - `#[export(false)]`: a preview-only output. It shows in the editor, but
//!   `isoline build`, F5 and Export skip it. `#[export]` and `#[export(true)]`
//!   are the default.
//! - `#[size(N)]` or `#[size(W, H)]`: the output's own export size. Outputs
//!   without one use the bake size.
//!
//! A manifest target overrides both (docs/guides/tiling-and-outputs.md).

use crate::ast::{Attr, AttrArg, ExprKind, File, Stmt, StmtKind};

/// The largest side a size may have, as for `--size`.
pub const MAX_SIDE: u32 = 16384;

/// An `out`'s export settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutSettings {
    pub name: String,
    /// Written by `build`, F5 and Export (`#[export(false)]` turns it off).
    pub export: bool,
    /// Its own size (`#[size]`); `None` is the bake size.
    pub size: Option<(u32, u32)>,
}

/// `export`'s value, if the attribute is well formed: bare, `true` or `false`.
pub fn export_arg(a: &Attr) -> Option<bool> {
    match a.args.as_slice() {
        [] => Some(true),
        [AttrArg::Expr(e)] => match &e.kind {
            ExprKind::Name(n) if n.name == "true" => Some(true),
            ExprKind::Name(n) if n.name == "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// `size`'s value, if the attribute is well formed: one or two whole
/// numbers in 1..=[`MAX_SIDE`].
pub fn size_arg(a: &Attr) -> Option<(u32, u32)> {
    let side = |x: &AttrArg| match x {
        AttrArg::Expr(e) => match e.kind {
            ExprKind::Number {
                value,
                is_int: true,
            } if (1.0..=MAX_SIDE as f64).contains(&value) => Some(value as u32),
            _ => None,
        },
        AttrArg::Str(..) => None,
    };
    match a.args.as_slice() {
        [n] => side(n).map(|n| (n, n)),
        [w, h] => Some((side(w)?, side(h)?)),
        _ => None,
    }
}

/// A statement's settings: the last well-formed `export` and `size` win
/// (W0007), malformed ones are ignored (W0006).
pub fn of_stmt(s: &Stmt) -> OutSettings {
    fn last<T>(s: &Stmt, name: &str, f: fn(&Attr) -> Option<T>) -> Option<T> {
        s.attrs
            .iter()
            .rev()
            .filter(|a| a.name.name == name)
            .find_map(f)
    }
    OutSettings {
        name: s.name.name.clone(),
        export: last(s, "export", export_arg).unwrap_or(true),
        size: last(s, "size", size_arg),
    }
}

/// Every `out`'s settings, in source order.
pub fn out_settings(file: &File) -> Vec<OutSettings> {
    file.stmts
        .iter()
        .filter(|s| s.kind == StmtKind::Out)
        .map(of_stmt)
        .collect()
}

/// `size(N)` for a square, else `size(W, H)`: the attribute as the editor
/// and `graph size` write it.
pub fn size_attr((w, h): (u32, u32)) -> String {
    if w == h {
        format!("{w}")
    } else {
        format!("{w}, {h}")
    }
}

/// `size` scaled by `scale` (the export multiplier), each side rounded and
/// kept in 1..=[`MAX_SIDE`].
pub fn scaled((w, h): (u32, u32), scale: f64) -> (u32, u32) {
    let s = |n: u32| ((n as f64 * scale).round() as u32).clamp(1, MAX_SIDE);
    (s(w), s(h))
}

/// `names` grouped by the size each is baked at, sizes in first-seen
/// order: one compile and one bake per size (`texel` is compiled in), so
/// outputs that share a size share a bake.
pub fn by_size<'a>(
    names: impl IntoIterator<Item = &'a str>,
    size_of: impl Fn(&str) -> (u32, u32),
) -> Vec<((u32, u32), Vec<&'a str>)> {
    let mut groups: Vec<((u32, u32), Vec<&str>)> = Vec::new();
    for n in names {
        let at = size_of(n);
        match groups.iter_mut().find(|g| g.0 == at) {
            Some(g) => g.1.push(n),
            None => groups.push((at, vec![n])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    #[test]
    fn reads_export_and_size() {
        let f = parse(
            "#[export(false), size(2048, 1024)]\nout a = uv.x\n\
             #[size(512)]\nout b = uv.y\nout c = 1.0\n\
             #[export(true), size(0)]\nout d = 0.5\n#[export, size(1.5)]\nout e = 0.5\n",
        )
        .file;
        let s = out_settings(&f);
        let got: Vec<_> = s
            .iter()
            .map(|o| (o.name.as_str(), o.export, o.size))
            .collect();
        assert_eq!(
            got,
            [
                ("a", false, Some((2048, 1024))),
                ("b", true, Some((512, 512))),
                ("c", true, None),
                ("d", true, None),
                ("e", true, None),
            ]
        );
    }

    #[test]
    fn the_last_well_formed_one_wins() {
        let f =
            parse("#[export(false)]\n#[export(true), size(64), size(nope)]\nout a = 1.0\n").file;
        assert_eq!(
            of_stmt(&f.stmts[0]),
            OutSettings {
                name: "a".into(),
                export: true,
                size: Some((64, 64)),
            }
        );
    }

    #[test]
    fn scaling_keeps_sides_in_range() {
        assert_eq!(scaled((2048, 1024), 0.25), (512, 256));
        assert_eq!(scaled((3, 1), 0.25), (1, 1));
        assert_eq!(scaled((8192, 8192), 4.0), (MAX_SIDE, MAX_SIDE));
        assert_eq!(size_attr((64, 64)), "64");
        assert_eq!(size_attr((64, 32)), "64, 32");
    }

    #[test]
    fn outputs_of_one_size_share_a_group() {
        let size = |n: &str| if n == "b" { (64, 32) } else { (16, 16) };
        assert_eq!(
            by_size(["a", "b", "c"], size),
            [((16, 16), vec!["a", "c"]), ((64, 32), vec!["b"])]
        );
        assert!(by_size([], size).is_empty());
    }
}
