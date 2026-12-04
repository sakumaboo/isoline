# Tiling and outputs

This guide covers how isoline makes textures that tile, and how outputs are written
to files.

## Tiling

`set tile = true`, the default, makes every output periodic over `uv ∈ [0,1)²`: the
right edge continues into the left, the bottom into the top. Tiling is a property of
the graph, not a filter applied afterwards.

- **Lattice noise** (`value`, `perlin`, `worley` and friends): with tiling on, `freq`
  must be a constant, and it is rounded to a whole number of cells across the
  texture (warning W0001 when it changes).
- **Simplex noise** tiles with an even frequency in y, so `freq` is rounded to an
  even number.
- **fBm and friends** (`fbm`, `ridged`, `billow`) round each octave's frequency. The
  default `lacunarity` of 2 keeps the intended spectrum.
- **Domain warping** stays tileable when the warp is built from tileable nodes.
- **SDFs**: `repeat(p, n)` with a whole `n` tiles by construction. A shape that
  crosses the edge of the texture needs `wrap(s)`, which takes the nearest of the 3×3
  neighbouring copies. `bricks` and `cells` check neighbouring cells themselves, so
  their shapes may overhang a cell.
- **Finite differences** (`normal_from_height`, `curvature`, `ao_from_height`) sample
  the function itself at `uv ± ε`, so they have no seams.
- **`scatter`** rounds `density` to a whole number of cells.
- **Images** read with `image()` and **passes** wrap at the edges in a tiled graph.

With `set tile = false`, frequencies may be any value, even one that varies, and
nothing wraps.

To see seams: press `t` in the editor to tile the preview 2×2 or 3×3; bake with
`isoline build --tile 2x2` to write a repeated `NAME.tiled.png`; or run `isoline
check --seams` to measure them (exit 1 when an output does not tile).

## Non-square outputs

A bake can be any W×H: `isoline build --size 2048x1024`, `size = "2048x1024"` in a
target, a width and height in the editor's export dialog, and `:size 512x256` or
`:size 2:1` for the preview. For example, a spherical projection needs 2:1.

- **`uv` is 0..1 on each axis**, whatever the size. On a 2:1 texture one unit of
  `uv.x` spans twice the pixels of one unit of `uv.y`, so features stretch: a
  circle of radius 0.25 is an ellipse twice as wide as it is tall, and
  `fbm(uv, freq=4)` has cells twice as wide as tall. The same graph baked at 1024²
  and at 2048×1024 computes the same values, sampled more finely across.
- **`texel` is `(1/W, 1/H)`**: one pixel per axis. Finite differences
  (`normal_from_height`, `curvature`, `ao_from_height`) step one texel on each axis.
- **Passes** with `res=auto` (the default) are W×H. A `res=N` pass stays N², and
  reading it on a W×H texture resamples it. `blur` and `distance_transform` run on
  a W×H pass too, so a blur radius is in `uv` on each axis: a blur of radius 0.05
  spans 5% of the width across and 5% of the height down. The erosion builtins
  simulate on 512² unless they are the value of a `pass` with its own `res`
  (`with res=auto` for W×H).
- **Tiling** works at any size: `uv` wraps on each axis, so a graph that tiles at
  1024² tiles at 2048×1024 too. Noise frequencies are rounded per texture, not per
  pixel, so a stretched graph needs no change. `isoline check --seams --size
  2048x1024` measures it at that size.

**Square features.** To keep features round on a non-square texture, scale `uv` by
the aspect on the longer axis. The aspect is `texel.y / texel.x` (W / H):

```isoline
let aspect = texel.y / texel.x
// 2 on a 2:1 texture, 0.5 on 1:2
let p = uv * vec2(max(aspect, 1.0), max(1.0 / aspect, 1.0))
out height = fbm(p, freq=4)
```

On 2:1 this gives 8 cells across and 4 down, all square. It tiles when the aspect
is a whole number either way (2:1, 1:2, 3:1): the longer axis then covers a whole
number of periods. At 4:3 or 16:9 it covers 1.33 or 1.78 periods and leaves a
seam, so either keep the stretched `uv` there or scale by a whole number of your
choice (`uv * vec2(2.0, 1.0)`), accepting slightly non-square cells.

There is no `aspect` implicit value. `texel.y / texel.x` already gives it, and a
new implicit name would be reserved in every graph, breaking those that already
use `aspect` as a param or node name. Because it comes from `texel`, the recipe
also follows a pass's own grid, and an output's own size (below).

## Per-output export: preview-only outputs and sizes

Two attributes on an `out` say how it is exported. They live in the graph, so a
graph without a manifest keeps them:

```isoline
#[size(2048, 1024)]
out albedo = mix(#2b1d14, #c47a52, fbm(uv, freq=4))
#[size(512)]
out roughness = fbm(uv, freq=8)
#[export(false)]
out debug_mask = step(0.5, fbm(uv, freq=4))
```

- **`#[export(false)]`** makes an output preview-only. It shows in the editor's
  preview tabs and on its node, but `isoline build`, F5 and Export skip it, and
  `check --seams` does not measure it. `#[export]` and `#[export(true)]` are the
  default. When every output is preview-only, `build` writes nothing and says so.
- **`#[size(N)]` or `#[size(W, H)]`** is the output's own size. An output without
  one is baked at the bake size (`--size`, the target's `size`, the export
  dialog's size).
- **`--scale F`** (and the export dialog's ×¼ ×½ ×1 ×2 ×4, or a typed factor)
  multiplies every output's size, its own or the bake size, keeping their ratios:
  ×¼ for quick previews and ×2 for final bakes from the same graph. Sides are
  rounded and kept in 1..=16384.

They are two attributes rather than one: each is set and cleared on its own (the
eye on a node writes only `export`, its size field only `size`), and `size`
reads like `--size`.

**Precedence**, highest first:

| Setting | 1 | 2 | 3 |
|---|---|---|---|
| Which outputs | `--only` | the target's `only` | the graph's `#[export]` |
| An output's size | `[target.outputs.NAME] size` | the graph's `#[size]` | the bake size |

`--only` or `only` names exactly what is baked, preview-only outputs included.
`--size` changes the bake size only, so outputs with a size of their own keep it;
`--scale` applies after all of these.

**What a size means.** Each output is its own texture:

- `uv` is still 0..1 on each axis, and **`texel` follows the output's own size**:
  `(1/W, 1/H)` of that output. Finite differences step one of its texels.
- **Outputs that share a size share one bake**, so a graph whose outputs all use
  the bake size costs what it always did. Each further size is a compile and a
  bake of the outputs at that size.
- **Passes keep their `res`.** An `auto` pass is baked at the size of the outputs
  reading it; a `res=N` pass stays N². An output at another size reads a pass
  through `.at(uv)` or its value, which resamples it, as on a non-square texture.
- **Tiling** is per output: `check --seams` measures each exported output at its
  own size (others at `--size`, 256² by default) and reports that size.

## Outputs and file formats

Each `out NAME = expr` is one output. The graph decides *what* is computed; the
command line and the manifest decide *how* it is written, so the maths and the
packaging diff separately.

| Output type | Channels | PNG default | EXR |
|---|---|---|---|
| `float` | 1 (grey) | 16-bit, linear | 32-bit float |
| `sdf` | 1 (grey) | 16-bit, stored as `0.5 + d` | 32-bit float, the raw distance |
| `vec2` | written as RG, with B = 0 | 8-bit, linear | 32-bit float |
| `vec3` | 3 | 8-bit, linear | 32-bit float |
| `vec4` | 4 | 8-bit, linear | 32-bit float |
| `color` | 4 (RGB when alpha is always 1) | 8-bit, **sRGB** | 32-bit float, linear |

- Formats: **PNG**, 8 or 16 bits, grey, RGB or RGBA; and **OpenEXR**, 16-bit half or
  32-bit float, grey, RGB or RGBA. Choose with `--format` and `--bits`, or per output
  in the [manifest](cli.md#the-project-manifest).
- Files are named `{out_dir}/{graph}_{output}.{ext}` unless a target names them.
- **SDF outputs in PNG.** Distances are in uv units, so `0.5 + d` maps every distance
  that fits in the texture to [0, 1]. A 16-bit PNG keeps about 1.5e-5 uv of
  precision, and the shape's edge sits at mid-grey. Use EXR for raw signed values.
- **Normal maps** from `normal_from_height` are encoded to [0, 1] in the OpenGL
  convention (Y+); pass `flip_y=true` for DirectX.
- Values are quantised as `floor(clamp(v, 0, 1) · (2^bits − 1) + 0.5)`. PNG and EXR
  files are written the same way every time (fixed compression, no timestamps), and
  files whose bytes would not change are not rewritten.

## Channel packing

`pack(r=, g=, b=, a=)` packs `float` fields into the channels of one texture. A
missing channel is 0 (`a` is 1). Because packing is an ordinary expression, any
layout (ORM, MRAO, …) is one line, and the same values can also be written as
outputs of their own; shared work is computed once.

```isoline
// from examples/bricks.isoline
out orm = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

## Images in

`image("rock.png")` reads a PNG or EXR file as a colour field, so a graph can start
from a painted mask or a heightmap. In a tiled graph it wraps at the edges. See
[Image inputs](../reference/language.md#image-inputs) for formats, colour spaces and
addressing.
