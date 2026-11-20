//! `isoline init`: write an `isoline.toml` and an example graph.

use std::path::Path;

use crate::EXIT_IO;
use crate::term::{MessageFormat, Term};

const MANIFEST: &str = r#"# isoline project manifest — see docs/DESIGN.md §13.1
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

const EXAMPLE: &str = r#"// A tileable starting point: cells with a warped fbm overlay.
param scale: int = 6 in 1..32

let cells  = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert
let warped = fbm(uv, freq=4, octaves=5).at(uv + curl(uv, freq=3) * 0.02)

out height = height * mix(0.8, 1.0, warped)
out normal = normal_from_height(height, strength=2.0)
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
