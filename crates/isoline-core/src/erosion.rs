//! Shared definitions of the erosion kernels (docs/design/passes.md): grid
//! thermal weathering and virtual-pipe hydraulic erosion, both in gather form.
//!
//! Every step of a simulation is one or more passes of the stage DAG, so
//! each kernel here computes **one texel of one pass** from the textures of
//! the passes it reads. A texel only reads, never writes, its neighbours,
//! and every sum runs in a fixed order, so the CPU result does not depend on
//! the thread count and the GPU result does not depend on scheduling. The
//! CPU runs these functions (`isoline-cpu`); `isoline-gpu` repeats the same
//! arithmetic in WGSL (`kernel_erosion.wgsl`), with the same host-computed
//! constants ([`Thermal`], [`Hydraulic`]) as its uniforms.
//!
//! **Neighbours.** With `wrap` addressing a neighbour index is taken modulo
//! the grid, so the simulation is periodic and its result tiles. With
//! `clamp`, a neighbour outside the grid does not exist: no material or
//! water crosses the edge (finite differences still clamp to the edge).
//!
//! **Thermal** ([`thermal_outflow`], [`thermal_apply`]), two passes per step.
//! A texel sends material to each of its 8 neighbours whose drop exceeds the
//! talus: `e_i = h − h_i − t_i > 0`, where `t_i` is the talus as a height
//! difference over that neighbour's distance ([`Thermal::new`]). It sends
//! `rate/2 · max e_i` in all, split in proportion to the `e_i`; the first
//! pass stores `(h, k)` with `k = rate/2 · max e / Σ e`, and the second
//! subtracts the texel's own outflow `k · Σ e` and adds each neighbour's
//! `k_n · e_n` towards it.
//!
//! **Hydraulic** ([`hydraulic_flux`], [`hydraulic_erode`],
//! [`hydraulic_advect`]), three passes per step, after Mei, Decaudin & Hu
//! (2007). The state is two four-channel textures: `(b, d, s, a)` (terrain,
//! water, suspended sediment, accumulated outflow) and the outflow flux on
//! the four pipes `(L, R, T, B)`. Per step: rain `d₁ = d + r(x, y, step)`
//! (hash-jittered, no RNG state); the flux to each neighbour grows with the
//! difference in water surface and is scaled down so no more than `d₁`
//! leaves; the water depth changes by inflow minus outflow; the velocity is
//! the net flux through the texel over its depth; erosion or deposition
//! moves the sediment towards the capacity `C = capacity · sin α · |v| · d`;
//! the sediment is advected semi-Lagrangian (bilinear, back along `v`), and
//! the water evaporates. Heights and depths are in the field's units; the
//! slope uses `scale`, the height in uv that 1.0 stands for.

use crate::Texture;
use crate::noise::{hash3, to01};
use crate::sample::Addr;

/// The fewest and most steps of an erosion builtin (E0313 outside).
pub const MAX_STEPS: u32 = 2000;

/// The smallest `scale` the kernels use (a uniform `scale` of 0 or less is
/// clamped to it; a constant one is E0313).
pub const MIN_SCALE: f32 = 1e-6;

/// The 8 neighbours of a texel, in the order every sum visits them.
pub const NEIGHBOURS: [(i64, i64); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// The 4 pipes of the hydraulic model, in flux channel order: left, right,
/// top (−y), bottom (+y).
pub const PIPES: [(i64, i64); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

/// The flux channel of the pipe opposite pipe `i` (L ↔ R, T ↔ B).
pub const fn opposite(i: usize) -> usize {
    i ^ 1
}

/// Pipe conductance (`Δt · A · g / l`): the flux added per unit of water
/// surface difference per step.
pub const PIPE: f32 = 0.5;

/// The share of a pipe's flux kept from one step to the next: damping, so
/// water standing in a pool settles instead of sloshing for ever.
pub const DAMP: f32 = 0.9;

/// The water depth over which the capacity stops growing, so deep pools do
/// not dig pits.
pub const DEPTH: f32 = 0.01;

/// The least `sin α` used for the capacity, so flat water still carries
/// sediment.
pub const MIN_TILT: f32 = 0.05;

/// Water shallower than this has no velocity.
pub const DRY: f32 = 1e-5;

/// The largest velocity component, in texels per step.
pub const MAX_SPEED: f32 = 1.0;

/// The constant stride between the rain hashes of consecutive steps.
pub const STEP_STRIDE: u32 = 0x9e37_79b9;

/// One of the thermal kernel's two passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThermalStage {
    /// `h` → `(h, k)`: each texel's outflow factor.
    Outflow,
    /// `(h, k)` → `h`: subtract the outflow, add the neighbours' inflow.
    Apply,
}

impl ThermalStage {
    pub fn name(self) -> &'static str {
        match self {
            ThermalStage::Outflow => "outflow",
            ThermalStage::Apply => "apply",
        }
    }
}

