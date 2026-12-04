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
fn atan2_at_the_origin_agrees() {
    let Some(g) = gpu() else { return };
    // atan2(0, 0), which WGSL leaves undefined (WARP gives NaN), with both
    // zeros' signs as libm reads them. `z` is an exact zero at run time.
    let src = "
        let z = floor(uv * 0.5)
        out a = vec4(atan2(z.y, z.x), atan2(-z.y, z.x), atan2(z.y, -z.x), atan2(-z.y, -z.x))
    ";
    let p = program(src, 61, 53);
    for (name, d) in compare(g, &p, 61, 53) {
        assert!(d <= 1e-5, "`{name}` differs by {d}");
    }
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
        out centred = vec4(circle(uv, 0.2, center=vec2(0.4, 0.6)), box(p, vec2(0.3, 0.2), center=vec2(0.1, -0.1)), ngon(uv, 0.3, 5, center=vec2(0.5, 0.5)), ellipse(p, 0.3, 0.2, center=vec2(-0.1, 0.05)))
        out centred2 = vec3(arc(uv, 0.3, 2.0, 0.04, center=vec2(0.5, 0.45)), star(uv, 0.3, 5, 0.5, center=vec2(0.55, 0.5)), heart(uv, 0.25, center=vec2(0.5, 0.5)))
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

// ---- literals as uniforms (#138, docs/design/compiler.md) -----------------------

/// `src` with the literal at `span` (a byte range) replaced by `text`.
fn with_literal(src: &str, span: isoline_lang::Span, text: &str) -> String {
    let mut s = src.to_string();
    s.replace_range(span.start as usize..span.end as usize, text);
    s
}

/// The span of the literal that ends the first occurrence of `needle` in
/// `src`: a number, or a colour after its `#`, as in `soft: float = 0.25`
/// or `mix(0.8`.
fn literal_at(src: &str, needle: &str) -> isoline_lang::Span {
    let at = src.find(needle).expect("the literal is in the source");
    let tail = needle
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'#')
        .count();
    let end = at + needle.len();
    isoline_lang::Span::new(end - tail, end)
}

#[test]
fn literal_edits_reuse_the_pipeline() {
    let Some(g) = gpu() else { return };
    // A structure of this test's own, so its first bake compiles; every
    // number and colour in it can be scrubbed without a new pipeline.
    let src = "block shade(edge: float = 0.31, soft: float = 0.25) -> v: float {\n\
               \x20   smoothstep(edge, edge + soft, fbm(uv, freq=4, octaves=3, seed=138) * 1.15)\n\
               }\n\
               out h = shade.v * mix(0.8, 1.0, uv.x)\n\
               out c = gradient_map(shade.v, [0.0: #1a1c2c, 0.6: #5d275d, 1.0: hex(\"#ffcd75\")])";
    let base = compiled(src, 48, 40, Vec::new());
    assert!(
        base.structural_literals.len() >= 3,
        "octaves, seed, tiled freq"
    );
    let (first, t) = g
        .bake_staged_timed(base.gpu_staged.as_ref().unwrap(), 48, 40)
        .unwrap();
    assert!(t.cache_misses <= 1, "{t}");
    let edits = [
        ("edge: float = 0.31", "0.42"),
        ("soft: float = 0.25", "0.1"),
        ("* 1.15", "0.9"),
        ("mix(0.8", "0.55"),
        ("#1a1c2c, 0.6", "0.4"),
        ("#5d275d", "#20a040"),
        ("#ffcd75", "#aa0000"),
    ];
    for (needle, value) in edits {
        let edited = with_literal(src, literal_at(src, needle), value);
        let c = compiled(&edited, 48, 40, Vec::new());
        let (baked, t) = g
            .bake_staged_timed(c.gpu_staged.as_ref().unwrap(), 48, 40)
            .unwrap();
        assert_eq!(t.cache_misses, 0, "`{needle}` → {value}: {t}");
        // The new value reached the GPU: the image changed, and it is the
        // canonical program's.
        assert_ne!(baked, first, "`{needle}` → {value}");
        for (name, d) in compare_compiled(g, &c, 48, 40) {
            assert!(d <= 1e-3, "`{needle}` → {value}: `{name}` differs by {d}");
        }
    }
    // A literal a builtin needs at compile time is compiled in: a new
    // value is a new pipeline.
    for (needle, value) in [("octaves=3", "4"), ("seed=138", "139"), ("freq=4", "5")] {
        let span = literal_at(src, needle);
        assert!(base.structural_literals.contains(&span), "`{needle}`");
        let c = compiled(&with_literal(src, span, value), 48, 40, Vec::new());
        assert!(misses(g, &c, 48, 40) >= 1, "`{needle}` → {value}");
    }
    // Without tiling a frequency is only a multiplier: a uniform.
    let untiled = format!("set tile = false\n{src}");
    let span = literal_at(&untiled, "freq=4");
    let c = compiled(&untiled, 48, 40, Vec::new());
    assert!(!c.structural_literals.contains(&span));
    misses(g, &c, 48, 40);
    let c = compiled(&with_literal(&untiled, span, "5.5"), 48, 40, Vec::new());
    assert_eq!(misses(g, &c, 48, 40), 0);
}

