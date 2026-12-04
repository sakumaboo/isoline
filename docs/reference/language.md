# The isoline language

This page specifies the `.isoline` language: its syntax, types and rules. For a
gentler start, see [Getting started](../getting-started.md). The functions you can
call are listed in [Builtins](builtins.md).

A graph file is a list of **items** (`param`, `let`, `out`, `set`, `pass`, `block`,
`fn`). Every value is a **field**: a function of the domain coordinate `uv`. The
compiler turns the whole file into one program that computes every output at every
pixel.

```isoline
// A complete graph: tileable cells, with a height, a normal map and a colour.
param scale: int = 6 in 1..32

let cells = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert

out height = height
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

## Lexical structure

- Source is UTF-8. Whitespace and newlines are not significant: every item starts
  with a keyword, so no separators are needed, and a pipeline may continue on the
  next line.
- Comments run from `//` to the end of the line.
- Identifiers: `[A-Za-z_][A-Za-z0-9_]*`.
- Numbers: `12`, `0.5`, `.5`, `1e-3`. A number without `.` or an exponent is an `int`.
- Colour literals: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`. They are written in sRGB and
  converted to linear at compile time.
- `#[` (with nothing between the two characters) opens an attribute list. Any other
  `#` starts a colour literal; `# [` is an invalid colour.
- Strings: `"…"`, on one line, with the escapes `\"` and `\\` only. A string is
  allowed only as a whole attribute argument (`#[doc("…")]`) or a whole call argument
  for a builtin's `string` parameter (`image("rock.png")`). Write paths with `/`:
  `\` is an escape.
- Keywords: `param let out set in block fn pass with`.
- Operators and punctuation: `+ - * / %  |>  .  ,  :  =  ..  ->  ( ) [ ] { }  #[`.

## Items

```text
param NAME [: TYPE] = EXPR [in LO..HI]          // a tweakable constant
let   NAME [: TYPE] = EXPR                      // a named field
out   NAME [: TYPE] = EXPR                      // an output texture
set   NAME = EXPR                               // a graph setting: tile, seed
pass  NAME [: TYPE] = EXPR [with res=…, addr=…] // a field stored on a grid
block NAME(IN [: TYPE] = EXPR, …) -> OUT [: TYPE] { BODY }       // one node
block NAME(IN [: TYPE] = EXPR, …) -> (OUT [: TYPE], …) { BODY }  // several outputs
fn    NAME(P: TYPE [= EXPR], …) -> TYPE = EXPR                    // a reusable function
fn    NAME(P: TYPE [= EXPR], …) -> TYPE { BODY }
#[ATTR, …]                                      // editor metadata, before any item
```

- **Define before use.** A name must be defined above the place that uses it. This
  keeps files readable from top to bottom and makes cycles impossible. Using a later
  name is E0201.
- **One namespace.** Params, lets, passes, blocks and fns share one top-level
  namespace; outs have their own. Defining a name twice is E0207, and so is taking the name
  of an implicit value (`uv`, `texel`, `pi`, `tau`, `true`, `false`) or a builtin.
  An `out` may share a `let`'s name (`let height = …` and `out height = height`).
- An optional `: TYPE` annotation is checked against the value (E0301 on mismatch).

### Params

A `param` is a compile-time constant you can override from the command line, from
`isoline.toml` and with the editor's sliders.

- Its type is `int`, `float`, `vec2`, `vec3`, `vec4` or `color` (anything else is
  E0301). Without an annotation the type is the value's.
- The value must fold to a constant (E0303): numbers, other params and arithmetic on
  them; for a vector or colour, a constructor of constants (`vec2(0.1, 0.0)`,
  `rgb(1.0, 0.5, 0.0)`), a colour literal, a scalar that splats
  (`param s: vec3 = 0.5`), or arithmetic, negation and swizzles of those.
- `in LO..HI` gives the slider range. On a vector it applies to every component. A
  value outside the range is warning W0002. A `color` param takes no range (E0307).
- A `color` value is linear RGBA, exactly as the literal means it.

```isoline
param rows: int = 8
param gap = 0.03 in 0.0..0.1
param offset = vec2(0.1, 0.0) in -1.0..1.0
param tint: color = #ffcd75
param tiles: vec2 = 4.0 // splat: vec2(4.0, 4.0)

let shift = offset * tiles
out albedo = tint * (1.0 - gap * rows) + vec4(shift.x, shift.y, 0.0, 0.0)
```

