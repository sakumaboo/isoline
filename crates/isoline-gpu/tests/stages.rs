//! GPU stages (docs/design/passes.md): staged programs built by hand in the
//! IR, baked on the GPU and compared against the CPU stage runner. Skipped
//! with a notice when no GPU adapter (hardware or software) is available.

use std::sync::OnceLock;

use isoline_core::{
    Addr, Baked, BinOp, Builder, Intrinsic, Op, Output, Res, Staged, Type, UnOp, pixel_center,
};
use isoline_gpu::Gpu;

/// The process's shared device (docs/design/backends.md), as every test uses.
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| match Gpu::shared() {
        Ok(g) => {
            eprintln!("stages: using {}", g.adapter_name());
            Some(g)
        }
        Err(e) => {
            eprintln!("stages: SKIPPED, no GPU adapter: {e}");
            None
        }
    })
    .as_ref()
}

fn out(name: &str, ty: Type, regs: Vec<u32>) -> Output {
    Output {
        name: name.into(),
        ty,
        regs,
    }
}

/// Tileable value noise at frequency `freq` (lattice wrapped every `freq` cells).
fn noise(b: &mut Builder, u: u32, v: u32, freq: f32, seed: f32) -> u32 {
    let f = b.constant(freq);
    let x = b.bin(BinOp::Mul, u, f);
    let y = b.bin(BinOp::Mul, v, f);
    let seed = b.constant(seed);
    b.intr(Intrinsic::Value, &[x, y, f, f, seed])
}

fn bits(b: &Baked) -> Vec<u32> {
    b.data.iter().map(|f| f.to_bits()).collect()
}

/// Max |Δ| per output channel between two bakes (NaN against NaN is equal,
/// NaN against a number is infinite).
fn max_diff(a: &Baked, b: &Baked) -> Vec<(String, f32)> {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut v = Vec::new();
    for o in &a.outputs {
        for c in o.first_channel..o.first_channel + o.channels {
            let mut m = 0f32;
            for (x, y) in a.plane(c).iter().zip(b.plane(c)) {
                let d = match (x.is_nan(), y.is_nan()) {
                    (true, true) => 0.0,
                    (false, false) if x == y => 0.0,
                    (false, false) => (x - y).abs(),
                    _ => f32::INFINITY,
                };
                m = m.max(d);
            }
            v.push((format!("{}[{}]", o.name, c - o.first_channel), m));
        }
    }
    v
}

fn assert_agree(g: &Gpu, staged: &Staged, w: u32, h: u32, tol: f32) {
    let cpu = isoline_cpu::bake_staged(staged, w, h);
    let gpu = g.bake_staged(staged, w, h).expect("gpu bake");
    for (name, d) in max_diff(&cpu, &gpu) {
        assert!(d <= tol, "`{name}` differs by {d} at {w}×{h}");
    }
}

