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