/// One of the hydraulic kernel's three passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HydraulicStage {
    /// State and previous flux → the new flux `(L, R, T, B)`.
    Flux,
    /// State and new flux → `(b, d, s, a)` after the water update and
    /// erosion or deposition.
    Erode,
    /// Eroded state and flux → `(b, d, s, a)` with the sediment advected and
    /// the water evaporated.
    Advect,
}

impl HydraulicStage {
    pub fn name(self) -> &'static str {
        match self {
            HydraulicStage::Flux => "flux",
            HydraulicStage::Erode => "erode",
            HydraulicStage::Advect => "advect",
        }
    }
}

/// The thermal kernel's constants on a `w × h` grid, computed on the host
/// (both backends use these exact values).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thermal {
    /// The talus as a height difference to a neighbour along x, along y and
    /// on a diagonal.
    pub thr: [f32; 3],
    /// `rate / 2`.
    pub rate_half: f32,
}

impl Thermal {
    /// `talus` is the steepest stable slope (height over horizontal
    /// distance, in uv), `rate` in `0..=1` the share of the excess moved per
    /// step, `scale` the height in uv of 1.0. Out-of-range values are
    /// clamped (NaN counts as the lower bound).
    pub fn new(talus: f32, rate: f32, scale: f32, w: u32, h: u32) -> Thermal {
        let talus = talus.max(0.0);
        let rate = unit(rate);
        let scale = scale.max(MIN_SCALE);
        let (sx, sy) = (1.0 / w as f32, 1.0 / h as f32);
        let diag = (sx * sx + sy * sy).sqrt();
        Thermal {
            thr: [talus * sx / scale, talus * sy / scale, talus * diag / scale],
            rate_half: rate * 0.5,
        }
    }

    /// The talus height difference towards neighbour `(dx, dy)`.
    #[inline(always)]
    pub fn thr(&self, dx: i64, dy: i64) -> f32 {
        match (dx != 0, dy != 0) {
            (true, true) => self.thr[2],
            (true, false) => self.thr[0],
            _ => self.thr[1],
        }
    }
}

/// The hydraulic kernel's constants on a `w × h` grid, computed on the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hydraulic {
    /// Mean rain per step.
    pub rain: f32,
    pub capacity: f32,
    /// `0..=1`.
    pub dissolve: f32,
    /// `0..=1`.
    pub deposit: f32,
    /// `1 − evaporate`: the water kept per step.
    pub keep: f32,
    /// `scale · W / 2` and `scale · H / 2`: a central difference of the
    /// terrain to a slope.
    pub gx: f32,
    pub gy: f32,
    /// The rain hash's seed.
    pub seed: u32,
}

impl Hydraulic {
    /// Clamps every argument into its range (NaN counts as the lower bound).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rain: f32,
        capacity: f32,
        dissolve: f32,
        deposit: f32,
        evaporate: f32,
        scale: f32,
        seed: f32,
        w: u32,
        h: u32,
    ) -> Hydraulic {
        let scale = scale.max(0.0);
        Hydraulic {
            rain: rain.max(0.0),
            capacity: capacity.max(0.0),
            dissolve: unit(dissolve),
            deposit: unit(deposit),
            keep: 1.0 - unit(evaporate),
            gx: scale * w as f32 * 0.5,
            gy: scale * h as f32 * 0.5,
            seed: seed as i32 as u32,
        }
    }

    /// The rain on texel `(x, y)` (in the grid) at step `step`: between 0.5
    /// and 1.5 times [`Hydraulic::rain`].
    #[inline(always)]
    pub fn rain_at(&self, x: i64, y: i64, step: u32) -> f32 {
        let seed = self.seed.wrapping_add(step.wrapping_mul(STEP_STRIDE));
        let j = to01(hash3(x as i32, y as i32, seed));
        self.rain * (0.5 + j)
    }
}