/// A three-stage DAG covering every binding shape:
/// - pass 0 (`auto`, clamp, 1 channel): noise; read by `main` with a `Load`;
/// - pass 1 (37², wrap, 3 channels, `rgba32float`): samples pass 0 at a
///   warped coordinate (a pass reading a pass);
/// - pass 2 (16², wrap, 2 channels): noise, not read by pass 1;
/// - main: loads pass 0, samples passes 1 and 2 at warped coordinates.
fn three_stage(param: f32) -> Staged {
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let k = b.param(param);

    let n0 = noise(&mut b, u, v, 4.0, 3.0);
    let p0 = b.eval_pass("n0", Type::Float, vec![n0], Res::Auto, Addr::Clamp);

    let s = b.un(UnOp::Sin, v);
    let s = b.bin(BinOp::Mul, s, k);
    let qu = b.bin(BinOp::Add, u, s);
    let c13 = b.constant(1.3);
    let qv = b.bin(BinOp::Mul, v, c13);
    let a = b.sample(p0, 0, qu, qv);
    let t = b.bin(BinOp::Mul, a, u);
    let p1 = b.eval_pass("rgb", Type::Vec3, vec![a, t, v], Res::Fixed(37), Addr::Wrap);

    let n2 = noise(&mut b, u, v, 2.0, 5.0);
    let n3 = noise(&mut b, v, u, 3.0, 1.0);
    let p2 = b.eval_pass("pair", Type::Vec2, vec![n2, n3], Res::Fixed(16), Addr::Wrap);

    let l = b.read(p0, 0, u, v, Res::Auto);
    assert!(matches!(b.op(l), Op::Load { .. }));
    let c27 = b.constant(2.7);
    let m06 = b.constant(-0.6);
    let wu = b.bin(BinOp::Mul, u, c27);
    let wu = b.bin(BinOp::Add, wu, m06);
    let wv = b.bin(BinOp::Mul, v, k);
    let r0 = b.sample(p1, 0, wu, wv);
    let r1 = b.sample(p1, 1, wv, wu);
    let r2 = b.sample(p1, 2, u, v);
    let q0 = b.sample(p2, 0, wu, v);
    let q1 = b.sample(p2, 1, u, wv);
    b.finish_staged(vec![
        out("load", Type::Float, vec![l]),
        out("rgb", Type::Vec3, vec![r0, r1, r2]),
        out("pair", Type::Vec2, vec![q0, q1]),
    ])
}

#[test]
fn multi_stage_agrees_with_cpu() {
    let Some(g) = gpu() else { return };
    let staged = three_stage(0.4);
    assert_eq!(staged.validate(), Ok(()));
    assert_eq!(staged.passes.len(), 3);
    // One shader per stage; only the stages that read passes bind textures.
    let shaders = isoline_gpu::wgsl::generate_staged(&staged);
    assert_eq!(shaders.len(), 4);
    let textures = |w: &str| w.matches(": texture_2d<f32>; // pass").count();
    let counts: Vec<usize> = shaders.iter().map(|w| textures(w)).collect();
    assert_eq!(counts, [0, 1, 0, 3]);
    assert!(shaders[1].contains("texture_storage_2d<rgba32float, write>"));
    assert!(shaders[0].contains("texture_storage_2d<r32float, write>"));
    // Non-square, not a multiple of the workgroup size; and square.
    for (w, h) in [(61, 37), (64, 64), (5, 3)] {
        assert_agree(g, &staged, w, h, 1e-4);
    }
}

#[test]
fn aligned_loads_are_exact() {
    let Some(g) = gpu() else { return };
    // An `auto` pass read back at `uv`: every pixel is its own texel, so the
    // GPU output is the field the GPU computes directly, bit for bit (a
    // high-frequency noise, so a misaligned read would show).
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let hsh = noise(&mut b, u, v, 97.0, 7.0);
    let p = b.eval_pass("h", Type::Float, vec![hsh], Res::Auto, Addr::Wrap);
    let l = b.read(p, 0, u, v, Res::Auto);
    let staged = b.finish_staged(vec![
        out("l", Type::Float, vec![l]),
        out("h", Type::Float, vec![hsh]),
    ]);
    for (w, h) in [(333, 7), (100, 100), (1, 1)] {
        let gb = g.bake_staged(&staged, w, h).unwrap();
        assert_eq!(
            bits(&gb)[..(w * h) as usize],
            bits(&gb)[(w * h) as usize..],
            "{w}×{h}"
        );
        // Against the CPU, as the noise itself agrees at this frequency.
        assert_agree(g, &staged, w, h, 1e-4);
    }
}

