//! Accuracy of the shape builtins (`ellipse`, `arc`, `bezier`, `star`,
//! `heart`) and of `scatter`, checked on the CPU backend against brute-force
//! references written directly in Rust.

use isoline_core::Program;
use isoline_core::noise::hash01;
use isoline_lang::{Options, compile};

fn program(src: &str) -> Program {
    let c = compile(src, &Options::default());
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c.program.unwrap()
}

/// Points spread over `[-0.6, 0.6]²` plus a few special ones.
fn points() -> Vec<(f32, f32)> {
    let mut v = vec![(0.0, 0.0), (1e-7, 0.0), (0.0, 1e-7), (0.3, 0.0), (0.0, 0.2)];
    let n = 41;
    for j in 0..n {
        for i in 0..n {
            let x = -0.6 + 1.2 * i as f32 / (n - 1) as f32;
            let y = -0.6 + 1.2 * j as f32 / (n - 1) as f32;
            v.push((x + 0.0013, y - 0.0007));
        }
    }
    v
}

/// Unsigned distance from `p` to a densely sampled curve.
fn curve_dist(p: (f32, f32), samples: &[(f64, f64)]) -> f64 {
    let mut m = f64::INFINITY;
    for w in samples.windows(2) {
        m = m.min(seg((p.0 as f64, p.1 as f64), w[0], w[1]));
    }
    m
}

fn seg(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (pax, pay) = (p.0 - a.0, p.1 - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let den = bax * bax + bay * bay;
    let h = if den > 0.0 {
        ((pax * bax + pay * bay) / den).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((pax - bax * h).powi(2) + (pay - bay * h).powi(2)).sqrt()
}

fn check(src: &str, reference: impl Fn((f32, f32)) -> f64, tol: f64) {
    let p = program(src);
    let pts = points();
    let got = isoline_cpu::eval_points(&p, &pts);
    let mut worst = (0.0f64, (0.0, 0.0), 0.0, 0.0);
    for (pt, g) in pts.iter().zip(&got) {
        let want = reference(*pt);
        let d = (g[0] as f64 - want).abs();
        assert!(g[0].is_finite(), "{src}: not finite at {pt:?}");
        if d > worst.0 {
            worst = (d, *pt, g[0] as f64, want);
        }
    }
    assert!(
        worst.0 <= tol,
        "{src}: off by {} at {:?} (got {}, want {})",
        worst.0,
        worst.1,
        worst.2,
        worst.3
    );
}

#[test]
fn ellipse_is_exact() {
    for (a, b) in [
        (0.3, 0.2),
        (0.2, 0.3),
        (0.25, 0.25),
        (0.45, 0.04),
        (0.03, 0.4),
    ] {
        let samples: Vec<(f64, f64)> = (0..=20_000)
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / 20_000.0;
                (a * t.cos(), b * t.sin())
            })
            .collect();
        check(
            &format!("out d = ellipse(uv, {a}, {b})"),
            |p| {
                let d = curve_dist(p, &samples);
                let k = (p.0 as f64 / a).powi(2) + (p.1 as f64 / b).powi(2);
                if k > 1.0 { d } else { -d }
            },
            2e-5,
        );
    }
}

#[test]
fn arc_is_exact() {
    for (r, angle, w) in [
        (0.3, 2.0, 0.04),
        (0.2, 5.5, 0.02),
        (0.35, 0.5, 0.0),
        (0.25, 6.2831855, 0.03),
    ] {
        let h = angle / 2.0f64;
        let samples: Vec<(f64, f64)> = (0..=20_000)
            .map(|i| {
                let t = -h + angle * i as f64 / 20_000.0;
                (r * t.cos(), r * t.sin())
            })
            .collect();
        check(
            &format!("out d = arc(uv, {r}, {angle}, {w})"),
            |p| curve_dist(p, &samples) - w / 2.0,
            2e-5,
        );
    }
}