/// `x` clamped to `0..=1`, with NaN as 0.
fn unit(x: f32) -> f32 {
    if x >= 0.0 { x.min(1.0) } else { 0.0 }
}

/// The neighbour `(x + dx, y + dy)` of a texel of `t`, addressed: modulo the
/// grid under `wrap`, `None` outside it under `clamp`.
#[inline(always)]
pub fn neighbour(t: &Texture, x: i64, y: i64, dx: i64, dy: i64) -> Option<(i64, i64)> {
    let (nx, ny) = (x + dx, y + dy);
    match t.addr {
        Addr::Wrap => Some((
            nx.rem_euclid(t.width as i64),
            ny.rem_euclid(t.height as i64),
        )),
        Addr::Clamp => {
            let inside = (0..t.width as i64).contains(&nx) && (0..t.height as i64).contains(&ny);
            inside.then_some((nx, ny))
        }
    }
}

/// The thermal outflow pass at texel `(x, y)` of the height `src`:
/// `(h, k)`, where the texel sends `k · e_i` to each neighbour `i`.
pub fn thermal_outflow(src: &Texture, x: i64, y: i64, p: &Thermal) -> [f32; 2] {
    let h = src.texel(0, x, y);
    let mut sum = 0f32;
    let mut most = 0f32;
    for (dx, dy) in NEIGHBOURS {
        if let Some((nx, ny)) = neighbour(src, x, y, dx, dy) {
            let e = h - src.texel(0, nx, ny) - p.thr(dx, dy);
            if e > 0.0 {
                sum += e;
                most = most.max(e);
            }
        }
    }
    let k = if sum > 0.0 {
        p.rate_half * most / sum
    } else {
        0.0
    };
    [h, k]
}

/// The thermal apply pass at texel `(x, y)` of `src`, the outflow pass
/// `(h, k)`: the new height.
pub fn thermal_apply(src: &Texture, x: i64, y: i64, p: &Thermal) -> f32 {
    let h = src.texel(0, x, y);
    let k = src.texel(1, x, y);
    let mut sum = 0f32;
    let mut inflow = 0f32;
    for (dx, dy) in NEIGHBOURS {
        if let Some((nx, ny)) = neighbour(src, x, y, dx, dy) {
            let hn = src.texel(0, nx, ny);
            let t = p.thr(dx, dy);
            let out = h - hn - t;
            if out > 0.0 {
                sum += out;
            }
            let inc = hn - h - t;
            if inc > 0.0 {
                inflow += src.texel(1, nx, ny) * inc;
            }
        }
    }
    h - k * sum + inflow
}

/// The hydraulic flux pass at texel `(x, y)`: the outflow on the four pipes
/// after step `step`'s rain, from the state `(b, d, s, a)` and the previous
/// flux (`None` before the first step: no flow yet).
pub fn hydraulic_flux(
    state: &Texture,
    flux: Option<&Texture>,
    x: i64,
    y: i64,
    step: u32,
    p: &Hydraulic,
) -> [f32; 4] {
    let d1 = state.texel(1, x, y) + p.rain_at(x, y, step);
    let surface = state.texel(0, x, y) + d1;
    let mut f = [0f32; 4];
    for (i, (dx, dy)) in PIPES.into_iter().enumerate() {
        if let Some((nx, ny)) = neighbour(state, x, y, dx, dy) {
            let other = state.texel(0, nx, ny) + (state.texel(1, nx, ny) + p.rain_at(nx, ny, step));
            let old = flux.map_or(0.0, |t| t.texel(i, x, y));
            f[i] = (old * DAMP + PIPE * (surface - other)).max(0.0);
        }
    }
    let sum = f[0] + f[1] + f[2] + f[3];
    if sum > d1 {
        let k = d1 / sum;
        for v in &mut f {
            *v *= k;
        }
    }
    f
}

