//! Multi-tap builtins (`normal_from_height`, `curvature`, `ao_from_height`;
//! docs/design/passes.md, "Multi-tap builtins", issue #137): a heavy input is
//! materialised as one pass instead of being inlined once per tap. The bakes
//! are cross-checked in `isoline-gpu/tests/crosscheck.rs`.

use std::path::Path;

use isoline_core::{Addr, Intrinsic, Op, PassKind, Program, Res, Staged};
use isoline_lang::{
    Compiled, ExtraOutput, ExtraTarget, Options, compile, compile_with_extra_outputs, render,
};

fn opts(size: u32) -> Options {
    Options {
        width: size,
        height: size,
        ..Options::default()
    }
}

fn compiled(src: &str) -> Compiled {
    let c = compile(src, &opts(64));
    let errors: Vec<String> = c
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    assert!(errors.is_empty(), "{src}\n{}", errors.join("\n"));
    c
}

fn codes(c: &Compiled) -> Vec<&'static str> {
    c.diagnostics.iter().map(|d| d.code).collect()
}

fn eval_passes(s: &Staged) -> Vec<(&str, &Program, Res, Addr)> {
    s.passes
        .iter()
        .filter_map(|p| match &p.kind {
            PassKind::Eval(prog) => Some((p.name.as_str(), prog, p.res, p.addr)),
            _ => None,
        })
        .collect()
}

fn count(p: &Program, f: impl Fn(&Op) -> bool) -> usize {
    p.ops.iter().filter(|op| f(op)).count()
}

fn is_worley(op: &Op) -> bool {
    matches!(op, Op::Intr(Intrinsic::WorleyF1 | Intrinsic::WorleyF2, _))
}

/// Noise evaluations of every stage.
fn noise(s: &Staged) -> usize {
    let stages = eval_passes(s).into_iter().map(|p| p.1);
    stages
        .chain([&s.main])
        .map(|p| count(p, |op| matches!(op, Op::Intr(..))))
        .sum()
}

fn mossy() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/multitap/mossy.isoline");
    std::fs::read_to_string(path).unwrap()
}

/// A height of about 30 noise evaluations, like the one in #137.
const HEAVY: &str = "let h = fbm(uv, freq=6, octaves=8) * 0.5 + fbm(uv, freq=48, octaves=4, basis=worley) * 0.3 + worley_edge(uv, freq=12) * 0.2\n";

/// The budget of the #137 graph: one copy of its height in a pass and one
/// in the main stage (for `out height`), instead of 22.
#[test]
fn issue_137_graph_stays_within_budget() {
    let c = compiled(&mossy());
    assert!(codes(&c).is_empty(), "{:?}", c.diagnostics);
    for s in [c.staged.as_ref().unwrap(), c.gpu_staged.as_ref().unwrap()] {
        let passes = eval_passes(s);
        assert_eq!(passes.len(), 1, "one pass, shared by AO and the normal");
        let (name, pass, res, addr) = passes[0];
        assert_eq!((name, res, addr), ("height", Res::Auto, Addr::Wrap));
        // The height has 6 Worley evaluations (`moss_tuft` and `grain`).
        assert_eq!(count(pass, is_worley), 6);
        assert_eq!(count(&s.main, is_worley), 6, "only `out height` inlines it");
        // Inlined per tap it was over 500.
        assert!(noise(s) <= 64, "{} noise evaluations", noise(s));
        // 4 normal taps + 16 AO taps sample it; the AO centre is a load.
        let samples = count(&s.main, |op| matches!(op, Op::Sample { .. }));
        let loads = count(&s.main, |op| matches!(op, Op::Load { .. }));
        assert_eq!((samples, loads), (20, 1));
        // It was 3304 ops in one stage.
        let ops = pass.ops.len() + s.main.ops.len();
        assert!(ops <= 1000, "{ops} ops");
    }
}

#[test]
fn light_inputs_stay_inline_and_lower_as_before() {
    for src in [
        "out n = normal_from_height(perlin(uv, freq=8), strength=2.0)",
        "out c = curvature(fbm(uv, freq=4, octaves=4))",
        "out a = ao_from_height(perlin(uv, freq=8), radius=0.02)",
        // The `marble` example's height: about 0.8 s to compile inlined.
        "let flow = curl(uv, freq=2, seed=1)\n\
         let veins = ridged(uv, freq=4, octaves=6, basis=simplex).warp(flow * 0.08)\n\
         let base = billow(uv, freq=6, octaves=3, seed=4)\n\
         let height = blend(base, veins, mode=screen, opacity=0.8) |> levels(in_lo=0.1, in_hi=0.95)\n\
         out n = normal_from_height(height, strength=0.5)",
    ] {
        let c = compiled(src);
        assert!(c.staged.as_ref().unwrap().is_single(), "{src}");
        assert!(codes(&c).is_empty(), "{src}: {:?}", c.diagnostics);
    }
}

#[test]
fn the_centre_tap_is_the_value_at_uv() {
    // `curvature` and `ao_from_height` read their input at offset 0: that is
    // the value at `uv` itself, not a second copy at `uv + 0`.
    let one = compiled("out c = curvature(perlin(uv, freq=8))");
    let p = &one.staged.as_ref().unwrap().main;
    assert_eq!(count(p, |op| matches!(op, Op::Intr(..))), 5);
    let ao = compiled("out a = ao_from_height(perlin(uv, freq=8))");
    let p = &ao.staged.as_ref().unwrap().main;
    assert_eq!(count(p, |op| matches!(op, Op::Intr(..))), 17);
}