#[test]
fn bezier_is_exact() {
    let cases = [
        ((-0.4, 0.2), (0.0, -0.5), (0.4, 0.3)),
        ((-0.3, -0.3), (0.5, 0.0), (-0.3, 0.3)),
        // Control point on the chord's midpoint: a straight segment.
        ((-0.3, -0.1), (0.0, 0.0), (0.3, 0.1)),
        // Nearly straight.
        ((-0.3, -0.1), (0.0, 0.002), (0.3, 0.1)),
        // Coincident ends.
        ((0.0, 0.0), (0.2, 0.4), (0.0, 0.0)),
    ];
    for (a, b, c) in cases {
        let samples: Vec<(f64, f64)> = (0..=20_000)
            .map(|i| {
                let t = i as f64 / 20_000.0;
                let s = 1.0 - t;
                (
                    s * s * a.0 + 2.0 * s * t * b.0 + t * t * c.0,
                    s * s * a.1 + 2.0 * s * t * b.1 + t * t * c.1,
                )
            })
            .collect();
        check(
            &format!(
                "out d = bezier(uv, vec2({}, {}), vec2({}, {}), vec2({}, {}), 0.02)",
                a.0, a.1, b.0, b.1, c.0, c.1
            ),
            |p| curve_dist(p, &samples) - 0.01,
            1e-4,
        );
    }
}

fn star_polygon(r: f64, n: u32, inner: f64) -> Vec<(f64, f64)> {
    let an = std::f64::consts::PI / n as f64;
    let mut v: Vec<(f64, f64)> = (0..2 * n)
        .map(|k| {
            let t = k as f64 * an;
            let rr = if k % 2 == 0 { r } else { r * inner };
            // Angle measured from -y, so the first point is at the top.
            (rr * t.sin(), -rr * t.cos())
        })
        .collect();
    v.push(v[0]);
    v
}

fn inside_polygon(p: (f64, f64), poly: &[(f64, f64)]) -> bool {
    let mut inside = false;
    for w in poly.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
    }
    inside
}

#[test]
fn star_is_exact() {
    for (r, n, inner) in [
        (0.4, 5, 0.5),
        (0.3, 6, 0.7),
        (0.45, 3, 0.3),
        (0.35, 12, 0.85),
    ] {
        let poly = star_polygon(r, n, inner);
        check(
            &format!("out d = star(uv, {r}, {n}, {inner})"),
            |p| {
                let d = curve_dist(p, &poly);
                if inside_polygon((p.0 as f64, p.1 as f64), &poly) {
                    -d
                } else {
                    d
                }
            },
            2e-5,
        );
    }
}

#[test]
fn star_points_up() {
    let p = program("out d = star(uv, 0.4, 5, 0.4)");
    let v = isoline_cpu::eval_points(&p, &[(0.0, -0.39), (0.0, 0.39)]);
    assert!(v[0][0] < 0.0, "the top point is inside");
    assert!(v[1][0] > 0.0, "the bottom is between two points");
}

#[test]
fn heart_is_upright_and_a_distance() {
    let r = 0.3f32;
    let p = program(&format!("out d = heart(uv, {r})"));
    let pts = points();
    let v = isoline_cpu::eval_points(&p, &pts);
    // Centre inside; the tip at the bottom (+v) on the edge, about r below
    // the centre; above the lobes and below the tip outside.
    let probe =
        isoline_cpu::eval_points(&p, &[(0.0, 0.0), (0.0, r), (0.0, -1.2 * r), (0.0, 1.1 * r)]);
    assert!(probe[0][0] < -0.1 * r);
    assert!(probe[1][0].abs() < 1e-5, "tip at (0, r): {}", probe[1][0]);
    assert!(probe[2][0] > 0.0);
    assert!(probe[3][0] > 0.0);
    let e = 1e-3f32;
    let shifted: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (x + e, y)).collect();
    let up: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (x, y + e)).collect();
    let vx = isoline_cpu::eval_points(&p, &shifted);
    let vy = isoline_cpu::eval_points(&p, &up);
    let mut near_one = 0;
    for i in 0..pts.len() {
        let gx = (vx[i][0] - v[i][0]) / e;
        let gy = (vy[i][0] - v[i][0]) / e;
        // Each difference is bounded by the step (1-Lipschitz); their norm
        // is ~1 except near the medial axis and the cusp.
        assert!(
            gx.abs() <= 1.001 && gy.abs() <= 1.001,
            "({gx}, {gy}) at {:?}",
            pts[i]
        );
        let g = (gx * gx + gy * gy).sqrt();
        if (g - 1.0).abs() < 0.02 {
            near_one += 1;
        }
    }
    assert!(near_one * 10 > pts.len() * 9, "{near_one} of {}", pts.len());
}