/// Sample and load a small pass at fixed coordinates, including far outside
/// the grid, at infinities and NaN: the GPU must address texels exactly as
/// the CPU does, with the same saturating conversion of texel indices.
fn edge_reads(addr: Addr) -> Staged {
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    // Texel (i, j) of the 5×5 grid holds 10·j + i.
    let c5 = b.constant(5.0);
    let half = b.constant(0.5);
    let i = b.bin(BinOp::Mul, u, c5);
    let i = b.bin(BinOp::Sub, i, half);
    let j = b.bin(BinOp::Mul, v, c5);
    let j = b.bin(BinOp::Sub, j, half);
    let j = b.un(UnOp::Round, j);
    let i = b.un(UnOp::Round, i);
    let ten = b.constant(10.0);
    let jt = b.bin(BinOp::Mul, j, ten);
    let val = b.bin(BinOp::Add, jt, i);
    let p = b.eval_pass("grid", Type::Float, vec![val], Res::Fixed(5), addr);
    let coords = [
        0.0,
        1.0,
        0.5,
        0.1,
        -0.3,
        1.7,
        -1.0,
        3.25,
        -7.9,
        1e5,
        -1e5,
        3e9,
        -3e9,
        1e30,
        -1e30,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    let mut outs = Vec::new();
    for (k, &cu) in coords.iter().enumerate() {
        let cv = coords[(k * 7 + 3) % coords.len()];
        let ru = b.constant(cu);
        let rv = b.constant(cv);
        // Mixed with the pixel's own uv so each pixel reads somewhere else.
        let su = b.bin(BinOp::Add, ru, u);
        let sv = b.bin(BinOp::Add, rv, v);
        let s0 = b.sample(p, 0, ru, rv);
        let s1 = b.sample(p, 0, su, sv);
        let s2 = b.sample(p, 0, rv, su);
        outs.push(out(&format!("s{k}"), Type::Vec3, vec![s0, s1, s2]));
    }
    let l = b.load(p, 0);
    outs.push(out("load", Type::Float, vec![l]));
    b.finish_staged(outs)
}

#[test]
fn addressing_and_extreme_coordinates_agree() {
    let Some(g) = gpu() else { return };
    for addr in [Addr::Wrap, Addr::Clamp] {
        let staged = edge_reads(addr);
        assert_eq!(staged.passes[0].addr, addr);
        // The texels are integers 0..=44 that differ by at least 1 between
        // neighbours, so a texel addressed differently shows as an error of
        // 1 or more; the weights differ only by f32 rounding (WGSL division,
        // FMA), well under the tolerance.
        for (w, h) in [(9, 7), (5, 5), (16, 3)] {
            assert_agree(g, &staged, w, h, 1e-3);
        }
    }
}

#[test]
fn banded_main_stage_matches_single_band() {
    let Some(g) = gpu() else { return };
    let staged = three_stage(0.4);
    let (w, h) = (50, 45);
    let whole = g.bake_staged(&staged, w, h).unwrap();
    // 6 channels * 50 px * 4 bytes * 7 rows: forces bands of up to 7 rows,
    // while the passes are whole textures.
    let small = gpu().unwrap().clone().with_max_binding(6 * 50 * 4 * 7);
    let banded = small.bake_staged(&staged, w, h).unwrap();
    assert_eq!(bits(&whole), bits(&banded));
}

#[test]
fn gpu_stages_are_deterministic_on_one_device() {
    let Some(g) = gpu() else { return };
    let staged = three_stage(0.25);
    let a = g.bake_staged(&staged, 64, 48).unwrap();
    let b = g.bake_staged(&staged, 64, 48).unwrap();
    assert_eq!(bits(&a), bits(&b));
}

#[test]
fn a_param_change_reuses_every_stage_pipeline() {
    if gpu().is_none() {
        return;
    }
    // The shared device's cache is the whole binary's, so this counts each
    // bake's own compiles (its cache misses), not the device's.
    let g = gpu().unwrap();
    let staged = three_stage(0.4);
    let (_, t) = g.bake_staged_timed(&staged, 40, 30).unwrap();
    let stages = staged.passes.len() as u32 + 1;
    assert_eq!(t.cache_hits + t.cache_misses, stages, "{t}");
    for k in [0.1, 0.7, -2.0] {
        let mut s = staged.clone();
        s.set_uniforms(&[k]);
        let (gb, t) = g.bake_staged_timed(&s, 40, 30).unwrap();
        assert_eq!((t.cache_hits, t.cache_misses), (stages, 0), "k = {k}: {t}");
        // And the new value is used, by the passes and by main.
        let cpu = isoline_cpu::bake_staged(&s, 40, 30);
        for (name, d) in max_diff(&cpu, &gb) {
            assert!(d <= 1e-4, "k = {k}: `{name}` differs by {d}");
        }
        assert_eq!(three_stage(k), s);
    }
}

#[test]
fn single_stage_bakes_exactly_as_before() {
    let Some(g) = gpu() else { return };
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let n = noise(&mut b, u, v, 5.0, 2.0);
    let p = b.finish(vec![out("n", Type::Float, vec![n, u, v])]);
    let staged = Staged::from(p.clone());
    assert_eq!(
        bits(&g.bake_staged(&staged, 45, 33).unwrap()),
        bits(&g.bake(&p, 45, 33).unwrap())
    );
}

#[test]
fn a_program_that_reads_passes_needs_its_stages() {
    let Some(g) = gpu() else { return };
    let staged = three_stage(0.4);
    let e = g.bake(&staged.main, 8, 8).unwrap_err().to_string();
    assert!(e.contains("bake_staged"), "{e}");
}

#[test]
fn a_pass_larger_than_the_device_allows_is_an_error() {
    let Some(g) = gpu() else { return };
    let mut b = Builder::new();
    let u = b.coord_u();
    let p = b.eval_pass(
        "huge",
        Type::Float,
        vec![u],
        Res::Fixed(1 << 20),
        Addr::Wrap,
    );
    let v = b.coord_v();
    let s = b.sample(p, 0, v, u);
    let staged = b.finish_staged(vec![out("s", Type::Float, vec![s])]);
    let e = g.bake_staged(&staged, 8, 8).unwrap_err().to_string();
    assert!(
        e.contains("pass `huge`") && e.contains("--backend cpu"),
        "{e}"
    );
}

#[test]
fn pixel_centres_of_a_pass_grid_match_the_cpu() {
    let Some(g) = gpu() else { return };
    // A pass storing its own uv, read back at texel centres of a same-size
    // fixed grid: checks the pass stage's coordinates and the texture write.
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let p = b.eval_pass("uv", Type::Vec2, vec![u, v], Res::Fixed(24), Addr::Clamp);
    let lu = b.read(p, 0, u, v, Res::Fixed(24));
    let lv = b.read(p, 1, u, v, Res::Fixed(24));
    let staged = b.finish_staged(vec![out("uv", Type::Vec2, vec![lu, lv])]);
    let gb = g.bake_staged(&staged, 24, 24).unwrap();
    for y in 0..24 {
        for x in 0..24 {
            let i = (y * 24 + x) as usize;
            assert!((gb.plane(0)[i] - pixel_center(x, 24)).abs() <= 1e-7);
            assert!((gb.plane(1)[i] - pixel_center(y, 24)).abs() <= 1e-7);
        }
    }
}

/// A chain of `n` passes, long enough to need several submissions: each
/// pass samples the one before at a warped coordinate and adds noise; every
/// fifth also reads the pass five back, and the grids alternate between
/// `auto` and fixed, one channel and three. Main samples the last two.
fn long_chain(n: usize) -> Staged {
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let k = b.param(0.3);
    let mut passes = Vec::new();
    for i in 0..n {
        let f = noise(&mut b, u, v, 2.0 + (i % 5) as f32, i as f32);
        let x = match passes.last() {
            Some(&p) => {
                let s = b.un(UnOp::Sin, v);
                let s = b.bin(BinOp::Mul, s, k);
                let wu = b.bin(BinOp::Add, u, s);
                let a = b.sample(p, 0, wu, v);
                let a = b.bin(BinOp::Mul, a, k);
                b.bin(BinOp::Add, a, f)
            }
            None => f,
        };
        let x = match i.checked_sub(5).map(|j| passes[j]) {
            Some(p) if i % 5 == 0 => {
                let back = b.sample(p, 0, v, u);
                b.bin(BinOp::Sub, x, back)
            }
            _ => x,
        };
        let (res, addr) = if i % 2 == 0 {
            (Res::Auto, Addr::Wrap)
        } else {
            (Res::Fixed(19 + i as u32), Addr::Clamp)
        };
        let p = if i % 3 == 0 {
            b.eval_pass(&format!("c{i}"), Type::Vec3, vec![x, u, x], res, addr)
        } else {
            b.eval_pass(&format!("c{i}"), Type::Float, vec![x], res, addr)
        };
        passes.push(p);
    }
    let (p, q) = (passes[n - 1], passes[n - 2]);
    let a = b.sample(p, 0, u, v);
    let c = b.sample(q, 0, v, u);
    b.finish_staged(vec![out("o", Type::Vec2, vec![a, c])])
}

#[test]
fn split_submissions_are_bit_identical_to_one() {
    let Some(g) = gpu() else { return };
    let staged = long_chain(40);
    assert_eq!(staged.validate(), Ok(()));
    assert_eq!(
        isoline_gpu::budget::submissions(40, isoline_gpu::budget::PASSES_PER_SUBMISSION).len(),
        3
    );
    let (w, h) = (45, 31);
    // The default: submissions of at most 16 passes.
    let split = g.bake_staged(&staged, w, h).unwrap();
    let one = gpu()
        .unwrap()
        .clone()
        .with_passes_per_submission(usize::MAX)
        .bake_staged(&staged, w, h)
        .unwrap();
    assert_eq!(bits(&split), bits(&one), "16 per submission");
    for n in [1, 3, 7] {
        let small = gpu().unwrap().clone().with_passes_per_submission(n);
        let b = small.bake_staged(&staged, w, h).unwrap();
        assert_eq!(bits(&b), bits(&one), "{n} per submission");
    }
    // And it is the right answer.
    assert_agree(g, &staged, w, h, 1e-3);
}

#[test]
fn a_bake_over_the_memory_budget_fails_before_it_starts() {
    let Some(shared) = gpu() else { return };
    let staged = three_stage(0.4);
    // At 512² the `auto` pass is 1 MiB and the output buffers 12 MiB.
    let g = shared.clone().with_memory_budget(2 << 20);
    // The budget is the handle's: the shared device's others keep theirs.
    assert_ne!(shared.memory_budget(), g.memory_budget());
    // The message is `budget::check`'s, which runs before anything is
    // compiled or allocated.
    let e = g.bake_staged(&staged, 512, 512).unwrap_err().to_string();
    assert!(e.contains("over the 2 MiB budget"), "{e}");
    assert!(e.contains("`n0` 512×512 r32float (1 MiB)"), "{e}");
    assert!(e.contains("ISOLINE_GPU_MEMORY_MIB"), "{e}");
    // Smaller, it fits.
    g.bake_staged(&staged, 64, 64).unwrap();
    assert!(g.memory_budget() == 2 << 20);
}

#[test]
fn bake_timing_is_filled_and_consistent() {
    use isoline_gpu::Submission;
    if gpu().is_none() {
        return;
    }
    // Banded, so the main stage takes several submissions.
    let g = gpu()
        .unwrap()
        .clone()
        .with_passes_per_submission(2)
        .with_max_binding(6 * 40 * 4 * 8);
    let staged = three_stage(0.4);
    let stages = staged.passes.len() as u32 + 1;
    let (w, h) = (40, 30);
    let check = |t: &isoline_gpu::BakeTiming| {
        assert!(t.parts() <= t.total, "{t}");
        assert!(t.compile <= t.pipeline, "{t}");
        assert_eq!(t.cache_hits + t.cache_misses, stages, "{t}");
        assert_eq!(t.gpu, t.submissions.iter().map(|s| s.gpu).sum(), "{t}");
        // Passes 0–1, pass 2, then bands of 8 rows.
        let subs: Vec<_> = t.submissions.iter().map(|s| s.submission.clone()).collect();
        assert_eq!(
            subs,
            vec![
                Submission::Passes(0..2),
                Submission::Passes(2..3),
                Submission::Band { y0: 0, rows: 8 },
                Submission::Band { y0: 8, rows: 8 },
                Submission::Band { y0: 16, rows: 8 },
                Submission::Band { y0: 24, rows: 6 },
            ]
        );
        assert!(t.total > std::time::Duration::ZERO);
        assert!(t.readback > std::time::Duration::ZERO, "{t}");
    };
    // The first bake compiles what the shared cache lacks (other tests may
    // have baked this program).
    let (first, t1) = g.bake_staged_timed(&staged, w, h).unwrap();
    check(&t1);
    assert!(
        t1.cache_misses == 0 || t1.compile > std::time::Duration::ZERO,
        "{t1}"
    );
    assert!(g.cached_pipelines() >= stages as usize);

    // The same program again, with another param: every stage is a hit.
    let mut s = staged.clone();
    s.set_uniforms(&[0.7]);
    let (_, t2) = g.bake_staged_timed(&s, w, h).unwrap();
    check(&t2);
    assert_eq!((t2.cache_hits, t2.cache_misses), (stages, 0), "{t2}");
    assert_eq!(t2.compile, std::time::Duration::ZERO);

    // Timing does not change the result.
    assert_eq!(bits(&first), bits(&g.bake_staged(&staged, w, h).unwrap()));
}

#[test]
fn single_stage_timing() {
    let Some(g) = gpu() else { return };
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    let n = noise(&mut b, u, v, 7.0, 4.0);
    let p = b.finish(vec![out("n", Type::Float, vec![n, v, u])]);
    let (baked, t) = g.bake_timed(&p, 33, 21).unwrap();
    assert_eq!(bits(&baked), bits(&g.bake(&p, 33, 21).unwrap()));
    assert_eq!(t.cache_hits + t.cache_misses, 1, "{t}");
    assert_eq!(t.submissions.len(), 1, "{t}");
    assert!(t.parts() <= t.total, "{t}");
    let (_, again) = g.bake_timed(&p, 33, 21).unwrap();
    assert_eq!((again.cache_hits, again.cache_misses), (1, 0), "{again}");
}

#[test]
fn info_names_adapter_and_backend() {
    let Some(g) = gpu() else { return };
    let info = g.info();
    assert!(!info.adapter.is_empty());
    assert!(
        ["Vulkan", "DX12", "Metal", "GL", "WebGPU", "Noop"].contains(&info.backend),
        "{info:?}"
    );
    assert_eq!(info.software, info.device_type == "cpu");
    assert_eq!(info.software, g.is_software());
}

/// Bakes from several threads run at once on the shared device (#131), and
/// each gets the same bits as the same bake alone.
#[test]
fn concurrent_bakes_on_the_shared_device_agree() {
    let Some(g) = gpu() else { return };
    let params = [0.1, 0.4, 0.7, -1.0, 2.5, 0.0];
    let alone: Vec<Vec<u32>> = params
        .iter()
        .map(|&k| bits(&g.bake_staged(&three_stage(k), 48, 40).unwrap()))
        .collect();
    let together: Vec<Vec<u32>> = std::thread::scope(|s| {
        let handles: Vec<_> = params
            .iter()
            .map(|&k| {
                let g = Gpu::shared().unwrap();
                s.spawn(move || bits(&g.bake_staged(&three_stage(k), 48, 40).unwrap()))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(alone, together);
}
