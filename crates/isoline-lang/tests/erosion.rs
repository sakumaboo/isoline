//! Erosion builtins (docs/design/passes.md, #78): how `erode_thermal`,
//! `erode_hydraulic`, `erosion_flow` and `erosion_deposit` lower to stages,
//! their grids, the shared simulation, params and diagnostics. Their
//! results are tested in `isoline-cpu/tests/kernels.rs` and
//! `isoline-gpu/tests/crosscheck.rs`.

use isoline_core::{Addr, HydraulicStage, PassKind, Res, Scalar, Staged, ThermalStage};
use isoline_lang::{Compiled, Options, compile, render};

fn options() -> Options {
    Options {
        width: 64,
        height: 64,
        ..Options::default()
    }
}

fn compiled(src: &str) -> Compiled {
    let c = compile(src, &options());
    let errors: Vec<String> = c
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    assert!(errors.is_empty(), "{src}\n{}", errors.join("\n"));
    c
}

fn staged(src: &str) -> Staged {
    let s = compiled(src).staged.unwrap();
    assert_eq!(s.validate(), Ok(()));
    s
}

const F: &str = "let f = fbm(uv, freq=4)\n";

fn count(s: &Staged, f: impl Fn(&PassKind) -> bool) -> usize {
    s.passes.iter().filter(|p| f(&p.kind)).count()
}

#[test]
fn thermal_is_an_input_pass_and_two_passes_per_step() {
    let s = staged(&format!("{F}out o = erode_thermal(f, steps=3)"));
    assert_eq!(s.passes.len(), 1 + 2 * 3, "{s}");
    assert!(matches!(s.passes[0].kind, PassKind::Eval(_)));
    // Outside a `pass` item, erosion runs on 512² (docs/design/passes.md).
    for p in &s.passes {
        assert_eq!((p.res, p.addr), (Res::Fixed(512), Addr::Wrap), "{}", p.name);
    }
    for k in 0..3 {
        let (o, a) = (&s.passes[1 + 2 * k], &s.passes[2 + 2 * k]);
        assert!(
            matches!(o.kind, PassKind::Thermal { src, stage: ThermalStage::Outflow, .. } if src as usize == 2 * k),
            "{s}"
        );
        assert_eq!(o.channels, 2);
        assert!(
            matches!(a.kind, PassKind::Thermal { src, stage: ThermalStage::Apply, .. } if src as usize == 1 + 2 * k)
        );
        assert_eq!(a.channels, 1);
    }
    assert_eq!(s.passes[6].name, "erode_thermal");
    let text = s.to_string();
    assert!(
        text.contains(
            "pass 1 · erode_thermal.0.outflow · 512² wrap · thermal outflow talus=0.6 \
             rate=0.5 scale=0.1 ← pass 0"
        ),
        "{text}"
    );
}

#[test]
fn hydraulic_is_three_passes_per_step_over_a_four_channel_state() {
    let s = staged(&format!("{F}out o = erode_hydraulic(f, steps=2, seed=4)"));
    assert_eq!(s.passes.len(), 1 + 3 * 2, "{s}");
    assert_eq!(s.passes[0].channels, 4);
    let stages: Vec<_> = s
        .passes
        .iter()
        .filter_map(|p| match p.kind {
            PassKind::Hydraulic {
                stage,
                state,
                flux,
                step,
                ..
            } => Some((stage, state, flux, step)),
            _ => None,
        })
        .collect();
    use HydraulicStage::*;
    assert_eq!(
        stages,
        [
            (Flux, 0, None, 0),
            (Erode, 0, Some(1), 0),
            (Advect, 2, Some(1), 0),
            (Flux, 3, Some(1), 1),
            (Erode, 3, Some(4), 1),
            (Advect, 5, Some(4), 1),
        ]
    );
    assert!(
        s.passes
            .iter()
            .all(|p| (p.res, p.channels) == (Res::Fixed(512), 4))
    );
    assert_eq!(s.passes[6].name, "erode_hydraulic.state");
}

