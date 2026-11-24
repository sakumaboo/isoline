//! CPU/GPU cross-check: the same programs baked on both backends must agree
//! within tolerance (docs/design/backends.md). Skipped with a notice when no GPU
//! adapter (hardware or software) is available.

use isoline_core::{Baked, Program};
use isoline_gpu::Gpu;
use isoline_lang::{Options, compile};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The process's shared device (docs/design/backends.md), as every test uses.
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| match Gpu::shared() {
        Ok(g) => {
            eprintln!("cross-check: using {}", g.adapter_name());
            Some(g)
        }
        Err(e) => {
            eprintln!("cross-check: SKIPPED, no GPU adapter: {e}");
            None
        }
    })
    .as_ref()
}

/// The pipelines one bake of `c` compiled (its cache misses).
fn misses(g: &Gpu, c: &isoline_lang::Compiled, w: u32, h: u32) -> u32 {
    let (_, t) = g
        .bake_staged_timed(c.gpu_staged.as_ref().unwrap(), w, h)
        .unwrap();
    t.cache_misses
}

fn program(src: &str, w: u32, h: u32) -> Program {
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c.program.unwrap()
}

/// Max |Δ| per output between CPU and GPU.
fn compare(gpu: &Gpu, p: &Program, w: u32, h: u32) -> Vec<(String, f32)> {
    let a = isoline_cpu::bake(p, w, h);
    let b = gpu.bake(p, w, h).expect("gpu bake");
    diff(&a, &b)
}

fn diff(a: &Baked, b: &Baked) -> Vec<(String, f32)> {
    a.outputs
        .iter()
        .map(|o| {
            let mut m = 0f32;
            for c in o.first_channel..o.first_channel + o.channels {
                for (x, y) in a.plane(c).iter().zip(b.plane(c)) {
                    let d = (x - y).abs();
                    if d.is_nan() || d > m {
                        m = if d.is_nan() { f32::INFINITY } else { d };
                    }
                }
            }
            (o.name.clone(), m)
        })
        .collect()
}

#[test]
fn intrinsics_agree_tightly() {
    let Some(g) = gpu() else { return };
    let src = "
        out h = rand(uv / texel, seed=3)
        out v = value(uv, freq=7)
        out p = perlin(uv, freq=9, seed=2)
        out s = simplex(uv, freq=6)
        out w1 = worley(uv, freq=5, jitter=0.8)
        out w2 = worley_f2(uv, freq=5)
    ";
    // Non-square, not a multiple of the workgroup size.
    let p = program(src, 61, 37);
    for (name, d) in compare(g, &p, 61, 37) {
        assert!(d <= 1e-5, "intrinsic `{name}` differs by {d}");
    }
}

#[test]
fn scalar_ops_agree() {
    let Some(g) = gpu() else { return };
    let src = "
        let x = uv.x * 4 - 2
        out a = vec4(abs(x), floor(x), ceil(x), fract(x))
        out b = vec4(sign(x), round(x * 3), mod(x, 0.7), step(x, 0.25))
        out c = vec4(min(x, uv.y), max(x, uv.y), clamp(x, -1, 1), smoothstep(x, -1, 1))
        out d = vec4(sqrt(uv.x), exp(uv.y), log(uv.x + 1), atan2(uv.y - 0.5, uv.x - 0.5) / tau)
        out e = vec3(sin(x), cos(x), pow(uv.x, 2.2))
    ";
    let p = program(src, 40, 24);
    for (name, d) in compare(g, &p, 40, 24) {
        assert!(d <= 1e-4, "`{name}` differs by {d}");
    }
}

/// Every `examples/*.isoline`, sorted.
fn example_paths() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "isoline"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty());
    paths
}

/// Max |Δ| per output between the CPU and GPU bakes of a compiled graph,
/// through its stages (a graph without passes is one stage).
fn compare_compiled(gpu: &Gpu, c: &isoline_lang::Compiled, w: u32, h: u32) -> Vec<(String, f32)> {
    let a = isoline_cpu::bake_staged(c.staged.as_ref().unwrap(), w, h);
    let b = gpu
        .bake_staged(c.gpu_staged.as_ref().unwrap(), w, h)
        .expect("gpu bake");
    diff(&a, &b)
}