/// What a texel's water does in one step, from the new flux: the inflow
/// from its neighbours, its outflow, and the net flux through it along x
/// and y.
#[inline(always)]
fn water(flux: &Texture, x: i64, y: i64) -> (f32, f32, f32, f32) {
    // Each neighbour's flux towards this texel (0 outside a clamped grid).
    let mut towards = [0f32; 4];
    for (i, (dx, dy)) in PIPES.into_iter().enumerate() {
        if let Some((nx, ny)) = neighbour(flux, x, y, dx, dy) {
            towards[i] = flux.texel(opposite(i), nx, ny);
        }
    }
    let me = [0, 1, 2, 3].map(|i| flux.texel(i, x, y));
    let inflow = towards[0] + towards[1] + towards[2] + towards[3];
    let outflow = me[0] + me[1] + me[2] + me[3];
    // Mei et al.: the mean of the net flux through the left and right
    // (top and bottom) faces.
    let wx = 0.5 * ((towards[0] - me[0]) + (me[1] - towards[1]));
    let wy = 0.5 * ((towards[2] - me[2]) + (me[3] - towards[3]));
    (inflow, outflow, wx, wy)
}

/// The velocity (texels per step) of net flux `(wx, wy)` through water of
/// depth `d`.
#[inline(always)]
fn velocity(wx: f32, wy: f32, d: f32) -> (f32, f32) {
    if d > DRY {
        (
            (wx / d).clamp(-MAX_SPEED, MAX_SPEED),
            (wy / d).clamp(-MAX_SPEED, MAX_SPEED),
        )
    } else {
        (0.0, 0.0)
    }
}

/// The hydraulic erode pass at texel `(x, y)`: from the state `(b, d, s, a)`
/// before step `step` and that step's flux, the state after the water
/// update and erosion or deposition.
pub fn hydraulic_erode(
    state: &Texture,
    flux: &Texture,
    x: i64,
    y: i64,
    step: u32,
    p: &Hydraulic,
) -> [f32; 4] {
    let b = state.texel(0, x, y);
    let d1 = state.texel(1, x, y) + p.rain_at(x, y, step);
    let s = state.texel(2, x, y);
    let a = state.texel(3, x, y);
    let (inflow, outflow, wx, wy) = water(flux, x, y);
    let d2 = (d1 + inflow - outflow).max(0.0);
    let (vx, vy) = velocity(wx, wy, d2);
    // The terrain's slope by central differences (clamped at the edge).
    let sx = (state.texel(0, x + 1, y) - state.texel(0, x - 1, y)) * p.gx;
    let sy = (state.texel(0, x, y + 1) - state.texel(0, x, y - 1)) * p.gy;
    let s2 = sx * sx + sy * sy;
    let tilt = (s2 / (1.0 + s2)).sqrt().max(MIN_TILT);
    let speed = (vx * vx + vy * vy).sqrt();
    let c = p.capacity * tilt * speed * d2.min(DEPTH);
    let (b, s) = if c > s {
        let e = p.dissolve * (c - s);
        (b - e, s + e)
    } else {
        let e = p.deposit * (s - c);
        (b + e, s - e)
    };
    [b, d2, s, a + (wx * wx + wy * wy).sqrt()]
}

