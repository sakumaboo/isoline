//! The CPU reference backend.
//!
//! Evaluates a [`Program`] over batches of [`LANES`] pixels: every register is
//! a `[f32; LANES]` array and every op is a tight loop over lanes. Rows are
//! distributed across threads with rayon; each pixel's result depends only on
//! its coordinate, so output is bit-identical regardless of thread count.
//! All scalar semantics come from `isoline_core::scalar` (libm-based), so the
//! result is also identical across platforms.
//!
//! **Stages** (docs/design/passes.md). [`bake_staged`] runs a [`Staged`]
//! program's passes in order, each into a whole-grid [`Texture`] through the
//! same banded evaluator, with a barrier between stages, then the final
//! stage. Each texture is freed after the last stage that reads it. Sampling
//! is [`Texture::sample`] / [`Texture::load`], so it is as deterministic as
//! every other op. A program without passes bakes exactly as [`bake`].
//! An image input (`image()`, docs/design/compiler.md) is a pass whose texture
//! is the decoded image itself, so it is sampled by the same code. Operator
//! passes (`blur`, `distance_transform`, the erosion steps, docs/design/passes.md) run the
//! kernels of [`kernels`] over the textures of the passes they read.

pub mod kernels;

use isoline_core::ir::{MAX_INTRINSIC_ARGS, pass_texture};
use isoline_core::stages::{self, NoHooks, Progress, StageHooks};
use isoline_core::{Baked, Op, PassKind, Program, Staged, Texture, pixel_center, scalar};
use rayon::prelude::*;

pub const LANES: usize = 64;

type Lanes = [f32; LANES];

/// Per-thread register file with constants and uniform slots pre-filled.
struct Regs {
    r: Vec<Lanes>,
}

impl Regs {
    fn new(p: &Program) -> Regs {
        let mut r = vec![[0.0; LANES]; p.ops.len()];
        for (i, op) in p.ops.iter().enumerate() {
            match op {
                Op::Const(c) => r[i] = [*c; LANES],
                Op::Param(k) => r[i] = [p.uniforms[*k as usize]; LANES],
                _ => {}
            }
        }
        Regs { r }
    }

    /// Evaluate every op for the given lane coordinates; `passes[k]` is the
    /// texture of pass `k`.
    fn run(&mut self, p: &Program, u: &Lanes, v: &Lanes, passes: &[Option<&Texture>]) {
        for (i, op) in p.ops.iter().enumerate() {
            let (lo, hi) = self.r.split_at_mut(i);
            let dst = &mut hi[0];
            match *op {
                Op::Const(_) | Op::Param(_) => {}
                Op::CoordU => *dst = *u,
                Op::CoordV => *dst = *v,
                Op::Un(o, a) => {
                    let a = &lo[a as usize];
                    for l in 0..LANES {
                        dst[l] = scalar::un(o, a[l]);
                    }
                }
                Op::Bin(o, a, b) => {
                    let (a, b) = (&lo[a as usize], &lo[b as usize]);
                    for l in 0..LANES {
                        dst[l] = scalar::bin(o, a[l], b[l]);
                    }
                }
                Op::Tern(o, a, b, c) => {
                    let (a, b, c) = (&lo[a as usize], &lo[b as usize], &lo[c as usize]);
                    for l in 0..LANES {
                        dst[l] = scalar::tern(o, a[l], b[l], c[l]);
                    }
                }
                Op::Intr(f, args) => {
                    let n = f.arity();
                    let mut x = [0f32; MAX_INTRINSIC_ARGS];
                    for l in 0..LANES {
                        for k in 0..n {
                            x[k] = lo[args[k] as usize][l];
                        }
                        dst[l] = f.eval(&x);
                    }
                }
                Op::Sample {
                    pass,
                    chan,
                    u: su,
                    v: sv,
                } => {
                    let t = pass_texture(passes, pass);
                    let (su, sv) = (&lo[su as usize], &lo[sv as usize]);
                    for l in 0..LANES {
                        dst[l] = t.sample(chan as usize, su[l], sv[l]);
                    }
                }
                Op::Load { pass, chan } => {
                    let t = pass_texture(passes, pass);
                    for l in 0..LANES {
                        dst[l] = t.load(chan as usize, u[l], v[l]);
                    }
                }
            }
        }
    }
}

