
// ---- pass reads (docs/design/passes.md) ----------------------------------------
// Mirrors isoline_core::sample: manual bilinear from textureLoad (never a
// hardware sampler), weights in f32 in the same order, integer addressing.

// floor(x) as a texel index, saturating like Rust's `as i32`; NaN gives 0.
fn s_index(x: f32) -> i32 {
    let f = floor(x);
    if ((bitcast<u32>(f) & 0x7fffffffu) > 0x7f800000u) { return 0i; }
    if (f >= 2147483648.0) { return 2147483647i; }
    if (f <= -2147483648.0) { return -2147483647i - 1i; }
    return i32(f);
}

// Map texel index i into 0..n: Euclidean modulo (wrap) or clamp to the edge.
fn s_addr(i: i32, n: i32, wrap: bool) -> i32 {
    if (wrap) {
        let r = i % n;
        return select(r, r + n, r < 0i);
    }
    return clamp(i, 0i, n - 1i);
}

// The index of i + 1 given a = s_addr(i, n, wrap), without overflowing i32
// (the CPU computes i + 1 in i64).
fn s_next(i: i32, a: i32, n: i32, wrap: bool) -> i32 {
    if (wrap) { return select(a + 1i, 0i, a + 1i == n); }
    return select(a, min(a + 1i, n - 1i), i >= 0i);
}

fn s_texel(t: texture_2d<f32>, c: u32, i: i32, j: i32) -> f32 {
    return textureLoad(t, vec2<i32>(i, j), 0)[c];
}

// Texture::load: the texel that contains (u, v).
fn s_load(t: texture_2d<f32>, c: u32, u: f32, v: f32, wrap: bool) -> f32 {
    let d = vec2<i32>(textureDimensions(t));
    let i = s_addr(s_index(u * f32(d.x)), d.x, wrap);
    let j = s_addr(s_index(v * f32(d.y)), d.y, wrap);
    return s_texel(t, c, i, j);
}

// Texture::sample: bilinear on the four nearest texel centres.
fn s_sample(t: texture_2d<f32>, c: u32, u: f32, v: f32, wrap: bool) -> f32 {
    let d = vec2<i32>(textureDimensions(t));
    let x = u * f32(d.x) - 0.5;
    let y = v * f32(d.y) - 0.5;
    let fl_x = floor(x);
    let fl_y = floor(y);
    let fx = x - fl_x;
    let fy = y - fl_y;
    let i = s_index(fl_x);
    let j = s_index(fl_y);
    let i0 = s_addr(i, d.x, wrap);
    let j0 = s_addr(j, d.y, wrap);
    let i1 = s_next(i, i0, d.x, wrap);
    let j1 = s_next(j, j0, d.y, wrap);
    let top = i_mix(s_texel(t, c, i0, j0), s_texel(t, c, i1, j0), fx);
    let bot = i_mix(s_texel(t, c, i0, j1), s_texel(t, c, i1, j1), fx);
    return i_mix(top, bot, fy);
}
