//! Shared definitions of the operator kernels (docs/design/passes.md): the
//! separable blur and the exact Euclidean distance transform.
//!
//! The kernels themselves are written twice, in Rust (`isoline-cpu`) and in
//! WGSL (`isoline-gpu`), like the noise intrinsics. What both need to agree
//! on lives here: the blur's tap weights (computed once on the host and
//! uploaded, docs/design/passes.md), the radius cap, and the distance transform's constants.
//!
//! **Blur.** A pass of `n` texels along the blur's axis blurs over
//! `r_px = radius · n` texels ([`blur_px`]). Taps are summed from `−m` to `m`
//! in that order, each texel read with the pass's addressing, with the weights
//! of [`blur_weights`]: `weights[|k|]`. The last tap carries the fractional
//! part of `r_px`, so the result varies continuously with the radius.
//!
//! **Distance transform.** Two stages. The column stage stores, for every
//! texel, the distance in texels to the nearest texel of the *other* class
//! (inside is `mask ≥ threshold`) in its column, negative for inside texels
//! and [`EDT_NONE`] in magnitude when the column has no such texel. The row
//! stage finds, for each texel, the nearest texel of the other class in the
//! whole grid, `min over x' of (Δx/W)² + (a(x')/H)²` where `a(x')` is that
//! column's vertical distance (0 when `(x', y)` itself is of the other class),
//! by searching outwards from `x` until `(k/W)²` exceeds the best candidate:
//! an exact Euclidean distance, in uv, without scratch memory and gather-only.
//! The result is shifted by [`edt_shift`] so the zero level lies on the texel
//! edges between the classes.

use std::fmt;

/// The axis of one blur stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
}

impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Axis::X => "x",
            Axis::Y => "y",
        }
    }
}

/// The blur's kernel shape (`kind=` of `blur`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlurKind {
    /// σ = radius / 3, truncated at the radius.
    Gaussian,
    /// Uniform over `[−radius, radius]`.
    Box,
}

impl BlurKind {
    pub fn name(self) -> &'static str {
        match self {
            BlurKind::Gaussian => "gaussian",
            BlurKind::Box => "box",
        }
    }
}

impl fmt::Display for BlurKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The largest blur radius in texels (docs/design/passes.md). Lowering rejects a
/// larger one; the kernels clamp to it, so a uniform radius dragged past it
/// cannot make a bake run away.
pub const MAX_BLUR_PX: f32 = 512.0;

/// The blur radius in texels for a pass of `n` texels along the axis:
/// `radius · n`, clamped to `0..=MAX_BLUR_PX` (NaN gives 0).
pub fn blur_px(radius: f32, n: u32) -> f32 {
    let r = radius * n as f32;
    if r.is_nan() || r <= 0.0 {
        0.0
    } else {
        r.min(MAX_BLUR_PX)
    }
}

/// The tap weights of a blur of `r_px` texels: `w[k]` weighs the taps at
/// `±k`, and `w[0] + 2·Σ w[k] = 1`. There are `floor(r_px) + 1` full taps,
/// plus one more at `floor(r_px) + 1` scaled by the fractional part of `r_px`
/// when that is not zero.
///
/// `gaussian`: `exp(−k² / 2σ²)` with `σ = r_px / 3`. `box`: `1`. Computed in
/// `f64` in a fixed order, then rounded to `f32`, so both backends use the
/// same weights.
pub fn blur_weights(kind: BlurKind, r_px: f32) -> Vec<f32> {
    let r = if r_px.is_nan() {
        0.0
    } else {
        r_px.clamp(0.0, MAX_BLUR_PX) as f64
    };
    let n = r.floor();
    let frac = r - n;
    let n = n as usize;
    let sigma = r / 3.0;
    let shape = |k: usize| -> f64 {
        match kind {
            BlurKind::Box => 1.0,
            BlurKind::Gaussian => {
                let k = k as f64;
                libm::exp(-(k * k) / (2.0 * sigma * sigma))
            }
        }
    };
    let mut w: Vec<f64> = (0..=n).map(shape).collect();
    if frac > 0.0 {
        w.push(shape(n + 1) * frac);
    }
    if r == 0.0 {
        w = vec![1.0];
    }
    let total = w[0] + 2.0 * w[1..].iter().sum::<f64>();
    w.iter().map(|x| (x / total) as f32).collect()
}

/// Magnitude of a column-stage value with no texel of the other class in the
/// column. Larger than any real distance, so the row stage never picks it
/// over one.
pub const EDT_NONE: f32 = 1.0e9;

/// A squared distance (in uv²) above this means the grid has no texel of the
/// other class at all (real ones are at most 2).
pub const EDT_NONE_SQ: f32 = 4.0;

/// The distance given to every texel when the grid holds only one class:
/// `±√2`, farther than any two points of the unit square.
pub const EDT_FAR: f32 = std::f32::consts::SQRT_2;