/// The hydraulic advect pass at texel `(x, y)`: from the eroded state and
/// the step's flux, the state with the sediment carried along the velocity
/// (a bilinear read back along it) and the water evaporated.
pub fn hydraulic_advect(
    state: &Texture,
    flux: &Texture,
    x: i64,
    y: i64,
    p: &Hydraulic,
) -> [f32; 4] {
    let d = state.texel(1, x, y);
    let (_, _, wx, wy) = water(flux, x, y);
    let (vx, vy) = velocity(wx, wy, d);
    let px = x as f32 - vx;
    let py = y as f32 - vy;
    let (fl_x, fl_y) = (libm::floorf(px), libm::floorf(py));
    let (fx, fy) = (px - fl_x, py - fl_y);
    let (i, j) = (fl_x as i64, fl_y as i64);
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let top = mix(state.texel(2, i, j), state.texel(2, i + 1, j), fx);
    let bot = mix(state.texel(2, i, j + 1), state.texel(2, i + 1, j + 1), fx);
    [
        state.texel(0, x, y),
        d * p.keep,
        mix(top, bot, fy),
        state.texel(3, x, y),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex(w: u32, h: u32, ch: usize, addr: Addr, f: impl Fn(usize, i64, i64) -> f32) -> Texture {
        let mut data = Vec::new();
        for c in 0..ch {
            for y in 0..h as i64 {
                for x in 0..w as i64 {
                    data.push(f(c, x, y));
                }
            }
        }
        Texture::new(w, h, ch, addr, data)
    }

    #[test]
    fn thermal_conserves_mass_and_flattens_a_spike() {
        for addr in [Addr::Wrap, Addr::Clamp] {
            let h0 = tex(
                9,
                7,
                1,
                addr,
                |_, x, y| if (x, y) == (4, 3) { 1.0 } else { 0.0 },
            );
            let p = Thermal::new(0.5, 0.5, 0.1, 9, 7);
            let mut out = Vec::new();
            for y in 0..7 {
                for x in 0..9 {
                    out.extend(thermal_outflow(&h0, x, y, &p));
                }
            }
            // Planar (h, k).
            let n = 63;
            let planar: Vec<f32> = (0..2)
                .flat_map(|c| (0..n).map(move |i| (c, i)))
                .map(|(c, i)| out[i * 2 + c])
                .collect();
            let hk = Texture::new(9, 7, 2, addr, planar);
            let mut h1 = Vec::new();
            for y in 0..7 {
                for x in 0..9 {
                    h1.push(thermal_apply(&hk, x, y, &p));
                }
            }
            let total: f32 = h1.iter().sum();
            assert!((total - 1.0).abs() < 1e-6, "{addr:?}: {total}");
            assert!(
                h1[3 * 9 + 4] < 1.0 && h1[3 * 9 + 4] > 0.5,
                "{}",
                h1[3 * 9 + 4]
            );
            assert!(h1.iter().all(|&v| v >= 0.0));
        }
    }

    #[test]
    fn thermal_leaves_slopes_under_the_talus() {
        // A gentle ramp: 0.001 per texel at scale 0.1 and 64 texels is a
        // slope of 0.0064, far under the talus.
        let h0 = tex(64, 8, 1, Addr::Clamp, |_, x, _| x as f32 * 0.001);
        let p = Thermal::new(0.6, 0.5, 0.1, 64, 8);
        for y in 0..8 {
            for x in 0..64 {
                assert_eq!(thermal_outflow(&h0, x, y, &p)[1], 0.0);
            }
        }
    }

    #[test]
    fn rain_is_jittered_around_its_mean() {
        let p = Hydraulic::new(0.01, 1.0, 0.3, 0.3, 0.015, 0.1, 3.0, 32, 32);
        let mut sum = 0.0;
        for y in 0..32 {
            for x in 0..32 {
                let r = p.rain_at(x, y, 5);
                assert!((0.005..0.015).contains(&r));
                sum += r as f64;
            }
        }
        assert!((sum / 1024.0 - 0.01).abs() < 5e-4, "{sum}");
        assert_ne!(p.rain_at(1, 1, 0), p.rain_at(1, 1, 1));
    }

    #[test]
    fn flux_never_drains_more_than_the_water() {
        let state = tex(8, 8, 4, Addr::Wrap, |c, x, y| match c {
            0 => ((x * 7 + y * 3) % 5) as f32 * 0.2,
            1 => 0.01,
            _ => 0.0,
        });
        let p = Hydraulic::new(0.01, 1.0, 0.3, 0.3, 0.015, 0.1, 0.0, 8, 8);
        for y in 0..8 {
            for x in 0..8 {
                let f = hydraulic_flux(&state, None, x, y, 0, &p);
                let d1 = 0.01 + p.rain_at(x, y, 0);
                assert!(f.iter().all(|&v| v >= 0.0));
                assert!(f.iter().sum::<f32>() <= d1 * 1.000_001, "{f:?} {d1}");
            }
        }
    }
}