/// Brute-force `scatter` of a circle over a 7×7 neighbourhood, with the same
/// hashes and seeds as the builtin (`seed = 0`, graph seed 0, no CLI seed).
fn scatter_circle(u: f32, v: f32, n: f32, r: f32, jitter: f32) -> f32 {
    let (qx, qy) = (u * n, v * n);
    let (cx, cy) = (qx.floor(), qy.floor());
    let mut m = f32::INFINITY;
    for dy in -3..=3 {
        for dx in -3..=3 {
            let (ix, iy) = (cx + dx as f32, cy + dy as f32);
            let hx = ix.rem_euclid(n) + 0.5;
            let hy = iy.rem_euclid(n) + 0.5;
            let jx = (hash01(hx, hy, 0.0) - 0.5) * jitter;
            let jy = (hash01(hx, hy, 7717.0) - 0.5) * jitter;
            let lx = (qx - (ix + 0.5 + jx)) / n;
            let ly = (qy - (iy + 0.5 + jy)) / n;
            m = m.min((lx * lx + ly * ly).sqrt() - r);
        }
    }
    m
}

#[test]
fn scatter_matches_a_wide_brute_force() {
    // A copy reaches at most r + jitter/2 cells from its cell's centre, so 3×3
    // is enough when that is under one cell.
    let (n, r, jitter) = (6.0f32, 0.05f32, 0.9f32);
    let p = program(&format!(
        "out d = circle(uv, {r}) |> scatter(density={n}, jitter={jitter})"
    ));
    let pts: Vec<(f32, f32)> = (0..64 * 64)
        .map(|i| {
            (
                ((i % 64) as f32 + 0.5) / 64.0,
                ((i / 64) as f32 + 0.5) / 64.0,
            )
        })
        .collect();
    let got = isoline_cpu::eval_points(&p, &pts);
    for (pt, g) in pts.iter().zip(&got) {
        let want = scatter_circle(pt.0, pt.1, n, r, jitter);
        // Only where the 3×3 window can see the nearest copy at all.
        if want < 1.0 / n - r {
            assert!((g[0] - want).abs() < 1e-5, "{pt:?}: {} vs {want}", g[0]);
        }
    }
}

#[test]
fn scatter_without_jitter_is_repeat() {
    let a = program("out d = circle(uv, 0.04) |> scatter(density=5, jitter=0)");
    let b = program("out d = circle(repeat(uv, 5), 0.04)");
    let pts: Vec<(f32, f32)> = (0..50 * 50)
        .map(|i| {
            (
                ((i % 50) as f32 + 0.5) / 50.0,
                ((i / 50) as f32 + 0.5) / 50.0,
            )
        })
        .collect();
    let va = isoline_cpu::eval_points(&a, &pts);
    let vb = isoline_cpu::eval_points(&b, &pts);
    for ((pt, x), y) in pts.iter().zip(&va).zip(&vb) {
        assert!((x[0] - y[0]).abs() < 1e-6, "{pt:?}: {} vs {}", x[0], y[0]);
    }
}

#[test]
fn scatter_rotation_turns_copies() {
    // A thin box turned by up to ±pi/2 differs from the unturned scatter.
    let base = "box(uv, vec2(0.08, 0.01)) |> scatter(density=4, jitter=0";
    let a = program(&format!("out d = {base})"));
    let b = program(&format!("out d = {base}, rotation=1.5)"));
    let c = program(&format!("out d = {base}, rotation=1.5, seed=3)"));
    let pts: Vec<(f32, f32)> = (0..40 * 40)
        .map(|i| {
            (
                ((i % 40) as f32 + 0.5) / 40.0,
                ((i / 40) as f32 + 0.5) / 40.0,
            )
        })
        .collect();
    let [va, vb, vc] = [&a, &b, &c].map(|p| isoline_cpu::eval_points(p, &pts));
    let differ = |x: &Vec<Vec<f32>>, y: &Vec<Vec<f32>>| {
        x.iter()
            .zip(y)
            .filter(|(p, q)| (p[0] - q[0]).abs() > 1e-3)
            .count()
    };
    assert!(differ(&va, &vb) > 100);
    assert!(differ(&vb, &vc) > 100, "the seed changes the angles");
    // Centres stay put without jitter, and a turned box still covers its centre.
    let centre = isoline_cpu::eval_points(&b, &[(0.125, 0.125), (0.625, 0.375)]);
    assert!(centre[0][0] < 0.0 && centre[1][0] < 0.0);
}

