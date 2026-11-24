//! Image inputs (`image()`, docs/design/compiler.md) baked by the CPU: texels
//! come back exactly, a wrapped image is exactly periodic (seams), a clamped
//! one holds its edge, and bakes do not depend on the thread count.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use isoline_core::{ColorSpace, ImageData, ImageLoader, Staged, pixel_center};
use isoline_lang::{Images, Options, compile};

/// One image, `rock.png`: channel `c` of texel `(i, j)` is
/// `sin(1.3·i + 2.1·j + c)`, so neighbours differ and edges show.
struct One {
    w: u32,
    h: u32,
}

impl One {
    fn value(&self, c: u32, i: u32, j: u32) -> f32 {
        (1.3 * i as f32 + 2.1 * j as f32 + c as f32).sin()
    }
}

impl ImageLoader for One {
    fn load(&self, path: &Path, _: Option<ColorSpace>) -> Result<Arc<ImageData>, String> {
        if path.file_name().is_none_or(|n| n != "rock.png") {
            return Err("no such file".into());
        }
        let mut data = Vec::new();
        for c in 0..4 {
            for j in 0..self.h {
                for i in 0..self.w {
                    data.push(self.value(c, i, j));
                }
            }
        }
        Ok(Arc::new(ImageData::new(
            "rock.png", self.w, self.h, data, 7,
        )))
    }
}

fn staged_with(src: &str, size: u32, images: Images) -> Staged {
    let c = compile(
        src,
        &Options {
            width: size,
            height: size,
            images,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c.staged.unwrap()
}

fn staged(src: &str, size: u32, img: One) -> Staged {
    staged_with(src, size, Images::new(None, Arc::new(img)))
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests")
}

/// Images from `tests/images/` through the real file loader.
fn files() -> Images {
    Images::new(
        Some(tests_dir().join("images")),
        Arc::new(isoline_io::FileLoader::new()),
    )
}

#[test]
fn a_bake_at_the_image_size_reads_every_texel_exactly() {
    // Power-of-two sizes: a pixel centre is exactly a texel centre, so the
    // bilinear weights are zero.
    let (w, h) = (16, 16);
    let s = staged("out o = image(\"rock.png\")", 16, One { w, h });
    let baked = isoline_cpu::bake_staged(&s, w, h);
    let img = One { w, h };
    for c in 0..4 {
        let plane = baked.plane(c as usize);
        for j in 0..h {
            for i in 0..w {
                assert_eq!(
                    plane[(j * w + i) as usize].to_bits(),
                    img.value(c, i, j).to_bits(),
                    "channel {c} texel ({i}, {j})"
                );
            }
        }
    }
}

#[test]
fn a_wrapped_image_has_no_seam() {
    // Not square and not a power of two: periodic, because texel indices
    // wrap as integers. The only difference is the f32 rounding of `u + 1`
    // (and of `(u + 1)·3` when scaled), as for any field (docs/guides/tiling-and-outputs.md).
    for (src, tol) in [
        ("out o = image(\"rock.png\")", 2e-6),
        (
            "out o = image(\"rock.png\", p=uv * 3.0 + vec2(0.31, 0.17))",
            1e-4,
        ),
    ] {
        let s = staged(src, 40, One { w: 7, h: 5 });
        for (name, err) in isoline_cpu::seam_error_staged(&s, 40, 40) {
            assert!(err < tol, "{src}: `{name}` has a seam ({err})");
        }
    }
}

#[test]
fn a_clamped_image_holds_its_edges() {
    let s = staged(
        "set tile = false\nout o = image(\"rock.png\")",
        12,
        One { w: 6, h: 6 },
    );
    let img = One { w: 6, h: 6 };
    let tex = isoline_cpu::bake_passes(&s, 12, 12);
    let views: Vec<_> = tex.iter().map(Some).collect();
    let at = |u, v| s.main.eval_at_with(u, v, &views)[0][0];
    // Left of the first texel centre, and far outside: the edge texel.
    let v = pixel_center(2, 6);
    assert_eq!(at(0.0, v), img.value(0, 0, 2));
    assert_eq!(at(-5.0, v), img.value(0, 0, 2));
    assert_eq!(at(9.0, 9.0), img.value(0, 5, 5));
    // The wrapped one blends the two edges at u = 0.
    let wrapped = staged("out o = image(\"rock.png\")", 12, One { w: 6, h: 6 });
    let tex = isoline_cpu::bake_passes(&wrapped, 12, 12);
    let views: Vec<_> = tex.iter().map(Some).collect();
    let mid = wrapped.main.eval_at_with(0.0, v, &views)[0][0];
    let (a, b) = (img.value(0, 5, 2), img.value(0, 0, 2));
    assert!((mid - (a + b) / 2.0).abs() < 1e-6, "{mid}");
}

#[test]
fn the_committed_textures_read_back_and_tile() {
    // tile.png is 32×32 sRGB: a 32² bake is its decoded texels exactly.
    let s = staged_with("out o = image(\"tile.png\")", 32, files());
    let baked = isoline_cpu::bake_staged(&s, 32, 32);
    let isoline_core::PassKind::Image(img) = &s.passes[0].kind else {
        panic!("an image pass");
    };
    assert_eq!(baked.data, *img.data);
    // height.exr is 24×16 and keeps values outside [0, 1].
    let s = staged_with("out o = image(\"height.exr\").r", 48, files());
    let baked = isoline_cpu::bake_staged(&s, 48, 48);
    let (lo, hi) = baked
        .data
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    assert!(lo < 0.0 && hi > 0.0, "{lo}..{hi}");
    for (name, err) in isoline_cpu::seam_error_staged(&s, 48, 48) {
        assert!(err < 2e-6, "`{name}` has a seam ({err})");
    }
}

#[test]
fn baking_images_is_deterministic() {
    let src = std::fs::read_to_string(tests_dir().join("passes/image.isoline")).unwrap();
    let images = isoline_cli_images();
    let size = 70;
    let s = staged_with(&src, size, images);
    assert_eq!(s.passes.len(), 2);
    let pool = |n| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
    };
    let one = pool(1).install(|| isoline_cpu::bake_staged(&s, size, size));
    let many = pool(7).install(|| isoline_cpu::bake_staged(&s, size, size));
    assert_eq!(one, many);
}

/// How the CLI reads `tests/passes/image.isoline`'s images: relative to
/// its folder.
fn isoline_cli_images() -> Images {
    Images::new(
        Some(tests_dir().join("passes")),
        Arc::new(isoline_io::FileLoader::new()),
    )
}
