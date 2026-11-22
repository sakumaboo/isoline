//! Example sources shared by the tests of this crate and of the editor.

/// A block-form graph: a two-output block, wires to specific output ports,
/// a literal binding, an expression binding and an implicit-value wire.
pub const BLOCKS: &str = "\
param scale: int = 6 in 1..32
param sea = 0.45

#[pos(40, 60)]
block terrain(freq: int = scale, sea: float = sea) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

block shade(h: float = terrain.height, m: float = terrain.coast, p = uv, soft: float = 0.004, k: float = sea * 2) -> (c: color, d: sdf) {
    (c: mix(#000000, #ffffff, h * m), d: as_sdf(length(p) - soft * k))
}

let warp = curl(uv, freq=3) * 0.02
let lit = terrain.height.at(uv + warp)

out height = lit
out coast = terrain.coast
out albedo = shade.c
";

pub const FNS: &str = "#[doc(\"A ring of radius r\")]
fn ring(p: vec2, r: float, w: float = 0.02) -> sdf = circle(p, r) |> onion(w)

fn tile(p: vec2, n: int) -> vec2 {
    let q = fract(p * n)
    q - 0.5
}

let shape = ring(tile(uv, 4), 0.3)
let m = shape |> fill
out o = m
";