#[test]
fn the_three_hydraulic_builtins_share_one_simulation() {
    let args = "steps=4, rain=0.02, seed=2";
    let s = staged(&format!(
        "{F}out h = erode_hydraulic(f, {args})\nout w = erosion_flow(f, {args})\n\
         out d = erosion_deposit(f, {args})"
    ));
    assert_eq!(s.passes.len(), 1 + 3 * 4, "{s}");
    // Different arguments are a different simulation (over the same input).
    let s = staged(&format!(
        "{F}out h = erode_hydraulic(f, {args})\nout w = erosion_flow(f, steps=4, seed=3)"
    ));
    assert_eq!(s.passes.len(), 1 + 2 * 3 * 4, "{s}");
}

#[test]
fn as_the_value_of_a_pass_item_it_runs_on_the_item_grid() {
    let s = staged(&format!(
        "set tile = false\n{F}pass t = erode_thermal(f, steps=2) with res=128\nout o = t"
    ));
    assert_eq!(s.passes.len(), 5, "{s}");
    assert!(
        s.passes
            .iter()
            .all(|p| (p.res, p.addr) == (Res::Fixed(128), Addr::Clamp))
    );
    // The last step is the item's pass.
    assert_eq!(s.passes[4].name, "t");
    // A hydraulic item is one channel of the state, read aligned into a
    // pass of its own; the siblings in items share the simulation.
    let s = staged(&format!(
        "{F}pass e = erode_hydraulic(f, steps=2) with res=64\n\
         pass w = erosion_flow(f, steps=2) with res=64\nout a = e\nout b = w"
    ));
    assert_eq!(s.passes.len(), 1 + 3 * 2 + 2, "{s}");
    let items: Vec<&str> = s
        .passes
        .iter()
        .filter(|p| p.channels == 1)
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(items, ["e", "w"]);
    assert!(s.passes.iter().all(|p| p.res == Res::Fixed(64)));
    // The same call outside the items runs at 512², a separate simulation.
    let s = staged(&format!(
        "{F}pass e = erode_hydraulic(f, steps=2) with res=64\n\
         out a = e\nout b = erosion_flow(f, steps=2)"
    ));
    assert_eq!(s.passes.len(), 2 * (1 + 3 * 2) + 1, "{s}");
}

#[test]
fn constant_inputs_fold() {
    let s = staged(
        "out a = erode_thermal(0.3, steps=10)\nout b = erode_hydraulic(0.7, steps=10)\n\
         out c = erosion_flow(0.7, steps=10)\nout d = erosion_deposit(0.7, steps=10)",
    );
    assert!(s.is_single(), "{s}");
    let out = isoline_cpu_free_eval(&s);
    assert_eq!(out, [0.3, 0.7, 0.0, 0.0]);
}

/// The constant outputs of a folded graph.
fn isoline_cpu_free_eval(s: &Staged) -> Vec<f32> {
    s.main
        .outputs
        .iter()
        .map(|o| match s.main.ops[o.regs[0] as usize] {
            isoline_core::Op::Const(c) => c,
            op => panic!("`{}` is not constant: {op:?}", o.name),
        })
        .collect()
}

#[test]
fn erosion_params_are_uniforms_and_steps_and_seed_are_structure() {
    let c = compiled(&format!(
        "param talus = 0.5\nparam rain = 0.02\nparam steps = 3\nparam seed = 1\n{F}\
         out a = erode_thermal(f, steps=steps, talus=talus)\n\
         out b = erode_hydraulic(f, steps=steps, rain=rain, seed=seed)"
    ));
    let structural: Vec<(&str, bool)> = c
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.structural))
        .collect();
    assert_eq!(
        structural,
        [
            ("talus", false),
            ("rain", false),
            ("steps", true),
            ("seed", true)
        ]
    );
    let g = c.gpu_staged.unwrap();
    assert_eq!(g.validate(), Ok(()));
    let thermal = count(
        &g,
        |k| matches!(k, PassKind::Thermal { args, .. } if matches!(args.talus, Scalar::Slot(_))),
    );
    let hydraulic = count(&g, |k| {
        matches!(k, PassKind::Hydraulic { args, .. }
            if matches!(args.rain, Scalar::Slot(_)) && matches!(args.seed, Scalar::Const(_)))
    });
    assert_eq!((thermal, hydraulic), (6, 9));
}

