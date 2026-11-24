//! Multi-pass builtins (docs/design/passes.md, #77): how `blur` and
//! `distance_transform` lower to stages, their grids, sharing, params and
//! diagnostics. Their results are tested in `isoline-cpu/tests/kernels.rs`
//! and `isoline-gpu/tests/crosscheck.rs`.

use isoline_core::{Addr, Axis, BlurKind, PassKind, Res, Scalar, Staged};
use isoline_lang::{Compiled, Options, compile, render};

fn compiled(src: &str) -> Compiled {
    let c = compile(
        src,
        &Options {
            width: 64,
            height: 64,
            ..Options::default()
        },
    );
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

#[test]
fn a_blur_is_an_input_pass_and_two_directions() {
    let s = staged(&format!("{F}out o = blur(f, 0.02, kind=box)"));
    assert_eq!(s.passes.len(), 3);
    assert!(matches!(s.passes[0].kind, PassKind::Eval(_)));
    for (k, axis) in [(1, Axis::X), (2, Axis::Y)] {
        let p = &s.passes[k];
        assert_eq!((p.res, p.addr, p.channels), (Res::Auto, Addr::Wrap, 1));
        assert_eq!(
            p.kind,
            PassKind::Blur {
                src: k as u32 - 1,
                axis,
                kind: BlurKind::Box,
                radius: Scalar::Const(0.02),
            }
        );
    }
    let text = s.to_string();
    assert!(
        text.contains("pass 2 · blur · auto wrap · blur y box radius=0.02 ← pass 1"),
        "{text}"
    );
}

#[test]
fn blur_keeps_the_channels_and_drops_sdf() {
    let c = compiled(&format!(
        "{F}out c = blur(vec3(f, f, 1.0 - f), 0.01)\nout s = blur(circle(uv, 0.2), 0.01)"
    ));
    let s = c.staged.unwrap();
    let chans: Vec<u8> = s.passes.iter().map(|p| p.channels).collect();
    assert!(chans.contains(&3), "{chans:?}");
    assert_eq!(c.outputs[1].1, isoline_core::Type::Float);
}

#[test]
fn a_distance_transform_is_an_input_pass_columns_and_rows() {
    let c = compiled(&format!(
        "set tile = false\n{F}out d = distance_transform(f, threshold=0.4)"
    ));
    assert_eq!(c.outputs[0].1, isoline_core::Type::Sdf);
    let s = c.staged.unwrap();
    assert_eq!(s.passes.len(), 3);
    assert!(s.passes.iter().all(|p| p.addr == Addr::Clamp));
    assert_eq!(
        s.passes[1].kind,
        PassKind::EdtColumns {
            src: 0,
            threshold: Scalar::Const(0.4)
        }
    );
    assert_eq!(s.passes[2].kind, PassKind::EdtRows { src: 1 });
}

#[test]
fn as_the_value_of_a_pass_item_it_runs_on_the_item_grid() {
    let s = staged(&format!(
        "set tile = false\n{F}pass soft = blur(f, 0.05) with res=32, addr=wrap\nout o = soft"
    ));
    // The blur is the pass: no copy stage after it.
    assert_eq!(s.passes.len(), 3);
    for p in &s.passes {
        assert_eq!((p.res, p.addr), (Res::Fixed(32), Addr::Wrap), "{}", p.name);
    }
    assert_eq!(s.passes[2].name, "soft");
    // A blur of a pass item on its own grid reads that pass directly.
    let s = staged(&format!("{F}pass p = f\nout o = blur(p, 0.05)"));
    assert_eq!(s.passes.len(), 3, "{s}");
}

#[test]
fn identical_calls_share_their_passes() {
    let s = staged(&format!(
        "{F}out a = blur(f, 0.02) + blur(f, 0.02)\nout b = blur(f, 0.02).at(uv * 2)\n\
         out c = distance_transform(f) * distance_transform(f)"
    ));
    // One input pass for both operators (the same field on the same grid).
    assert_eq!(s.passes.len(), 5, "{s}");
}

#[test]
fn constant_inputs_fold() {
    assert!(staged("out o = blur(0.3, 0.1)").is_single());
    assert!(staged("out o = distance_transform(0.7)").is_single());
    // Within a pass item the constant warns, as a constant pass does.
    let c = compile("pass p = blur(0.3, 0.1)\nout o = p", &Options::default());
    assert!(
        c.diagnostics.iter().any(|d| d.code == "W0009"),
        "{:?}",
        c.diagnostics
    );
}

#[test]
fn operator_params_are_uniforms_not_structure() {
    let c = compiled(&format!(
        "param r = 0.02 in 0.0..0.1\nparam t = 0.5\n{F}out b = blur(f, r)\nout d = distance_transform(f, threshold=t)"
    ));
    assert!(c.params.iter().all(|p| !p.structural), "{:?}", c.params);
    let g = c.gpu_staged.unwrap();
    let slots = g
        .passes
        .iter()
        .filter(|p| {
            matches!(
                p.kind,
                PassKind::Blur {
                    radius: Scalar::Slot(_),
                    ..
                } | PassKind::EdtColumns {
                    threshold: Scalar::Slot(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(slots, 3);
    // `kind` is an enum, part of the structure.
    let s = staged(&format!("{F}out b = blur(f, 0.1, kind=box)"));
    assert!(matches!(
        s.passes[1].kind,
        PassKind::Blur {
            kind: BlurKind::Box,
            ..
        }
    ));
}

#[test]
fn operators_work_in_fns_blocks_and_at() {
    let s = staged(&format!(
        "{F}fn soft(x: float) -> float {{ blur(x, 0.03) }}\n\
         block glow(m: float = f) -> dist: sdf {{ distance_transform(m) }}\n\
         out a = soft(f)\nout b = glow.at(uv + 0.1)"
    ));
    assert_eq!(s.passes.len(), 5, "{s}");
}

#[test]
fn a_radius_beyond_512_texels_is_e0312() {
    let src = format!("{F}out o = blur(f, 9.0)");
    let c = compile(
        &src,
        &Options {
            width: 64,
            height: 64,
            ..Options::default()
        },
    );
    let d: Vec<_> = c.diagnostics.iter().filter(|d| d.is_error()).collect();
    assert_eq!(d.len(), 1, "{:?}", c.diagnostics);
    assert_eq!(d[0].code, "E0312");
    let text = render(d[0], "t.isoline", &src, false);
    assert!(text.contains("576 texels; the limit is 512"), "{text}");
    assert!(c.staged.is_none() && c.program.is_none());
    // The same radius on a small enough grid is fine.
    compiled(&format!("{F}pass p = blur(f, 9.0) with res=32\nout o = p"));
}

#[test]
fn operator_arguments_must_be_constant() {
    let c = compile(&format!("{F}out o = blur(f, f * 0.1)"), &Options::default());
    assert!(
        c.diagnostics.iter().any(|d| d.code == "E0303"),
        "{:?}",
        c.diagnostics
    );
    let c = compile(
        &format!("{F}out o = distance_transform(f, threshold=uv.x)"),
        &Options::default(),
    );
    assert!(
        c.diagnostics.iter().any(|d| d.code == "E0303"),
        "{:?}",
        c.diagnostics
    );
}
