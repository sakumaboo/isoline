//! Multi-tap builtins on the GPU (docs/design/passes.md, "Multi-tap builtins",
//! issue #137): the generated WGSL of the issue's graph stays within a size
//! budget, and its materialised input agrees with the CPU.

use std::path::Path;

use isoline_gpu::Gpu;
use isoline_lang::{Compiled, Options, compile};

fn mossy() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/multitap/mossy.isoline");
    std::fs::read_to_string(path).unwrap()
}

fn compiled(src: &str, w: u32, h: u32) -> Compiled {
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    c
}

/// The WGSL budget of the #137 graph. Inlined per tap, its one shader was
/// 118 KB with 132 Worley calls and took about 20 s to compile; now each
/// stage evaluates the height once.
#[test]
fn issue_137_wgsl_stays_within_budget() {
    let c = compiled(&mossy(), 512, 512);
    let shaders = isoline_gpu::wgsl::generate_staged(c.gpu_staged.as_ref().unwrap());
    assert_eq!(shaders.len(), 2, "the height pass, then the outputs");
    let total: usize = shaders.iter().map(String::len).sum();
    assert!(total <= 48 * 1024, "{total} bytes of WGSL");
    for s in &shaders {
        // One call per Worley evaluation of one height (and the prelude's
        // definition): `moss_tuft` has 4 octaves, `worley_edge` F1 and F2.
        let worley = s.matches("n_worley(").count() - 1;
        assert!(worley <= 6, "{worley} Worley calls in a stage");
        assert!(s.len() <= 32 * 1024, "a stage of {} bytes", s.len());
    }
}

fn gpu() -> Option<Gpu> {
    match Gpu::shared() {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("multitap: SKIPPED, no GPU adapter: {e}");
            None
        }
    }
}

/// Max |Δ| per output between the CPU and GPU bakes.
fn max_diff(g: &Gpu, c: &Compiled, w: u32, h: u32) -> Vec<(String, f32)> {
    let a = isoline_cpu::bake_staged(c.staged.as_ref().unwrap(), w, h);
    let b = g
        .bake_staged(c.gpu_staged.as_ref().unwrap(), w, h)
        .expect("gpu bake");
    a.outputs
        .iter()
        .map(|o| {
            let mut m = 0f32;
            for ch in o.first_channel..o.first_channel + o.channels {
                for (x, y) in a.plane(ch).iter().zip(b.plane(ch)) {
                    let d = (x - y).abs();
                    m = if d.is_nan() { f32::INFINITY } else { m.max(d) };
                }
            }
            (o.name.clone(), m)
        })
        .collect()
}

#[test]
fn materialised_inputs_agree() {
    let Some(g) = gpu() else { return };
    let heavy = "let h = fbm(uv, freq=6, octaves=8) * 0.5 + fbm(uv, freq=48, octaves=4, basis=worley) * 0.3 + worley_edge(uv, freq=12) * 0.2\n";
    let mut graphs = vec![("mossy".to_string(), mossy())];
    for tile in ["true", "false"] {
        graphs.push((
            format!("tile = {tile}"),
            format!(
                "set tile = {tile}\n{heavy}out n = normal_from_height(h, strength=3.0)\n\
                 out c = curvature(h)\nout a = ao_from_height(h, radius=0.03)"
            ),
        ));
    }
    for (name, src) in &graphs {
        for (w, h) in [(96, 80), (37, 53)] {
            let c = compiled(src, w, h);
            assert!(!c.staged.as_ref().unwrap().is_single(), "{name}: a pass");
            for (out, d) in max_diff(&g, &c, w, h) {
                assert!(d <= 1e-3, "{name} {w}×{h}: output `{out}` differs by {d}");
            }
        }
    }
}
