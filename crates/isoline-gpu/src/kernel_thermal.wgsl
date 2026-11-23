
// ---- thermal: two passes per step ---------------------------------------------

fn t_thr(dx: i32, dy: i32) -> f32 {
    if (dx != 0i && dy != 0i) { return E.a.z; }
    if (dx != 0i) { return E.a.x; }
    return E.a.y;
}

// h -> (h, k): the texel sends k * e_i to each neighbour i below the talus.
@compute @workgroup_size(8, 8, 1)
fn thermal_outflow(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= E.w || gid.y >= E.h) { return; }
    var nb = array<vec2<i32>, 8>(
        vec2<i32>(-1i, -1i), vec2<i32>(0i, -1i), vec2<i32>(1i, -1i), vec2<i32>(-1i, 0i),
        vec2<i32>(1i, 0i), vec2<i32>(-1i, 1i), vec2<i32>(0i, 1i), vec2<i32>(1i, 1i),
    );
    let x = i32(gid.x);
    let y = i32(gid.y);
    let h = textureLoad(src, vec2<i32>(x, y), 0).r;
    var sum = 0.0;
    var most = 0.0;
    for (var i = 0; i < 8; i++) {
        let o = nb[i];
        let n = e_nb(x, y, o.x, o.y);
        if (n.z != 0i) {
            let e = h - textureLoad(src, n.xy, 0).r - t_thr(o.x, o.y);
            if (e > 0.0) {
                sum = sum + e;
                most = max(most, e);
            }
        }
    }
    var k = 0.0;
    if (sum > 0.0) {
        k = E.a.w * most / sum;
    }
    textureStore(out_tex, vec2<i32>(x, y), vec4<f32>(h, k, 0.0, 0.0));
}

// (h, k) -> h: subtract the texel's outflow, add its neighbours' towards it.
@compute @workgroup_size(8, 8, 1)
fn thermal_apply(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= E.w || gid.y >= E.h) { return; }
    var nb = array<vec2<i32>, 8>(
        vec2<i32>(-1i, -1i), vec2<i32>(0i, -1i), vec2<i32>(1i, -1i), vec2<i32>(-1i, 0i),
        vec2<i32>(1i, 0i), vec2<i32>(-1i, 1i), vec2<i32>(0i, 1i), vec2<i32>(1i, 1i),
    );
    let x = i32(gid.x);
    let y = i32(gid.y);
    let me = textureLoad(src, vec2<i32>(x, y), 0);
    let h = me.x;
    var sum = 0.0;
    var inflow = 0.0;
    for (var i = 0; i < 8; i++) {
        let o = nb[i];
        let n = e_nb(x, y, o.x, o.y);
        if (n.z != 0i) {
            let other = textureLoad(src, n.xy, 0);
            let t = t_thr(o.x, o.y);
            let out = h - other.x - t;
            if (out > 0.0) {
                sum = sum + out;
            }
            let inc = other.x - h - t;
            if (inc > 0.0) {
                inflow = inflow + other.y * inc;
            }
        }
    }
    let v = h - me.y * sum + inflow;
    textureStore(out_tex, vec2<i32>(x, y), vec4<f32>(v, 0.0, 0.0, 0.0));
}
