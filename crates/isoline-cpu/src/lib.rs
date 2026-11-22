//! The CPU reference backend.
//!
//! Evaluates a [`Program`] over batches of [`LANES`] pixels: every register is
//! a `[f32; LANES]` array and every op is a tight loop over lanes. Rows are
//! distributed across threads with rayon; each pixel's result depends only on
//! its coordinate, so output is bit-identical regardless of thread count.
//! All scalar semantics come from `isoline_core::scalar` (libm-based), so the
//! result is also identical across platforms.

use isoline_core::ir::MAX_INTRINSIC_ARGS;
use isoline_core::{Baked, Op, Program, pixel_center, scalar};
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

    /// Evaluate every op for the given lane coordinates.
    fn run(&mut self, p: &Program, u: &Lanes, v: &Lanes) {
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
pub fn bake(program: &Program, width: u32, height: u32) -> Baked {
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
                    regs.run(program, &u, &v);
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
        regs.run(program, &u, &v);
        out.extend(
            (0..chunk.len()).map(|l| channels.iter().map(|&r| regs.r[r as usize][l]).collect()),
        );
    }
    out
}

/// Tileability check: the largest difference, per output, between the field
/// at a border pixel centre and the same point shifted by one period
/// (`u + 1` / `v + 1`). Zero (up to rounding) for a correctly tiling graph.
pub fn seam_error(program: &Program, width: u32, height: u32) -> Vec<(String, f32)> {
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
    let ea = eval_points(program, &a);
    let eb = eval_points(program, &b);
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
}