/// The shift that puts the zero level on the texel edges: half of the smaller
/// texel side, `0.5 / max(W, H)` (half a texel on a square grid).
pub fn edt_shift(width: u32, height: u32) -> f32 {
    0.5 / width.max(height).max(1) as f32
}

/// Is a mask value inside (`≥ threshold`; NaN is outside)?
#[inline(always)]
pub fn edt_inside(m: f32, threshold: f32) -> bool {
    m >= threshold
}

/// The column stage for one line of `n` classes (`inside[i]`): for each
/// texel, the distance in texels to the nearest texel of the other class,
/// negative inside, `±EDT_NONE` when the line has none. With `wrap` the line
/// is periodic. Linear time: each run of one class is written once, from its
/// two ends.
pub fn edt_line(inside: &[bool], wrap: bool, out: &mut [f32]) {
    let n = inside.len();
    debug_assert_eq!(out.len(), n);
    if n == 0 {
        return;
    }
    let sign = |c: bool| if c { -1.0f32 } else { 1.0 };
    if inside.iter().all(|&c| c == inside[0]) {
        out.fill(sign(inside[0]) * EDT_NONE);
        return;
    }
    // Under wrap, start at a class boundary so every run is whole.
    let s = if wrap {
        (0..n)
            .find(|&i| inside[i] != inside[(i + n - 1) % n])
            .unwrap()
    } else {
        0
    };
    let at = |off: usize| (s + off) % n;
    let mut a = 0;
    while a < n {
        let c = inside[at(a)];
        let mut b = a;
        while b + 1 < n && inside[at(b + 1)] == c {
            b += 1;
        }
        for off in a..=b {
            let before = (wrap || a > 0).then_some(off - a + 1);
            let after = (wrap || b < n - 1).then_some(b + 1 - off);
            let d = match (before, after) {
                (Some(x), Some(y)) => x.min(y),
                (Some(x), None) | (None, Some(x)) => x,
                (None, None) => unreachable!("a line of one class was handled above"),
            };
            out[at(off)] = sign(c) * d as f32;
        }
        a = b + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_sum_to_one_and_are_symmetric_halves() {
        for kind in [BlurKind::Gaussian, BlurKind::Box] {
            for r in [0.0f32, 0.3, 1.0, 2.5, 7.0, 61.2, 512.0, 900.0] {
                let w = blur_weights(kind, r);
                let total: f64 = w[0] as f64 + 2.0 * w[1..].iter().map(|&x| x as f64).sum::<f64>();
                assert!((total - 1.0).abs() < 1e-5, "{kind} {r}: {total}");
                let full = r.min(MAX_BLUR_PX).floor() as usize;
                let extra = (r.min(MAX_BLUR_PX).fract() > 0.0) as usize;
                assert_eq!(w.len(), full + 1 + extra, "{kind} {r}");
            }
        }
        assert_eq!(blur_weights(BlurKind::Gaussian, 0.0), vec![1.0]);
        // A box of radius 1 is three equal taps.
        let w = blur_weights(BlurKind::Box, 1.0);
        assert_eq!(w, vec![1.0 / 3.0; 2]);
    }

    #[test]
    fn weights_vary_continuously_with_the_radius() {
        for kind in [BlurKind::Gaussian, BlurKind::Box] {
            let a = blur_weights(kind, 3.0);
            let b = blur_weights(kind, 3.0 + 1e-4);
            assert_eq!(b.len(), a.len() + 1);
            for (x, y) in a.iter().zip(&b) {
                assert!((x - y).abs() < 1e-4);
            }
            assert!(*b.last().unwrap() < 1e-4);
        }
    }

    #[test]
    fn blur_px_is_clamped() {
        assert_eq!(blur_px(0.01, 256), 2.56);
        assert_eq!(blur_px(-1.0, 256), 0.0);
        assert_eq!(blur_px(f32::NAN, 256), 0.0);
        assert_eq!(blur_px(10.0, 256), MAX_BLUR_PX);
    }

    fn brute(inside: &[bool], wrap: bool) -> Vec<f32> {
        let n = inside.len() as i64;
        (0..n)
            .map(|i| {
                let c = inside[i as usize];
                let d = (0..n)
                    .filter(|&j| inside[j as usize] != c)
                    .map(|j| {
                        let d = (i - j).abs();
                        if wrap { d.min(n - d) } else { d }
                    })
                    .min();
                let s = if c { -1.0 } else { 1.0 };
                s * d.map_or(EDT_NONE, |d| d as f32)
            })
            .collect()
    }

    #[test]
    fn lines_match_brute_force() {
        let mut seed = 12345u32;
        for len in 1..24 {
            for _ in 0..40 {
                let line: Vec<bool> = (0..len)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        seed >> 31 == 1
                    })
                    .collect();
                for wrap in [false, true] {
                    let mut out = vec![0.0; len];
                    edt_line(&line, wrap, &mut out);
                    assert_eq!(out, brute(&line, wrap), "{line:?} wrap={wrap}");
                }
            }
        }
    }
}
