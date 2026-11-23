
// ---- distance transform: column stage, one invocation per column ------------
// isoline_core::kernel::edt_line: each run of one class is written once, from
// its two ends; under wrap the line starts at a class boundary.

fn inside_at(x: i32, y: i32) -> bool {
    return textureLoad(src, vec2<i32>(x, y), 0).r >= K.threshold;
}

fn put(x: i32, y: i32, v: f32) {
    textureStore(out_tex, vec2<i32>(x, y), vec4<f32>(v, 0.0, 0.0, 0.0));
}

@compute @workgroup_size(64, 1, 1)
fn columns(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= K.w) { return; }
    let x = i32(gid.x);
    let n = i32(K.h);
    let wrap = K.wrap != 0u;
    let c0 = inside_at(x, 0);
    var s = -1;
    for (var i = 1; i < n; i++) {
        if (inside_at(x, i) != c0) {
            s = 0;
            break;
        }
    }
    if (s < 0) {
        let v = select($NONE, -$NONE, c0);
        for (var y = 0; y < n; y++) { put(x, y, v); }
        return;
    }
    if (wrap) {
        for (var i = 0; i < n; i++) {
            if (inside_at(x, i) != inside_at(x, (i + n - 1) % n)) {
                s = i;
                break;
            }
        }
    }
    var a = 0;
    loop {
        if (a >= n) { break; }
        let c = inside_at(x, (s + a) % n);
        var b = a;
        loop {
            if (b + 1 >= n) { break; }
            if (inside_at(x, (s + b + 1) % n) != c) { break; }
            b = b + 1;
        }
        let has_before = wrap || a > 0;
        let has_after = wrap || b < n - 1;
        for (var off = a; off <= b; off++) {
            var d = 2147483647i;
            if (has_before) { d = off - a + 1; }
            if (has_after) { d = min(d, b + 1 - off); }
            put(x, (s + off) % n, f32(d) * select(1.0, -1.0, c));
        }
        a = b + 1;
    }
}

// ---- distance transform: row stage, one invocation per texel ----------------
// The nearest texel of the other class, searching outwards along the row until
// (k/W)² is no better than the best candidate.

fn other(g: f32, inside: bool) -> f32 {
    if ((g < 0.0) != inside) { return 0.0; }
    return abs(g) * K.sy;
}

@compute @workgroup_size(8, 8, 1)
fn rows(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= K.w || gid.y >= K.h) { return; }
    let x = i32(gid.x);
    let y = i32(gid.y);
    let w = i32(K.w);
    let wrap = K.wrap != 0u;
    let g = textureLoad(src, vec2<i32>(x, y), 0).r;
    let inside = g < 0.0;
    let a0 = other(g, inside);
    var best = a0 * a0;
    var k = 1;
    loop {
        if (wrap && 2 * k > w) { break; }
        if (!wrap && k > x && x + k >= w) { break; }
        let kx = f32(k) * K.sx;
        let kk = kx * kx;
        if (kk >= best) { break; }
        var left = x - k;
        var right = x + k;
        if (wrap) {
            left = (x + w - k) % w;
            right = (x + k) % w;
        }
        if (left >= 0) {
            let a = other(textureLoad(src, vec2<i32>(left, y), 0).r, inside);
            let c = kk + a * a;
            if (c < best) { best = c; }
        }
        if (right < w) {
            let a = other(textureLoad(src, vec2<i32>(right, y), 0).r, inside);
            let c = kk + a * a;
            if (c < best) { best = c; }
        }
        k = k + 1;
    }
    var d = sqrt(best) - K.shift;
    if (best > $NONE_SQ) { d = $FAR; }
    put(x, y, select(d, -d, inside));
}
