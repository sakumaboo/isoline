// isoline WGSL prelude: scalar semantics and noise intrinsics.
// Mirrors crates/isoline-core/src/{scalar,noise}.rs line for line; keep in sync.

fn i_min(a: f32, b: f32) -> f32 { return select(a, b, b < a); }
fn i_max(a: f32, b: f32) -> f32 { return select(a, b, b > a); }
fn i_clamp(x: f32, lo: f32, hi: f32) -> f32 { return i_min(i_max(x, lo), hi); }
fn i_mix(a: f32, b: f32, t: f32) -> f32 { return a + (b - a) * t; }
fn i_smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = i_min(i_max((x - e0) / (e1 - e0), 0.0), 1.0);
    return t * t * (3.0 - 2.0 * t);
}
fn i_fract(x: f32) -> f32 { return x - floor(x); }
fn i_mod(a: f32, b: f32) -> f32 { return a - b * floor(a / b); }
fn i_step(edge: f32, x: f32) -> f32 { return select(0.0, 1.0, x >= edge); }
fn i_sign(x: f32) -> f32 { return select(select(0.0, -1.0, x < 0.0), 1.0, x > 0.0); }
// WGSL leaves atan2(0, 0) undefined (WARP returns NaN); libm's atan2f gives
// +-0 or +-pi by the zeros' signs.
fn i_atan2(y: f32, x: f32) -> f32 {
    if (y == 0.0 && x == 0.0) {
        let a = select(0.0, 3.14159265358979, (bitcast<u32>(x) >> 31u) != 0u);
        return select(a, -a, (bitcast<u32>(y) >> 31u) != 0u);
    }
    return atan2(y, x);
}

// ---- noise -----------------------------------------------------------------

