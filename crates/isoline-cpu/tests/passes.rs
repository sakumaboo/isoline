//! `pass` items baked by the CPU stage runner (docs/design/passes.md): a pass of
//! a field reproduces the field (exactly when the read is aligned, within
//! bilinear sampling error otherwise), wrapped passes tile, and bakes are
//! deterministic.

use isoline_core::{Baked, Staged};
use isoline_lang::{Options, compile};

fn compiled(src: &str, size: u32) -> isoline_lang::Compiled {
    let c = compile(
        src,
        &Options {
            width: size,
            height: size,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

fn staged(src: &str, size: u32) -> Staged {
    compiled(src, size).staged.unwrap()
}

/// Max |Δ| over every channel of output `k` of `a` and `b`.
fn max_diff(a: &Baked, b: &Baked, k: usize) -> f32 {
    let (oa, ob) = (&a.outputs[k], &b.outputs[k]);
    (0..oa.channels)
        .flat_map(|c| {
            a.plane(oa.first_channel + c)
                .iter()
                .zip(b.plane(ob.first_channel + c))
        })
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max)
}

const FIELD: &str = "let h = fbm(uv, freq=4, octaves=4) * mix(0.5, 1.0, perlin(uv, freq=3))";

#[test]
fn an_auto_pass_reproduces_the_field_exactly() {
    let size = 64;
    let plain = staged(&format!("{FIELD}\nout o = h"), size);
    let pass = staged(&format!("{FIELD}\npass p = h\nout o = p"), size);
    assert!(plain.is_single());
    assert_eq!(pass.passes.len(), 1);
    // Aligned reads are texel loads: the same bits.
    let a = isoline_cpu::bake_staged(&plain, size, size);
    let b = isoline_cpu::bake_staged(&pass, size, size);
    assert_eq!(a, b);
}

#[test]
fn a_fixed_pass_reproduces_the_field_within_sampling_error() {
    let size = 96;
    let plain = isoline_cpu::bake_staged(&staged(&format!("{FIELD}\nout o = h"), size), size, size);
    let mut last = f32::INFINITY;
    for res in [128, 256, 1024] {
        let s = staged(
            &format!("{FIELD}\npass p = h with res={res}\nout o = p"),
            size,
        );
        let b = isoline_cpu::bake_staged(&s, size, size);
        let d = max_diff(&plain, &b, 0);
        assert!(d > 0.0, "res {res}: a {res}² grid is sampled, not loaded");
        assert!(d < 0.02, "res {res}: max |Δ| = {d}");
        // Finer grids sample closer to the field.
        assert!(d < last, "res {res}: {d} ≥ {last}");
        last = d;
    }
}

#[test]
fn vector_passes_and_at_read_the_right_texels() {
    let size = 48;
    let src = |field: &str| {
        format!(
            // Periodic in uv, as a wrapped pass is.
            "let v = vec3(fbm(uv, freq=3), sin(uv.y * tau), perlin(uv, freq=5))\n{field}\n\
             out o = w.zyx\nout q = w.at(uv + vec2(0.25, 0.5)).y"
        )
    };
    let a = isoline_cpu::bake_staged(&staged(&src("let w = v"), size), size, size);
    // `auto`: aligned reads and samples at whole-texel offsets (a quarter and
    // a half of 48 px) are exact up to rounding of the coordinate.
    let b = isoline_cpu::bake_staged(&staged(&src("pass w = v"), size), size, size);
    assert_eq!(max_diff(&a, &b, 0), 0.0);
    assert!(max_diff(&a, &b, 1) < 1e-5, "{}", max_diff(&a, &b, 1));
}

#[test]
fn wrapped_passes_tile_and_clamped_ones_need_not() {
    let size = 64;
    for addr in ["wrap", "clamp"] {
        let src =
            format!("set tile = false\n{FIELD}\npass p = h with res=40, addr={addr}\nout o = p");
        let s = staged(&src, size);
        let seams = isoline_cpu::seam_error_staged(&s, size, size);
        // `h` tiles (its noise is periodic), and so does a wrapped grid of it.
        if addr == "wrap" {
            assert!(seams[0].1 < 1e-5, "{seams:?}");
        } else {
            assert!(seams[0].1 > 1e-3, "{seams:?}");
        }
    }
}

#[test]
fn baking_passes_is_deterministic() {
    let size = 70;
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/blur.isoline"
    ))
    .unwrap();
    let s = staged(&src, size);
    assert_eq!(s.passes.len(), 3);
    let pool = |n| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
    };
    let one = pool(1).install(|| isoline_cpu::bake_staged(&s, size, size));
    let many = pool(7).install(|| isoline_cpu::bake_staged(&s, size, size));
    assert_eq!(one, many);
    // The uniform form bakes to the same values on the CPU.
    let g = compiled(&src, size).gpu_staged.unwrap();
    assert_eq!(isoline_cpu::bake_staged(&g, size, size), one);
}

/// Non-square bakes (#148): `uv` is 0..1 on each axis, so a stretched graph
/// tiles at any W×H; passes, `blur`, `distance_transform` and erosion wrap
/// at W×H; and the aspect-corrected coordinate of the tiling guide
/// (`uv` times the aspect on the longer axis) tiles when the aspect is a
/// whole number either way, and not at 4:3.
#[test]
fn non_square_bakes_tile() {
    let graph = |p: &str| {
        format!(
            "let aspect = texel.y / texel.x
            let p = {p}
            let f = fbm(p, freq=4, octaves=4)
            pass a = f with res=auto
            out f = f
            out a = a.at(uv + vec2(0.25, 0.5))
            out b = blur(a, 0.05)
            out d = distance_transform(f, threshold=0.43)
            out n = normal_from_height(f, strength=2.0)
            out t = erode_thermal(f, steps=4)"
        )
    };
    let tiles = |src: &str, w: u32, h: u32| {
        let c = compile(
            src,
            &Options {
                width: w,
                height: h,
                ..Options::default()
            },
        );
        assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
        let s = c.staged.unwrap();
        let baked = isoline_cpu::bake_staged(&s, w, h);
        assert_eq!((baked.width, baked.height), (w, h));
        isoline_cpu::seam_error_staged(&s, w, h)
    };
    let stretched = graph("uv");
    let corrected = graph("uv * vec2(max(aspect, 1.0), max(1.0 / aspect, 1.0))");
    for (w, h) in [(96, 48), (48, 96), (90, 30)] {
        for src in [&stretched, &corrected] {
            for (name, e) in tiles(src, w, h) {
                assert!(e < 2e-3, "{w}×{h}: `{name}` jumps by {e}\n{src}");
            }
        }
    }
    // 4:3: the stretched graph still tiles; a 4/3 cell count across does not.
    for (name, e) in tiles(&stretched, 64, 48) {
        assert!(e < 2e-3, "64×48: `{name}` jumps by {e}");
    }
    let seams = tiles(&corrected, 64, 48);
    let f = seams.iter().find(|(n, _)| n == "f").unwrap().1;
    assert!(f > 1e-2, "an aspect of 4/3 does not tile: {f}");
}
