//! Path arguments in the editor (#99, docs/design/editor.md): the pure parts
//! of picking, converting and dropping files. The path arithmetic itself is
//! [`isoline_lang::paths`], shared with `isoline fmt --paths`.

use std::path::{Path, PathBuf};

use isoline_lang::ast::File;
use isoline_lang::paths::{self, PathArg};

/// The path argument whose literal contains byte `at` of the source, if
/// any (the code editor's browse and `:path`).
pub fn path_at(file: &File, at: usize) -> Option<PathArg> {
    paths::path_args(file)
        .into_iter()
        .find(|p| p.span.range().contains(&at))
}

/// `text` with the path argument `arg` written as `new`; `None` when the
/// literal is no longer where `arg` says.
pub fn replace_arg(text: &str, arg: &PathArg, new: &str) -> Option<String> {
    let old = text.get(arg.span.range())?;
    if old != paths::literal(&arg.text) {
        return None;
    }
    let mut out = text.to_string();
    out.replace_range(arg.span.range(), &paths::literal(new));
    Some(out)
}

/// Whether `file` has one of the extensions `exts` (no case).
pub fn has_ext(file: &Path, exts: &[&str]) -> bool {
    file.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// A `let` name from a file's stem: lower case, `_` for anything that is
/// not a letter or digit, `img_` in front of a leading digit
/// (`Rock Wall-02.png` → `rock_wall_02`).
pub fn stem_name(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut s = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('_') && !s.is_empty() {
            s.push('_');
        }
    }
    let s = s.trim_end_matches('_').to_string();
    match s.chars().next() {
        None => "img".into(),
        Some(c) if c.is_ascii_digit() => format!("img_{s}"),
        Some(_) => s,
    }
}

/// Space between dropped image nodes, in canvas units.
const DROP_STEP: i64 = 160;

/// The isoline text of one `image` node per file of `files` with one of
/// `exts`, stacked from `(0, 0)` (a paste moves them to the drop point):
/// named from each file's stem, unique in `file` and among themselves,
/// with the path written for a graph in `graph_dir`
/// ([`paths::written`]). The other files are returned by name.
pub fn image_clip(
    file: &File,
    files: &[PathBuf],
    exts: &[&str],
    graph_dir: Option<&str>,
) -> (String, Vec<String>) {
    let mut text = String::new();
    let mut skipped = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for f in files {
        if !has_ext(f, exts) {
            skipped.push(f.file_name().map_or_else(
                || f.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ));
            continue;
        }
        let base = stem_name(f);
        let name = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}{n}")))
            .find(|n| crate::palette::free(file, n) && !taken.contains(n))
            .expect("a free name");
        let written = paths::written(&f.to_string_lossy(), graph_dir);
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!(
            "#[pos(0, {})]\nlet {name} = image({})\n",
            taken.len() as i64 * DROP_STEP,
            paths::literal(&written)
        ));
        taken.push(name);
    }
    (text, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_lang::parser::parse;

    #[test]
    fn names_from_stems() {
        assert_eq!(
            stem_name(Path::new("C:/a/Rock Wall-02.png")),
            "rock_wall_02"
        );
        assert_eq!(stem_name(Path::new("/x/2k.exr")), "img_2k");
        assert_eq!(stem_name(Path::new("/x/--.png")), "img");
    }

    #[test]
    fn dropped_files_become_image_nodes() {
        let f = parse("let rock = 1.0\nout o = rock\n").file;
        // Forward slashes, so the paths split on Unix too.
        let files = [
            PathBuf::from("C:/g/art/rock.png"),
            PathBuf::from("C:/g/notes.txt"),
            PathBuf::from("D:/scans/Rock.PNG"),
            PathBuf::from("C:/g/fbm.exr"),
        ];
        let (clip, skipped) = image_clip(&f, &files, &["png", "exr"], Some("C:/g"));
        assert_eq!(skipped, ["notes.txt"]);
        assert_eq!(
            clip,
            "#[pos(0, 0)]\nlet rock2 = image(\"art/rock.png\")\n\n\
             #[pos(0, 160)]\nlet rock3 = image(\"D:/scans/Rock.PNG\")\n\n\
             #[pos(0, 320)]\nlet fbm2 = image(\"fbm.exr\")\n"
        );
        // Pasted, they compile and are fmt-stable.
        let src = "let rock = 1.0\nout o = rock\n";
        let p = crate::clip::paste(src, &clip, (100.0, 40.0)).unwrap();
        assert!(
            p.text
                .contains("#[pos(100, 40)]\nlet rock2 = image(\"art/rock.png\")")
        );
        assert_eq!(
            isoline_lang::fmt::format(&p.text).as_deref(),
            Ok(p.text.as_str())
        );
        assert!(!crate::refactor::compile(&p.text).has_errors());
        // An unsaved graph: absolute.
        let (clip, _) = image_clip(&f, &files[..1], &["png"], None);
        assert!(clip.contains("image(\"C:/g/art/rock.png\")"));
    }

    #[test]
    fn the_path_under_the_cursor() {
        let src = "let a = image(\"x.png\")\nout o = a\n";
        let f = parse(src).file;
        let at = src.find("x.png").unwrap();
        assert_eq!(path_at(&f, at).unwrap().text, "x.png");
        assert_eq!(path_at(&f, at - 1).unwrap().text, "x.png");
        assert!(path_at(&f, 2).is_none());
        let arg = path_at(&f, at).unwrap();
        assert_eq!(
            replace_arg(src, &arg, "art/y.exr").as_deref(),
            Some(
                "let a = image(\"art/y.exr\")
out o = a
"
            )
        );
        assert_eq!(
            replace_arg(
                "let b = 1.0
",
                &arg,
                "y.png"
            ),
            None
        );
    }
}