/// Whether a graph runs a long simulation, which is held to the looser bound
/// of `erosion_examples_agree` (docs/design/passes.md) instead of `examples_agree`'s.
fn simulates(src: &str) -> bool {
    ["erode_hydraulic", "erosion_flow", "erosion_deposit"]
        .iter()
        .any(|b| src.contains(b))
}

#[test]
fn examples_agree() {
    let Some(g) = gpu() else { return };
    for path in example_paths() {
        let src = std::fs::read_to_string(&path).unwrap();
        if simulates(&src) {
            continue;
        }
        let c = compiled(&src, 96, 80, Vec::new());
        for (name, d) in compare_compiled(g, &c, 96, 80) {
            // SDF outputs are distances in uv units, not normalised; same bound applies.
            assert!(
                d <= 1e-3,
                "{}: output `{name}` differs by {d}",
                path.display()
            );
        }
    }
}

#[test]
fn banded_bake_matches_single_band() {
    if gpu().is_none() {
        return;
    }
    let p = program("out a = fbm(uv, freq=3)\nout b = uv", 50, 45);
    let whole = gpu().unwrap().bake(&p, 50, 45).unwrap();
    // 3 channels * 50 px * 4 bytes * 7 rows: forces 7 bands of up to 7 rows.
    let small = gpu().unwrap().clone().with_max_binding(3 * 50 * 4 * 7);
    let banded = small.bake(&p, 50, 45).unwrap();
    let bits = |b: &Baked| b.data.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&whole), bits(&banded));
}

#[test]
fn gpu_is_deterministic_on_one_device() {
    let Some(g) = gpu() else { return };
    let p = program("out a = ridged(uv, freq=4, octaves=6)", 64, 64);
    let a = g.bake(&p, 64, 64).unwrap();
    let b = g.bake(&p, 64, 64).unwrap();
    assert_eq!(a, b);
}

#[test]
fn block_graph_agrees() {
    let Some(g) = gpu() else { return };
    // Blocks with ports, several outputs, `at()` through a wire and a field
    // builtin sampling a block output (docs/reference/language.md).
    let src = "
        param rows: int = 8
        param cols: int = 4
        param gap       = 0.03 in 0.0..0.1
        param scale: int = 6

        set seed = 7

        #[pos(40, 80)]
        block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
            let b    = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
            let chip = fbm(uv, freq=16, octaves=4) * 0.04
            (b + chip) |> round(0.01)
        }

        block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
            d |> fill(soft=soft)
        }

        block terrain(freq: int = scale, sea: float = 0.45) -> (height: float, coast: float) {
            let h = ridged(uv, freq=freq, octaves=5)
            (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
        }

        let warp    = curl(uv, freq=3) * 0.02
        let shifted = mask.at(uv + vec2(0.5 / cols, 0.0))

        out mask    = mask
        out shifted = shifted
        out height  = terrain.height.at(uv + warp)
        out coast   = terrain.coast
        out normal  = normal_from_height(mask * terrain.height, strength=3.0)
    ";
    let p = program(src, 96, 80);
    for (name, d) in compare(g, &p, 96, 80) {
        assert!(d <= 1e-3, "block graph: output `{name}` differs by {d}");
    }
}

#[test]
fn bricks_blocks_example_agrees() {
    let Some(g) = gpu() else { return };
    // `examples_agree` covers it too; this names it and also checks that the
    // block form bakes on the GPU exactly like the flat `bricks.isoline`.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let blocks = program(&read("bricks_blocks.isoline"), 96, 80);
    let flat = program(&read("bricks.isoline"), 96, 80);
    for (name, d) in compare(g, &blocks, 96, 80) {
        assert!(d <= 1e-3, "bricks_blocks: output `{name}` differs by {d}");
    }
    assert_eq!(
        g.bake(&blocks, 96, 80).unwrap(),
        g.bake(&flat, 96, 80).unwrap()
    );
}

