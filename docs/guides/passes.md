# Passes: blur, distance transforms and erosion

Most of a graph compiles into one function of `uv`, evaluated once per pixel. That
is fast, but some operations need a field's *values* stored on a grid and read back:

- a **blur** reads hundreds of neighbours per pixel;
- a **distance transform** needs the nearest edge anywhere in the image;
- **erosion** is a simulation: each step reads the whole result of the step before.

These run as **passes**. A pass evaluates a field once at the pixel centres of its own
grid, stores the values, and later code reads them back by sampling. The CPU and GPU
backends bake passes the same way, and the editor caches each one between edits.

![outline.isoline and terrain.isoline: islands outlined from their distance field, and a blurred, eroded terrain](../img/passes.png)

## Multi-pass builtins

Call one like any other builtin. It stores its input on a grid, runs its kernels
there, and you read the result as an ordinary field.

| Builtin | Does |
|---|---|
| `blur(f, radius, kind=gaussian\|box)` | A separable blur of any field. `radius` is in uv units. |
| `distance_transform(mask, threshold=0.5)` | The exact signed distance to the edge of a mask, in uv units, negative inside (`mask ≥ threshold`). |
| `erode_thermal(h, steps, talus, rate, scale)` | Thermal weathering: steep slopes crumble until they are no steeper than `talus`. |
| `erode_hydraulic(h, steps, rain, capacity, dissolve, deposit, evaporate, scale, seed)` | Hydraulic erosion: rain flows downhill, carries sediment and deposits it. |
| `erosion_flow(…)`, `erosion_deposit(…)` | The same simulation's accumulated water flow and net deposition. |