fn pcg(x: u32) -> u32 {
    let state = x * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn hash3(x: i32, y: i32, seed: u32) -> u32 {
    return pcg(pcg(pcg(seed) + bitcast<u32>(x)) + bitcast<u32>(y));
}

fn to01(h: u32) -> f32 { return f32(h >> 8u) * (1.0 / 16777216.0); }

fn wrapi(i: i32, p: i32) -> i32 {
    if (p > 0) { return ((i % p) + p) % p; }
    return i;
}

fn seed_u32(s: f32) -> u32 { return bitcast<u32>(i32(s)); }

fn fade(t: f32) -> f32 { return t * t * t * (t * (t * 6.0 - 15.0) + 10.0); }

fn lerp(a: f32, b: f32, t: f32) -> f32 { return a + (b - a) * t; }

const S: f32 = 0.70710677f;

fn grad(h: u32, dx: f32, dy: f32) -> f32 {
    var g = vec2<f32>(0.0, 0.0);
    switch (h & 7u) {
        case 0u: { g = vec2<f32>(1.0, 0.0); }
        case 1u: { g = vec2<f32>(-1.0, 0.0); }
        case 2u: { g = vec2<f32>(0.0, 1.0); }
        case 3u: { g = vec2<f32>(0.0, -1.0); }
        case 4u: { g = vec2<f32>(S, S); }
        case 5u: { g = vec2<f32>(-S, S); }
        case 6u: { g = vec2<f32>(S, -S); }
        default: { g = vec2<f32>(-S, -S); }
    }
    return g.x * dx + g.y * dy;
}

fn n_hash(x: f32, y: f32, seed: f32) -> f32 {
    return to01(hash3(i32(floor(x)), i32(floor(y)), seed_u32(seed)));
}

fn n_value(x: f32, y: f32, pxf: f32, pyf: f32, seed: f32) -> f32 {
    let px = i32(pxf); let py = i32(pyf); let s = seed_u32(seed);
    let fx = floor(x); let fy = floor(y);
    let ix = i32(fx); let iy = i32(fy);
    let tx = x - fx; let ty = y - fy;
    let x0 = wrapi(ix, px); let x1 = wrapi(ix + 1, px);
    let y0 = wrapi(iy, py); let y1 = wrapi(iy + 1, py);
    let a = to01(hash3(x0, y0, s));
    let b = to01(hash3(x1, y0, s));
    let c = to01(hash3(x0, y1, s));
    let d = to01(hash3(x1, y1, s));
    let ux = fade(tx); let uy = fade(ty);
    return lerp(lerp(a, b, ux), lerp(c, d, ux), uy);
}

fn n_perlin(x: f32, y: f32, pxf: f32, pyf: f32, seed: f32) -> f32 {
    let px = i32(pxf); let py = i32(pyf); let s = seed_u32(seed);
    let fx = floor(x); let fy = floor(y);
    let ix = i32(fx); let iy = i32(fy);
    let tx = x - fx; let ty = y - fy;
    let x0 = wrapi(ix, px); let x1 = wrapi(ix + 1, px);
    let y0 = wrapi(iy, py); let y1 = wrapi(iy + 1, py);
    let a = grad(hash3(x0, y0, s), tx, ty);
    let b = grad(hash3(x1, y0, s), tx - 1.0, ty);
    let c = grad(hash3(x0, y1, s), tx, ty - 1.0);
    let d = grad(hash3(x1, y1, s), tx - 1.0, ty - 1.0);
    let ux = fade(tx); let uy = fade(ty);
    return lerp(lerp(a, b, ux), lerp(c, d, ux), uy) * S + 0.5;
}

fn simplex_corner(x: f32, y: f32, a: i32, b: i32, px: i32, py: i32, s: u32) -> f32 {
    let vx = f32(a) - f32(b) * 0.5;
    let vy = f32(b);
    let dx = x - vx;
    let dy = y - vy;
    var x2 = 2 * a - b;
    var yb = b;
    if (px > 0) { x2 = wrapi(x2, 2 * px); }
    if (py > 0) { yb = wrapi(yb, py); }
    let aw = (x2 + yb) >> 1u;
    var w = 0.8 - (dx * dx + dy * dy);
    if (!(w > 0.0)) { w = 0.0; }
    let w2 = w * w;
    return w2 * w2 * grad(hash3(aw, yb, s), dx, dy);
}

fn n_simplex(x: f32, y: f32, pxf: f32, pyf: f32, seed: f32) -> f32 {
    let px = i32(pxf); let py = i32(pyf); let s = seed_u32(seed);
    let su = x + y * 0.5;
    let fu = floor(su);
    let fv = floor(y);
    let i0 = i32(fu); let j0 = i32(fv);
    var o1 = 0; var o2 = 1;
    if (su - fu >= y - fv) { o1 = 1; o2 = 0; }
    let n = simplex_corner(x, y, i0, j0, px, py, s)
        + simplex_corner(x, y, i0 + o1, j0 + o2, px, py, s)
        + simplex_corner(x, y, i0 + 1, j0 + 1, px, py, s);
    let r = n * 5.45 + 0.5;
    if (r < 0.0) { return 0.0; }
    if (r > 1.0) { return 1.0; }
    return r;
}

fn n_worley(x: f32, y: f32, pxf: f32, pyf: f32, seed: f32, jitter: f32) -> vec2<f32> {
    let px = i32(pxf); let py = i32(pyf); let s = seed_u32(seed);
    let fx = floor(x); let fy = floor(y);
    let ix = i32(fx); let iy = i32(fy);
    let tx = x - fx; let ty = y - fy;
    var f1 = 8.0;
    var f2 = 8.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let h = hash3(wrapi(ix + dx, px), wrapi(iy + dy, py), s);
            let ox = to01(h);
            let oy = to01(pcg(h));
            let qx = f32(dx) + 0.5 + (ox - 0.5) * jitter - tx;
            let qy = f32(dy) + 0.5 + (oy - 0.5) * jitter - ty;
            let d = qx * qx + qy * qy;
            if (d < f1) {
                f2 = f1;
                f1 = d;
            } else if (d < f2) {
                f2 = d;
            }
        }
    }
    return vec2<f32>(sqrt(f1), sqrt(f2));
}