#[test]
fn erosion_works_in_fns_blocks_and_at() {
    let s = staged(&format!(
        "{F}fn worn(x: float) -> float {{ erode_thermal(x, steps=1) }}\n\
         block wet(h: float = f) -> flow: float {{ erosion_flow(h, steps=1) }}\n\
         out a = worn(f)\nout b = wet.at(uv + 0.1)"
    ));
    // One input pass (the same field on the same grid) shared by both, then
    // their steps. The hydraulic input is the four-channel state.
    assert_eq!(s.passes.len(), (1 + 2) + (1 + 3), "{s}");
}

fn errors(src: &str) -> Vec<String> {
    let c = compile(src, &options());
    let d: Vec<String> = c
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| render(d, "t.isoline", src, false))
        .collect();
    if !d.is_empty() {
        assert!(c.staged.is_none() && c.program.is_none());
    }
    d
}

#[test]
fn out_of_range_arguments_are_e0313() {
    for (args, msg, label) in [
        (
            "steps=0",
            "`steps` = 0 is out of range for `erode_thermal`",
            "not in 1..=2000",
        ),
        (
            "steps=2001",
            "`steps` = 2001 is out of range",
            "not in 1..=2000",
        ),
        (
            "steps=2, rate=1.5",
            "`rate` = 1.5 is out of range",
            "not in 0..=1",
        ),
        (
            "steps=2, talus=-1",
            "`talus` = -1 is out of range",
            "must be at least 0",
        ),
        (
            "steps=2, scale=0",
            "`scale` = 0 is out of range",
            "must be more than 0",
        ),
    ] {
        let e = errors(&format!("{F}out o = erode_thermal(f, {args})"));
        assert_eq!(e.len(), 1, "{args}: {e:?}");
        assert!(e[0].contains("E0313") && e[0].contains(msg), "{}", e[0]);
        assert!(e[0].contains(label), "{}", e[0]);
    }
    for (args, msg) in [
        ("steps=2, rain=-0.1", "`rain` = -0.1"),
        ("steps=2, capacity=-1", "`capacity` = -1"),
        ("steps=2, dissolve=2", "`dissolve` = 2"),
        ("steps=2, deposit=-0.5", "`deposit` = -0.5"),
        ("steps=2, evaporate=1.1", "`evaporate` = 1.1"),
    ] {
        let e = errors(&format!("{F}out o = erosion_flow(f, {args})"));
        assert_eq!(e.len(), 1, "{args}: {e:?}");
        assert!(
            e[0].contains(&format!("{msg} is out of range for `erosion_flow`")),
            "{}",
            e[0]
        );
    }
    // In a pass item the message names the item.
    let e = errors(&format!(
        "{F}pass p = erode_hydraulic(f, steps=0) with res=64\nout o = p"
    ));
    assert!(
        e[0].contains("for `erode_hydraulic` (pass `p`)"),
        "{}",
        e[0]
    );
    // A param's current value is checked too; the edges of a range are fine.
    assert_eq!(
        errors(&format!(
            "param r = 2.0\n{F}out o = erode_thermal(f, steps=1, rate=r)"
        ))
        .len(),
        1
    );
    assert!(
        errors(&format!(
            "{F}out o = erode_hydraulic(f, steps=2000, rain=0, dissolve=1, deposit=0, \
             evaporate=1, capacity=0)\nout t = erode_thermal(f, steps=1, rate=1, talus=0)"
        ))
        .is_empty()
    );
}

#[test]
fn erosion_arguments_must_be_constant() {
    for src in [
        format!("{F}out o = erode_thermal(f, steps=2, talus=f)"),
        format!("{F}out o = erode_hydraulic(f, steps=2, rain=uv.x)"),
    ] {
        let c = compile(&src, &Options::default());
        assert!(
            c.diagnostics.iter().any(|d| d.code == "E0303"),
            "{src}: {:?}",
            c.diagnostics
        );
    }
}