How to override params: [`--param`](../guides/cli.md#params) on the command line and
`params` in a [manifest target](../guides/cli.md#the-project-manifest).

### Settings

| Setting | Values | Default | Meaning |
|---|---|---|---|
| `tile` | `true` / `false` (or `1` / `0`) | `true` | Make every output periodic over `uv ∈ [0,1)²`. See [Tiling](../guides/tiling-and-outputs.md#tiling). |
| `seed` | `int` | `0` | The graph's seed, mixed with each node's `seed=` and the CLI's `--seed`. |

An unknown setting is E0208.

## Expressions

```text
expr     := pipe
pipe     := additive ( "|>" IDENT [ "(" args ")" ] )*
additive := term (("+" | "-") term)*
term     := unary (("*" | "/" | "%") unary)*
unary    := "-" unary | postfix
postfix  := primary ( "." IDENT [ "(" args ")" ] )*
primary  := NUMBER | COLOR | IDENT | IDENT "(" args ")" | "(" expr ")" | stops
args     := [ arg ("," arg)* [","] ]
arg      := [ IDENT "=" ] expr
stops    := "[" expr ":" expr ("," expr ":" expr)* [","] "]"
```

The parser rewrites the sugar below into plain calls:

- **Pipe**: `a |> f(b, k=c)` is `f(a, b, k=c)`, and `a |> f` is `f(a)`.
- **Method call**: `a.f(b)` is `f(a, b)`, so `h.at(q)` is `at(h, q)`.
- **Swizzle**: `.x`, `.xy`, `.rgb`, `.yx`, …: one to four components from `xyzw` or
  `rgba`, without parentheses.
- **Gradient stops**: `[t0: v0, t1: v1, …]` is a compile-time list of positions and
  values, valid only as a builtin argument (E0306 elsewhere). Positions should
  ascend (W0004).

Arguments are positional or named (`fbm(uv, octaves=6)`); a positional argument
after a named one is E0210. Unknown, missing, repeated and extra arguments are
E0203, E0204, E0205 and E0206.

## The domain: `uv` and `at`

Every expression is a field over the domain coordinate `uv`: a `vec2` in `[0,1)²`,
with the origin at the top left and `v` pointing down (the image convention).
`at(f, q)`, or `f.at(q)`, evaluates the field `f` with `uv` replaced by `q`. That one
operation gives you:

- domain warping: `fbm(uv, freq=4).at(uv + 0.05 * curl(uv, freq=2))`;
- finite differences: `normal_from_height(h)` samples `h` at `uv ± ε` (a heavy `h`
  is evaluated once, as a pass, and sampled: see
  [multi-tap builtins](../guides/passes.md#multi-tap-builtins));
- wrap-aware SDFs: `wrap(s)` takes the minimum of `s` over the 3×3 neighbouring
  copies of the tile;
- scatter: `scatter(shape, …)` evaluates `shape` at each copy's local coordinate, so
  a shape is an ordinary expression: `star(uv, 0.03) |> scatter(density=8)`.

Implicit values: `uv`; `texel` (`vec2`, the size of one pixel, `1/size`); `pi`;
`tau`; `true` and `false`.

## Types

| Type | Components | Notes |
|---|---|---|
| `float` | 1 | |
| `int` | 1 | Compile-time only (octaves, counts, seeds, periods). Every `int` expression must fold to a constant; it coerces to `float`. |
| `vec2`, `vec3`, `vec4` | 2, 3, 4 | Component-wise arithmetic. |
| `color` | 4 | Linear RGBA. Distinct from `vec4` so that outputs know to encode it as sRGB. |
| `sdf` | 1 | A signed distance in uv units, negative inside. |
| `stops` | – | A gradient list; only valid as a builtin argument. |
| enum names | – | `basis=simplex`, `mode=multiply`; only valid as builtin arguments. |

**Coercions** (implicit, one step):

- `int` → `float`;
- `float` → `vecN` or `color` (a splat), where a generic `T` is being unified;
- `sdf` → `float` (a distance is a number; the reverse needs `as_sdf(x)`);
- `vec4` and `color` unify to `color`, so outputs stay colour-tagged.

**Arithmetic**: `T op T`, `T op float` and `float op T` for `T` in `float`, `vecN`,
`color`. `sdf + float`, `sdf - float` and `sdf * float` stay `sdf` (an offset or a
uniformly scaled distance field is still one). `sdf + sdf` is E0302: combine shapes
with `union`, `smooth_union`, `subtract`, `min` or `max`. A builtin that returns
`sdf` promises a distance (or a bound on one); the checker cannot prove it, so this
is a documented convention per builtin.

**Builtin parameter kinds**, as shown in [Builtins](builtins.md): a concrete type;
a generic `T` (all `T` parameters of a call unify, and a `float` splats into a vector
`T`); `const int` and `const float` (must fold to a constant, E0303); `field T`
(passed unevaluated, so the builtin can sample it at other coordinates); an enum
(`gaussian|box`); `string`; a path (a `string` naming a file).

## Colours

Every way of writing a colour gives a linear RGBA `color`.

| Builtin | Arguments | Meaning |
|---|---|---|
| `#ff8800`, `#f80`, `#ff8800cc` | literal | sRGB, decoded to linear |
| `rgb(r, g, b)`, `rgba(r, g, b, a)` | floats 0–1 | linear, not converted |
| `srgb(r, g, b)`, `srgba(r, g, b, a)` | floats 0–1 | sRGB-encoded, decoded to linear; alpha linear |
| `rgb8(r, g, b)`, `rgba8(r, g, b, a)` | 0–255 | 8-bit sRGB as in CSS, decoded; alpha is `a / 255` |
| `hsv(h, s, v)`, `hsva(h, s, v, a)` | floats | HSV on sRGB-encoded values, decoded to linear |
| `hsl(h, s, l)`, `hsla(h, s, l, a)` | floats | HSL (as in CSS) on sRGB-encoded values, decoded |
| `gray(v)`, `graya(v, a)` | float 0–1 | `srgb(v, v, v)` |
| `hex("#ff8800")` | a string | the same as the literal `#ff8800` |

- **Hue is in turns**: `h` from 0 to 1 goes once round the wheel (red 0, yellow 1/6,
  green 1/3, cyan 1/2, blue 2/3, magenta 5/6) and wraps. For degrees, write
  `hsv(30 / 360, …)`.
- HSV is `v · mix(1, hue(h), s)` and HSL is `l + s · (hue(h) − ½) · (1 − |2l − 1|)`,
  where `hue(h)` per channel is `clamp(|fract(h + k) · 6 − 3| − 1, 0, 1)` for
  `k` = 0, 2/3, 1/3. sRGB decoding is the standard curve (linear below 0.04045).
- Any argument can be a field: the conversion then runs per pixel. `hex`'s argument
  must be a string holding a colour literal (E0311 otherwise).
- `rgb8(255, 136, 0)`, `srgb(1.0, 136 / 255, 0.0)`, `hex("#ff8800")` and `#ff8800`
  are the same colour. `examples/swatches.isoline` shows them side by side.

## Blocks

A `block` is one node on the editor's canvas: a piece of code with declared inputs
and outputs. Its header binds each input, either to a wire (`d: sdf = shape`, a
reference to another node's output) or to a literal (`soft: float = 0.004`, shown on
the node as a widget). Its body sees only its inputs; its last expression is its
output.

```isoline
param rows: int = 8
param cols: int = 4
param gap = 0.03 in 0.0..0.1

#[pos(320, 80), doc("Chipped brick distance field")]
block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
    let b = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
    let chip = fbm(uv, freq=16, octaves=4) * 0.04
    (b + chip) |> round(0.01)
}

#[pos(600, 80), preview]
block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
    d |> fill(soft=soft)
}

out height = mask * (0.85 + 0.15 * perlin(uv, freq=24))
```

A block is an *instance*, evaluated once per coordinate like a `let`. The reusable
kind is a [`fn`](#functions). A block graph means exactly the same as the same graph
written with plain `let`s: replace each block with its body's `let`s and each input
with its binding. Both compile to identical code.

### Inputs and outputs

- **Names.** The block's name is a top-level name. Input names and body `let` names
  are local: they may repeat top-level names (`rows: int = rows` is the usual way to
  pass a param in), but not builtin or implicit names (E0207) or each other (E0219
  for two inputs or two outputs; E0207 for a body `let`). An input and an output may
  share a name (`block blur(h = h) -> h { … }`).
- **Output names** may not be swizzles (`x`, `rgb`, `xy`, …), builtin names, implicit
  names or the names of `fn`s defined above (E0218), because `B.NAME` would then read
  as a swizzle or a call.
- **Bindings.** An input's binding is an ordinary expression, checked in the
  enclosing (top-level) scope at the block's position. The editor shows a binding to
  a name or `name.output` as a wire, a literal (a number, a negated number, a colour,
  `true`/`false`) as a widget, and any other expression (`= gap * 2`) as code. The
  compiler treats all three alike.
- **Unconnected inputs.** An input without a binding parses, so that the editor can
  remove a wire, but is error E0220. The body is still checked.
- **Types** of inputs and outputs are optional and inferred, as for `let`. An input
  bound to a param or a literal is a constant inside the body, so `bricks(uv,
  rows=rows)` works through a port. Gradients and enum values cannot pass through a
  block (E0306).
- **The tail.** A block with one output ends in a plain expression, or a one-entry
  named tail. A block with several outputs must end in a named tail,
  `(height: h, mask: m)`, that names every declared output exactly once, in any
  order (E0217 otherwise). One output may be written `-> m: float` or
  `-> (m: float)`.

### Closed scope

A body sees only its inputs, its own `let`s (define before use), builtins, the `fn`s
defined above the block, and the implicit values. Top-level params, lets and other
blocks are not visible, even when defined earlier: using one is E0214, whose note
suggests adding an input. Params reach a block only through a port. `uv` inside a
body is the same coordinate as outside, and `set tile` and `set seed` apply
everywhere.

Input bindings belong to the enclosing scope: in `block f(a = 1, b = a)`, `b` is
bound to the *top-level* `a`.

A body holds only `let`s and the tail. `param`, `out`, `set`, `pass` and nested
blocks inside a body are E0101; an attribute inside a body is E0102.

### Referencing outputs

- `NAME.out` is output `out` of block `NAME`.
- A bare `NAME` is the block's only output (`mask` is `mask.m`). For a block with
  several outputs a bare reference is E0216, which lists them.
- Any other `.b` keeps its usual meaning on the bare reference: a swizzle
  (`mask.x`) or a method call (`mask.at(q)` is `at(mask.m, q)`). If `b` is none of
  these, it is E0215 ("did you mean …?").
- A parenthesised receiver is a bare reference: `(terrain).height` is
  `height(terrain)`, so E0216.
- Calling a block, `mask(uv)`, is E0202.

A block output can be used anywhere a top-level `let` can.

### Ordering

A block's input bindings may use only names defined above the block (E0201
otherwise, also for the block itself), so the graph has no cycles. Inside a body,
`let`s are define-before-use too, and the tail sees all of them. When you wire a
later node into an earlier one on the canvas, the editor moves the source's
definition above its user.

### Fields and `at()`

A block output is a field over `uv`, like a `let`. `mask.at(q)` evaluates the block
at `q`, *including its inputs*: input bindings are fields too. A binding to a param
or a literal is constant, so it does not change. Field-taking builtins
(`normal_from_height`, `wrap`, …) sample block outputs the same way.

```isoline
param scale: int = 6 in 1..32

#[pos(40, 60), doc("Ridged heightfield with a coast mask")]
block terrain(freq: int = scale, sea: float = 0.45) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

let warp = curl(uv, freq=3) * 0.02
let warped = terrain.height.at(uv + warp) // evaluates terrain at uv + warp

out height = warped
out coast = terrain.coast
out normal = normal_from_height(warped, strength=2.0)
```

Here `terrain.at(uv + warp)` or `out h = terrain` would be E0216, and
`terrain.heigth` is E0215 ("did you mean `height`?").

## Attributes

`#[a, b(…), …]` attaches editor metadata to the top-level item that follows it.
Several groups may be stacked. An argument is an expression or a string; colour
literals work (`#[color(#ffb000)]`). Attributes never change what a graph computes
at a given size: removing them all gives the same program. Two of them, `export`
and `size` on an `out`, say which outputs are written and at what size
([Per-output export](../guides/tiling-and-outputs.md#per-output-export-preview-only-outputs-and-sizes)).
An attribute problem is a warning,
never an error that stops a bake (a syntax error inside `#[...]` is still a parse
error). Because `#[pos]` is in the source, moving a node on the canvas is a one-line
diff.

| Attribute | Arguments | Meaning (for the editor) |
|---|---|---|
| `pos(x, y)` | two number literals, possibly negated | The node's position on the canvas, in canvas units (logical pixels at 100% zoom). The editor writes integers. |
| `preview`, `preview(name)` | none; on a block, optionally one of its outputs | Show a live thumbnail under the node: of output `name`, else the block's first output; on a `let`, `param` or `out`, its value. An unknown output is W0006 and the first output is shown. |
| `collapsed` | none | Draw the node folded to its header. |
| `color(#hex)` | one colour literal | Tint the node's header. |
| `doc("…")` | one string | A description, shown in the node's tooltip and in hover help. |
| `export`, `export(false)` | none, `true` or `false` | On an `out`: `export(false)` makes it preview-only, shown in the editor but skipped by `build`, F5 and Export (#152). |
| `size(N)`, `size(W, H)` | one or two whole numbers in 1..=16384 | On an `out`: its own export size instead of the bake size (#215). |
| `uv(dx, dy)`, `texel(dx, dy)`, `pi(dx, dy)`, `tau(dx, dy)` | two number literals, possibly negated | Where the item's own `uv` (or `texel`, `pi`, `tau`) node sits, relative to the item's node. The default is `(-160, 0)`, each further one 60 lower. Ignored when the item does not read that value. |

- Any attribute may appear on any item; the editor ignores those that mean nothing
  there (for example `preview` on a `set`, or `pos` on a `fn`).
- An unknown attribute is W0005. Its arguments are only parsed, so future
  attributes parse today.
- A known attribute with the wrong arguments is W0006 and is ignored. Arguments are
  matched syntactically, never name-resolved.
- A known attribute given twice on one item is W0007; the last one wins.

## Functions

A `fn` is a reusable function that you call like a builtin. Each call is replaced by
the function's body with the arguments substituted, so a call computes exactly what
the expression written out by hand would.

```isoline
#[doc("A ring of radius r and half-width w")]
fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = circle(p, r) |> onion(w)

fn tile(p: vec2, n: int) -> vec2 {
    let q = fract(p * n)
    q - 0.5
}

out rings = ring(tile(uv, 4), 0.3) |> fill
```

### Form

- Two body forms: `fn NAME(…) -> TYPE = EXPR`, and `fn NAME(…) -> TYPE { let… EXPR }`,
  which is parsed like a block body. A named tail in a `fn` is E0224: a function
  returns one value.
- Parameters are `NAME: TYPE` or `NAME: TYPE = DEFAULT`. The type is required
  (E0221) and is one of `int`, `float`, `vec2`, `vec3`, `vec4`, `color` and `sdf`
  (E0213 otherwise). A parameter with a default may come before one without, because
  arguments can be named.
- The return type after `->` is required (E0101 without it). The result is checked
  against it like `let x: T = …` (E0301 on mismatch).
- There are no generic parameters: a function that should work on `float` and `vec3`
  is written twice, under two names.
- `#[doc("…")]` is the function's description in tooltips. The editor ignores the
  other attributes on a `fn`, which is not a node.

### Scope and names

- **Closed scope, as for blocks.** A body and its defaults see only the parameters,
  the body's own `let`s, builtins, implicit values and the `fn`s defined above.
  Using a top-level param, `let` or block is E0214. A default may use the parameters
  before it (`fn f(a: float, b: float = a * 2)`). `uv` is the caller's coordinate,
  so `p: vec2 = uv` behaves like a builtin's `p` parameter.
- **No recursion.** A `fn` may call only `fn`s defined above it. Calling a later one
  is E0201, calling itself E0223.
- **Where calls go.** Anywhere a builtin can be called: top-level `let`s, `out`s and
  params (`param p = half(4.0)` folds to `2.0`), block input bindings, block bodies
  and other `fn`s.
- **Names.** A `fn`'s name is a top-level name (E0207 on redefinition). It may not be
  a builtin's name (E0222). A bare `fn` name that is not called is E0211.
  Parameter names are local; two with one name are E0219.

### Calls

A call binds its arguments exactly like a builtin call: positional and named
arguments, the pipe and method forms (`x |> ring(0.3)` is `ring(x, 0.3)`), and
defaults. Each argument is checked in the caller's scope and must be assignable to
its parameter in one implicit step, so a `float` splats into a `vec2` parameter and
an `sdf` passes as a `float` (E0301 otherwise). Gradients and enum names cannot be
passed.

Constness is checked per call, as if the call were written out: `fbm(uv,
octaves=n)` in a body works when the caller passes a constant `n`. Errors that depend
on argument values (E0303, E0304) are reported at the call, with the label "in this
call to `f`"; every other error in a body is reported once, at the definition. A
function whose definition has errors reports nothing more at its calls.

A `fn` cannot be passed as an argument. A shape for `scatter` is a field, so a call
works as it is: `ring(uv, 0.03) |> scatter(density=6)`.

## Passes

A `pass` item stores a field on a grid of its own, so that later code reads stored
values instead of evaluating the field again. It is how expensive or non-local
operations (blur, distance transform, erosion) work. The
[Passes guide](../guides/passes.md) explains when to use one and what it costs.

```text
pass NAME [: TYPE] = EXPR [with SETTING ("," SETTING)*]
SETTING := "res" "=" ( EXPR | "auto" ) | "addr" "=" ( "wrap" | "clamp" )
```

```isoline
let h = ridged(uv, freq=6, octaves=6)

#[preview]
pass eroded = erode_hydraulic(h, steps=40, seed=3) with res=256
pass sharp = h + 0.5 * (h - blur(h, 0.004)) // unsharp mask, at the bake size

out height = mix(h, eroded, 0.6)
out detail = sharp
```

- **`res`**: a constant `int` in `16..=16384` (params allowed) for a square `R×R`
  grid, or `auto`, the bake size (the preview size in the editor). Default `auto`.
- **`addr`**: `wrap` or `clamp`. The default is `wrap` when the graph tiles, else
  `clamp`. `addr=clamp` in a tiled graph is warning W0008.
- **Type**: the value's (`float`, `vecN`, `color` or `sdf`), stored with 1 to 4
  channels. A pass whose value does not depend on `uv` is W0009 and compiles to the
  constant.
- **Where**: top level only. In a block or `fn` body, `pass` is E0101. Multi-pass
  builtins (`blur`, …) may be called anywhere.
- Inside a pass, `texel` is the pass's texel, `1/R`.
- `with` ends the value the way `in` ends a param's. `with` after another item is
  E0101.
- Unknown and repeated settings are E0225 and E0226; a bad `res` is E0309, a bad
  `addr` E0310.

A pass is read wherever a `let` can be: in `let`s, block inputs, `fn` arguments,
`at()` and outputs. `at()` moves where a pass is *sampled*, never what is inside it.

`normal_from_height`, `curvature` and `ao_from_height` make a pass of their own from
a heavy input they would otherwise evaluate once per tap
([multi-tap builtins](../guides/passes.md#multi-tap-builtins)). Under `at`, `warp`,
`scatter` or `wrap` they cannot, and a heavy input is warning W0010: make it a
`pass` item.

## Image inputs

```text
image(path: string, p: vec2 = uv, space: auto|srgb|linear = auto,
      addr: auto|wrap|clamp = auto) -> color
```

`image("rock.png")` reads an image file as a colour field: linear RGBA, sampled at
`p`. `image("rock.png", p=uv * 4)` repeats it four times, `.at(q)` works as for any
field, `image("h.exr").r` is a float field, and alpha is `.a`.

- **Paths** are string literals, relative to the graph's folder. Absolute paths are
  used as written; an unsaved editor buffer resolves relative paths against the
  current directory. Use `/` on every platform. `isoline fmt --paths
  relative|absolute` rewrites every path in a graph.
- **Formats**: PNG at 8 or 16 bits per channel, any colour type (palettes and low
  bit depths are expanded, `tRNS` becomes alpha), and OpenEXR (half or float, the
  first layer; channels `R G B A`, `Y`, or one channel of any name). The file type
  is read from its signature, not its extension. Greyscale fills R, G and B; missing
  alpha is 1. PNG values are normalised to [0, 1]; EXR values are kept, so a height
  outside [0, 1] survives.
- **Colour space** (`space`): `srgb` decodes R, G and B with the sRGB curve, `linear`
  keeps them; alpha is always linear. `auto` is `linear` for EXR and for a greyscale
  PNG without an `sRGB` or `iCCP` chunk, and `srgb` for every other PNG. This matches
  how isoline writes its own outputs, so a baked output reads back as written.
- **Addressing** (`addr`): `wrap` treats the image as tileable, so a graph that reads
  it at `uv` still tiles; `clamp` holds the edge texels. `auto` is `wrap` when the
  graph tiles and `clamp` otherwise. An image that does not tile shows its seam under
  `wrap`.
- **Filtering**: bilinear between the four nearest texel centres, on the image's own
  `W×H` grid. A bake at the image's size reads its texels exactly when the size is a
  power of two. `normal_from_height` and `curvature` step at least one image texel.
- A file that cannot be read is E0227, reported once at its first use. A string
  where a value is expected, or a non-string path, is E0311.
- A signed distance field from a mask image is `distance_transform(image("mask.png").a)`
  (`.r` for a greyscale mask).

`isoline build`, `isoline watch` and the editor notice when an image changes; see
[the CLI guide](../guides/cli.md#incremental-builds) and
[the editor guide](../guides/editor.md#images-and-file-paths).

## Builtin conventions

- **Noise range.** Every noise returns values in [0, 1] (approximately, for gradient
  noises). `n * 2 - 1` gives the signed form.
- **Seeds.** A node's `seed=` defaults to 0, so two identical `perlin(uv)` calls are
  identical. The effective seed combines the graph's `set seed`, the CLI's `--seed`
  and the node's `seed=`.
- **SDF shapes** are exact signed distances in uv units, centred on the origin of
  `p`. The centred ones (`circle`, `box`, `ngon`, `ellipse`, `arc`, `star`, `heart`)
  take an optional `center`, subtracted from `p` first: draw a circle in the middle
  of the texture with `circle(uv, 0.3, center=vec2(0.5, 0.5))`, the same as
  `circle(uv - 0.5, 0.3)`. `segment` and `bezier` take their points explicitly.
  `repeat(uv, n)` returns cell-local coordinates centred on 0. "Up" is −v, the top of
  the image.
- **`round`** is two functions, picked by the type of the first argument:
  `round(s: sdf, r)` rounds a shape's corners and `round(x)` rounds a number.
- **`smoothstep` and `step` take the value first** (`smoothstep(x, e0, e1)`,
  `step(x, edge)`), so they read naturally in pipes: `h |> smoothstep(0.2, 0.8)`.
  This differs from GLSL.
- **`normal_from_height`** measures slopes in uv units and scales them by
  `0.01 * strength`, so normals do not change with the bake size. Normal maps are
  OpenGL style (Y+); pass `flip_y=true` for DirectX.
- **`rand(p)`** hashes the integer cell `floor(p)`: `rand(cell_id(uv, n))` is one
  value per cell, `rand(uv / texel)` is per-pixel white noise.
- **`scatter(shape, density, jitter, rotation, seed, p)`** places copies of `shape`
  on a grid of `density` cells per axis. Each copy moves by up to `jitter / 2` cells
  and turns by a random angle within ±`rotation` radians (`pi` for any angle). The
  result is the minimum over the 3×3 neighbouring cells, so it is exact while a copy
  reaches no further than `(1 − jitter / 2) / density` from its centre. It costs nine
  evaluations of `shape` per pixel. With tiling on, `density` is rounded to an
  integer, like a noise frequency.

## Grammar

The full grammar of items, with the expression grammar above:

```text
file     := item*
item     := attrs stmt
attrs    := ( "#[" attr ("," attr)* [","] "]" )*
attr     := IDENT [ "(" [ aarg ("," aarg)* [","] ] ")" ]
aarg     := expr | STRING
stmt     := param | let | out | set | block | fn | pass
param    := "param" IDENT [ ":" IDENT ] "=" expr [ "in" expr ".." expr ]
let      := "let" IDENT [ ":" IDENT ] "=" expr
out      := "out" IDENT [ ":" IDENT ] "=" expr
set      := "set" IDENT "=" expr
block    := "block" IDENT "(" [ input ("," input)* [","] ] ")" "->" outputs body
input    := IDENT [ ":" IDENT ] [ "=" expr ]
outputs  := output | "(" output ("," output)* [","] ")"
output   := IDENT [ ":" IDENT ]
body     := "{" let* tail "}"
tail     := named | expr
named    := "(" IDENT ":" expr ("," IDENT ":" expr)* [","] ")"
fn       := "fn" IDENT "(" [ fparam ("," fparam)* [","] ] ")" "->" IDENT ( "=" expr | body )
fparam   := IDENT [ ":" IDENT ] [ "=" expr ]
pass     := "pass" IDENT [ ":" IDENT ] "=" expr [ "with" setting ("," setting)* ]
setting  := IDENT "=" expr
```

Rules the grammar alone does not pin down:

- **`( IDENT :` never continues an expression.** When a body `let`'s value is
  followed by `(`, a name and `:`, the `let` ends there and a named tail begins.
  Without this rule, `let h = n |> invert` followed by `(height: h, mask: m)` would
  read as a call.
- **A body `let` is read greedily**, like every top-level item: its value runs until
  a token that cannot continue an expression. A tail that starts with `-`, or with
  `(` after a value that ends in a name, is therefore read as part of the `let`
  before it (`let a = x` then `-y` reads as `let a = x - y`). This is never silent:
  the body is left without a tail, which is E0103, with a note pointing at the line.
  The fix that always works: bind the output to a `let` (`let r = -y`) and end the
  body with `r`.
- `#[...]` is valid only before a top-level item (E0102 otherwise).
- A setting's value is an expression, so `auto`, `wrap` and `clamp` parse as names.
- **Error recovery.** After a syntax error, the parser skips to the start of the next
  item (a keyword or `#[` at the start of a line, outside braces opened while
  skipping) and carries on, so one typo gives one error, not twenty, and every other
  item still parses. Inside a body it recovers at the next `let` or at the closing
  `}`. Checking runs only when the file parses. If a `{` is never closed, or a body
  that is never closed takes in a `let` at the start of a line, the file is marked
  *unrecovered*, and tools such as the editor's canvas do not edit it until it is
  fixed.

## Formatting

`isoline fmt` (also run by the editor on save) prints a graph in canonical form. It
is idempotent, keeps comments, and never changes what the graph computes: literals
are copied from the source rather than re-printed. Graph files are reviewed in pull
requests, so the rules aim for small diffs.

- One item per line, with exactly one space on each side of an item's `=`, never
  aligned across items (renaming a `let` changes one line, not its neighbours).
- Named arguments have no spaces around `=` (`freq=8`).
- `|>` chains break one stage per line when the line would pass 90 columns;
  continuation lines are indented 4 more.
- A *run* of consecutive items without blank lines aligns its trailing comments
  (as gofmt does). Runs of blank lines collapse to one. An item with a comment
  *inside* it is kept verbatim.
- **Attributes**: each `#[...]` group on its own line above its item, in source
  order, as `#[pos(320, 120), preview]`. Groups are not merged and attributes are not
  sorted. An attribute line does not end a run.
- **Block headers** stay on one line when they fit in 90 columns. Otherwise each
  input goes on its own line, indented 4, with a trailing comma, and `) -> outputs {`
  on its own line; if that is still too long, the output list breaks the same way.
  Inputs are never aligned on `=`. Outputs keep the form they were written in.
- **Block bodies** are indented 4. Body `let`s follow the top-level rules (90
  columns counts the indent). The tail is on its own line; a named tail stays on one
  line when it fits, else one `name: expr` per line with a trailing comma. `}` is
  alone at column 0. A comment inside the header, a body `let` or the tail keeps
  that piece verbatim.
- **Spacing**: a `block`, and a block-body `fn`, has one blank line before and after
  it. No blank lines after `{` or before `}`.
- **One-expression `fn`s** print on one line, are never part of a run, and
  consecutive ones are not separated by blank lines. A long one breaks its
  parameters like a block header, with `) -> TYPE = EXPR` on its own line.
- **`pass`** keeps `with` on its line and prints settings as `res=512, addr=clamp`;
  past 90 columns it breaks before `with`, indented 4.

```isoline
#[pos(40, 60), doc("Ridged heightfield with a coast mask")]
block terrain(
    freq: int = 6,
    sea: float = 0.45,
    sharp: float = 0.02,
) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - sharp, sea + sharp))
}

out coast = terrain.coast
```

## Diagnostics

Codes follow one scheme: E00xx lexer, E01xx parser, E02xx names and scope, E03xx
types and values, E09xx command-line arguments, W00xx warnings. Every diagnostic
has a primary span, and may have labelled secondary spans and notes:

```text
error[E0214]: `gap` is not visible inside block `mask`
   ╭─[bricks.isoline:9:20]
   │
 3 │ param gap = 0.03 in 0.0..0.1
   │       ─┬─
   │        ╰── defined here
   ·
 9 │     d |> fill(soft=gap)
   │                    ─┬─
   │                     ╰── defined outside this block
   │
   = a block body sees only its inputs, builtins and `uv`, `texel`, `pi`, `tau`
   = add an input: `block mask(…, gap = gap)`
───╯
```

| Code | When |
|---|---|
| E0001 | an unexpected character |
| E0002 | an invalid number |
| E0003 | an invalid colour literal (`# [` has the note "attributes are written `#[`") |
| E0004 | an unterminated string |
| E0005 | an invalid escape in a string (only `\"` and `\\`) |
| E0101 | a syntax error: an unexpected token; a statement other than `let` in a block or `fn` body; a string outside a call or attribute argument; a `fn` without `->`; `with` after an item other than `pass` |
| E0102 | an attribute inside a body, or with no item after it |
| E0103 | a block or `fn` body without an output expression (with a note when the last `let` took in the line meant as the tail) |
| E0201 | an unknown name, or a name used before it is defined (also a later `fn`) |
| E0202 | an unknown function (also a block called like a function) |
| E0203 | an unknown argument ("did you mean `octaves`?") |
| E0204 | a missing argument |
| E0205 | an argument given twice |
| E0206 | too many arguments |
| E0207 | a name defined twice, or a builtin or implicit name redefined |
| E0208 | an unknown setting in `set` |
| E0209 | `--param` names no param of the graph |
| E0210 | a positional argument after a named one |
| E0211 | a function (builtin or `fn`) used as a value |
| E0212 | an invalid value for an enum argument |
| E0213 | an unknown type |
| E0214 | a top-level name used inside a block or `fn` body |
| E0215 | `B.X` where `X` is not an output of block `B` |
| E0216 | a bare reference to a block with several outputs |
| E0217 | a block's tail does not match its declared outputs |
| E0218 | an output named like a swizzle, builtin, implicit value or `fn` |
| E0219 | two inputs, outputs or parameters with one name |
| E0220 | a block input without a binding |
| E0221 | a `fn` parameter without a type |
| E0222 | a `fn` named like a builtin |
| E0223 | a `fn` that calls itself |
| E0224 | a `fn` body that ends in a named tail |
| E0225 | an unknown `pass` setting |
| E0226 | a `pass` setting given twice |
| E0227 | an image file that cannot be read |
| E0301 | a type mismatch (with "expected because of this annotation" where one applies) |
| E0302 | `sdf + sdf` or `sdf - sdf` |
| E0303 | a value that must be a compile-time constant is not |
| E0304 | an `int` value that is not an integer |
| E0305 | an invalid swizzle |
| E0306 | a gradient or enum value where none is allowed (also through a block) |
| E0307 | a `color` param with a range |
| E0308 | a `--param` override with the wrong number of components |
| E0309 | a `pass`'s `res` that is not a constant `int` or `auto`, or is outside `16..=16384` |
| E0310 | a `pass`'s `addr` that is not `wrap` or `clamp` |
| E0311 | a string where a value is expected, or a non-string path |
| E0312 | a blur radius over 512 texels of its grid |
| E0313 | an erosion argument out of range |
| E0901 | `--only` names no `out`, `let`, param or block output |
| W0001 | a frequency rounded so the noise tiles |
| W0002 | a param value outside its range |
| W0003 | a graph with no outputs |
| W0004 | gradient stops not in ascending order |
| W0005 | an unknown attribute |
| W0006 | a known attribute with the wrong arguments |
| W0007 | an attribute given twice on one item |
| W0008 | `addr=clamp` on a pass in a tiled graph |
| W0009 | a pass whose value does not depend on `uv` |
| W0010 | a multi-tap builtin (`normal_from_height`, `curvature`, `ao_from_height`) under `at`, `warp`, `scatter` or `wrap` that inlines a heavy input once per tap |