#[test]
fn shapes_and_scatter_agree() {
    let Some(g) = gpu() else { return };
    // Raw distances (not masks), over points inside, outside and on the
    // degenerate spots (centres, the bezier's straight case, a full arc).
    let src = "
        let p = (uv - 0.5) * 1.4
        out ellipse = vec4(ellipse(p, 0.3, 0.2), ellipse(p, 0.25, 0.25), ellipse(p, 0.45, 0.04), ellipse(p, 0.03, 0.4))
        out arc     = vec3(arc(p, 0.3, 2.0, 0.04), arc(p, 0.2, 5.5, 0.02), arc(p, 0.25, tau, 0.03))
        out bezier  = vec3(bezier(p, vec2(-0.4, 0.2), vec2(0.0, -0.5), vec2(0.4, 0.3), 0.02), bezier(p, vec2(-0.3, -0.1), vec2(0.0, 0.0), vec2(0.3, 0.1), 0.02), bezier(p, vec2(-0.3, -0.3), vec2(0.5, 0.0), vec2(-0.3, 0.3), 0.0))
        out star    = vec3(star(p, 0.4, 5, 0.5), star(p, 0.3, 6, 0.7), star(p, 0.45, 3, 0.3))
        out heart   = heart(p, 0.3)
        out scatter = vec3(star(uv, 0.03) |> scatter(density=7, rotation=3.0), heart(uv, 0.02) |> scatter(density=5, jitter=0.5, seed=4), ellipse(uv, 0.03, 0.01) |> scatter(density=6, rotation=pi))
    ";
    let p = program(src, 61, 53);
    for (name, d) in compare(g, &p, 61, 53) {
        assert!(d <= 1e-4, "`{name}` differs by {d}");
    }
}

// ---- params as uniforms (#66, docs/design/compiler.md) -------------------------