[Builtins](../reference/builtins.md#multi-pass) has the full signatures and
defaults. Examples:

```isoline
// from examples/outline.isoline
let land = fbm(uv, freq=3, octaves=5)

let coast = distance_transform(land, threshold=level)
```

`examples/outline.isoline` outlines islands from their distance field, so the
coastline has an even width everywhere. `examples/terrain.isoline` blurs ridged
noise, then weathers and carves it with `erode_thermal` and `erode_hydraulic`, and
tints the wet ground with `erosion_flow`.

A signed distance field from a mask image is `distance_transform(image("mask.png").a)`
(`.r` for a greyscale mask).

## Multi-tap builtins

`normal_from_height`, `curvature` and `ao_from_height` read their input at several
offsets around each pixel: 4, 5 and 17 of them. A cheap input is simply evaluated
again at each one. A heavy one, such as a height built from many octaves of noise,
would make a GPU shader so large that it takes seconds to compile. So these builtins
evaluate a heavy input once, as a pass at the bake size, and sample it. In this
graph, `height` mixes about thirty octaves of noise, and both builtins read one pass
of it:

```isoline
// from tests/multitap/mossy.isoline
let albedo_col = mix(stone_col, moss_col, moss) * (0.55 + 0.45 * ao_from_height(height, radius=0.015, strength=1.5))

#[pos(1160, 120)]
let normal_map = normal_from_height(height, strength=4.0)
```

- **When.** When the input's estimated cost times the number of taps is over a
  budget: roughly a hundred noise octaves' worth. A few octaves read by a normal stay
  inline, while the same height read by `ao_from_height` (17 taps) usually becomes a
  pass. `isoline ir` shows the pass, named after the input's `let`.
- **What changes.** Normals are the same. Ambient occlusion moves by about 1% at most,
  because its taps interpolate between stored values. With `set tile = false`, the
  outermost pixels' taps clamp to the edge.
- **Where it cannot.** Under `at`, `warp`, `scatter` or `wrap`, the taps can land
  anywhere, so the input stays inline. If it is heavy, warning W0010 says so; make it
  a `pass` item to sample it instead.

## The `pass` item

A `pass` item stores any field on a grid you choose:

```isoline
// from examples/terrain.isoline
pass hills = blur(rough, soften) with res=128
pass weathered = erode_thermal(hills, steps=6, talus=0.5) with res=128
```

Use a `pass` item to:

- **choose the resolution** of an expensive step (`with res=256`);
- **compute once** a field that is read many times, for example at many `at()`
  coordinates (`examples/blur.isoline` builds a blur by hand this way);
- **see the cost** on the canvas: a pass is a node of its own, with its grid as
  subtitle.

Settings, after `with`:

- `res=N` gives an `N×N` grid (16 to 16384; params allowed). `res=auto`, the default,
  is the bake size (the preview size in the editor).
- `addr=wrap` or `addr=clamp` sets what happens at the edges. The default is `wrap`
  in a tiled graph, so the result still tiles, and `clamp` otherwise.

When a multi-pass builtin is the whole value of a `pass` item, it runs on the item's
grid and its result *is* the pass. Otherwise a blur or distance transform runs at the
bake size, and erosion on a fixed **512²** grid.

[The language reference](../reference/language.md#passes) has the full syntax and
rules: `pass` items are top level only, and inside a pass `texel` is the pass's
texel.

## How passes behave

- **Sampling.** Reading a pass interpolates bilinearly between the four nearest
  stored values. Reading an `auto` pass at the unmodified `uv` reads its texels
  exactly.
- **`at()`** moves where a pass is *sampled*, never what is inside it:
  `blur(h, r).at(q)` is the blurred field at `q`, while `blur(h.at(q), r)` blurs the
  warped field.
- **Sharing.** Two identical passes are computed once: two `blur(h, 0.01)` calls, or
  `erode_hydraulic` and `erosion_flow` with the same arguments, share one simulation.
- **Derivatives.** `normal_from_height` and `curvature` of a field that reads a pass
  step at least one pass texel, so normals don't show the grid.
- **Precision.** Passes store 32-bit floats on both backends.
- **Params.** A param that sets `steps`, `kind`, `res` or `addr` shapes the passes,
  so changing it recompiles. Other arguments (`radius`, `talus`, `rain`, …) can be
  dragged in the editor without recompiling.
- **Determinism.** The CPU gives bit-identical results on every machine and thread
  count, and the GPU on one adapter and driver, as for every graph. The CPU and GPU
  agree within `1e-3`; long erosion runs within a mean of `1e-3` and a maximum of
  `1e-2`.

## Resolution and cost

Blur and the distance transform give the same picture at any resolution, only
sharper, because their arguments are in uv units. Erosion does not: a step moves
material about one texel, so the same `steps` erodes less, in uv terms, on a finer
grid. That is why erosion has a fixed 512² default (so the editor's preview matches
the final bake) and why you choose its grid with `with res=…`.

Approximate costs, for an 8-core CPU and a mid-range GPU:

| Operation | Cost |
|---|---|
| `blur` | `2 · (2·r + 1)` reads per texel, `r` = the radius in texels. 2048² at radius 0.03 is about 0.3–0.6 s on the CPU, a few ms on the GPU. |
| `distance_transform` | Grows with the distance between shapes; about 10–20 ms on the GPU at 2048². |
| `erode_thermal` | About 0.2 s on the CPU, 10 ms on the GPU, for 512² × 200 steps. |
| `erode_hydraulic` | About 1.8 s on the CPU and 1.6 s on the GPU for 512² × 200 steps; 2048² is 16 times the work. |

## Limits and errors

- A blur radius over 512 texels of its grid is error E0312. Use a smaller radius, or
  a `pass` item with a lower `res`.
- An erosion argument out of range is error E0313: `steps` in `1..=2000`; `rate`,
  `dissolve`, `deposit` and `evaporate` in `0..=1`; `talus`, `rain` and `capacity`
  at least 0; `scale` above 0.
- On the GPU, a stage may read at most 16 passes, and a grid may not exceed the
  adapter's largest texture (usually 8192² or 16384²). Over these limits, or over the
  [GPU memory budget](cli.md#choose-a-backend), the bake fails before it starts,
  naming the pass; bake it with `--backend cpu`, or lower `res`.
- Long simulations run in GPU submissions of at most 16 passes each, which keeps them
  under the operating system's GPU watchdog and lets the editor cancel between them.
