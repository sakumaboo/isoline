//! The erosion operators on the CPU (docs/design/passes.md, #78): thermal
//! weathering conserves material and flattens slopes over the talus,
//! hydraulic erosion keeps its water and sediment sane, the three hydraulic
//! builtins read one simulation, and every bake is the same at any thread
//! count, with uniform or folded arguments, and tiles when wrapped.

use isoline_core::{PassKind, Scalar, Staged, Texture};
use isoline_lang::{Options, compile};

fn compiled(src: &str, w: u32, h: u32) -> isoline_lang::Compiled {
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

fn staged(src: &str, w: u32, h: u32) -> Staged {
    let s = compiled(src, w, h).staged.unwrap();
    assert_eq!(s.validate(), Ok(()));
    s
}

fn sum(t: &Texture, c: usize) -> f64 {
    t.plane(c).iter().map(|&v| v as f64).sum()
}

/// The steepest drop (height per texel) between 4-neighbours.
fn steepest(t: &Texture) -> f32 {
    let mut most = 0f32;
    for y in 0..t.height as i64 {
        for x in 0..t.width as i64 {
            let h = t.texel(0, x, y);
            most = most
                .max((h - t.texel(0, x + 1, y)).abs())
                .max((h - t.texel(0, x, y + 1)).abs());
        }
    }
    most
}

const TERRAIN: &str = "let f = ridged(uv, freq=3, octaves=4)\n";

#[test]
fn thermal_conserves_material_and_flattens_steep_slopes() {
    for (tile, w, h) in [("true", 48, 48), ("false", 40, 28)] {
        let src = format!(
            "set tile = {tile}\n{TERRAIN}pass t = erode_thermal(f, steps=12, talus=0.2, rate=0.5) \
             with res=auto\nout o = t"
        );
        let s = staged(&src, w, h);
        let t = isoline_cpu::bake_passes(&s, w, h);
        let (input, out) = (&t[0], t.last().unwrap());
        let (a, b) = (sum(input, 0), sum(out, 0));
        assert!(
            ((a - b) / a).abs() < 1e-5,
            "tile={tile}: material {a} became {b}"
        );
        assert!(
            steepest(out) < 0.8 * steepest(input),
            "tile={tile}: {} → {}",
            steepest(input),
            steepest(out)
        );
        // Nothing above the highest input or below the lowest.
        let (lo, hi) = input
            .plane(0)
            .iter()
            .fold((f32::MAX, f32::MIN), |(l, h), &v| (l.min(v), h.max(v)));
        assert!(
            out.plane(0)
                .iter()
                .all(|&v| v >= lo - 1e-6 && v <= hi + 1e-6)
        );
    }
}

#[test]
fn thermal_leaves_terrain_under_the_talus_alone() {
    // At a huge talus nothing is steep enough to slide.
    let s = staged(
        &format!("{TERRAIN}pass t = erode_thermal(f, steps=4, talus=1000) with res=32\nout o = t"),
        32,
        32,
    );
    let t = isoline_cpu::bake_passes(&s, 32, 32);
    assert_eq!(t[0].plane(0), t.last().unwrap().plane(0));
}

#[test]
fn hydraulic_state_stays_physical() {
    for tile in ["true", "false"] {
        let src = format!(
            "set tile = {tile}\n{TERRAIN}pass e = erode_hydraulic(f, steps=20, seed=5) with res=40\n\
             out o = e"
        );
        let s = staged(&src, 40, 40);
        let t = isoline_cpu::bake_passes(&s, 40, 40);
        for (k, p) in s.passes.iter().enumerate() {
            let PassKind::Hydraulic { stage, .. } = p.kind else {
                continue;
            };
            let tex = &t[k];
            for c in 0..4 {
                assert!(
                    tex.plane(c).iter().all(|v| v.is_finite()),
                    "{}: channel {c}",
                    p.name
                );
            }
            match stage {
                // Flux is never negative.
                isoline_core::HydraulicStage::Flux => {
                    assert!((0..4).all(|c| tex.plane(c).iter().all(|&v| v >= 0.0)))
                }
                // Water and accumulated flow are never negative.
                _ => {
                    assert!(tex.plane(1).iter().all(|&v| v >= 0.0), "{}", p.name);
                    assert!(tex.plane(3).iter().all(|&v| v >= 0.0), "{}", p.name);
                }
            }
        }
        // The terrain changed, but by a bounded amount.
        let (start, end) = (&t[0], &t[s.passes.len() - 2]);
        let most = start
            .plane(0)
            .iter()
            .zip(end.plane(0))
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(most > 1e-4 && most < 0.2, "tile={tile}: {most}");
    }
}

#[test]
fn deposit_and_flow_read_the_same_simulation() {
    let args = "steps=10, rain=0.02, seed=1";
    let src = format!(
        "{TERRAIN}pass e = erode_hydraulic(f, {args}) with res=auto\n\
         pass d = erosion_deposit(f, {args}) with res=auto\n\
         pass w = erosion_flow(f, {args}) with res=auto\nout a = e\nout b = d\nout c = w"
    );
    let s = staged(&src, 32, 32);
    let n = s.passes.len();
    assert_eq!(n, 1 + 3 * 10 + 3, "{s}");
    let t = isoline_cpu::bake_passes(&s, 32, 32);
    let (input, state) = (&t[0], &t[n - 4]);
    let (e, d, w) = (&t[n - 3], &t[n - 2], &t[n - 1]);
    for i in 0..32 * 32 {
        assert_eq!(e.plane(0)[i], state.plane(0)[i]);
        assert_eq!(d.plane(0)[i], state.plane(0)[i] - input.plane(0)[i]);
        assert_eq!(w.plane(0)[i], state.plane(3)[i] / (10.0 * 0.02));
    }
    // Rain on a slope runs off: on average about one texel's rain passes
    // through each texel, more along the channels.
    let mean = sum(w, 0) / 1024.0;
    let most = w.plane(0).iter().fold(0f32, |a, &b| a.max(b));
    assert!(mean > 0.05 && most > 2.0 * mean as f32, "{mean} {most}");
}

#[test]
fn erosion_bakes_do_not_depend_on_the_thread_count() {
    let pool = |n| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
    };
    for (tile, w, h) in [("true", 40, 40), ("false", 37, 23)] {
        let src = format!(
            "set tile = {tile}\n{TERRAIN}pass t = erode_thermal(f, steps=6) with res=auto\n\
             pass e = erode_hydraulic(t, steps=6, seed=2) with res=auto\n\
             out a = t\nout b = e\nout c = erosion_flow(t, steps=6, seed=2)"
        );
        let s = staged(&src, w, h);
        let one = pool(1).install(|| isoline_cpu::bake_staged(&s, w, h));
        let many = pool(7).install(|| isoline_cpu::bake_staged(&s, w, h));
        assert_eq!(one, many, "tile={tile}");
    }
}