fn channel_regs(program: &Program) -> Vec<u32> {
    program
        .outputs
        .iter()
        .flat_map(|o| o.regs.iter().copied())
        .collect()
}

/// Bake `program` at `width × height` on all available threads.
///
/// # Panics
/// If the program reads a pass; use [`bake_staged`].
pub fn bake(program: &Program, width: u32, height: u32) -> Baked {
    bake_with(program, width, height, &[])
}

/// [`bake`] for a program that reads passes: `passes[k]` is the texture of
/// pass `k` (`None` for a pass it does not read).
pub fn bake_with(program: &Program, width: u32, height: u32, passes: &[Option<&Texture>]) -> Baked {
    let mut out = Baked::new(program, width, height);
    let channels = channel_regs(program);
    let nc = channels.len();
    if nc == 0 || width == 0 || height == 0 {
        return out;
    }
    let w = width as usize;
    // Each row produces `nc * w` floats (channel-major within the row).
    let rows: Vec<Vec<f32>> = (0..height)
        .into_par_iter()
        .map_init(
            || Regs::new(program),
            |regs, y| {
                let mut row = vec![0f32; nc * w];
                let v = [pixel_center(y, height); LANES];
                let mut u = [0f32; LANES];
                for x0 in (0..w).step_by(LANES) {
                    let n = LANES.min(w - x0);
                    for (l, slot) in u.iter_mut().enumerate() {
                        // Lanes past the end of the row repeat the last pixel.
                        let x = (x0 + l.min(n - 1)) as u32;
                        *slot = pixel_center(x, width);
                    }
                    regs.run(program, &u, &v, passes);
                    for (c, &reg) in channels.iter().enumerate() {
                        row[c * w + x0..c * w + x0 + n].copy_from_slice(&regs.r[reg as usize][..n]);
                    }
                }
                row
            },
        )
        .collect();
    let plane = w * height as usize;
    for (y, row) in rows.iter().enumerate() {
        for c in 0..nc {
            out.data[c * plane + y * w..c * plane + (y + 1) * w]
                .copy_from_slice(&row[c * w..(c + 1) * w]);
        }
    }
    out
}

/// Evaluate every output at arbitrary coordinates. Returns, per point, the
/// output channels concatenated in output order.
pub fn eval_points(program: &Program, points: &[(f32, f32)]) -> Vec<Vec<f32>> {
    eval_points_with(program, points, &[])
}

/// [`eval_points`] for a program that reads passes (see [`bake_with`]).
pub fn eval_points_with(
    program: &Program,
    points: &[(f32, f32)],
    passes: &[Option<&Texture>],
) -> Vec<Vec<f32>> {
    let channels = channel_regs(program);
    let mut regs = Regs::new(program);
    let mut out = Vec::with_capacity(points.len());
    for chunk in points.chunks(LANES) {
        let mut u = [chunk[0].0; LANES];
        let mut v = [chunk[0].1; LANES];
        for (l, &(pu, pv)) in chunk.iter().enumerate() {
            u[l] = pu;
            v[l] = pv;
        }
        regs.run(program, &u, &v, passes);
        out.extend(
            (0..chunk.len()).map(|l| channels.iter().map(|&r| regs.r[r as usize][l]).collect()),
        );
    }
    out
}

/// Bake pass `k` of `staged` for a bake of `width × height` (non-zero),
/// given the textures of the passes before it.
fn bake_pass(
    staged: &Staged,
    k: usize,
    width: u32,
    height: u32,
    passes: &[Option<&Texture>],
) -> Texture {
    let pass = &staged.passes[k];
    let (w, h) = pass.res.size(width, height);
    let uniforms = &staged.main.uniforms;
    let data = match &pass.kind {
        PassKind::Eval(program) => bake_with(program, w, h, passes).data,
        // An image input is its decoded planes, shared, not copied.
        PassKind::Image(image) => return image.texture(pass.addr),
        &PassKind::Blur {
            src,
            axis,
            kind,
            radius,
        } => kernels::blur(
            pass_texture(passes, src),
            axis,
            kind,
            radius.value(uniforms),
        ),
        &PassKind::EdtColumns { src, threshold } => {
            kernels::edt_columns(pass_texture(passes, src), threshold.value(uniforms))
        }
        &PassKind::EdtRows { src } => kernels::edt_rows(pass_texture(passes, src)),
        PassKind::Thermal { src, stage, args } => kernels::thermal(
            pass_texture(passes, *src),
            *stage,
            &args.constants(uniforms, w, h),
        ),
        PassKind::Hydraulic {
            stage,
            state,
            flux,
            step,
            args,
        } => kernels::hydraulic(
            *stage,
            pass_texture(passes, *state),
            flux.map(|f| pass_texture(passes, f)),
            *step,
            &args.constants(uniforms, w, h),
        ),
    };
    Texture::new(w, h, pass.channels as usize, pass.addr, data)
}

