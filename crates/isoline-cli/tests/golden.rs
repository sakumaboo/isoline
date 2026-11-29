//! Golden-image and seam tests over `examples/*.isoline`.
//!
//! Every example is baked at 128² by the CPU backend and each output's PNG is
//! compared byte-for-byte with `tests/golden/{graph}_{output}.png`.
//! Regenerate with `ISOLINE_BLESS=1 cargo test -p isoline-cli --test golden`,
//! or only some graphs' goldens with their names, `ISOLINE_BLESS=rings,tiles`
//! (the others are still compared).
//!
//! A block-form example `X_blocks.isoline` must render exactly like its flat
//! sibling `X.isoline` (blocks are inlined, docs/design/compiler.md), so it has
//! no goldens of its own: it is compared with `X`'s, and blessing never
//! rewrites them from the block form.
//!
//! Graphs with passes (docs/design/passes.md) are examples like any other
//! (`examples/blur.isoline` → `blur_*.png`, also `terrain` and `outline`),
//! baked by the CPU stage runner;
//! one without passes is a single stage, baked exactly as before. Graphs
//! that need test-only inputs live in `tests/passes/`: image inputs
//! (`image()`, #70), as `tests/passes/image.isoline` reads the tiny textures
//! in `tests/images/`.
//!
//! The seam test checks every example that tiles; one with `set tile = false`
//! (`examples/logo.isoline`) has goldens but no seam check.

use std::path::{Path, PathBuf};

use isoline_io::{Format, encode, output_file_name};
use isoline_lang::{Options, compile};

const SIZE: u32 = 128;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn examples() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["examples", "tests/passes"]
        .iter()
        .flat_map(|d| std::fs::read_dir(root().join(d)).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "isoline"))
        .collect();
    v.sort();
    v
}

/// The graph whose goldens `graph` is compared with, and whether they are
/// shared (`bricks_blocks` → `bricks`).
fn golden_graph(graph: &str) -> (String, bool) {
    match graph.strip_suffix("_blocks") {
        Some(flat) if root().join(format!("examples/{flat}.isoline")).is_file() => {
            (flat.to_string(), true)
        }
        _ => (graph.to_string(), false),
    }
}

fn compiled(path: &Path) -> isoline_lang::Compiled {
    let src = std::fs::read_to_string(path).unwrap();
    let c = compile(
        &src,
        &Options {
            width: SIZE,
            height: SIZE,
            images: isoline_cli::images_for(Some(path)),
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{}: {:?}", path.display(), c.diagnostics);
    c
}

fn program(path: &Path) -> isoline_core::Staged {
    compiled(path).staged.unwrap()
}

#[test]
fn golden_images() {
    let bless_var = std::env::var("ISOLINE_BLESS").unwrap_or_default();
    // `1` blesses every graph; a comma-separated list blesses those graphs.
    let bless_graph = |graph: &str| match bless_var.as_str() {
        "" | "0" => false,
        "1" => true,
        list => list.split(',').any(|g| g.trim() == graph),
    };
    let bless = !matches!(bless_var.as_str(), "" | "0");
    let dir = root().join("tests/golden");
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for path in examples() {
        let graph = path.file_stem().unwrap().to_string_lossy().into_owned();
        let (golden_graph, shared) = golden_graph(&graph);
        let p = program(&path);
        let baked = isoline_cpu::bake_staged(&p, SIZE, SIZE);
        for o in &baked.outputs {
            let bytes = encode(&baked, o, Format::Png, None).unwrap();
            let golden = dir.join(output_file_name(&golden_graph, &o.name, Format::Png));
            if bless_graph(&graph) && !shared {
                std::fs::write(&golden, &bytes).unwrap();
                continue;
            }
            match std::fs::read(&golden) {
                Ok(expected) if expected == bytes => checked += 1,
                Ok(_) => failures.push(format!(
                    "{} differs{}",
                    golden.display(),
                    if shared {
                        format!(" (rendering {graph}.isoline)")
                    } else {
                        String::new()
                    }
                )),
                Err(_) => failures.push(format!("{} is missing", golden.display())),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "golden mismatches (if intended, rerun with ISOLINE_BLESS=1 and review the PNGs):\n  {}",
        failures.join("\n  ")
    );
    assert!(bless || checked > 0);
}

#[test]
fn block_form_examples_share_their_flat_goldens() {
    // `bricks_blocks` exists and is checked against every `bricks` golden.
    let shared: Vec<String> = examples()
        .iter()
        .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
        .filter(|g| golden_graph(g).1)
        .collect();
    assert!(shared.contains(&"bricks_blocks".to_string()), "{shared:?}");
    for graph in shared {
        let (flat, _) = golden_graph(&graph);
        let a = program(&root().join(format!("examples/{graph}.isoline")));
        let b = program(&root().join(format!("examples/{flat}.isoline")));
        // Identical IR (outputs included) bakes to identical pixels.
        assert_eq!(a.to_string(), b.to_string(), "{graph} and {flat} differ");
    }
}

#[test]
fn pass_examples_have_passes() {
    let blur = program(&root().join("examples/blur.isoline"));
    assert_eq!(blur.passes.len(), 3, "{blur}");
    // The multi-pass examples of #80: blur and erosion, and a distance transform.
    for name in ["terrain", "outline"] {
        let p = program(&root().join(format!("examples/{name}.isoline")));
        assert!(!p.is_single(), "{name}: {p}");
    }
    // Everything in `tests/passes/` is there for its passes.
    for path in examples() {
        if path.parent().is_some_and(|d| d.ends_with("passes")) {
            assert!(!program(&path).is_single(), "{}", path.display());
        }
    }
}

#[test]
fn examples_tile_seamlessly() {
    let mut checked = 0;
    for path in examples() {
        let c = compiled(&path);
        // A graph with `set tile = false` (the logo) makes no promise to tile.
        // Tiling is a graph setting, so it covers all its outputs.
        if !c.tile {
            continue;
        }
        checked += 1;
        let p = c.staged.unwrap();
        for (output, err) in isoline_cpu::seam_error_staged(&p, SIZE, SIZE) {
            // Normalised outputs; f32 rounding of `u + 1` is the only allowed difference.
            // SDF outputs from repeat() are exact; derivative outputs amplify rounding slightly.
            assert!(
                err < 2e-3,
                "{}: output `{output}` has a seam ({err})",
                path.display()
            );
        }
    }
    assert!(checked > 0, "no example tiles");
}

#[test]
fn the_logo_does_not_tile() {
    // The seam test skips graphs by their setting, not by name; the logo is one.
    assert!(!compiled(&root().join("examples/logo.isoline")).tile);
    assert!(compiled(&root().join("examples/cells.isoline")).tile);
}