fn compiled(src: &str, w: u32, h: u32, params: Vec<(String, Vec<f64>)>) -> isoline_lang::Compiled {
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            params,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

/// A small deterministic generator (no dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Random values, away from the defaults, for the non-structural params of
/// `c`: within the declared range, else 0.5–1.5× the default (an `int` at
/// least 1, so a count stays a count).
fn random_params(c: &isoline_lang::Compiled, rng: &mut Lcg) -> Vec<(String, Vec<f64>)> {
    c.params
        .iter()
        .filter(|p| !p.structural)
        .map(|p| {
            let v = p
                .value
                .iter()
                .map(|&d| {
                    let x = match p.range {
                        Some((lo, hi)) => lo + (hi - lo) * rng.next(),
                        None => d * (0.5 + rng.next()),
                    };
                    if p.ty == isoline_core::Type::Int {
                        x.round().max(1.0)
                    } else {
                        x
                    }
                })
                .collect();
            (p.name.clone(), v)
        })
        .collect()
}

#[test]
fn uniform_programs_agree_with_random_params() {
    let Some(g) = gpu() else { return };
    let mut rng = Lcg(0x66);
    let (w, h) = (96, 80);
    for path in example_paths() {
        let src = std::fs::read_to_string(&path).unwrap();
        let defaults = compiled(&src, w, h, Vec::new());
        // The defaults first, then params moved away from them.
        let mut runs = vec![Vec::new()];
        runs.extend((0..3).map(|_| random_params(&defaults, &mut rng)));
        for params in runs {
            let c = compiled(&src, w, h, params.clone());
            for (name, d) in compare_compiled(g, &c, w, h) {
                assert!(
                    d <= 1e-3,
                    "{} {params:?}: output `{name}` differs by {d}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn non_structural_param_changes_reuse_the_pipeline() {
    let Some(g) = gpu() else { return };
    // The shared device's cache is the whole binary's, so this counts each
    // bake's own compiles (its cache misses), not the device's.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let src = std::fs::read_to_string(dir.join("bricks_blocks.isoline")).unwrap();
    let structural: Vec<String> = compiled(&src, 64, 64, Vec::new())
        .params
        .iter()
        .filter(|p| p.structural)
        .map(|p| p.name.clone())
        .collect();
    assert!(!structural.contains(&"gap".to_string()), "{structural:?}");
    let mut last = None;
    for (k, gap) in [0.03, 0.0, 0.05, 0.09].into_iter().enumerate() {
        let c = compiled(&src, 64, 64, vec![("gap".into(), vec![gap])]);
        let p = c.gpu_program.unwrap();
        let (baked, t) = g.bake_timed(&p, 64, 64).unwrap();
        // The new value reached the GPU: the image changed.
        assert_ne!(Some(&baked), last.as_ref(), "gap = {gap}");
        last = Some(baked);
        // The first may compile (unless another test did); then none do.
        let most = if k == 0 { 1 } else { 0 };
        assert!(t.cache_misses <= most, "gap = {gap}: {t}");
    }
    // Another size is the same structure too.
    let c = compiled(&src, 64, 64, vec![("gap".into(), vec![0.02])]);
    let (_, t) = g
        .bake_timed(c.gpu_program.as_ref().unwrap(), 40, 30)
        .unwrap();
    assert_eq!(t.cache_misses, 0, "{t}");

    // A structural param (`octaves`) builds a new pipeline per value. These
    // structures are this test's own, so their first bakes compile.
    let s = "param o: int = 3 in 1..8\nparam k = 0.5\nout n = fbm(uv, freq=4, octaves=o) * k";
    for (o, k, want) in [(3.0, 0.5, 1), (3.0, 0.9, 0), (5.0, 0.9, 1), (3.0, 0.1, 0)] {
        let c = compiled(
            s,
            32,
            32,
            vec![("o".into(), vec![o]), ("k".into(), vec![k])],
        );
        assert!(c.params[0].structural && !c.params[1].structural);
        let (_, t) = g
            .bake_timed(c.gpu_program.as_ref().unwrap(), 32, 32)
            .unwrap();
        assert_eq!(t.cache_misses, want, "o = {o}, k = {k}: {t}");
    }
}

/// The pass graph (`examples/blur.isoline`, docs/design/passes.md): a pass at
/// a fixed 256² grid, two `auto` passes that sample it, and outputs that load
/// and sample them, at sizes where the `auto` passes differ.
#[test]
fn pass_example_agrees() {
    let Some(g) = gpu() else { return };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let src = std::fs::read_to_string(dir.join("blur.isoline")).unwrap();
    for (w, h) in [(96, 80), (128, 128), (37, 53)] {
        let c = compiled(&src, w, h, Vec::new());
        assert_eq!(c.gpu_staged.as_ref().unwrap().passes.len(), 3);
        for (name, d) in compare_compiled(g, &c, w, h) {
            assert!(d <= 1e-3, "blur {w}×{h}: output `{name}` differs by {d}");
        }
    }
    // A param change re-runs every stage on the same pipelines.
    for radius in [0.012, 0.03, 0.0] {
        let params = vec![("radius".to_string(), vec![radius])];
        let c = compiled(&src, 64, 64, params);
        for (name, d) in compare_compiled(g, &c, 64, 64) {
            assert!(d <= 1e-3, "blur radius={radius}: `{name}` differs by {d}");
        }
        assert_eq!(misses(g, &c, 64, 64), 0, "radius = {radius}");
    }
}

// ---- image inputs (#70, docs/design/compiler.md) -----------------------------

/// Compile `src` reading images from `tests/images/` (or `dir`).
fn compiled_images(src: &str, w: u32, h: u32, dir: &str) -> isoline_lang::Compiled {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(dir);
    let c = compile(
        src,
        &Options {
            width: w,
            height: h,
            images: isoline_lang::Images::new(
                Some(dir),
                std::sync::Arc::new(isoline_io::FileLoader::new()),
            ),
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

#[test]
fn image_example_agrees() {
    let Some(g) = gpu() else { return };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/passes");
    let src = std::fs::read_to_string(dir.join("image.isoline")).unwrap();
    for (w, h) in [(128, 128), (96, 80), (37, 53), (32, 32)] {
        let c = compiled_images(&src, w, h, "tests/passes");
        assert_eq!(c.gpu_staged.as_ref().unwrap().passes.len(), 2);
        for (name, d) in compare_compiled(g, &c, w, h) {
            assert!(d <= 1e-4, "image {w}×{h}: output `{name}` differs by {d}");
        }
    }
}

#[test]
fn image_reads_agree_with_either_addressing_and_any_coordinate() {
    let Some(g) = gpu() else { return };
    // Wrap and clamp, a non-square image, scaled and offset reads, and
    // coordinates far outside the image.
    let src = "
        set tile = false
        let t = image(\"tile.png\", p=uv * 3.7 - vec2(1.2, 0.4))
        let c = image(\"tile.png\", p=uv * 3.7 - vec2(1.2, 0.4), addr=clamp)
        let w = image(\"tile.png\", p=uv * 3.7 - vec2(1.2, 0.4), addr=wrap)
        let h = image(\"height.exr\", p=uv + vec2(1000.0, -2000.0), space=linear, addr=wrap).r
        out wrap  = w
        out clamp = c
        out same  = t - c
        out far   = h
        out lin   = image(\"tile.png\", space=linear)
    ";
    for (w, h) in [(64, 64), (45, 71)] {
        let c = compiled_images(src, w, h, "tests/images");
        for (name, d) in compare_compiled(g, &c, w, h) {
            // Far reads (a thousand periods away) round `u + 1000` the
            // same way on both backends but keep fewer bits of `uv`, which
            // the GPU computes with a division that is not correctly
            // rounded (docs/design/passes.md): within the extreme-coordinate bound.
            let tol = if name == "far" { 1e-3 } else { 1e-4 };
            assert!(d <= tol, "{w}×{h}: output `{name}` differs by {d}");
        }
    }
}

// ---- multi-pass operators (#77, docs/design/passes.md) ----------------------

/// `blur` and `distance_transform` on both backends, wrapped and clamped, on
/// square and non-square grids, as implicit calls and as `pass` items.
#[test]
fn operators_agree() {
    let Some(g) = gpu() else { return };
    for tile in [true, false] {
        let src = format!(
            "set tile = {tile}
            let f = fbm(uv, freq=4, octaves=4)
            pass coarse = blur(f, 0.05, kind=box) with res=48
            out g = blur(f, 0.03)
            out c = blur(vec3(f, f * f, perlin(uv, freq=3)), 0.06, kind=box)
            out d = distance_transform(f)
            out w = distance_transform(worley(uv, freq=5), threshold=0.25).at(uv * 1.7)
            out k = coarse.at(uv + vec2(0.13, 0.4))
            out n = normal_from_height(blur(f, 0.01), strength=3.0)"
        );
        for (w, h) in [(64, 64), (96, 80), (37, 53)] {
            let c = compiled(&src, w, h, Vec::new());
            for (name, d) in compare_compiled(g, &c, w, h) {
                assert!(d <= 1e-3, "tile={tile} {w}×{h}: `{name}` differs by {d}");
            }
        }
    }
}

/// Dragging a blur radius or a threshold re-runs the kernels on the same
/// pipelines, and both backends still agree.
#[test]
fn operator_params_reuse_their_pipelines() {
    let Some(g) = gpu() else { return };
    let src = "param r = 0.02 in 0.0..0.1
        param t = 0.5 in 0.0..1.0
        let f = fbm(uv, freq=3, octaves=3)
        out b = blur(f, r)
        out d = distance_transform(f, threshold=t)";
    for (r, t) in [(0.02, 0.5), (0.07, 0.3), (0.0, 0.62)] {
        let params = vec![("r".to_string(), vec![r]), ("t".to_string(), vec![t])];
        let c = compiled(src, 64, 64, params);
        for (name, d) in compare_compiled(g, &c, 64, 64) {
            assert!(d <= 1e-3, "r={r} t={t}: `{name}` differs by {d}");
        }
        // Compiled by the bake above, if not before: none now.
        assert_eq!(misses(g, &c, 64, 64), 0, "r={r} t={t}");
    }
}

/// The pass examples of #77: a blurred mask, and texture to SDF.
#[test]
fn operator_examples_agree() {
    let Some(g) = gpu() else { return };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/passes");
    for name in ["blur_mask", "texture_sdf"] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.isoline"))).unwrap();
        for (w, h) in [(128, 128), (96, 80), (37, 53)] {
            let c = compiled_images(&src, w, h, "tests/passes");
            for (out, d) in compare_compiled(g, &c, w, h) {
                assert!(d <= 1e-3, "{name} {w}×{h}: `{out}` differs by {d}");
            }
        }
    }
}

// ---- erosion (#78, docs/design/passes.md) -----------------------------

/// Mean and max |Δ| per output between two bakes.
fn mean_max(a: &Baked, b: &Baked) -> Vec<(String, f64, f32)> {
    a.outputs
        .iter()
        .map(|o| {
            let (mut sum, mut n, mut m) = (0f64, 0usize, 0f32);
            for c in o.first_channel..o.first_channel + o.channels {
                for (x, y) in a.plane(c).iter().zip(b.plane(c)) {
                    let d = (x - y).abs();
                    let d = if d.is_nan() { f32::INFINITY } else { d };
                    sum += d as f64;
                    n += 1;
                    m = m.max(d);
                }
            }
            (o.name.clone(), sum / n.max(1) as f64, m)
        })
        .collect()
}

fn compare_mean_max(
    gpu: &Gpu,
    c: &isoline_lang::Compiled,
    w: u32,
    h: u32,
) -> Vec<(String, f64, f32)> {
    let a = isoline_cpu::bake_staged(c.staged.as_ref().unwrap(), w, h);
    let b = gpu
        .bake_staged(c.gpu_staged.as_ref().unwrap(), w, h)
        .expect("gpu bake");
    mean_max(&a, &b)
}

/// 8-step erosion graphs on both backends, wrapped and clamped, square and
/// not, in `pass` items and on the default 512² grid: within `max |Δ| ≤
/// 1e-3` (docs/design/passes.md).
#[test]
fn erosion_steps_agree() {
    let Some(g) = gpu() else { return };
    for tile in [true, false] {
        let src = format!(
            "set tile = {tile}
            let f = ridged(uv, freq=3, octaves=4)
            pass t = erode_thermal(f, steps=8, talus=0.3) with res=auto
            pass e = erode_hydraulic(f, steps=8, rain=0.02, seed=3) with res=auto
            pass w = erosion_flow(f, steps=8, rain=0.02, seed=3) with res=auto
            pass d = erosion_deposit(f, steps=8, rain=0.02, seed=3) with res=auto
            out t = t
            out e = e
            out w = w
            out d = d
            out big = erode_hydraulic(erode_thermal(f, steps=8), steps=8).at(uv * 1.3)"
        );
        for (w, h) in [(64, 64), (96, 80), (37, 53)] {
            let c = compiled(&src, w, h, Vec::new());
            for (name, mean, max) in compare_mean_max(g, &c, w, h) {
                assert!(
                    max <= 1e-3,
                    "tile={tile} {w}×{h}: `{name}` differs by {max} (mean {mean})"
                );
            }
        }
    }
}

/// Dragging an erosion argument re-runs the kernels on the same pipelines,
/// and both backends still agree.
#[test]
fn erosion_params_reuse_their_pipelines() {
    let Some(g) = gpu() else { return };
    let src = "param talus = 0.4 in 0.0..2.0
        param rain = 0.01 in 0.0..0.05
        let f = ridged(uv, freq=3, octaves=3)
        pass t = erode_thermal(f, steps=4, talus=talus) with res=64
        pass e = erode_hydraulic(f, steps=4, rain=rain) with res=64
        out t = t
        out e = e";
    for (t, r) in [(0.4, 0.01), (0.1, 0.03), (1.5, 0.0)] {
        let params = vec![
            ("talus".to_string(), vec![t]),
            ("rain".to_string(), vec![r]),
        ];
        let c = compiled(src, 64, 64, params);
        for (name, d) in compare_compiled(g, &c, 64, 64) {
            assert!(d <= 1e-3, "talus={t} rain={r}: `{name}` differs by {d}");
        }
        // Compiled by the bake above, if not before: none now.
        assert_eq!(misses(g, &c, 64, 64), 0, "talus={t} rain={r}");
    }
}

/// The erosion examples (`tests/passes/erosion.isoline` and every example that
/// simulates, such as `examples/terrain.isoline`): a full simulation on both
/// backends, within mean `|Δ| ≤ 1e-3` and max `|Δ| ≤ 1e-2` (docs/design/passes.md).
#[test]
fn erosion_examples_agree() {
    let Some(g) = gpu() else { return };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/passes");
    let mut paths = vec![dir.join("erosion.isoline")];
    paths.extend(
        example_paths()
            .into_iter()
            .filter(|p| simulates(&std::fs::read_to_string(p).unwrap())),
    );
    assert!(paths.len() >= 2, "{paths:?}");
    for path in paths {
        let src = std::fs::read_to_string(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy();
        for (w, h) in [(128, 128), (96, 80)] {
            let c = compiled(&src, w, h, Vec::new());
            for (out, mean, max) in compare_mean_max(g, &c, w, h) {
                assert!(
                    mean <= 1e-3 && max <= 1e-2,
                    "{name} {w}×{h}: `{out}` differs by {max} (mean {mean})"
                );
            }
        }
    }
}