#[test]
fn every_multi_tap_builtin_materialises_a_heavy_input() {
    for (call, samples, loads) in [
        ("normal_from_height(h)", 4, 0),
        ("curvature(h)", 4, 1),
        ("ao_from_height(h)", 16, 1),
    ] {
        let src = format!("{HEAVY}out o = {call}");
        let c = compiled(&src);
        let s = c.staged.as_ref().unwrap();
        let passes = eval_passes(s);
        assert_eq!(passes.len(), 1, "{call}");
        assert_eq!(passes[0].0, "h", "named after the let");
        assert_eq!(count(&s.main, |op| matches!(op, Op::Intr(..))), 0, "{call}");
        let sampled = count(&s.main, |op| matches!(op, Op::Sample { .. }));
        let loaded = count(&s.main, |op| matches!(op, Op::Load { .. }));
        assert_eq!((sampled, loaded), (samples, loads), "{call}");
    }
    // Not a let: named after the builtin.
    let c = compiled("out o = ao_from_height(fbm(uv, freq=6, octaves=8))");
    assert_eq!(
        eval_passes(c.staged.as_ref().unwrap())[0].0,
        "ao_from_height.in"
    );
}

#[test]
fn materialised_inputs_follow_tiling_and_the_stage_grid() {
    for (tile, addr) in [("true", Addr::Wrap), ("false", Addr::Clamp)] {
        let c = compiled(&format!(
            "set tile = {tile}\n{HEAVY}out o = normal_from_height(h)"
        ));
        let passes = eval_passes(c.staged.as_ref().unwrap());
        assert_eq!(
            (passes[0].2, passes[0].3),
            (Res::Auto, addr),
            "tile = {tile}"
        );
    }
    // Inside a `pass` item with its own `res`: on that grid.
    let c = compiled(&format!(
        "{HEAVY}pass n = normal_from_height(h).x with res=128\nout o = n"
    ));
    let s = c.staged.as_ref().unwrap();
    let grids: Vec<(&str, Res)> = eval_passes(s).iter().map(|p| (p.0, p.2)).collect();
    assert_eq!(grids, [("h", Res::Fixed(128)), ("n", Res::Fixed(128))]);
}

#[test]
fn the_choice_does_not_depend_on_param_values_or_the_mode() {
    // A param that folds to 0 or 1 changes the CPU's folded IR, not the
    // typed tree that the estimate reads: both programs make the same choice.
    let src = format!("param k = 1.0\nparam z = 0.0\n{HEAVY}out o = ao_from_height(h * k + z * h)");
    for k in [0.0, 1.0] {
        let o = Options {
            params: vec![("k".into(), vec![k])],
            ..opts(64)
        };
        let c = compile(&src, &o);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let cpu = eval_passes(c.staged.as_ref().unwrap()).len();
        let gpu = eval_passes(c.gpu_staged.as_ref().unwrap()).len();
        assert_eq!((cpu, gpu), (1, 1), "k = {k}");
    }
}

#[test]
fn a_moved_coordinate_inlines_with_w0010() {
    for call in [
        "normal_from_height(h).at(uv * 0.5)",
        "ao_from_height(h).warp(vec2(0.01, 0.0))",
    ] {
        let src = format!("{HEAVY}out o = {call}");
        let c = compiled(&src);
        assert!(c.staged.as_ref().unwrap().is_single(), "{call}");
        assert_eq!(codes(&c), ["W0010"], "{call}");
        let text = render(&c.diagnostics[0], "t.isoline", &src, false);
        assert!(text.contains("evaluates its input"), "{text}");
        assert!(text.contains("`pass` item"), "{text}");
    }
    // A `pass` item, as W0010 suggests: sampled, no warning.
    let src = HEAVY.replace("let h", "pass h") + "out o = normal_from_height(h).at(uv * 0.5)";
    let c = compiled(&src);
    assert!(codes(&c).is_empty(), "{:?}", c.diagnostics);
    assert_eq!(eval_passes(c.staged.as_ref().unwrap()).len(), 1);
}

#[test]
fn a_pass_input_is_sampled_directly() {
    let src = HEAVY.replace("let h", "pass h") + "out o = ao_from_height(h)";
    let c = compiled(&src);
    let s = c.staged.as_ref().unwrap();
    assert_eq!(eval_passes(s).len(), 1, "no second pass of the same value");
}

#[test]
fn thumbnails_materialise_on_their_own_grid() {
    let src = format!("{HEAVY}let n = normal_from_height(h)\nout o = n");
    let extra = [ExtraOutput {
        name: "n".into(),
        target: ExtraTarget::Let("n".into()),
    }];
    let (c, thumbs) = compile_with_extra_outputs(&src, &opts(256), (32, 32), |_| extra.to_vec());
    assert!(!c.has_errors());
    let thumbs = thumbs.expect("thumbnails");
    for s in [&thumbs.program, &thumbs.gpu_program] {
        let passes = eval_passes(s);
        assert_eq!(passes.len(), 1);
        assert_eq!(passes[0].2, Res::Auto, "the thumbnail's own size");
    }
}

#[test]
fn only_the_outputs_that_need_it_keep_the_pass() {
    // `--only` and thumbnails drop unread passes (dead-code elimination).
    let src = format!("{HEAVY}out a = h\nout n = normal_from_height(h)");
    let c = compiled(&src);
    let s = c.staged.as_ref().unwrap();
    assert_eq!(eval_passes(s).len(), 1);
    let only_a = compiled(&format!("{HEAVY}out a = h"));
    assert!(only_a.staged.as_ref().unwrap().is_single());
}