fn validated(staged: &Staged) {
    if let Err(e) = staged.validate() {
        panic!("invalid staged program: {e}");
    }
}

/// Bake a staged program at `width × height` (the size of the final stage
/// and of every `auto` pass). Stages run in order; each pass's texture is
/// freed after its last reader, so peak memory is the largest live set.
/// Bit-identical across machines and thread counts, like [`bake`], which
/// this is for a program without passes.
///
/// # Panics
/// If `staged` is invalid ([`Staged::validate`]).
pub fn bake_staged(staged: &Staged, width: u32, height: u32) -> Baked {
    bake_staged_with(staged, width, height, &mut NoHooks).expect("NoHooks never stops a bake")
}

/// [`bake_staged`] with the caller in the loop (docs/design/passes.md):
/// passes that `hooks` kept are reused, and the passes only they read are
/// not run ([`isoline_core::stages::plan`]); each computed pass is handed to
/// `hooks`; and `hooks` can stop the bake before each pass and before the
/// output stage, which returns `None`. A pass is never stopped half-way.
///
/// # Panics
/// If `staged` is invalid ([`Staged::validate`]).
pub fn bake_staged_with(
    staged: &Staged,
    width: u32,
    height: u32,
    hooks: &mut dyn StageHooks<Texture>,
) -> Option<Baked> {
    if staged.is_single() {
        return Some(bake(&staged.main, width, height));
    }
    validated(staged);
    if width == 0 || height == 0 || staged.main.channel_count() == 0 {
        return Some(Baked::new(&staged.main, width, height));
    }
    let n = staged.passes.len();
    let mut textures: Vec<Option<Texture>> = (0..n).map(|k| hooks.cached(k)).collect();
    let have: Vec<bool> = textures.iter().map(Option::is_some).collect();
    let plan = stages::plan(staged, &have);
    for (t, &reuse) in textures.iter_mut().zip(&plan.reuse) {
        if !reuse {
            *t = None;
        }
    }
    let total = plan.runs();
    let mut done = 0;
    for k in (0..n).filter(|&k| plan.run[k]) {
        let progress = Progress {
            done,
            total,
            next: Some(&staged.passes[k].name),
        };
        if !hooks.proceed(progress) {
            return None;
        }
        let views: Vec<Option<&Texture>> = textures.iter().map(Option::as_ref).collect();
        let t = bake_pass(staged, k, width, height, &views);
        hooks.computed(k, &t);
        textures[k] = Some(t);
        done += 1;
        free_dead(&mut textures, &plan.last, k);
    }
    let progress = Progress {
        done,
        total,
        next: None,
    };
    if !hooks.proceed(progress) {
        return None;
    }
    let views: Vec<Option<&Texture>> = textures.iter().map(Option::as_ref).collect();
    Some(bake_with(&staged.main, width, height, &views))
}

/// Free the textures whose last reader is stage `stage`.
fn free_dead(textures: &mut [Option<Texture>], last: &[usize], stage: usize) {
    for (t, &l) in textures.iter_mut().zip(last) {
        if l == stage {
            *t = None;
        }
    }
}

/// Bake every pass of `staged` for a bake of `width × height` (non-zero)
/// and keep them all: for tooling, tests and callers that read the final
/// stage at arbitrary points ([`eval_points_with`]).
pub fn bake_passes(staged: &Staged, width: u32, height: u32) -> Vec<Texture> {
    validated(staged);
    let mut textures: Vec<Texture> = Vec::with_capacity(staged.passes.len());
    for k in 0..staged.passes.len() {
        let views: Vec<Option<&Texture>> = textures.iter().map(Some).collect();
        let t = bake_pass(staged, k, width, height, &views);
        textures.push(t);
    }
    textures
}

