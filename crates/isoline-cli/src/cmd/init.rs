//! `isoline init`: write an `isoline.toml` and an example graph.

use std::path::Path;

use crate::EXIT_IO;
use crate::term::{MessageFormat, Term};

const MANIFEST: &str = r#"# isoline project manifest — see
# https://github.com/sakumaboo/isoline/blob/main/docs/guides/cli.md#the-project-manifest
[project]
name    = "textures"
out_dir = "out"

[defaults]
size    = 1024
backend = "cpu"        # canonical for committed artefacts; "auto" uses the GPU when present
format  = "png"

[[target]]
graph = "graphs/example.isoline"

  [target.outputs.albedo]
  file = "example_BaseColor.png"
"#;

const EXAMPLE: &str = r#"// A tileable starting point: cells with a warped fbm overlay, as blocks.
#[pos(40, 60)]
param scale: int = 6 in 1..32

#[pos(300, 0), preview]
block cells(freq: int = scale, jitter: float = 0.9) -> h: float {
    worley(uv, freq=freq, jitter=jitter) |> smoothstep(0.0, 0.6) |> invert
}

#[pos(300, 200)]
block warp(freq: int = 4, amount: float = 0.02) -> v: float {
    fbm(uv, freq=freq, octaves=5).at(uv + curl(uv, freq=3) * amount)
}

#[pos(580, 80)]
let height = cells * mix(0.8, 1.0, warp)

#[pos(860, 0)]
out height = height
#[pos(860, 120)]
out normal = normal_from_height(height, strength=2.0)
#[pos(860, 240)]
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
"#;

pub fn run(dir: &Path) -> u8 {
    let term = Term::new(MessageFormat::Human);
    let files = [
        (dir.join(isoline_io::MANIFEST_NAME), MANIFEST),
        (dir.join("graphs").join("example.isoline"), EXAMPLE),
    ];
    for (path, _) in &files {
        if path.exists() {
            term.verb(
                "error",
                format!(
                    "{} already exists; not overwriting",
                    super::display_path(path)
                ),
            );
            return EXIT_IO;
        }
    }
    for (path, text) in &files {
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            term.verb("error", format!("{}: {e}", parent.display()));
            return EXIT_IO;
        }
        if let Err(e) = std::fs::write(path, text) {
            term.verb("error", format!("{}: {e}", path.display()));
            return EXIT_IO;
        }
        term.verb("created", super::display_path(path));
    }
    term.verb(
        "next",
        "run `isoline build` (or `isoline watch`) in this directory",
    );
    0
}

#[cfg(test)]
mod tests {
    use super::EXAMPLE;

    /// The starter graph compiles with no diagnostics at all, is already
    /// formatted, and uses blocks with `#[pos]` and a `#[preview]` (#20).
    #[test]
    fn example_is_clean_and_uses_blocks() {
        let c = isoline_lang::compile(EXAMPLE, &isoline_lang::Options::default());
        assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
        assert_eq!(
            isoline_lang::fmt::format(EXAMPLE).ok().as_deref(),
            Some(EXAMPLE)
        );
        assert!(EXAMPLE.contains("block ") && EXAMPLE.contains("preview]"));
        let lines: Vec<&str> = EXAMPLE.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            if ["param ", "let ", "out ", "block "]
                .iter()
                .any(|k| l.starts_with(k))
            {
                assert!(lines[i - 1].starts_with("#[pos("), "no #[pos] on `{l}`");
            }
        }
    }
}
