//! Golden-image and seam tests over `examples/*.isoline`.
//!
//! Every example is baked at 128² by the CPU backend and each output's PNG is
//! compared byte-for-byte with `tests/golden/{graph}_{output}.png`.
//! Regenerate with `ISOLINE_BLESS=1 cargo test -p isoline-cli --test golden`.

use std::path::{Path, PathBuf};

use isoline_io::{Format, encode, output_file_name};
use isoline_lang::{Options, compile};

const SIZE: u32 = 128;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn examples() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root().join("examples"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "isoline"))
        .collect();
    v.sort();
    v
}

fn program(path: &Path) -> isoline_core::Program {
    let src = std::fs::read_to_string(path).unwrap();
    let c = compile(
        &src,
        &Options {
            width: SIZE,
            height: SIZE,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{}: {:?}", path.display(), c.diagnostics);
    c.program.unwrap()
}

#[test]
fn golden_images() {
    let bless = std::env::var_os("ISOLINE_BLESS").is_some_and(|v| v != "0");
    let dir = root().join("tests/golden");
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    for path in examples() {
        let graph = path.file_stem().unwrap().to_string_lossy().into_owned();
        let p = program(&path);
        let baked = isoline_cpu::bake(&p, SIZE, SIZE);
        for o in &baked.outputs {
            let bytes = encode(&baked, o, Format::Png, None).unwrap();
            let golden = dir.join(output_file_name(&graph, &o.name, Format::Png));
            if bless {
                std::fs::write(&golden, &bytes).unwrap();
                continue;
            }
            match std::fs::read(&golden) {
                Ok(expected) if expected == bytes => checked += 1,
                Ok(_) => failures.push(format!("{} differs", golden.display())),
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
fn examples_tile_seamlessly() {
    for path in examples() {
        let p = program(&path);
        for (output, err) in isoline_cpu::seam_error(&p, SIZE, SIZE) {
            // Normalised outputs; f32 rounding of `u + 1` is the only allowed difference.
            // SDF outputs from repeat() are exact; derivative outputs amplify rounding slightly.
            assert!(
                err < 2e-3,
                "{}: output `{output}` has a seam ({err})",
                path.display()
            );
        }
    }
}