/// Tileability check: the largest difference, per output, between the field
/// at a border pixel centre and the same point shifted by one period
/// (`u + 1` / `v + 1`). Zero (up to rounding) for a correctly tiling graph.
pub fn seam_error(program: &Program, width: u32, height: u32) -> Vec<(String, f32)> {
    seam_error_with(program, width, height, &[])
}

/// [`seam_error`] for a staged program: its passes are baked for a
/// `width × height` bake, then the final stage is checked.
pub fn seam_error_staged(staged: &Staged, width: u32, height: u32) -> Vec<(String, f32)> {
    let textures = bake_passes(staged, width, height);
    let views: Vec<Option<&Texture>> = textures.iter().map(Some).collect();
    seam_error_with(&staged.main, width, height, &views)
}

fn seam_error_with(
    program: &Program,
    width: u32,
    height: u32,
    passes: &[Option<&Texture>],
) -> Vec<(String, f32)> {
    let mut a = Vec::new();
    let mut b = Vec::new();
    for y in 0..height {
        let v = pixel_center(y, height);
        for u in [pixel_center(0, width), pixel_center(width - 1, width)] {
            a.push((u, v));
            b.push((u + 1.0, v));
        }
    }
    for x in 0..width {
        let u = pixel_center(x, width);
        for v in [pixel_center(0, height), pixel_center(height - 1, height)] {
            a.push((u, v));
            b.push((u, v + 1.0));
        }
    }
    let ea = eval_points_with(program, &a, passes);
    let eb = eval_points_with(program, &b, passes);
    let mut first = 0;
    program
        .outputs
        .iter()
        .map(|o| {
            let n = o.regs.len();
            let mut m = 0f32;
            for (pa, pb) in ea.iter().zip(&eb) {
                for c in first..first + n {
                    let d = (pa[c] - pb[c]).abs();
                    if d.is_nan() {
                        m = f32::INFINITY;
                    } else if d > m {
                        m = d;
                    }
                }
            }
            first += n;
            (o.name.clone(), m)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_lang::{Options, compile};

    fn program(src: &str, size: u32) -> Program {
        let c = compile(
            src,
            &Options {
                width: size,
                height: size,
                ..Options::default()
            },
        );
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        c.program.unwrap()
    }

    #[test]
    fn matches_scalar_evaluation() {
        let p = program(
            "out a = fbm(uv, freq=4) * uv.x\nout b = vec2(uv.y, perlin(uv))",
            37,
        );
        let baked = bake(&p, 37, 19);
        for (x, y) in [(0, 0), (36, 18), (5, 7), (33, 2)] {
            let (u, v) = (pixel_center(x, 37), pixel_center(y, 19));
            let expect: Vec<f32> = p.eval_at(u, v).concat();
            let i = (y * 37 + x) as usize;
            let got: Vec<f32> = (0..3).map(|c| baked.plane(c)[i]).collect();
            assert_eq!(expect, got);
        }
    }

    #[test]
    fn thread_count_does_not_change_output() {
        let p = program(
            "out a = ridged(uv, freq=3, octaves=4)\nout n = normal_from_height(worley(uv))",
            70,
        );
        let pool = |n| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .unwrap()
        };
        let one = pool(1).install(|| bake(&p, 70, 70));
        let many = pool(7).install(|| bake(&p, 70, 70));
        let bits = |b: &Baked| b.data.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&one), bits(&many));
    }

    #[test]
    fn seams() {
        let p = program("out a = fbm(uv, freq=5)\nout b = uv.x", 64);
        let e = seam_error(&p, 64, 64);
        assert!(e[0].1 < 1e-5, "{e:?}");
        assert!(e[1].1 > 0.9, "uv.x does not tile: {e:?}");
    }

    // ---- stages ----------------------------------------------------------

    use isoline_core::{Addr, BinOp, Builder, Intrinsic, Output, Res, Type, UnOp};

    fn bits(b: &Baked) -> Vec<u32> {
        b.data.iter().map(|f| f.to_bits()).collect()
    }

    fn pool(n: usize) -> rayon::ThreadPool {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
    }

    /// Tileable value noise at frequency 4 (lattice wrapped every 4 cells).
    fn noise(b: &mut Builder, u: u32, v: u32) -> u32 {
        let f = b.constant(4.0);
        let x = b.bin(BinOp::Mul, u, f);
        let y = b.bin(BinOp::Mul, v, f);
        let seed = b.constant(3.0);
        b.intr(Intrinsic::Value, &[x, y, f, f, seed])
    }

    fn out(name: &str, ty: Type, regs: Vec<u32>) -> Output {
        Output {
            name: name.into(),
            ty,
            regs,
        }
    }

    #[test]
    fn single_stage_bakes_exactly_as_before() {
        let p = program(
            "out a = ridged(uv, freq=3, octaves=4)\nout n = normal_from_height(worley(uv))",
            45,
        );
        let staged = Staged::from(p.clone());
        assert_eq!(bits(&bake_staged(&staged, 45, 33)), bits(&bake(&p, 45, 33)));
        assert_eq!(seam_error_staged(&staged, 45, 33), seam_error(&p, 45, 33));
    }

    /// The issue's hand-built two-stage IR: pass 0 is noise on a fixed 32²
    /// wrapped grid; the outputs sample it bilinearly at a warped coordinate
    /// and at `uv`, and also read the noise directly.
    fn two_stage() -> Staged {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let n = noise(&mut b, u, v);
        let p = b.eval_pass("n", Type::Float, vec![n], Res::Fixed(32), Addr::Wrap);
        let s = b.read(p, 0, u, v, Res::Auto);
        let k = b.constant(0.3);
        let w = b.un(UnOp::Sin, v);
        let w = b.bin(BinOp::Mul, w, k);
        let q = b.bin(BinOp::Add, u, w);
        let warped = b.sample(p, 0, q, v);
        b.finish_staged(vec![
            out("s", Type::Float, vec![s]),
            out("warped", Type::Float, vec![warped]),
            out("direct", Type::Float, vec![n]),
        ])
    }

    #[test]
    fn two_stage_bake_matches_the_reference() {
        let staged = two_stage();
        assert_eq!(staged.validate(), Ok(()));
        // The pass is not aligned with a 50×30 bake, so `s` is a sample.
        assert!(matches!(
            staged.main.ops.iter().find(|o| o.pass().is_some()),
            Some(Op::Sample { .. })
        ));
        let (w, h) = (50, 30);
        let baked = bake_staged(&staged, w, h);

        // Reference: bake the pass's program alone, wrap it in a texture,
        // and evaluate the outputs point by point.
        let PassKind::Eval(pp) = &staged.passes[0].kind else {
            panic!("an eval pass")
        };
        let pass = bake(pp, 32, 32);
        let tex = Texture::new(32, 32, 1, Addr::Wrap, pass.data.clone());
        assert_eq!(bake_passes(&staged, w, h), vec![tex.clone()]);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (pixel_center(x, w), pixel_center(y, h));
                let expect = staged.main.eval_at_with(u, v, &[Some(&tex)]).concat();
                let i = (y * w + x) as usize;
                let got: Vec<f32> = (0..3).map(|c| baked.plane(c)[i]).collect();
                assert_eq!(
                    expect.iter().map(|f| f.to_bits()).collect::<Vec<_>>(),
                    got.iter().map(|f| f.to_bits()).collect::<Vec<_>>(),
                    "pixel ({x}, {y})"
                );
                assert_eq!(got[0], tex.sample(0, u, v));
            }
        }
        // Sampling a 32² grid of the noise approximates the noise itself.
        let max = (0..(w * h) as usize)
            .map(|i| (baked.plane(0)[i] - baked.plane(2)[i]).abs())
            .fold(0f32, f32::max);
        assert!(max < 0.1, "sampled noise is far from the noise: {max}");
    }

    #[test]
    fn aligned_reads_are_exact() {
        // An `auto` pass read at `uv` by the outputs is a `Load` and gives
        // back the pass's own values bit for bit, at any size.
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let n = noise(&mut b, u, v);
        let p = b.eval_pass("n", Type::Float, vec![n], Res::Auto, Addr::Wrap);
        let l = b.read(p, 0, u, v, Res::Auto);
        let staged = b.finish_staged(vec![out("l", Type::Float, vec![l])]);
        assert!(staged.main.ops.contains(&Op::Load { pass: 0, chan: 0 }));
        let PassKind::Eval(pp) = &staged.passes[0].kind else {
            panic!("an eval pass")
        };
        for (w, h) in [(37, 19), (64, 64), (100, 3), (1, 1)] {
            assert_eq!(
                bits(&bake_staged(&staged, w, h)),
                bits(&bake(pp, w, h)),
                "{w}×{h}"
            );
        }
    }

    /// Three stages with a vec3 pass, clamp addressing and a pass that reads
    /// a pass: `p0 = noise` (auto, wrap), `p1 = (p0 sampled at 2·uv, u, v)`
    /// (24², clamp), outputs read both.
    fn three_stage() -> Staged {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let n = noise(&mut b, u, v);
        let p0 = b.eval_pass("n", Type::Float, vec![n], Res::Auto, Addr::Wrap);
        let two = b.constant(2.0);
        let (u2, v2) = (b.bin(BinOp::Mul, u, two), b.bin(BinOp::Mul, v, two));
        let s = b.read(p0, 0, u2, v2, Res::Fixed(24));
        let p1 = b.eval_pass(
            "rgb",
            Type::Vec3,
            vec![s, u, v],
            Res::Fixed(24),
            Addr::Clamp,
        );
        let c: Vec<u32> = (0..3).map(|k| b.read(p1, k, u, v, Res::Auto)).collect();
        let l = b.read(p0, 0, u, v, Res::Auto);
        b.finish_staged(vec![out("c", Type::Color, vec![c[0], c[1], c[2], l])])
    }

    #[test]
    fn three_stages_match_the_reference() {
        let staged = three_stage();
        assert_eq!(staged.validate(), Ok(()));
        assert_eq!(staged.last_use(), vec![2, 2]);
        let (w, h) = (40, 28);
        let baked = bake_staged(&staged, w, h);
        let textures = bake_passes(&staged, w, h);
        assert_eq!((textures[0].width, textures[0].height), (40, 28));
        assert_eq!((textures[1].width, textures[1].channels), (24, 3));
        // The middle channel of the vec3 pass is its own `u`: exact at texel
        // centres, and clamped (not wrapped) past the edge.
        assert_eq!(textures[1].texel(1, 5, 0), pixel_center(5, 24));
        assert_eq!(textures[1].sample(1, 0.0, 0.5), pixel_center(0, 24));
        let views: Vec<Option<&Texture>> = textures.iter().map(Some).collect();
        let pts: Vec<(f32, f32)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (pixel_center(x, w), pixel_center(y, h))))
            .collect();
        let expect = eval_points_with(&staged.main, &pts, &views);
        for (i, e) in expect.iter().enumerate() {
            for (c, &want) in e.iter().enumerate() {
                assert_eq!(
                    baked.plane(c)[i].to_bits(),
                    want.to_bits(),
                    "pixel {i} chan {c}"
                );
            }
        }
    }

    #[test]
    fn stages_are_deterministic_across_thread_counts() {
        for staged in [two_stage(), three_stage()] {
            let one = pool(1).install(|| bake_staged(&staged, 61, 47));
            let many = pool(7).install(|| bake_staged(&staged, 61, 47));
            assert_eq!(bits(&one), bits(&many));
        }
    }

    #[test]
    fn wrapped_passes_tile() {
        // Wrapped pass of tileable noise, sampled off-grid and loaded on-grid:
        // the outputs tile (up to the rounding of `u + 1`).
        let staged = two_stage().select_outputs(&["s"]);
        assert_eq!(staged.passes.len(), 1);
        let e = seam_error_staged(&staged, 48, 48);
        assert!(e[0].1 < 1e-5, "{e:?}");
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let n = noise(&mut b, u, v);
        let p = b.eval_pass("n", Type::Float, vec![n], Res::Auto, Addr::Wrap);
        let l = b.read(p, 0, u, v, Res::Auto);
        let staged = b.finish_staged(vec![out("l", Type::Float, vec![l])]);
        let e = seam_error_staged(&staged, 48, 48);
        assert_eq!(e[0].1, 0.0, "{e:?}");
    }

    #[test]
    fn empty_bakes() {
        let staged = two_stage();
        let b = bake_staged(&staged, 0, 5);
        assert!(b.data.is_empty());
        assert_eq!(b.outputs.len(), 3);
    }
}
