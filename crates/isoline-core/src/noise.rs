//! Reference implementations of the noise intrinsics.
//!
//! These are mirrored line-for-line by the WGSL prelude in `isoline-gpu`; keep
//! the two in sync. Rules that keep results deterministic and portable:
//!
//! - hashing is integer-only (a PCG-derived permutation on `u32`, wrapping);
//! - lattice coordinates come from `floor` then `as i32`; periods are applied with
//!   an integer Euclidean modulo, so tiling is exact;
//! - gradients come from a fixed 8-direction table, never `sin`/`cos` of a hash;
//! - only `+ - * floor` (and `sqrt` for Worley) are used on floats.

/// PCG-derived integer hash (Jarzynski & Olano, "Hash Functions for GPU Rendering").
#[inline(always)]
pub fn pcg(x: u32) -> u32 {
    let state = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28) + 4)) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

/// Hash of an integer lattice point and a seed.
#[inline(always)]
pub fn hash3(x: i32, y: i32, seed: u32) -> u32 {
    pcg(pcg(pcg(seed).wrapping_add(x as u32)).wrapping_add(y as u32))
}

/// Top 24 bits of a hash as a float in `[0, 1)` (exact in f32).
#[inline(always)]
pub fn to01(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

#[inline(always)]
fn wrap(i: i32, p: i32) -> i32 {
    if p > 0 { i.rem_euclid(p) } else { i }
}

#[inline(always)]
fn seed_u32(s: f32) -> u32 {
    s as i32 as u32
}

#[inline(always)]
fn period(p: f32) -> i32 {
    p as i32
}

#[inline(always)]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline(always)]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

const S: f32 = 0.707_106_77;

/// Fixed 8-direction gradient table (unit length).
pub const GRADIENTS: [(f32, f32); 8] = [
    (1.0, 0.0),
    (-1.0, 0.0),
    (0.0, 1.0),
    (0.0, -1.0),
    (S, S),
    (-S, S),
    (S, -S),
    (-S, -S),
];

#[inline(always)]
fn grad(h: u32, dx: f32, dy: f32) -> f32 {
    let (gx, gy) = GRADIENTS[(h & 7) as usize];
    gx * dx + gy * dy
}

/// `[0, 1)` hash of the integer cell containing `(x, y)`.
#[inline(always)]
pub fn hash01(x: f32, y: f32, seed: f32) -> f32 {
    to01(hash3(
        libm::floorf(x) as i32,
        libm::floorf(y) as i32,
        seed_u32(seed),
    ))
}

/// Value noise in `[0, 1)`. `(x, y)` in lattice units; periods `<= 0` disable wrapping.
#[inline(always)]
pub fn value(x: f32, y: f32, px: f32, py: f32, seed: f32) -> f32 {
    let (px, py, s) = (period(px), period(py), seed_u32(seed));
    let fx = libm::floorf(x);
    let fy = libm::floorf(y);
    let (ix, iy) = (fx as i32, fy as i32);
    let (tx, ty) = (x - fx, y - fy);
    let (x0, x1) = (wrap(ix, px), wrap(ix + 1, px));
    let (y0, y1) = (wrap(iy, py), wrap(iy + 1, py));
    let a = to01(hash3(x0, y0, s));
    let b = to01(hash3(x1, y0, s));
    let c = to01(hash3(x0, y1, s));
    let d = to01(hash3(x1, y1, s));
    let (ux, uy) = (fade(tx), fade(ty));
    lerp(lerp(a, b, ux), lerp(c, d, ux), uy)
}

/// Gradient noise remapped to `[0, 1]`.
#[inline(always)]
pub fn perlin(x: f32, y: f32, px: f32, py: f32, seed: f32) -> f32 {
    let (px, py, s) = (period(px), period(py), seed_u32(seed));
    let fx = libm::floorf(x);
    let fy = libm::floorf(y);
    let (ix, iy) = (fx as i32, fy as i32);
    let (tx, ty) = (x - fx, y - fy);
    let (x0, x1) = (wrap(ix, px), wrap(ix + 1, px));
    let (y0, y1) = (wrap(iy, py), wrap(iy + 1, py));
    let a = grad(hash3(x0, y0, s), tx, ty);
    let b = grad(hash3(x1, y0, s), tx - 1.0, ty);
    let c = grad(hash3(x0, y1, s), tx, ty - 1.0);
    let d = grad(hash3(x1, y1, s), tx - 1.0, ty - 1.0);
    let (ux, uy) = (fade(tx), fade(ty));
    // |n| <= sqrt(2)/2 for unit gradients, so this maps exactly into [0, 1].
    lerp(lerp(a, b, ux), lerp(c, d, ux), uy) * S + 0.5
}

#[inline(always)]
fn simplex_corner(x: f32, y: f32, a: i32, b: i32, px: i32, py: i32, s: u32) -> f32 {
    // Corner position in texture space: (a - b/2, b).
    let vx = a as f32 - b as f32 * 0.5;
    let vy = b as f32;
    let dx = x - vx;
    let dy = y - vy;
    // Wrap in unsheared space using doubled integer coordinates so it stays exact:
    // X2 = 2a - b = 2*vx. With even moduli, X2 and b keep equal parity.
    let mut x2 = 2 * a - b;
    let mut yb = b;
    if px > 0 {
        x2 = x2.rem_euclid(2 * px);
    }
    if py > 0 {
        yb = yb.rem_euclid(py);
    }
    let aw = (x2 + yb) >> 1;
    let w = 0.8 - (dx * dx + dy * dy);
    let w = if w > 0.0 { w } else { 0.0 };
    let w2 = w * w;
    w2 * w2 * grad(hash3(aw, yb, s), dx, dy)
}

/// Simplex noise on the sheared triangular lattice with vertices at `(i - j/2, j)`
/// (after Gustavson & McEwan's psrdnoise). Tiles for integer `px` and even `py`.
/// Remapped and clamped to `[0, 1]`.
#[inline(always)]
pub fn simplex(x: f32, y: f32, px: f32, py: f32, seed: f32) -> f32 {
    let (px, py, s) = (period(px), period(py), seed_u32(seed));
    let su = x + y * 0.5;
    let fu = libm::floorf(su);
    let fv = libm::floorf(y);
    let (i0, j0) = (fu as i32, fv as i32);
    let (o1, o2) = if su - fu >= y - fv { (1, 0) } else { (0, 1) };
    let n = simplex_corner(x, y, i0, j0, px, py, s)
        + simplex_corner(x, y, i0 + o1, j0 + o2, px, py, s)
        + simplex_corner(x, y, i0 + 1, j0 + 1, px, py, s);
    let r = n * 5.45 + 0.5;
    r.clamp(0.0, 1.0)
}

/// Cellular noise: `(F1, F2)` distances (in lattice units) to the nearest and
/// second-nearest feature points, searching the 3×3 neighbourhood.
#[inline(always)]
pub fn worley(x: f32, y: f32, px: f32, py: f32, seed: f32, jitter: f32) -> (f32, f32) {
    let (px, py, s) = (period(px), period(py), seed_u32(seed));
    let fx = libm::floorf(x);
    let fy = libm::floorf(y);
    let (ix, iy) = (fx as i32, fy as i32);
    let (tx, ty) = (x - fx, y - fy);
    let mut f1 = 8.0f32;
    let mut f2 = 8.0f32;
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            let h = hash3(wrap(ix + dx, px), wrap(iy + dy, py), s);
            let ox = to01(h);
            let oy = to01(pcg(h));
            let qx = dx as f32 + 0.5 + (ox - 0.5) * jitter - tx;
            let qy = dy as f32 + 0.5 + (oy - 0.5) * jitter - ty;
            let d = qx * qx + qy * qy;
            if d < f1 {
                f2 = f1;
                f1 = d;
            } else if d < f2 {
                f2 = d;
            }
        }
    }
    (libm::sqrtf(f1), libm::sqrtf(f2))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dyadic sample points: exactly representable, so periodicity must be bit-exact.
    fn samples() -> impl Iterator<Item = (f32, f32)> {
        (0..32).flat_map(|i| (0..32).map(move |j| (i as f32 / 32.0, j as f32 / 32.0)))
    }

    #[test]
    fn lattice_noises_tile_exactly() {
        let p = 8.0f32;
        for (u, v) in samples() {
            let (x, y) = (u * p, v * p);
            for f in [value, perlin, simplex] {
                let a = f(x, y, p, p, 3.0);
                assert_eq!(a.to_bits(), f(x + p, y, p, p, 3.0).to_bits(), "x period");
                assert_eq!(a.to_bits(), f(x, y + p, p, p, 3.0).to_bits(), "y period");
            }
            let a = worley(x, y, p, p, 5.0, 1.0);
            assert_eq!(a, worley(x + p, y + p, p, p, 5.0, 1.0));
        }
    }

    #[test]
    fn ranges() {
        for (u, v) in samples() {
            let (x, y) = (u * 7.3 + 0.01, v * 5.1 - 3.0);
            for f in [value, perlin, simplex] {
                let n = f(x, y, 0.0, 0.0, 1.0);
                assert!((0.0..=1.0).contains(&n), "{n}");
            }
            let (f1, f2) = worley(x, y, 0.0, 0.0, 1.0, 1.0);
            assert!(f1 <= f2 && f1 >= 0.0 && f2 < 2.0);
            let h = hash01(x, y, 9.0);
            assert!((0.0..1.0).contains(&h));
        }
    }

    #[test]
    fn hash_avalanche() {
        // Flipping one input bit should flip roughly half of the output bits.
        let mut total = 0u32;
        let n = 1000;
        for i in 0..n {
            let a = pcg(i);
            let b = pcg(i ^ 1);
            total += (a ^ b).count_ones();
        }
        let mean = total as f32 / n as f32;
        assert!((12.0..20.0).contains(&mean), "mean flipped bits {mean}");
    }

    #[test]
    fn seeds_differ() {
        assert_ne!(
            perlin(1.3, 2.7, 0.0, 0.0, 0.0),
            perlin(1.3, 2.7, 0.0, 0.0, 1.0)
        );
    }
}
