//! The multi-pass operators on the CPU (docs/design/passes.md, #77): `blur`
//! and `distance_transform` against brute-force references on small grids
//! (square and not, wrapped and clamped), seams, determinism across thread
//! counts, and texture-to-SDF over an image input.

use std::path::Path;
use std::sync::Arc;

use isoline_core::kernel::{EDT_FAR, MAX_BLUR_PX};
use isoline_core::{Addr, PassKind, Staged, Texture};
use isoline_lang::{Images, Options, compile};

fn compiled_with(src: &str, w: u32, h: u32, images: Images) -> isoline_lang::Compiled {
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            images,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

fn staged(src: &str, w: u32, h: u32) -> Staged {
    compiled_with(src, w, h, Images::default()).staged.unwrap()
}

/// The passes of `s` baked at `w × h`, and the texture of its last pass.
fn baked(s: &Staged, w: u32, h: u32) -> Vec<Texture> {
    assert_eq!(s.validate(), Ok(()));
    isoline_cpu::bake_passes(s, w, h)
}

/// `blur_weights` written out independently, in `f64`.
fn reference_weights(kind: &str, r_px: f64) -> Vec<f64> {
    let r = r_px.clamp(0.0, MAX_BLUR_PX as f64);
    if r == 0.0 {
        return vec![1.0];
    }
    let n = r.floor() as i64;
    let sigma = r / 3.0;
    let shape = |k: i64| {
        if kind == "box" {
            1.0
        } else {
            (-((k * k) as f64) / (2.0 * sigma * sigma)).exp()
        }
    };
    let mut w: Vec<f64> = (0..=n).map(shape).collect();
    if r.fract() > 0.0 {
        w.push(shape(n + 1) * r.fract());
    }
    let total = w[0] + 2.0 * w[1..].iter().sum::<f64>();
    w.iter().map(|x| x / total).collect()
}

/// The 2D blur of channel `c` of `t`, straight from the definition.
fn reference_blur(t: &Texture, c: usize, kind: &str, radius: f64) -> Vec<f64> {
    let (w, h) = (t.width as i64, t.height as i64);
    let wx = reference_weights(kind, radius * w as f64);
    let wy = reference_weights(kind, radius * h as f64);
    let (mx, my) = (wx.len() as i64 - 1, wy.len() as i64 - 1);
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for j in -my..=my {
                for i in -mx..=mx {
                    let v = t.texel(c, x + i, y + j) as f64;
                    acc += wy[j.unsigned_abs() as usize] * wx[i.unsigned_abs() as usize] * v;
                }
            }
            out.push(acc);
        }
    }
    out
}

/// The signed distance transform of `mask ≥ threshold`, straight from the
/// definition: the distance in uv to the nearest texel of the other class
/// (periodic under wrap), less half the smaller texel side, negative inside.
fn reference_edt(t: &Texture, threshold: f32) -> Vec<f64> {
    let (w, h) = (t.width as i64, t.height as i64);
    let wrap = t.addr == Addr::Wrap;
    let inside = |x: i64, y: i64| t.texel(0, x, y) >= threshold;
    let axis = |d: i64, n: i64| {
        let d = d.abs();
        if wrap { d.min(n - d) } else { d }
    };
    let shift = 0.5 / w.max(h) as f64;
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let c = inside(x, y);
            let mut best = f64::INFINITY;
            for yy in 0..h {
                for xx in 0..w {
                    if inside(xx, yy) != c {
                        let dx = axis(x - xx, w) as f64 / w as f64;
                        let dy = axis(y - yy, h) as f64 / h as f64;
                        best = best.min(dx * dx + dy * dy);
                    }
                }
            }
            let d = if best.is_finite() {
                best.sqrt() - shift
            } else {
                EDT_FAR as f64
            };
            out.push(if c { -d } else { d });
        }
    }
    out
}

fn max_err(got: &[f32], want: &[f64]) -> f64 {
    assert_eq!(got.len(), want.len());
    got.iter()
        .zip(want)
        .map(|(&g, &w)| (g as f64 - w).abs())
        .fold(0.0, f64::max)
}

const SIZES: [(u32, u32); 3] = [(31, 31), (40, 24), (17, 29)];

#[test]
fn blur_matches_brute_force() {
    for tile in [true, false] {
        for (w, h) in SIZES {
            for kind in ["gaussian", "box"] {
                for radius in [0.0, 0.03, 0.11, 0.37] {
                    let src = format!(
                        "set tile = {tile}\nlet f = fbm(uv, freq=3, octaves=3)\n\
                         out o = blur(vec3(f, 1.0 - f * f, perlin(uv, freq=2)), {radius}, kind={kind})"
                    );
                    let s = staged(&src, w, h);
                    if radius == 0.0 {
                        // Still a blur: three passes, an identity kernel.
                        assert_eq!(s.passes.len(), 3);
                    }
                    let t = baked(&s, w, h);
                    let (input, out) = (&t[0], t.last().unwrap());
                    assert_eq!(input.addr, if tile { Addr::Wrap } else { Addr::Clamp });
                    for c in 0..3 {
                        let want = reference_blur(input, c, kind, radius);
                        let e = max_err(out.plane(c), &want);
                        assert!(e < 2e-6, "{kind} r={radius} {w}×{h} tile={tile} c={c}: {e}");
                    }
                    // The outputs read the blurred pass exactly (aligned).
                    let b = isoline_cpu::bake_staged(&s, w, h);
                    for c in 0..3 {
                        assert_eq!(b.plane(c), out.plane(c));
                    }
                }
            }
        }
    }
}

