// ---- operator kernels (docs/design/passes.md) ----------------------------------
// Mirrors isoline-cpu's kernels.rs: the same loops in the same order. The host
// fills `K` and, for the blur, the weights (isoline_core::kernel::blur_weights).
// `$FORMAT` and the `$…` constants are substituted by wgsl::kernel_source.

struct Kp {
    w: u32,
    h: u32,
    // Blur: the last tap index m (taps run from -m to m).
    taps: u32,
    wrap: u32,
    // Blur: 0 for x, 1 for y.
    axis: u32,
    _p0: u32,
    _p1: u32,
    _p2: u32,
    // Distance rows: 1/W and 1/H, and the half-texel shift.
    sx: f32,
    sy: f32,
    shift: f32,
    // Distance columns: the mask threshold.
    threshold: f32,
}

@group(0) @binding(0) var<uniform> K: Kp;
@group(0) @binding(1) var out_tex: texture_storage_2d<$FORMAT, write>;
@group(0) @binding(2) var src: texture_2d<f32>;

// Map texel index i into 0..n: Euclidean modulo (wrap) or clamp to the edge.
fn k_addr(i: i32, n: i32) -> i32 {
    if (K.wrap != 0u) {
        let r = i % n;
        return select(r, r + n, r < 0i);
    }
    return clamp(i, 0i, n - 1i);
}
