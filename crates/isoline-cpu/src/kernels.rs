//! The operator kernels on the CPU (docs/design/passes.md): the separable
//! blur, the two stages of the exact distance transform, and the passes of
//! thermal and hydraulic erosion (per texel in [`isoline_core::erosion`]). The shared
//! definitions (weights, constants, the column algorithm) are in
//! [`isoline_core::kernel`]; `isoline-gpu` runs the same arithmetic in WGSL.
//!
//! Each output texel is computed by one closure in a fixed order (taps from
//! `−m` to `m`), and rayon splits the work by rows or columns, never a sum,
//! so the result does not depend on the thread count.

use isoline_core::erosion;
use isoline_core::kernel::{
    EDT_FAR, EDT_NONE_SQ, blur_px, blur_weights, edt_inside, edt_line, edt_shift,
};
use isoline_core::{Axis, BlurKind, HydraulicStage, Texture, ThermalStage};
use rayon::prelude::*;

/// One direction of a blur of `src` by `radius` (uv): every channel, on the
/// grid and with the addressing of `src`.
pub fn blur(src: &Texture, axis: Axis, kind: BlurKind, radius: f32) -> Vec<f32> {
    let (w, h) = (src.width as usize, src.height as usize);
    let n = match axis {
        Axis::X => src.width,
        Axis::Y => src.height,
    };
    let weights = blur_weights(kind, blur_px(radius, n));
    let m = weights.len() as i64 - 1;
    let mut out = vec![0f32; src.channels * w * h];
    for c in 0..src.channels {
        let plane = src.plane(c);
        let dst = &mut out[c * w * h..(c + 1) * w * h];
        dst.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            match axis {
                Axis::X => {
                    // The row with its addressed neighbours: ext[i] is x = i − m.
                    let ext: Vec<f32> = (-m..w as i64 + m)
                        .map(|i| plane[y * w + src.addr.index(i, src.width)])
                        .collect();
                    for (x, o) in row.iter_mut().enumerate() {
                        let mut acc = 0f32;
                        for k in -m..=m {
                            acc += weights[k.unsigned_abs() as usize]
                                * ext[(x as i64 + k + m) as usize];
                        }
                        *o = acc;
                    }
                }
                Axis::Y => {
                    row.fill(0.0);
                    for k in -m..=m {
                        let wk = weights[k.unsigned_abs() as usize];
                        let yy = src.addr.index(y as i64 + k, src.height);
                        let line = &plane[yy * w..(yy + 1) * w];
                        for (o, &t) in row.iter_mut().zip(line) {
                            *o += wk * t;
                        }
                    }
                }
            }
        });
    }
    out
}

/// The distance transform's column stage over the one-channel mask `src`
/// ([`edt_line`] on every column).
pub fn edt_columns(src: &Texture, threshold: f32) -> Vec<f32> {
    let (w, h) = (src.width as usize, src.height as usize);
    let plane = src.plane(0);
    let wrap = src.addr == isoline_core::Addr::Wrap;
    let cols: Vec<Vec<f32>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let inside: Vec<bool> = (0..h)
                .map(|y| edt_inside(plane[y * w + x], threshold))
                .collect();
            let mut col = vec![0f32; h];
            edt_line(&inside, wrap, &mut col);
            col
        })
        .collect();
    let mut out = vec![0f32; w * h];
    for (x, col) in cols.iter().enumerate() {
        for (y, &d) in col.iter().enumerate() {
            out[y * w + x] = d;
        }
    }
    out
}

/// The distance transform's row stage over the column stage `cols`: the
/// signed distance in uv to the nearest texel of the other class, shifted
/// by [`edt_shift`], negative inside; `±EDT_FAR` when there is none.
pub fn edt_rows(cols: &Texture) -> Vec<f32> {
    let (w, h) = (cols.width as usize, cols.height as usize);
    let plane = cols.plane(0);
    let wrap = cols.addr == isoline_core::Addr::Wrap;
    let sx = 1.0 / cols.width as f32;
    let sy = 1.0 / cols.height as f32;
    let shift = edt_shift(cols.width, cols.height);
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let line = &plane[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            *o = edt_texel(line, x, wrap, sx, sy, shift);
        }
    });
    out
}

