//! The colour constructors (#98) on the CPU backend: types, known values,
//! agreement with the pure formulas in `isoline_lang::color` (which the
//! editor's picker uses), and wired (per-pixel) arguments.

use isoline_core::Type;
use isoline_lang::color::{Ctor, srgb_decode};
use isoline_lang::{Options, compile};

/// The RGBA of each `out` of `src` at uv (0.25, 0.75).
fn colours(src: &str) -> Vec<(String, Type, [f32; 4])> {
    let c = compile(src, &Options::default());
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    let p = c.program.as_ref().unwrap();
    let v = isoline_cpu::eval_points(p, &[(0.25, 0.75)]);
    let mut at = 0;
    c.outputs
        .iter()
        .map(|(name, ty)| {
            let n = ty.components();
            let mut rgba = [0.0, 0.0, 0.0, 1.0];
            for (k, x) in rgba.iter_mut().enumerate().take(n) {
                *x = v[0][at + k];
            }
            at += n;
            (name.clone(), *ty, rgba)
        })
        .collect()
}

fn close(a: [f32; 4], b: [f64; 4], tol: f64) -> bool {
    a.iter()
        .zip(b)
        .all(|(&x, y)| (f64::from(x) - y).abs() <= tol)
}

#[test]
fn constructors_are_colours_and_match_the_literal() {
    let src = "
        out lit = #ff8800
        out hex = hex(\"#ff8800\")
        out b8 = rgb8(255, 136, 0)
        out s = srgb(1.0, 136.0 / 255.0, 0.0)
        out short = hex(\"#f80\")
        out a8 = rgba8(255, 136, 0, 51)
        out sa = srgba(1, 0.5, 0, 0.2)
    ";
    let out = colours(src);
    assert!(out.iter().all(|(_, t, _)| *t == Type::Color), "{out:?}");
    let lit = out[0].2;
    // The same colour, exactly as the literal is read.
    for (name, _, c) in &out[1..4] {
        let d: f32 = c
            .iter()
            .zip(lit)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(d < 2e-6, "{name}: {c:?} vs {lit:?}");
    }
    assert_eq!(out[4].2, out[1].2, "#f80 is #ff8800");
    assert!((out[5].2[3] - 0.2).abs() < 1e-6, "alpha 51 / 255");
    assert_eq!(out[6].2[3], 0.2, "srgba's alpha is linear");
}

#[test]
fn constructors_agree_with_the_pure_formulas() {
    let cases: &[(&str, Ctor, &[f64])] = &[
        ("rgb(0.2, 0.5, 0.9)", Ctor::Rgb, &[0.2, 0.5, 0.9]),
        ("srgb(0.2, 0.5, 0.9)", Ctor::Srgb, &[0.2, 0.5, 0.9]),
        (
            "srgb(0.02, 0.04045, 0.05)",
            Ctor::Srgb,
            &[0.02, 0.04045, 0.05],
        ),
        ("rgb8(12, 200, 255)", Ctor::Rgb8, &[12.0, 200.0, 255.0]),
        ("hsv(0.0889, 1.0, 1.0)", Ctor::Hsv, &[0.0889, 1.0, 1.0]),
        ("hsv(0.6, 0.3, 0.7)", Ctor::Hsv, &[0.6, 0.3, 0.7]),
        ("hsv(1.6, 0.3, 0.7)", Ctor::Hsv, &[1.6, 0.3, 0.7]),
        ("hsv(-0.4, 0.3, 0.7)", Ctor::Hsv, &[-0.4, 0.3, 0.7]),
        ("hsl(0.0833, 1.0, 0.5)", Ctor::Hsl, &[0.0833, 1.0, 0.5]),
        ("hsl(0.45, 0.6, 0.25)", Ctor::Hsl, &[0.45, 0.6, 0.25]),
        ("hsl(0.95, 0.4, 0.85)", Ctor::Hsl, &[0.95, 0.4, 0.85]),
        ("gray(0.5)", Ctor::Gray, &[0.5]),
    ];
    let src: String = cases
        .iter()
        .enumerate()
        .map(|(i, (call, ..))| format!("out o{i} = {call}\n"))
        .collect();
    for ((_, _, got), (call, ctor, args)) in colours(&src).into_iter().zip(cases) {
        let [r, g, b] = ctor.to_linear(args);
        assert!(
            close(got, [r, g, b, 1.0], 2e-6),
            "{call}: {got:?} vs {:?}",
            [r, g, b]
        );
    }
    // The alpha forms add a linear alpha (rgba8's over 255).
    let a = colours("out a = hsva(0.3, 0.5, 0.5, 0.25)\nout b = graya(0.5, 0.75)\n");
    assert_eq!(a[0].2[3], 0.25);
    let g = srgb_decode(0.5);
    assert!(close(a[1].2, [g, g, g, 0.75], 2e-6), "{:?}", a[1].2);
}

#[test]
fn arguments_can_be_fields() {
    // Wired arguments: the conversion runs per pixel.
    let src = "out c = hsv(uv.x, 1.0, 1.0)\nout d = rgb8(uv.x * 255, 0, 0)\n";
    let c = compile(src, &Options::default());
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    let p = c.program.unwrap();
    let pts = [(0.0, 0.5), (1.0 / 3.0, 0.5), (2.0 / 3.0, 0.5), (0.5, 0.5)];
    let v = isoline_cpu::eval_points(&p, &pts);
    let want = |args: &[f64]| Ctor::Hsv.to_linear(args);
    for (k, (x, _)) in pts.iter().enumerate() {
        let w = want(&[f64::from(*x), 1.0, 1.0]);
        for ch in 0..3 {
            assert!(
                (f64::from(v[k][ch]) - w[ch]).abs() < 2e-6,
                "hsv at {x}: {:?}",
                v[k]
            );
        }
        let r = srgb_decode(f64::from(*x));
        assert!((f64::from(v[k][4]) - r).abs() < 2e-6, "rgb8 at {x}");
    }
}

#[test]
fn bad_arguments_are_reported() {
    for (src, msg) in [
        (
            "out c = hex(\"#ff88800\")\nout d = hex(\"orange\")\n",
            "is not a colour",
        ),
        ("out c = hex(1.0)\n", "must be a string"),
        ("out c = hsv(0.5, 0.5)\n", "hsv"),
    ] {
        let c = compile(src, &Options::default());
        assert!(c.has_errors(), "{src}");
        assert!(
            c.diagnostics.iter().any(|d| d.message.contains(msg)),
            "{src}: {:?}",
            c.diagnostics
        );
    }
}