#[test]
fn compile_staged_compiles_what_a_bake_would() {
    let Some(g) = gpu() else { return };
    // Passes, an operator kernel and the main stage, in a structure of this
    // test's own.
    let src = "pass p = fbm(uv, freq=3, octaves=2, seed=1380) with res=32\n\
               out o = blur(p, 0.05) + p.at(uv * 0.5) * 0.25";
    let c = compiled(src, 40, 40, Vec::new());
    let staged = c.gpu_staged.as_ref().unwrap();
    assert!(g.needs_compile(staged));
    let t = g.compile_staged(staged).unwrap();
    assert!(t.cache_misses >= 2, "{t}");
    assert!(!g.needs_compile(staged));
    let (_, t) = g.bake_staged_timed(staged, 40, 40).unwrap();
    assert_eq!(t.cache_misses, 0, "{t}");
    // A new literal value is the same structure: nothing to compile.
    let c = compiled(&src.replace("0.25", "0.75"), 40, 40, Vec::new());
    assert!(!g.needs_compile(c.gpu_staged.as_ref().unwrap()));
    let c = compiled(&src.replace("octaves=2", "octaves=3"), 40, 40, Vec::new());
    assert!(g.needs_compile(c.gpu_staged.as_ref().unwrap()));
}

/// Every float literal that is a uniform slot in `src`, moved by up to 2%
/// either way; attributes and ranges are left alone.
fn move_literals(src: &str, rng: &mut Lcg) -> String {
    let c = compiled(src, 8, 8, Vec::new());
    let lexed = isoline_lang::lexer::lex(src);
    let mut out = src.to_string();
    let mut skip = 0usize;
    // Back to front, so earlier spans stay valid.
    let mut edits = Vec::new();
    let toks = &lexed.tokens;
    for (i, t) in toks.iter().enumerate() {
        use isoline_lang::lexer::Tok;
        match t.tok {
            Tok::HashBracket => skip = usize::MAX,
            Tok::RBracket if skip == usize::MAX => skip = 0,
            // A range's bounds: `in A..B`.
            Tok::In => skip = 3,
            _ => {}
        }
        if skip > 0 {
            if skip != usize::MAX {
                skip -= 1;
            }
            continue;
        }
        let range_end = toks.get(i + 1).is_some_and(|n| n.tok == Tok::DotDot);
        if t.tok != Tok::Float || range_end || c.structural_literals.contains(&t.span) {
            continue;
        }
        let text = &src[t.span.start as usize..t.span.end as usize];
        let v: f64 = text.parse().unwrap();
        let f = 1.0 + 0.04 * (rng.next() - 0.5);
        edits.push((t.span, format!("{:?}", v * f)));
    }
    for (span, text) in edits.into_iter().rev() {
        out.replace_range(span.start as usize..span.end as usize, &text);
    }
    out
}