/// One texel of [`edt_rows`]: `line` is its row of the column stage.
#[inline]
fn edt_texel(line: &[f32], x: usize, wrap: bool, sx: f32, sy: f32, shift: f32) -> f32 {
    let w = line.len();
    let inside = line[x] < 0.0;
    // The vertical distance (uv) from (x', y) to the other class in column x'.
    let other = |g: f32| -> f32 {
        if (g < 0.0) != inside {
            0.0
        } else {
            g.abs() * sy
        }
    };
    let a = other(line[x]);
    let mut best = a * a;
    let mut k = 1usize;
    loop {
        if wrap && 2 * k > w {
            break;
        }
        if !wrap && k > x && x + k >= w {
            break;
        }
        let kx = k as f32 * sx;
        let kk = kx * kx;
        if kk >= best {
            break;
        }
        let (left, right) = if wrap {
            (Some((x + w - k) % w), Some((x + k) % w))
        } else {
            ((k <= x).then(|| x - k), (x + k < w).then_some(x + k))
        };
        for i in [left, right].into_iter().flatten() {
            let a = other(line[i]);
            let c = kk + a * a;
            if c < best {
                best = c;
            }
        }
        k += 1;
    }
    let d = if best > EDT_NONE_SQ {
        EDT_FAR
    } else {
        best.sqrt() - shift
    };
    if inside { -d } else { d }
}

/// Run `f` at every texel of a `w × h` grid, one row per rayon task, and
/// store its `C` values as channel-major planes.
fn per_texel<const C: usize>(w: u32, h: u32, f: impl Fn(i64, i64) -> [f32; C] + Sync) -> Vec<f32> {
    let (w, h) = (w as usize, h as usize);
    let rows: Vec<Vec<[f32; C]>> = (0..h)
        .into_par_iter()
        .map(|y| (0..w).map(|x| f(x as i64, y as i64)).collect())
        .collect();
    let plane = w * h;
    let mut out = vec![0f32; C * plane];
    for (y, row) in rows.iter().enumerate() {
        for (x, t) in row.iter().enumerate() {
            for (c, &v) in t.iter().enumerate() {
                out[c * plane + y * w + x] = v;
            }
        }
    }
    out
}

/// One pass of a thermal erosion step ([`erosion::thermal_outflow`] or
/// [`erosion::thermal_apply`]) over `src`.
pub fn thermal(src: &Texture, stage: ThermalStage, p: &erosion::Thermal) -> Vec<f32> {
    match stage {
        ThermalStage::Outflow => per_texel(src.width, src.height, |x, y| {
            erosion::thermal_outflow(src, x, y, p)
        }),
        ThermalStage::Apply => per_texel(src.width, src.height, |x, y| {
            [erosion::thermal_apply(src, x, y, p)]
        }),
    }
}

/// One pass of hydraulic erosion step `step` over the state and flux
/// textures (see [`isoline_core::PassKind::Hydraulic`]).
pub fn hydraulic(
    stage: HydraulicStage,
    state: &Texture,
    flux: Option<&Texture>,
    step: u32,
    p: &erosion::Hydraulic,
) -> Vec<f32> {
    let (w, h) = (state.width, state.height);
    match (stage, flux) {
        (HydraulicStage::Flux, _) => per_texel(w, h, |x, y| {
            erosion::hydraulic_flux(state, flux, x, y, step, p)
        }),
        (HydraulicStage::Erode, Some(f)) => per_texel(w, h, |x, y| {
            erosion::hydraulic_erode(state, f, x, y, step, p)
        }),
        (HydraulicStage::Advect, Some(f)) => {
            per_texel(w, h, |x, y| erosion::hydraulic_advect(state, f, x, y, p))
        }
        (_, None) => panic!("a hydraulic {} pass needs the flux", stage.name()),
    }
}