#[test]
fn uniform_arguments_bake_like_folded_ones() {
    let src = format!(
        "param talus = 0.3\nparam rain = 0.015\nparam cap = 0.8\n{TERRAIN}\
         pass t = erode_thermal(f, steps=3, talus=talus) with res=24\n\
         pass e = erode_hydraulic(f, steps=3, rain=rain, capacity=cap) with res=24\n\
         out a = t\nout b = e"
    );
    let c = compiled(&src, 24, 24);
    let (folded, uniform) = (c.staged.unwrap(), c.gpu_staged.unwrap());
    assert!(
        uniform.passes.iter().any(|p| matches!(
            p.kind,
            PassKind::Hydraulic { args, .. } if matches!(args.rain, Scalar::Slot(_))
        )),
        "{uniform}"
    );
    assert_eq!(
        isoline_cpu::bake_staged(&folded, 24, 24),
        isoline_cpu::bake_staged(&uniform, 24, 24)
    );
}

#[test]
fn wrapped_erosion_tiles() {
    let src = format!(
        "{TERRAIN}pass t = erode_thermal(f, steps=4) with res=48\n\
         pass e = erode_hydraulic(f, steps=8) with res=48\nout a = t\nout b = e\n\
         out c = erosion_deposit(f, steps=8)"
    );
    let s = staged(&src, 48, 48);
    for (name, e) in isoline_cpu::seam_error_staged(&s, 48, 48) {
        assert!(e < 1e-5, "`{name}`: seam {e}");
    }
}
