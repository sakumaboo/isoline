
// ---- hydraulic: three passes per step -----------------------------------------
// `src` is the state (b, d, s, a); `src2` the flux (L, R, T, B).

@group(0) @binding(3) var src2: texture_2d<f32>;

fn h_pcg(x: u32) -> u32 {
    let state = x * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn h_hash3(x: i32, y: i32, seed: u32) -> u32 {
    return h_pcg(h_pcg(h_pcg(seed) + bitcast<u32>(x)) + bitcast<u32>(y));
}

// The rain on texel (x, y) at this step: 0.5 to 1.5 times the mean.
fn h_rain(x: i32, y: i32) -> f32 {
    let seed = E.seed + E.step * $STRIDE;
    let j = f32(h_hash3(x, y, seed) >> 8u) * (1.0 / 16777216.0);
    return E.a.x * (0.5 + j);
}

fn h_state(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(src, p, 0);
}

fn h_flux(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(src2, p, 0);
}

fn h_pipes() -> array<vec2<i32>, 4> {
    return array<vec2<i32>, 4>(vec2<i32>(-1i, 0i), vec2<i32>(1i, 0i), vec2<i32>(0i, -1i), vec2<i32>(0i, 1i));
}

// (inflow, outflow, net flux along x, along y) from the flux in src2.
fn h_water(x: i32, y: i32) -> vec4<f32> {
    var pipes = h_pipes();
    var towards = vec4<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        let o = pipes[i];
        let n = e_nb(x, y, o.x, o.y);
        if (n.z != 0i) {
            towards[i] = h_flux(n.xy)[i ^ 1];
        }
    }
    let me = h_flux(vec2<i32>(x, y));
    let inflow = towards.x + towards.y + towards.z + towards.w;
    let outflow = me.x + me.y + me.z + me.w;
    let wx = 0.5 * ((towards.x - me.x) + (me.y - towards.y));
    let wy = 0.5 * ((towards.z - me.z) + (me.w - towards.w));
    return vec4<f32>(inflow, outflow, wx, wy);
}

fn h_velocity(wx: f32, wy: f32, d: f32) -> vec2<f32> {
    if (d > $DRY) {
        return vec2<f32>(clamp(wx / d, -$MAX_SPEED, $MAX_SPEED), clamp(wy / d, -$MAX_SPEED, $MAX_SPEED));
    }
    return vec2<f32>(0.0, 0.0);
}

@compute @workgroup_size(8, 8, 1)
fn hydraulic_flux(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= E.w || gid.y >= E.h) { return; }
    var pipes = h_pipes();
    let x = i32(gid.x);
    let y = i32(gid.y);
    let me = h_state(vec2<i32>(x, y));
    let d1 = me.y + h_rain(x, y);
    let surface = me.x + d1;
    var old = vec4<f32>(0.0);
    if (E.has_flux != 0u) {
        old = h_flux(vec2<i32>(x, y));
    }
    var f = vec4<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        let o = pipes[i];
        let n = e_nb(x, y, o.x, o.y);
        if (n.z != 0i) {
            let s = h_state(n.xy);
            let other = s.x + (s.y + h_rain(n.x, n.y));
            f[i] = max(old[i] * $DAMP + $PIPE * (surface - other), 0.0);
        }
    }
    let sum = f.x + f.y + f.z + f.w;
    if (sum > d1) {
        let k = d1 / sum;
        f = vec4<f32>(f.x * k, f.y * k, f.z * k, f.w * k);
    }
    textureStore(out_tex, vec2<i32>(x, y), f);
}

@compute @workgroup_size(8, 8, 1)
fn hydraulic_erode(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= E.w || gid.y >= E.h) { return; }
    let x = i32(gid.x);
    let y = i32(gid.y);
    let me = h_state(vec2<i32>(x, y));
    var b = me.x;
    let d1 = me.y + h_rain(x, y);
    var s = me.z;
    let w = h_water(x, y);
    let d2 = max(d1 + w.x - w.y, 0.0);
    let v = h_velocity(w.z, w.w, d2);
    let sx = (h_state(e_at(x + 1i, y)).x - h_state(e_at(x - 1i, y)).x) * E.b.y;
    let sy = (h_state(e_at(x, y + 1i)).x - h_state(e_at(x, y - 1i)).x) * E.b.z;
    let s2 = sx * sx + sy * sy;
    let tilt = max(sqrt(s2 / (1.0 + s2)), $MIN_TILT);
    let speed = sqrt(v.x * v.x + v.y * v.y);
    let c = E.a.y * tilt * speed * min(d2, $DEPTH);
    if (c > s) {
        let e = E.a.z * (c - s);
        b = b - e;
        s = s + e;
    } else {
        let e = E.a.w * (s - c);
        b = b + e;
        s = s - e;
    }
    textureStore(out_tex, vec2<i32>(x, y), vec4<f32>(b, d2, s, me.w + sqrt(w.z * w.z + w.w * w.w)));
}

@compute @workgroup_size(8, 8, 1)
fn hydraulic_advect(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= E.w || gid.y >= E.h) { return; }
    let x = i32(gid.x);
    let y = i32(gid.y);
    let me = h_state(vec2<i32>(x, y));
    let w = h_water(x, y);
    let v = h_velocity(w.z, w.w, me.y);
    let px = f32(x) - v.x;
    let py = f32(y) - v.y;
    let fl_x = floor(px);
    let fl_y = floor(py);
    let fx = px - fl_x;
    let fy = py - fl_y;
    let i = i32(fl_x);
    let j = i32(fl_y);
    let s00 = h_state(e_at(i, j)).z;
    let s10 = h_state(e_at(i + 1i, j)).z;
    let s01 = h_state(e_at(i, j + 1i)).z;
    let s11 = h_state(e_at(i + 1i, j + 1i)).z;
    let top = s00 + (s10 - s00) * fx;
    let bot = s01 + (s11 - s01) * fx;
    textureStore(out_tex, vec2<i32>(x, y), vec4<f32>(me.x, me.y * E.b.x, top + (bot - top) * fy, me.w));
}