#[test]
fn uniform_programs_agree_with_moved_literals() {
    let Some(g) = gpu() else { return };
    let mut rng = Lcg(0x138);
    let (w, h) = (96, 80);
    let mut checked = 0;
    for path in example_paths() {
        let src = std::fs::read_to_string(&path).unwrap();
        if simulates(&src) {
            continue;
        }
        let moved = move_literals(&src, &mut rng);
        let c = compile(
            &moved,
            &Options {
                width: w,
                height: h,
                ..Options::default()
            },
        );
        // A moved value can leave a declared range; such a graph is skipped.
        if c.has_errors() {
            continue;
        }
        checked += 1;
        for (name, d) in compare_compiled(g, &c, w, h) {
            assert!(
                d <= 1e-3,
                "{} with moved literals: output `{name}` differs by {d}",
                path.display()
            );
        }
    }
    eprintln!("moved literals: {checked} examples checked");
    assert!(checked >= 6, "only {checked} examples checked");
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

// ---- non-square bakes (#148) ------------------------------------------------

/// A 2:1 and a 1:2 bake agree on both backends: `texel` is `(1/W, 1/H)`,
/// `auto` passes are W×H, and `blur`, `distance_transform`, erosion and the
/// finite differences step one texel per axis. The aspect-corrected
/// coordinate of the tiling guide (from `texel.y / texel.x`) agrees too.
/// (The threshold is off 0.5: fbm is exactly 0.5 on lattice points, where
/// the backends' last-bit differences could put a texel on either side.)
/// #215: two outputs at different sizes, as `build` bakes them: grouped by
/// size, one compile and one bake per size. Each output's `texel` follows its
/// own size; an `auto` pass follows the output reading it, and a pass with
/// its own `res` stays on its grid and is resampled by both. CPU and GPU
/// agree at both sizes.
#[test]
fn outputs_at_their_own_sizes_agree() {
    let Some(g) = gpu() else { return };
    let src = "let f = fbm(uv, freq=4, octaves=4)
        pass a = f * 0.5 + 0.25 with res=auto
        pass fixed = f with res=32
        #[size(128, 64)]
        out wide = blur(a, 0.04) + fixed * 0.25
        #[size(48)]
        out small = normal_from_height(f, strength=3.0) * 0.5 + fixed.at(uv + vec2(0.3, 0.1))
        #[size(128, 64)]
        out wide_texel = texel
        out base_texel = texel";
    let file = isoline_lang::parser::parse(src).file;
    let own = isoline_lang::outputs::out_settings(&file);
    let base = (40, 40);
    let size_of = |n: &str| {
        own.iter()
            .find(|o| o.name == n)
            .and_then(|o| o.size)
            .unwrap_or(base)
    };
    let names: Vec<&str> = own.iter().map(|o| o.name.as_str()).collect();
    let groups = isoline_lang::outputs::by_size(names, size_of);
    // Two outputs share 128×64: one bake for both.
    assert_eq!(
        groups,
        [
            ((128, 64), vec!["wide", "wide_texel"]),
            ((48, 48), vec!["small"]),
            ((40, 40), vec!["base_texel"]),
        ]
    );
    for ((w, h), names) in groups {
        let c = compiled(src, w, h, Vec::new());
        let cpu_p = c.staged.as_ref().unwrap().select_outputs(&names);
        let gpu_p = c.gpu_staged.as_ref().unwrap().select_outputs(&names);
        let cpu = isoline_cpu::bake_staged(&cpu_p, w, h);
        let gpu = g.bake_staged(&gpu_p, w, h).unwrap();
        for b in [&cpu, &gpu] {
            assert_eq!((b.width, b.height), (w, h));
            let names: Vec<&str> = b.outputs.iter().map(|o| o.name.as_str()).collect();
            assert_eq!(names, names_of(&cpu_p));
            for t in ["wide_texel", "base_texel"] {
                if let Some(o) = b.output(t) {
                    let planes = b.output_planes(o);
                    assert_eq!(planes[0][0], 1.0 / w as f32, "{t} at {w}×{h}");
                    assert_eq!(planes[1][0], 1.0 / h as f32, "{t} at {w}×{h}");
                }
            }
        }
        // `auto` passes follow this bake's size; `res=32` stays 32².
        for p in &cpu_p.passes {
            let want = if p.name == "fixed" { (32, 32) } else { (w, h) };
            assert_eq!(p.res.size(w, h), want, "{} at {w}×{h}", p.name);
        }
        for (name, mean, max) in mean_max(&cpu, &gpu) {
            assert!(
                max <= 1e-3,
                "{w}×{h}: `{name}` differs by {max} (mean {mean})"
            );
        }
    }
}

fn names_of(s: &isoline_core::Staged) -> Vec<&str> {
    s.main.outputs.iter().map(|o| o.name.as_str()).collect()
}

#[test]
fn non_square_bakes_agree() {
    let Some(g) = gpu() else { return };
    let src = "let aspect = texel.y / texel.x
        let p = uv * vec2(max(aspect, 1.0), max(1.0 / aspect, 1.0))
        let f = fbm(p, freq=4, octaves=4)
        pass a = f * 0.5 + 0.25 with res=auto
        pass t = erode_thermal(f, steps=6, talus=0.3) with res=auto
        pass e = erode_hydraulic(f, steps=6, rain=0.02, seed=3) with res=auto
        out texel_size = texel
        out ratio = aspect
        out g = blur(a, 0.04)
        out d = distance_transform(f, threshold=0.43)
        out n = normal_from_height(f, strength=3.0)
        out k = a.at(uv + vec2(0.3, 0.1))
        out t = t
        out e = e";
    for (w, h) in [(128, 64), (64, 128), (90, 30)] {
        let c = compiled(src, w, h, Vec::new());
        let cpu = isoline_cpu::bake_staged(c.staged.as_ref().unwrap(), w, h);
        let gpu = g.bake_staged(c.gpu_staged.as_ref().unwrap(), w, h).unwrap();
        for b in [&cpu, &gpu] {
            assert_eq!((b.width, b.height), (w, h));
            let o = b.output("texel_size").unwrap();
            let planes = b.output_planes(o);
            assert_eq!(planes[0][0], 1.0 / w as f32, "{w}×{h}");
            assert_eq!(planes[1][0], 1.0 / h as f32, "{w}×{h}");
            let r = b.output_planes(b.output("ratio").unwrap())[0][0];
            assert!((r - w as f32 / h as f32).abs() < 1e-5, "{w}×{h}: {r}");
        }
        for (name, mean, max) in mean_max(&cpu, &gpu) {
            assert!(
                max <= 1e-3,
                "{w}×{h}: `{name}` differs by {max} (mean {mean})"
            );
        }
        // Every pass is baked at the bake's own W×H.
        for p in &c.staged.as_ref().unwrap().passes {
            assert_eq!(p.res.size(w, h), (w, h));
        }
    }
    // The examples at 2:1.
    for path in example_paths() {
        let src = std::fs::read_to_string(&path).unwrap();
        if simulates(&src) {
            continue;
        }
        let c = compiled(&src, 128, 64, Vec::new());
        for (name, d) in compare_compiled(g, &c, 128, 64) {
            assert!(
                d <= 1e-3,
                "{} at 128×64: `{name}` differs by {d}",
                path.display()
            );
        }
    }
}
