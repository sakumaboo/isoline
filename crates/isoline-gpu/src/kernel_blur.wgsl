
// ---- blur: one direction, taps -m..m with host weights ----------------------
@group(0) @binding(3) var<storage, read> weights: array<f32>;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= K.w || gid.y >= K.h) { return; }
    let m = i32(K.taps);
    let x = i32(gid.x);
    let y = i32(gid.y);
    var acc = vec4<f32>(0.0);
    for (var k = -m; k <= m; k++) {
        let wk = weights[u32(abs(k))];
        var p = vec2<i32>(k_addr(x + k, i32(K.w)), y);
        if (K.axis != 0u) {
            p = vec2<i32>(x, k_addr(y + k, i32(K.h)));
        }
        acc = acc + wk * textureLoad(src, p, 0);
    }
    textureStore(out_tex, vec2<i32>(gid.xy), acc);
}