#[test]
fn shapes_and_scatter_tile() {
    let p = program(
        "out a = star(uv, 0.03, 5, 0.45) |> scatter(density=7, jitter=1, rotation=3.14)
         out b = ellipse(uv, 0.04, 0.02) |> scatter(density=5.4, jitter=0.7, seed=9)",
    );
    for (output, err) in isoline_cpu::seam_error(&p, 64, 64) {
        assert!(err < 1e-5, "output `{output}` has a seam ({err})");
    }
}

#[test]
fn scatter_density_rounds_when_tiling() {
    let c = compile(
        "out d = circle(uv, 0.03) |> scatter(density=5.4)",
        &Options::default(),
    );
    assert!(!c.has_errors());
    assert!(
        c.diagnostics.iter().any(|d| d.code == "W0001"),
        "{:?}",
        c.diagnostics
    );
    let c = compile(
        "set tile = false\nout d = circle(uv, 0.03) |> scatter(density=5.4)",
        &Options::default(),
    );
    assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
}

/// #178: a centred shape's `center` is subtracted from `p` first, so
/// `shape(uv, …, center=c)` is `shape(uv - c, …)` at every point, and the
/// default leaves the shape where it was.
#[test]
fn center_offsets_p() {
    let shapes = [
        ("circle", "0.2"),
        ("box", "vec2(0.3, 0.2)"),
        ("ngon", "0.2, 5"),
        ("ellipse", "0.3, 0.15"),
        ("arc", "0.25, 2.0, 0.03"),
        ("star", "0.3, 5, 0.5"),
        ("heart", "0.2"),
    ];
    let pts = points();
    for (f, args) in shapes {
        let moved = program(&format!("out d = {f}(uv, {args}, center=vec2(0.2, -0.1))"));
        let by_hand = program(&format!("out d = {f}(uv - vec2(0.2, -0.1), {args})"));
        let at_origin = program(&format!("out d = {f}(uv, {args}, center=vec2(0.0, 0.0))"));
        let plain = program(&format!("out d = {f}(uv, {args})"));
        assert_eq!(
            isoline_cpu::eval_points(&moved, &pts),
            isoline_cpu::eval_points(&by_hand, &pts),
            "{f}"
        );
        assert_eq!(
            isoline_cpu::eval_points(&at_origin, &pts),
            isoline_cpu::eval_points(&plain, &pts),
            "{f}"
        );
        // The default folds away: the program is the one without `center`.
        let default = program(&format!("out d = {f}(uv, {args}, center=0.0)"));
        assert_eq!(format!("{default:?}"), format!("{plain:?}"), "{f}");
    }
    // Positionally too, after the shape's own arguments.
    let a = program("out d = circle(uv, 0.2, vec2(0.5, 0.5))");
    let b = program("out d = circle(uv - 0.5, 0.2)");
    assert_eq!(
        isoline_cpu::eval_points(&a, &pts),
        isoline_cpu::eval_points(&b, &pts)
    );
}

/// #178: with tiling on, a centred shape near an edge wraps like one placed
/// by hand: `wrap` evaluates it at `uv + k`, and `center` moves with `p`.
#[test]
fn center_composes_with_wrap() {
    let pts = points();
    let a = program("set tile = true\nout d = wrap(circle(uv, 0.2, center=vec2(0.95, 0.5)))");
    let b = program("set tile = true\nout d = wrap(circle(uv - vec2(0.95, 0.5), 0.2))");
    let (ga, gb) = (
        isoline_cpu::eval_points(&a, &pts),
        isoline_cpu::eval_points(&b, &pts),
    );
    assert_eq!(ga, gb);
    // The copy one tile to the left reaches the point across the edge.
    let at = isoline_cpu::eval_points(&a, &[(0.0, 0.5)]);
    assert!((at[0][0] - (0.05 - 0.2)).abs() < 1e-6, "{at:?}");
}
