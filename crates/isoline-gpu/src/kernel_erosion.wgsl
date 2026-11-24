// ---- erosion kernels (docs/design/passes.md) -----------------------------------
// Mirrors isoline_core::erosion: the same per-texel arithmetic in the same
// order. The host fills `E` with the constants of isoline_core::erosion::Thermal
// or ::Hydraulic. `$FORMAT` and the `$…` constants are substituted by
// wgsl::kernel_source. Gather-only: every invocation writes its own texel.

struct Ep {
    w: u32,
    h: u32,
    wrap: u32,
    // Hydraulic: the step number (for the rain hash).
    step: u32,
    // Hydraulic: the rain hash's seed.
    seed: u32,
    // Hydraulic flux: 1 when `src2` holds the previous flux, 0 before the
    // first step (no flow yet; `src2` is then the state again).
    has_flux: u32,
    _p0: u32,
    _p1: u32,
    // Thermal: the talus along x, along y and on a diagonal, and rate/2.
    // Hydraulic: rain, capacity, dissolve, deposit.
    a: vec4<f32>,
    // Hydraulic: the water kept per step, and scale·W/2, scale·H/2.
    b: vec4<f32>,
}

@group(0) @binding(0) var<uniform> E: Ep;
@group(0) @binding(1) var out_tex: texture_storage_2d<$FORMAT, write>;
@group(0) @binding(2) var src: texture_2d<f32>;

// Texel index i addressed into 0..n: Euclidean modulo (wrap) or clamp.
fn e_addr(i: i32, n: i32) -> i32 {
    if (E.wrap != 0u) {
        let r = i % n;
        return select(r, r + n, r < 0i);
    }
    return clamp(i, 0i, n - 1i);
}

// The neighbour (x + dx, y + dy), addressed; z is 0 when it lies outside a
// clamped grid (it does not exist).
fn e_nb(x: i32, y: i32, dx: i32, dy: i32) -> vec3<i32> {
    let nx = x + dx;
    let ny = y + dy;
    let w = i32(E.w);
    let h = i32(E.h);
    if (E.wrap != 0u) {
        return vec3<i32>(e_addr(nx, w), e_addr(ny, h), 1i);
    }
    let inside = nx >= 0i && nx < w && ny >= 0i && ny < h;
    return vec3<i32>(nx, ny, select(0i, 1i, inside));
}

fn e_at(x: i32, y: i32) -> vec2<i32> {
    return vec2<i32>(e_addr(x, i32(E.w)), e_addr(y, i32(E.h)));
}