#[test]
fn distance_transform_matches_brute_force() {
    for tile in [true, false] {
        for (w, h) in SIZES {
            for (field, threshold) in [
                ("fbm(uv, freq=3, octaves=3)", 0.5),
                ("worley(uv, freq=4)", 0.2),
                ("checker(uv, 2)", 0.5),
            ] {
                let src = format!(
                    "set tile = {tile}\nout d = distance_transform({field}, threshold={threshold})"
                );
                let s = staged(&src, w, h);
                assert!(matches!(s.passes[1].kind, PassKind::EdtColumns { .. }));
                assert!(matches!(s.passes[2].kind, PassKind::EdtRows { .. }));
                let t = baked(&s, w, h);
                let want = reference_edt(&t[0], threshold);
                let e = max_err(t[2].plane(0), &want);
                assert!(e < 1e-6, "{field} {w}×{h} tile={tile}: {e}");
                assert_eq!(isoline_cpu::bake_staged(&s, w, h).plane(0), t[2].plane(0));
            }
        }
    }
}

#[test]
fn a_mask_of_one_class_is_far_everywhere() {
    for (field, want) in [("1.0", -EDT_FAR), ("0.0", EDT_FAR)] {
        // A constant mask folds to the constant; one that only looks
        // constant on the grid goes through the kernels.
        for src in [
            format!("out d = distance_transform({field})"),
            format!("out d = distance_transform({field} + 0.0 * step(2.0, uv.x))"),
        ] {
            let s = staged(&src, 12, 9);
            let b = isoline_cpu::bake_staged(&s, 12, 9);
            assert!(b.plane(0).iter().all(|&d| d == want), "{src}");
        }
    }
    assert!(staged("out d = distance_transform(1.0)", 8, 8).is_single());
    assert!(staged("out d = blur(0.25, 0.1)", 8, 8).is_single());
}

#[test]
fn a_disc_has_the_distance_of_a_circle() {
    // The distance transform of a disc mask is the disc's sdf, up to the
    // texel grid: within about one texel everywhere.
    let size = 96;
    let s = staged(
        "let c = circle(uv - vec2(0.5, 0.5), 0.25)\nout d = distance_transform(fill(c))\nout c = c",
        size,
        size,
    );
    let b = isoline_cpu::bake_staged(&s, size, size);
    let e = b
        .plane(0)
        .iter()
        .zip(b.plane(1))
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(e < 1.0 / size as f32, "{e}");
}

#[test]
fn operators_in_wrapped_graphs_tile() {
    let src = "let f = fbm(uv, freq=4, octaves=4)\n\
               out b = blur(f, 0.05)\nout x = blur(f, 0.08, kind=box)\n\
               out d = distance_transform(f)\n\
               out n = normal_from_height(blur(f, 0.02), strength=3.0)";
    for (w, h) in [(64, 64), (48, 30)] {
        let s = staged(src, w, h);
        for (name, e) in isoline_cpu::seam_error_staged(&s, w, h) {
            assert!(e < 1e-5, "`{name}` {w}×{h}: seam {e}");
        }
    }
}

#[test]
fn operator_bakes_do_not_depend_on_the_thread_count() {
    let src = "let f = fbm(uv, freq=4, octaves=5)\n\
               out b = blur(vec2(f, f * f), 0.07)\nout d = distance_transform(f)";
    let pool = |n| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
    };
    for (w, h) in [(70, 70), (53, 81)] {
        let s = staged(src, w, h);
        let one = pool(1).install(|| isoline_cpu::bake_staged(&s, w, h));
        let many = pool(7).install(|| isoline_cpu::bake_staged(&s, w, h));
        assert_eq!(one, many);
    }
}

#[test]
fn a_uniform_radius_bakes_like_a_folded_one() {
    let src = "param r = 0.04 in 0.0..0.1\nparam t = 0.45\nlet f = fbm(uv, freq=3)\n\
               out b = blur(f, r)\nout d = distance_transform(f, threshold=t)";
    let c = compiled_with(src, 40, 40, Images::default());
    let (folded, uniform) = (c.staged.unwrap(), c.gpu_staged.unwrap());
    assert!(
        uniform.passes.iter().any(|p| matches!(
            p.kind,
            PassKind::Blur {
                radius: isoline_core::Scalar::Slot(_),
                ..
            }
        )),
        "{uniform}"
    );
    assert_eq!(
        isoline_cpu::bake_staged(&folded, 40, 40),
        isoline_cpu::bake_staged(&uniform, 40, 40)
    );
}

/// Texture to SDF (#70, #77): the distance transform of an image's mask,
/// against brute force over the mask as the input pass holds it, and with
/// the image's classes.
#[test]
fn texture_to_sdf_matches_brute_force() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/images");
    let images = Images::new(Some(dir), Arc::new(isoline_io::FileLoader::new()));
    let src = "out d = distance_transform(image(\"mask.png\").r)";
    for (w, h) in [(48, 48), (40, 56)] {
        let c = compiled_with(src, w, h, images.clone());
        let s = c.staged.unwrap();
        assert!(matches!(s.passes[0].kind, PassKind::Image(_)));
        assert_eq!(s.passes.len(), 4, "image, mask, columns, rows");
        let t = baked(&s, w, h);
        let want = reference_edt(&t[1], 0.5);
        let e = max_err(t[3].plane(0), &want);
        assert!(e < 1e-6, "{w}×{h}: {e}");
        // At the image's own size, the mask is the image (aligned texels).
        if (w, h) == (48, 48) {
            let img = t[0].plane(0);
            for (k, &d) in t[3].plane(0).iter().enumerate() {
                assert_eq!(d < 0.0, img[k] >= 0.5, "texel {k}");
            }
        }
        let seams = isoline_cpu::seam_error_staged(&s, w, h);
        assert!(seams[0].1 < 1e-6, "{seams:?}");
    }
}
