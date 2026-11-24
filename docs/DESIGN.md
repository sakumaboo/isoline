# isoline — Design Document

Status: draft v1 (MVP design). Owner decisions are marked **[decided]**; choices made
during design with a sensible default are marked **[default]** and listed again in
[Open questions](#18-open-questions).

> Naming: the project was renamed from its working name `sdforge` to **isoline**.
> Crates are `isoline-*`, the binary is `isoline`, graph files use the `.isoline`
> extension (`.iso` was rejected: it collides with disk images), and the project
> manifest is `isoline.toml`.

---

## 1. Summary

isoline is a procedural texture and signed-distance-field (SDF) generator for game
developers and graphics programmers. It borrows the *workflow* of node-based tools
like Substance Designer (graphs of generators and filters, named outputs, channel
packing, seeds and parameters) but its *source of truth is text*: a small, typed,
expression-oriented language that diffs cleanly in git. The node editor is a view of
that text, not the other way round.

A graph compiles through a typed IR into either WGSL (GPU preview and bake via
headless wgpu) or a CPU reference evaluator. The CLI bakes graphs headless and
deterministically, so textures can be regenerated from source in CI or as part of a
game build.

```text
// examples/cells.isoline
param scale: int = 6 in 1..32

let cells = worley(uv, freq=scale, jitter=0.9)
let height = cells |> smoothstep(0.0, 0.6) |> invert
let warped = fbm(uv, freq=4, octaves=5).at(uv + curl(uv, freq=3) * 0.02)

out height = height * mix(0.8, 1.0, warped)
out normal = normal_from_height(height, strength=2.0)
out albedo = gradient_map(height, [0.0: #1a1c2c, 0.5: #5d275d, 1.0: #ffcd75])
```

```console
$ isoline build examples/cells.isoline --size 1024
  compiled  cells.isoline   3 outputs · 212 ops  (4.1 ms)
     baked  cells           gpu · 1024×1024       (18 ms)
     wrote  out/cells_height.png  out/cells_normal.png  out/cells_albedo.png
```

## 2. Goals and non-goals

### Goals

1. **Graphs are code.** A readable text format with a formatter, good diagnostics,
   and stable diffs. Every editor action maps to a textual edit.
2. **Math-first.** SDFs are a first-class type; masks, normals, curvature and AO are
   derived analytically or by finite differences of the *function*, not by blurring
   images.
3. **Headless and deterministic.** `isoline build` runs with no window, no surface and
   optionally no GPU. Same graph + same seed + same backend ⇒ bit-identical output.
4. **Tiling done properly.** Periodic lattice noise, wrap-aware SDF evaluation, and
   tile-aware filtering, so tileability is a property of the graph, not a post-process.
5. **Game-pipeline friendly.** Project manifest, many outputs per graph, channel
   packing, CLI suitable for build systems (exit codes, machine-readable output,
   incremental rebuilds), and later engine importers.
6. **Fast iteration.** Live preview in an editor that feels like a terminal tool.

### Non-goals

- Painting, photo-sourced materials, or image-based workflows (no "import a photo and
  blur it"). Image *inputs* may come later but are not a design driver.
- A general-purpose shader language. The language is deliberately small: no loops,
  no recursion, no mutable state. Repetition is expressed with builtins (`fbm`,
  `octaves=`) that the compiler unrolls.
- Mesh generation, 3D modelling, or rendering a material preview with lighting
  beyond a simple lit-normal preview.
- Bit-identical output *across* backends or GPU vendors (see §9).

## 3. Prior art and positioning

| Tool | Strengths | What isoline does differently |
|---|---|---|
| **Substance Designer** | Industry standard; huge node library; mature output/packing workflow. | Proprietary binary-ish `.sbs` XML that does not diff or merge well; GUI-first; headless batch tools exist but are licensed. isoline is text-first, open source, headless by design. |
| **Material Maker** | Open source (Godot); node graph compiled to GLSL; good node set. | GUI-first, JSON graphs, tied to the Godot runtime. isoline borrows the "compile the graph to one shader" idea but adds a typed IR, a CPU reference backend and a text language. |
| **Texture Lab** | Lightweight GPU node-based texture generator. | Same space, GUI-first. isoline targets programmers and pipelines. |
| **FastNoise2** | Very fast SIMD noise library with a node-tree "encoded" format. | A library, not a texture tool; no SDFs, outputs, or packing. isoline's CPU backend uses the same idea of evaluating a node tree in batches. |
| **libnoise** | Classic module-graph noise library. | Same composition model (modules = nodes) but runtime-dispatched per module; isoline compiles the graph instead of interpreting each node. |
| **Shadertoy / hand-written shaders** | Unlimited expressiveness. | No outputs, packing, tiling guarantees, determinism or pipeline story. isoline is "Shadertoy with a type system and a build system". |

Positioning: *the procedural texture tool you can put in a git repo and a CI job.*

## 4. Architecture overview

```text
 .isoline text ──► lexer ──► parser ──► AST ──► check (types, names) ──► lower
                                         ▲                                  │
                       editor views ─────┘                                  ▼
                                                    scalar SSA IR (isoline-core)
                                                      · hash-consing (CSE)
                                                      · constant folding
                                                      · dead-code elimination
                                                         │              │
                                               WGSL codegen        CPU batch evaluator
                                               (isoline-gpu)       (isoline-cpu)
                                                         │              │
                                                         └──► f32 planes ◄┘
                                                                  │
                                                         isoline-io (PNG/EXR, packing)
```

Key idea: **nodes are not runtime objects.** Each builtin is a *lowering rule* that
emits IR. Only a handful of primitive *intrinsics* (integer hash and the lattice
noise kernels) need a hand-written implementation per backend. `fbm`, `ridged`,
`curl`, SDF booleans, `normal_from_height`, `gradient_map` and so on are expressed in
IR, so they are automatically identical in structure on both backends.

## 5. The graph language

### 5.1 Lexical structure

- UTF-8 source. Whitespace and newlines are insignificant; statements start with a
  keyword, so no separators are needed and pipelines may continue on the next line.
- Comments: `// to end of line`.
- Identifiers: `[A-Za-z_][A-Za-z0-9_]*`.
- Numbers: `12`, `0.5`, `.5`, `1e-3`. A literal without `.`/exponent is an `int`.
- Colour literals: `#rgb`, `#rrggbb`, `#rrggbbaa`, written in sRGB and converted to
  linear at compile time.
- Attributes: `#[` (the two characters with nothing between them) opens an attribute
  list (§5.7.1). Any other `#` starts a colour literal.
- Strings: `"…"`, with the escapes `\"` and `\\` only and no newlines. A string
  is only valid as a whole attribute argument (`#[doc("…")]`) or a whole call
  argument (`image("rock.png")`, §11.4); anywhere else the parser reports E0101
  ("string literals are only allowed as call and attribute arguments"). The
  checker accepts a call argument only for a builtin's `string` parameter
  (E0311 otherwise). Write paths with `/`: `\` is only an escape.
- Keywords: `param let out set in block fn pass with`.
- Operators: `+ - * / %  |>  .  ,  :  =  ..  ->  ( ) [ ] { }  #[`.

The M6 additions do not change the meaning of any existing program **[default]**:
the lexer reads `#` followed by alphanumerics as a colour, so `#[` used to be an
invalid colour (E0003); `>`, `{`, `}` and `"` were not valid characters at all, so
`->`, braces and strings could not appear before; and no builtin, argument name, enum
value or example uses the identifier `block`. `]` is the existing `RBracket` token.
`#` followed by a space and `[` stays an invalid colour literal, with the note
"attributes are written `#[`".

Making `fn` a keyword (#68) is safe for the same reason: no builtin, argument
name, enum value or example uses the identifier `fn`, so no existing program
changes meaning. The same holds for `pass` and `with` (#75, §19.3).

### 5.2 Statements

```text
param NAME [: TYPE] = EXPR [in LO..HI]    // tweakable constant, overridable from CLI/manifest
let   NAME [: TYPE] = EXPR                // named sub-expression (a field over uv)
out   NAME [: TYPE] = EXPR                // an output texture
set   NAME = EXPR                         // graph setting: tile, seed
pass  NAME [: TYPE] = EXPR [with res=…, addr=…]   // a materialised field (§19.3)
block NAME(IN [: TYPE] = EXPR, …) -> OUT [: TYPE] { BODY }         // one node (§5.7)
block NAME(IN [: TYPE] = EXPR, …) -> (OUT [: TYPE], …) { BODY }    // several outputs
fn    NAME(P: TYPE [= EXPR], …) -> TYPE = EXPR                      // a reusable function (§5.8)
fn    NAME(P: TYPE [= EXPR], …) -> TYPE { BODY }
#[ATTR, …]                                // editor metadata before any statement
```

A **block** **[decided]** is one node on the editor's canvas: an encapsulated piece
of code with declared inputs and outputs. The header binds each input, either to a
wire (`d: sdf = shape`, a reference to another node's output) or to a literal
(`soft: float = 0.004`, shown on the node as a widget). The body sees only its
inputs, builtins and the implicit values; its last expression is the output, as in
Rust. Blocks are *instances*, not reusable functions: each `block` is evaluated once
per coordinate, exactly like a `let`. The reusable kind is a **`fn`** (§5.8): a
template that is not a node, is called like a builtin, and is inlined at every call.

```text
#[pos(320, 120), preview]
block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
    d |> fill(soft=soft)
}
```

**Attributes** **[decided]** (`#[pos(320, 120), preview]`) are editor metadata that
the compiler ignores semantically. They may precede any top-level statement
(`param`, `let`, `out`, `set`, `block`). Plain `let`/`param`/`out`/`set` are
unchanged: every existing file keeps exactly its current meaning. §5.7 specifies
blocks and attributes in full.

**Params** **[decided, #50]** are compile-time constants of type `int`, `float`,
`vec2`, `vec3`, `vec4` or `color` (any other type is E0301, "params must be `int`,
`float`, `vec2`, `vec3`, `vec4` or `color`, not `T`"). Without an annotation the type
is the value's. The value must fold to a constant (E0303): numbers, other params and
arithmetic on them for a scalar; for a vector or colour, a constructor of constants
(`vec2(0.1, 0.0)`, `rgb(1.0, 0.5, 0.0)`), a colour literal (`#ffcd75`), a scalar that
splats (`param s: vec3 = 0.5`), or arithmetic, negation and swizzles of those. A
`color` value is linear RGBA, exactly as the literal or `rgba(…)` means it.

**Colour constructors** **[built, #98]**. Every way of writing a colour gives a linear
RGBA `color`; the conversions are done in lowering with existing IR ops, so the
backends need nothing new. The formulas are written once more as plain Rust in
`isoline_lang::color`, which the editor's picker uses, and tests keep the two equal.

| Builtin | Arguments | Meaning |
|---|---|---|
| `rgb(r, g, b)`, `rgba(r, g, b, a)` | floats 0–1 | linear, not converted |
| `srgb(r, g, b)`, `srgba(r, g, b, a)` | floats 0–1 | sRGB-encoded, decoded to linear; alpha linear |
| `rgb8(r, g, b)`, `rgba8(r, g, b, a)` | 0–255 | sRGB 8-bit as in CSS, decoded; alpha `a / 255` |
| `hsv(h, s, v)`, `hsva(h, s, v, a)` | floats | HSV on sRGB-encoded values, decoded to linear |
| `hsl(h, s, l)`, `hsla(h, s, l, a)` | floats | HSL (as CSS) on sRGB-encoded values, decoded |
| `gray(v)`, `graya(v, a)` | float 0–1 | `srgb(v, v, v)` |
| `hex("#ff8800")` | a string | the same as the literal `#ff8800` |

- **Hue is in turns**: `h` in 0..1 goes once round the wheel (red 0, yellow 1/6, green
  1/3, cyan 1/2, blue 2/3, magenta 5/6) and wraps (`fract`), like the language's
  other 0..1 conventions. A `deg=` overload is not provided (the catalogue has no
  overloads by argument name); write `hsv(30 / 360, …)`.
- HSV is `v · mix(1, hue(h), s)` and HSL `l + s · (hue(h) − ½) · (1 − |2l − 1|)`, with
  `hue(h)` per channel `clamp(|fract(h + k) · 6 − 3| − 1, 0, 1)` for `k` = 0, 2/3,
  1/3; sRGB decoding is the standard curve (linear below 0.04045).
- Any argument can be a field: the conversion runs per pixel. `hex`'s argument must
  be a string holding a colour literal (E0311 otherwise), read like the literal.
- `rgb8(255, 136, 0)`, `srgb(1.0, 136 / 255, 0.0)`, `hex("#ff8800")` and `#ff8800`
  are the same colour (`examples/swatches.isoline` shows them side by side).
`in LO..HI` on a vector param applies to every component (W0002 names the whole value
when any component is outside). A `color` param takes no range (E0307, "`color` param
`NAME` cannot have a range"). Lowering treats every param as constants, so a param and
its value written inline lower to the same IR.

**Structural and uniform params (#66)** **[decided]**. A param is *structural* when its
value shapes the program: it reaches an argument that lowering needs at compile time
(`octaves`, `lacunarity`, `gain`, a `seed`, the corners of `ngon` and `star`, a frequency while
`tile` is on, since that is rounded to a period), a setting, or the value of another
structural param. Constness is followed through `let`s, block ports and `fn` call
sites, so a param passed through a `fn` into `octaves` is structural, while the same
`fn` called with a literal leaves it alone. Every other param (`float`, `vecN`,
`color`, an `int` used only arithmetically, a frequency with `set tile = false`) is
*non-structural*. `Compiled::params[i].structural` says which, so the editor knows which
slider changes are cheap. Lowering produces two programs from one check:

- `Compiled::program`, the **canonical** program: every param folded, exactly as
  before. The CPU bakes it; golden images and stamps use it.
- `Compiled::gpu_program`, where each non-structural param, and each constant
  sub-expression of them (`gap * 0.5`), is an `Op::Param(i)` load of a **uniform slot**
  holding the value the checker folded. Everything else folds as usual. The slots hold
  exactly the canonical program's constants, so both programs compute the same values
  bit for bit on the CPU (tested over every example, with randomised params). Where a
  constant only enables a shortcut (`fill`'s hard edge at `soft = 0`, `scatter`'s
  rotation by 0), the uniform form handles any value at run time.

Two `gpu_program`s that differ only in non-structural params have the same ops and
outputs (`Program::same_structure`), so the GPU reuses their pipeline (§8.1).

```text
param offset = vec2(0.1, 0.0) in -1.0..1.0
param tint: color = #ffcd75
param tiles: vec2 = 4.0          // splat: vec2(4.0, 4.0)
```

Order of statements matters only for name resolution: a name must be defined before
use (this keeps files readable top-to-bottom and prevents cycles by construction).
Redefinition is an error. Blocks follow the same rule (§5.7.5).

Settings:

| Setting | Type | Default | Meaning |
|---|---|---|---|
| `tile` | bool-ish int (0/1) or `true/false` | `true` | Periodic noise / wrap-aware ops. |
| `seed` | int | `0` | Graph seed; combined with each node's `seed=` and the CLI `--seed`. |

### 5.3 Expressions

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

Sugar, all resolved in the parser so the checker sees only calls:

- **Pipe**: `a |> f(b, k=c)` ≡ `f(a, b, k=c)`; `a |> f` ≡ `f(a)`.
- **Method call (UFCS)**: `a.f(b)` ≡ `f(a, b)`. So `h.at(q)` ≡ `at(h, q)`.
- **Swizzle**: `.x .xy .rgb .yx …` (1–4 components from `xyzw` or `rgba`, no parens).
- **Stops**: `[t0: v0, t1: v1, …]` is a gradient literal (positions and values may be
  any expressions; it is a compile-time list, not a runtime array).

Statements, attributes and blocks (M6):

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

Parsing rules that the EBNF alone does not pin down:

- **`( IDENT :` never continues an expression.** No existing form puts `IDENT :`
  directly after `(` (named call arguments use `=`, gradient stops use `[`), so when a
  body `let`'s value is followed by `(` `IDENT` `:`, the `let` ends there and a named
  tail begins. Without this rule `let h = n |> invert` followed by
  `(height: h, mask: m)` would read as the call `invert(n, height: …)`. The same three
  tokens select `named` over `expr` when parsing `tail`.
- **A body `let` is otherwise read greedily**, like every top-level statement: its
  value runs until a token that cannot continue an expression. A tail that starts
  with `-` or with a parenthesised expression can therefore be absorbed into the
  `let` before it (`let a = x` then `-y` reads as `let a = x - y`). This is never
  silent: the body is then left with no tail, which is error E0103, and its note
  points at the continued line (§5.7.7). The fix that always works is to bind the
  output to a `let` (`let r = -y`) and end the body with `r`. A `(` can only be
  absorbed after a value that ends in a name (a call needs `IDENT (`), so
  `(b + chip) |> round(0.01)` after `let chip = … * 0.04` is fine.
- `input`'s binding is optional in the grammar so that the editor can disconnect a
  wire and still have a file that parses; the checker reports the unconnected input
  (E0220).
- `outputs` with one entry may be written with or without parentheses; `-> m: float`
  and `-> (m: float)` mean the same thing. A single-output block's tail may be a
  plain expression or a one-entry `named` tail.
- `#[...]` is only valid before a top-level statement. Inside a body, or with no
  statement after it, it is error E0102. A body contains only `let`s and the tail:
  `param`, `out`, `set` and nested `block`s are E0101 ("expected `let` or the
  block's output expression").
- A `fn` (§5.8) has one of two bodies: `= expr`, read like a `let`'s value, or a
  body read exactly like a block body. For recovery, `fn` is a statement keyword
  like `block`.
- A `pass` item (§19.3) is read like a `let`; `with` ends its value as `in` ends a
  param's. A setting's value is an expression, so `auto`, `wrap` and `clamp` parse
  as names and the checker reads them. `with` after any other statement is E0101
  with the note "settings (`with res=…`) are only allowed on `pass`". In a block or
  `fn` body, `pass` is E0101 like `param` and `out`. For recovery, `pass` is a
  statement keyword.
- **Recovery** (#49). At top level the parser recovers per statement: after an
  error it skips to the next statement start, a statement keyword or `#[` that is
  the first token on its line, outside any `{ }` opened while skipping (a `block`
  keyword, with any `#[...]` groups before it, always counts, since bodies cannot
  nest). Inside a body it recovers at `let` or at the `}` that closes the body.
  The AST keeps every statement that parsed, plus an **error item** for each
  broken span (`File::errors`): its text from the first `#[` to the last token
  before the parser resumed, its keyword and name when it got that far, its
  attributes when they parsed, its diagnostic, and where it sits among the
  statements. A file without errors has no error items, and its diagnostics are
  exactly what they were before recovery existed. A broken file reports the same
  first error; later ones are real errors in later statements, not cascades (a
  keyword in the middle of a broken line, such as `out` in `fbm(uv, out=3)`, no
  longer starts a second, bogus statement).
- **Unrecovered files.** Recovery may misread a file in two ways, and then it
  marks the file `unrecovered` so that tools do not edit through the AST: a `{`
  that is never closed hides statements (they are read anyway, as if the braces
  were not there), or a block body that is never closed takes in a `let` that
  starts a line with no indent (a top-level `let`, most likely).

### 5.4 The implicit domain: `uv` and `.at()`

Every expression is a **field**: a function of the domain coordinate `uv`
(`vec2`, `[0,1)²`, origin top-left, `v` pointing down — image convention).
`at(f, q)` re-evaluates the field `f` with `uv := q`. This one primitive gives us:

- domain warping: `fbm(uv, freq=4).at(uv + 0.05 * curl(uv, freq=2))`
- finite differences: `normal_from_height(h)` samples `h.at(uv ± ε)`
- wrap-aware SDFs: `wrap(s)` takes `min` over `s.at(uv + k)`, `k ∈ {-1,0,1}²`
- scatter **[decided, #67]**: `scatter(shape, …)` evaluates the field `shape` with
  `uv :=` each copy's local coordinate, so a shape is passed as an ordinary
  expression (`star(uv, 0.03) |> scatter(density=8)`), not as a lambda (§11.3)

The compiler implements `at` by substitution while lowering (re-lowering the
sub-expression with a different coordinate binding). Hash-consing deduplicates work
that is evaluated at the same coordinate twice.

Other implicit values: `texel` (`vec2`, `1/size`), `pi`, `tau`.

### 5.5 Example

```text
// examples/bricks.isoline — tileable bricks with chipped edges
param rows: int = 8
param cols: int = 4
param gap = 0.03 in 0.0..0.1

set seed = 7

let b = bricks(uv, rows=rows, cols=cols, offset=0.5) // sdf, per-brick local
let chip = fbm(uv, freq=16, octaves=4) * 0.04
let shape = (b + chip) |> round(0.01)
let mask = shape |> fill(soft=0.004)
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

out height = height
out normal = normal_from_height(height, strength=3.0)
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
out orm = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

### 5.6 Formatting

`isoline fmt` (M2 stretch / M3) produces canonical text: one statement per line,
exactly one space on each side of a statement's `=` (never aligned across statements,
#94: a renamed or added `let` changes one line, not its neighbours), `|>` chains broken one per line
when the line exceeds 90 columns, named args with no spaces around `=`. The editor
applies the formatter on save. The formatter must be idempotent and preserve
comments; this is a hard requirement because graph files are reviewed in PRs.

As built (M5): literals are copied from the source rather than re-printed, so
formatting can never change a value; a statement with a comment *inside* it is kept
verbatim; trailing comments align within a block (gofmt style); runs of blank lines
collapse to one. Tests check idempotence and that every example compiles to the
identical IR before and after formatting.

Blocks and attributes (M6) **[default]**. Below, a *run* is what the paragraph above
calls a block of consecutive statements, to avoid confusion with `block` items.

- **Attributes**: each `#[...]` group on its own line directly above its statement,
  in source order, canonically `#[pos(320, 120), preview]`: no space after `#[` or
  before `]`, `, ` between attributes and between arguments, arguments copied from
  the source (like all literals). Groups are not merged and attributes are never
  sorted. An attribute line does *not* end a run: the statement below it stays in the
  run of the statements around it (for trailing-comment alignment).
- **Header** on one line when it fits in 90 columns:
  `block mask(d: sdf = shape, soft: float = 0.004) -> m: float {`. Inputs print as
  `name: type = binding` (`name = binding`, `name: type` when parts are absent).
  Past 90 columns, one input per line, indented 4 spaces, with a trailing comma, and
  `) -> outputs {` on its own line. If that line is still longer than 90 columns, the
  output list breaks the same way. Inputs are never aligned on `=` (a moved wire
  should change one line, not the whole header).
- **Outputs** keep the form they were written in (`-> m` or `-> (m)`; a plain or a
  one-entry named tail); fmt does not convert between them.
- **Body** indented 4 spaces. Body `let`s follow the top-level rules: one space
  around `=`, trailing comments aligned within a run, `|>` chains broken past 90 columns
  (measured including the indent, continuation lines indented 4 more). The tail is on
  its own line. A named tail is printed on one line when it fits,
  `(height: h, mask: m)`, otherwise one `name: expr` per line with a trailing comma.
  `}` is alone on the last line, at column 0.
- **Spacing**: a `block` item (with its attribute line) is separated from the items
  around it by exactly one blank line; fmt inserts one if missing. Blank lines
  inside a body collapse to one, and none are kept after `{` or before `}`.
- **Comments**: own-line and trailing comments inside a body are kept, as at top
  level. A comment inside the header, or inside a single body `let` or the tail,
  keeps that piece verbatim (the header, the `let`, or the tail), not the whole block.
- Tests: idempotence, and every block-form example compiles to identical IR before
  and after formatting (#6).

```text
#[pos(40, 60), doc("Ridged heightfield with a coast mask")]
block terrain(
    freq: int = scale,
    sea: float = 0.45,
    sharp: float = 0.02,
) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - sharp, sea + sharp))
}
```

### 5.7 Blocks

This section is the M6 specification (milestone "M6 · Blocks": parser #3, checker
#4, lowering #5, formatter #6, examples #7).

#### 5.7.1 Attributes

`#[a, b(…), …]` attaches editor metadata to the top-level statement that follows it
**[decided]**. Several groups may be stacked; all of them attach to the next statement, in source
order. An argument is an ordinary expression or a string (`aarg` in §5.3); colour
literals work as arguments (`#[color(#ffb000)]`). In the AST each `Stmt` carries
`attrs: Vec<Attr>`, with `Attr { name, args: Vec<AttrArg>, span }` and
`AttrArg = Expr | Str`.
The compiler ignores attributes semantically: removing every attribute from a file
never changes its IR, and an attribute problem is never an error that stops a bake
**[default]** (syntax errors inside `#[...]` are still parse errors, since the parser
cannot tell where the item starts otherwise). `#[pos]` lives in the source, so moving
a node on the canvas is a one-line diff **[decided]**.

| Attribute | Arguments | Meaning (for the editor) |
|---|---|---|
| `pos(x, y)` | two number literals, possibly negated (`int` or `float`) | Node position on the canvas, in canvas units (logical pixels at 100% zoom). The editor writes integers. |
| `preview`, `preview(name)` | none; on a block, optionally one bare name of its outputs | Show a preview thumbnail on the node (#14): of output `name`, else the block's first output (#33); on a plain `let`, `param` or `out`, of its value (#86). An unknown output name is W0006 (`` attribute `preview` expects an output of `B` ``, on the name) and the first output is shown; any other argument is W0006 as usual. |
| `collapsed` | none | Draw the node collapsed to its header. |
| `color(#hex)` | one colour literal (any of the four forms) | Node header tint. |
| `doc("…")` | one string | Description shown as the node's tooltip and in hover help. |
| `uv(dx, dy)`, `texel(dx, dy)` | two number literals, possibly negated, as for `pos` | Where the statement's own node of that implicit value sits (#94, #108, §14.3): its top-left corner at `(dx, dy)` canvas units from the statement's node. Without it the node is at `(-160, 0)`. Ignored when the statement does not read the value itself. |

Every attribute may appear on every statement kind; the editor ignores those that
mean nothing for it (for example `preview` on a `set`) **[default]**. Unknown
attributes are a warning (W0005), not an error **[decided]**, and their arguments
are not checked beyond the `aarg` grammar, so future attributes parse today.
Attribute arguments are never name-resolved or type-checked; a known attribute's
arguments are matched against the table syntactically (a number literal, `-` and a
number literal, a colour literal, a string).
A known attribute with the wrong arguments is a warning (W0006) and is ignored, and
a known attribute given twice on one item is a warning (W0007) where the last one
wins **[default]**.

#### 5.7.2 Inputs and outputs

- **Names.** The block's name is a top-level name in the same namespace as params
  and lets (so E0207 applies to redefinitions). Input names and body `let` names are
  local to the block: they may repeat top-level names (`rows: int = rows` is the
  normal way to pass a param in), but not builtin or implicit names (E0207, as for
  `let`) and not each other (E0219 for two inputs or two outputs with the same name;
  E0207 for a body `let` that repeats an input or an earlier body `let`). An input and
  an output may share a name (`block blur(h = h) -> h { … }`), because outputs are not
  names inside the body.
- **Output names** must not be swizzles (anything `ast::is_swizzle` accepts: `x`,
  `rgb`, `xy`, …), builtin function names or implicit names (E0218), because
  `a.NAME` would then read as a swizzle or a method call (§5.7.4).
- **Bindings.** An input's binding is an ordinary expression, checked like the value
  of a `let` in the *enclosing* (top-level) scope at the block's position. The
  syntactic kind of a binding decides how the editor shows the port **[default]**: a
  *wire* is a top-level name or `name.output` (`= shape`, `= terrain.height`); a
  *widget* is a literal (a number, a negated number, a colour, `true`/`false`); any
  other expression (`= gap * 2`) is shown as inline code and is edited in the text.
  The compiler treats all three alike.
- **Unconnected inputs.** An input without a binding is error E0220. The body is
  still checked, using the input's annotated type, or the error type when there is
  none (so one missing wire gives one error).
- **Input types** **[default]** are optional and inferred from the binding, exactly
  like `let x = …`. An annotation is checked with the same `assignable` rules as
  `let x: T = …` and the input then has type `T` (E0301 "expected because of this
  annotation" on mismatch). Constness flows through: an input bound to a param or
  literal is a compile-time constant inside the body, so `bricks(uv, rows=rows)` and
  other `const int` arguments work through a port. An `int` input must, as always,
  constant-fold.
- **Output types** **[default]** are optional and inferred from the tail; an
  annotation is checked like an input's. `stops` and enum values cannot flow out of a
  block (E0306, as for a `let`).
- **The tail** **[default]** is the body's last expression **[decided]**. A block with
  one output may use a plain expression or a one-entry named tail. A block with
  several outputs must end in a named tail `(height: h, mask: m)` that names every
  declared output exactly once, in any order; anything else is E0217. The
  parentheses and `IDENT :` cannot be confused with gradient stops, which use `[ ]`,
  or with call arguments, which use `=` (§5.3).

#### 5.7.3 Closed scope

A body sees only **[decided]**: its inputs; its own `let`s, define-before-use within
the body; builtins; and the implicit values `uv`, `texel`, `pi`, `tau`, `true`,
`false`. Top-level params, lets and other blocks are *not* visible, even if defined
earlier: using one is E0214, whose note suggests adding an input. Params reach a
block only through a port. `uv` inside a body is the same coordinate as outside it;
a block has no coordinate space of its own. Graph settings (`set tile`, `set seed`)
apply inside bodies as everywhere else (tiling rules and `seed=` mixing are global).

Input bindings are outside the closed scope: they are written in the header but
belong to the enclosing scope, so `block f(a = 1, b = a)` binds `b` to the
*top-level* `a`, not to input `a`.

#### 5.7.4 Referencing outputs

Outside a block, its outputs are referenced through its name **[default]**:

- `NAME.out` (no parentheses), where `NAME` is written as a plain identifier naming a
  block and `out` is one of its outputs, is that output.
- A **bare** `NAME` is the block's only output if it has one (`mask` ≡ `mask.m`).
  For a block with several outputs a bare reference is E0216, which lists them.
- Otherwise `.b` keeps its existing meaning applied to the bare reference: a swizzle
  (`mask.x` swizzles `mask`'s single output) or a UFCS method (`mask.at(q)` ≡
  `at(mask.m, q)`, `mask.invert` ≡ `invert(mask.m)`). If `b` is neither an output, a
  swizzle nor a builtin, it is E0215 (unknown output), which lists the outputs.
- Parenthesised receivers are bare references: `(terrain).height` is
  `height(terrain)`, which is E0216.
- Calling a block, `mask(uv)`, is E0202 (unknown function) with the note "`mask` is
  a block; reference its output as `mask` or `mask.m`".

The parser already produces `Call { style: Method { parens: false } }` for `a.b`
when `b` is not a swizzle; the checker recognises the form above when `args[0]` is
`ExprKind::Name` bound to a block. Because output names may not be swizzles or
builtins (E0218), these rules never compete: selection is decided by the name alone.

Block outputs may be used anywhere a top-level `let` may: in later `let`s and `out`s
and in later blocks' input bindings.

#### 5.7.5 Ordering

Define-before-use stays for M6 **[default]**. A block's input bindings may reference
only names defined by earlier top-level statements (a reference to a later name, or
to the block itself, is E0201 "used before it is defined"), so the dependency graph
stays acyclic by construction. Inside a body, `let`s follow define-before-use too,
and the tail sees all of them.

When the canvas wires a later node into an earlier one, the editor hoists the
source's definition (and, recursively, what it reads) above its user, so the file
stays define-before-use, and refuses only a wire that would close a cycle (#46,
§14.3). Order-independent top-level wiring with cycle detection may replace this
rule later; it would not change the meaning of any file that is valid today.

#### 5.7.6 Fields, `at()` and lowering

A block output is a field over `uv`, exactly like a `let` **[default]**.
`mask.at(q)` re-evaluates the block with `uv := q`, *including its inputs*: input
bindings are fields too and are re-evaluated at `q` (a binding to a param or a
literal is constant, so it is unaffected). This is precisely what `at` does to a
`let` that refers to other `let`s, so blocks add no new evaluation rule, and
field-taking builtins (`normal_from_height`, `wrap`, …) sample block outputs the
same way.

**Lowering inlines blocks** **[default]**. The checker turns every input, body `let`
and output into an ordinary typed let (`TKind::Let`): an input's value is its
binding (checked in the enclosing scope), a body `let` is itself, and an output's
value is its tail component; references inside the body resolve to those lets.
`lower.rs` is then unchanged: lets are lowered lazily and memoised per
`(let, coordinate)`, so each block output is computed once per coordinate however
often it is used, and `at()` lowers it again at the new coordinate. Consequently a
block graph and the equivalent flat graph (each block replaced by its `let`s, with
inputs substituted by their bindings) must lower to **identical IR**: `isoline ir`
prints the same text for both. The lowering tests (#5) assert this for the worked
examples below.

#### 5.7.7 Diagnostics

New codes follow the existing scheme: E00xx lexer, E01xx parser, E02xx names and
scoping, E03xx types, W000x warnings. `NAME`, `B`, `X` stand for the identifiers in
the source.

| Code | When | Message | Labels and notes |
|---|---|---|---|
| E0004 | unterminated string | `unterminated string literal` | label: "the string starts here"; note: "a string must end with `\"` on the same line" |
| E0005 | invalid escape in a string | ``invalid escape `\X` in string`` | label on the escape: "not a valid escape"; note: "the only escapes are `\"` and `\\`" |
| E0102 | `#[...]` inside a body, or with no statement after it | `attribute not allowed here` | label: "attributes go before a top-level statement" |
| E0103 | body has no tail | `block `B` has no output expression` | label at `}`: "expected an expression before `}`"; if the last `let` continued onto a line starting with `-` or `(`: note "the last line was read as part of `let X = …`; bind the output to a `let` and end the body with its name" |
| E0214 | top-level name used in a body | `` `X` is not visible inside block `B` `` | label: "defined outside this block"; secondary at the definition: "defined here"; notes: "a block body sees only its inputs, builtins and `uv`, `texel`, `pi`, `tau`", "add an input: `block B(…, X = X)`" |
| E0215 | `B.X`, `X` not an output | `` block `B` has no output `X` `` | label: "did you mean `Y`?" when close, else "not an output"; note: "outputs of `B`: `height`, `coast`" |
| E0216 | bare reference to a multi-output block | `` block `B` has several outputs `` | label: "pick one: `B.height` or `B.coast`"; note: "only a block with one output can be used by its name alone" |
| E0217 | tail does not match the outputs | one of: `` output `X` of block `B` is not given `` · `` block `B` has no output `X` `` · `` output `X` is given twice `` · `` block `B` declares N outputs; end the body with `(X: …, Y: …)` `` | label on the tail or the offending entry; secondary on the `->` list: "outputs declared here" |
| E0218 | output named like a swizzle, builtin or implicit value | `` `X` cannot be an output name `` | label: "choose another name"; note: "`B.X` would read as a swizzle" / "… as a call to the builtin `X`" / "`X` is a builtin value" |
| E0219 | two inputs or two outputs share a name | `` `X` is declared twice in block `B` `` | label: "declared again here"; secondary: "first declared here" |
| E0220 | input without a binding | `` input `X` of block `B` is not connected `` | label: "no value"; note: "wire it with `X = NAME` or give it a value"; if it also has no type: note "an unconnected input needs a type: `X: float`" |
| W0005 | unknown attribute | `` unknown attribute `X` `` | label: "did you mean `pos`?" when close, else "ignored"; note: "known attributes: `pos`, `preview`, `collapsed`, `color`, `doc`, `uv`, `texel`" |
| W0006 | known attribute, wrong arguments | `` attribute `X` expects A `` (e.g. "`pos` expects two numbers") | label on the arguments: "ignored" |
| W0007 | attribute repeated on one item | `` attribute `X` is given twice `` | label: "this one is used"; secondary: "this one is ignored" |

Existing codes extended to blocks: E0101 (a statement other than `let` in a body),
E0201 (input binding uses a later name), E0202 (a block called like a function),
E0207 (a block, input or body `let` redefines a name), E0301 (input or output
annotation mismatch), E0306 (`stops` flowing through a block).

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

#### 5.7.8 Worked examples

**Bricks, partly in block form.** `examples/bricks.isoline` with the shape and mask
as nodes, while simple one-liners stay plain `let`s. Params reach the shape block
through ports (`rows = rows`, …); `mask` is wired to `shape` and has a literal
widget for `soft`.

```text
// bricks, block form
param rows: int = 8
param cols: int = 4
param gap = 0.03 in 0.0..0.1

set seed = 7

#[pos(40, 80), doc("Chipped brick distance field")]
block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
    let b = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
    let chip = fbm(uv, freq=16, octaves=4) * 0.04
    (b + chip) |> round(0.01)
}

#[pos(320, 80), preview]
block mask(d: sdf = shape, soft: float = 0.004) -> m: float {
    d |> fill(soft=soft)
}

let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

out height = height
out normal = normal_from_height(height, strength=3.0)
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
out orm = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

The equivalent flat form is the current example: inline each block, substituting
inputs by their bindings (`rows` → the param `rows`, `d` → `shape`, `soft` →
`0.004`). Both lower to identical IR (§5.7.6).

```text
let b = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
let chip = fbm(uv, freq=16, octaves=4) * 0.04
let shape = (b + chip) |> round(0.01)
let mask = shape |> fill(soft=0.004)
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))
```

**Several outputs and `at()`.** A terrain node with two outputs, one of them
domain-warped downstream:

```text
param scale: int = 6 in 1..32

#[pos(40, 60), doc("Ridged heightfield with a coast mask")]
block terrain(freq: int = scale, sea: float = 0.45) -> (height: float, coast: float) {
    let h = ridged(uv, freq=freq, octaves=5)
    (height: h, coast: h |> smoothstep(sea - 0.02, sea + 0.02))
}

let warp = curl(uv, freq=3) * 0.02
let warped = terrain.height.at(uv + warp)      // re-evaluates terrain at uv + warp

out height = warped
out coast = terrain.coast
out normal = normal_from_height(warped, strength=2.0)
```

`terrain.at(uv + warp)` or `out h = terrain` would be E0216; `terrain.heigth` is
E0215 ("did you mean `height`?"). Flat equivalent:

```text
let terrain_h = ridged(uv, freq=scale, octaves=5)
let terrain_coast = terrain_h |> smoothstep(0.45 - 0.02, 0.45 + 0.02)
let warp = curl(uv, freq=3) * 0.02
let warped = terrain_h.at(uv + warp)
```

**`at()` through a wire.** `mask.at(q)` re-evaluates `mask` *and* the `shape` it is
wired to at `q`, exactly as `fill(shape, soft=0.004).at(q)` would in the flat form;
only `soft`, a literal, stays constant:

```text
let shifted = mask.at(uv + vec2(0.5 / cols, 0.0))   // half a brick to the right
```

`cols` is fine here because this `let` is at top level; inside a body the same
line would be E0214 for `cols` unless `cols` were an input of that block.

### 5.8 Functions

This section specifies user functions (#68). A **`fn`** **[decided]** is a reusable
template that you call like a builtin. A `block` is an *instance*: one node,
evaluated once per coordinate. A `fn` is not a node and has no value of its own.
Each call inlines the body with the arguments bound to the parameters, so a call
lowers to exactly the IR of the expression written out by hand (§5.8.5).

```text
#[doc("A ring of radius r and half-width w")]
fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = circle(p, r) |> onion(w)

fn tile(p: vec2, n: int) -> vec2 {
    let q = fract(p * n)
    q - 0.5
}

let rings = ring(tile(uv, 4), 0.3) |> fill
```

#### 5.8.1 Form

- **Two body forms.**
  - `fn NAME(…) -> TYPE = EXPR` is the one-expression form.
  - `fn NAME(…) -> TYPE { let…  EXPR }` is the block-body form: zero or more
    `let`s, then the result expression.

  The block body is parsed exactly like a block body (§5.3): `let`s are greedy, a
  body with no last expression is E0103, and recovery is the same. The result is
  one value, so a named tail `(a: …, b: …)` is E0224.
- **Parameters** are `NAME: TYPE` or `NAME: TYPE = DEFAULT`.
  - The type is required: a missing type is E0221. The parser accepts the missing
    type so that the checker can report it clearly.
  - The types are `int`, `float`, `vec2`, `vec3`, `vec4`, `color` and `sdf`. Any
    other name is E0213.
  - A parameter with a default may come before one without, as with builtins,
    because arguments can be named.
- **The return type** after `->` is required.
  - Without it, the parser reports E0101 "expected `->`", with the note "a fn
    declares its result type: `fn NAME(p: vec2) -> float = …`".
  - The result expression is checked against it with the `assignable` rules of
    `let x: T = …` (§6.2). A mismatch is E0301, with the secondary label
    "expected because of this annotation" on the return type.
- **No generics** **[default]**. Every type is concrete, so a `fn` that should work
  on both `float` and `vec3` is written twice, under two names. Generic `T`
  parameters, like those of builtins, may come later; adding them would not change
  any valid file.
- **Attributes.**
  - `#[doc("…")]` is the function's description in tooltips.
  - The other attributes parse and are checked as on any statement (§5.7.1). They
    mean nothing on a `fn`, because a `fn` is not a node, so the editor ignores
    `pos`, `preview`, `collapsed` and `color` on it.

#### 5.8.2 Scope

- **Closed scope, as for blocks** **[decided]**. A `fn`'s body and its defaults see
  only:
  - its parameters;
  - its own `let`s, define-before-use;
  - builtins, and the implicit values `uv`, `texel`, `pi`, `tau`, `true`, `false`;
  - the `fn`s defined above it.

  Top-level params, lets and blocks are not visible:
  - Using one is E0214, "`X` is not visible inside fn `f`", with the note "add a
    parameter: `fn f(…, X: TYPE)`".
  - A default may use the parameters before it (`fn f(a: float, b: float = a * 2)`).
  - `uv` in a body or a default is the caller's coordinate, as everywhere (§5.4).
    So `p: vec2 = uv` behaves like a builtin's `p` parameter, which defaults to
    `uv`.
- **Calls between functions.** A `fn` may call any `fn` defined *above* it
  (define-before-use, as for every name).
  - Calling a later `fn` is E0201 "used before it is defined".
  - A `fn` that calls itself is E0223.
  - Only earlier functions can be called, so mutual recursion cannot be written
    either, and inlining always terminates.
- **Where calls may appear.** A `fn` can be called everywhere a builtin can:
  - in top-level `let`s, `out`s and params;
  - in block input bindings;
  - in block bodies: a block's closed scope includes the `fn`s above the block,
    as it includes builtins;
  - in other `fn`s.

  A param that calls a `fn` folds when the result folds: `param p = half(4.0)`
  is `2.0`.

#### 5.8.3 Names

- **One top-level namespace.** A `fn`'s name is a top-level name, like the names of
  params, lets and blocks.
  - Redefining any of them is E0207.
  - A `fn` may not take a builtin's name, because `circle(…)` would then be
    ambiguous. That is E0222, "`circle` is a builtin; a fn cannot take its name",
    labelled on the name.
  - An implicit value's name is E0207, as for a `let`.
- **Not a value.**
  - A bare `fn` name that is not called is E0211, "`ring` is a function, not a
    value", as for builtins.
  - A block output named like a `fn` defined above the block is E0218, because
    `B.ring` would read as a call to `ring`.
- **Parameter names** are local, like block inputs.
  - They may repeat top-level names.
  - Two parameters with the same name are E0219, "`X` is declared twice in fn `f`".
  - A parameter named like a builtin or an implicit value is E0207.
  - A body `let` may not repeat a parameter or an earlier body `let` (E0207).

#### 5.8.4 Calls

A call is written and bound exactly like a builtin call (§5.3, §6.3), and every
existing argument diagnostic applies, naming the `fn`:

- positional and named arguments, with E0203 (unknown argument), E0204 (missing
  argument), E0205 (given twice), E0206 (too many) and E0210 (positional after
  named);
- the pipe and method forms: `x |> ring(0.3)` and `x.ring(0.3)` both mean
  `ring(x, 0.3)`;
- defaults for omitted arguments, checked as above.

Each argument is checked in the *caller's* scope and must be assignable to its
parameter's type in one implicit step (§6.2). So a `float` splats into a `vec2`
parameter, and an `sdf` passes as a `float`. A mismatch is E0301, "expected `T` for
`p` of `f`, found `U`". `stops` and enum identifiers cannot be passed: a gradient
is E0306, and an enum name is an unknown name (E0201).

**Constness is checked per call, as if the call were written out.** Inside the
body, an argument keeps the constness it has at the call. `ring(uv, r=0.3)` gives
the body a constant `r`, and `fbm(uv, octaves=n)` in a body works when the caller
passes a constant `n`. An `int` parameter's argument is an `int` expression, so it
always folds (§6.1).

The checker checks the body in two steps:

1. **Once, at the definition.** Each parameter is a non-constant value of its
   declared type. This step reports name, scope and type errors. It skips the
   errors that depend on argument values: "must be a compile-time constant"
   (E0303) and "must be an integer" (E0304).
2. **At each call, against the real arguments.** This step reports E0303 and
   E0304. Each is reported where the body needs the constant, with a secondary
   label "in this call to `f`" on the call.

A `fn` with errors in its definition is poisoned: its calls are silently errors and
report nothing more.

**A `fn` as an argument is not supported today** (a bare name is E0211). It is not
needed for scatter (§11.3): its `shape` is a field, so a call works as it is,
`ring(uv, 0.03) |> scatter(density=6)`. The inlined call is re-evaluated for each copy
with `uv` rebound, exactly like the same expression written out by hand. A later
`scatter(ring, …)` form would add a builtin parameter kind, *function*, which accepts
either of:

- the bare name of a `fn` whose first parameter is `p: vec2` and whose result is
  `sdf` or `float`;
- a call with that first argument left out, such as `ring(r=0.02)`, which fixes
  the other parameters.

The builtin would then inline the `fn` once per neighbour cell, with `p` bound to
the cell-local coordinate. This is the same inlining as a call, done by lowering
instead of by the checker, and it needs no new syntax.

#### 5.8.5 Lowering

**The checker inlines calls** **[default]**, as it inlines blocks (§5.7.6). At each
call:

1. The arguments, and any defaults used, become ordinary typed lets.
2. The body is checked again in the closed scope, with the parameters bound to
   those lets. Its `let`s become lets too.
3. The call's value is the result expression, coerced to the return type.

`lower.rs` is unchanged. Lets lower lazily and are memoised per
`(let, coordinate)`, and hash-consing merges equal IR. So a call lowers to the same
IR as the body written out with the arguments substituted: `ring(uv - 0.5, 0.3)`
and `circle(uv - 0.5, 0.3) |> onion(0.01)` give identical `isoline ir` text, and a
test asserts this. A parameter is a field like any other value, so
`ring(p, 0.3).at(q)` re-evaluates the whole call at `q`, including `p`.

#### 5.8.6 Diagnostics

| Code | When | Message | Labels and notes |
|---|---|---|---|
| E0221 | a parameter has no type | `` parameter `X` of fn `f` needs a type `` | label on the name: "add `: TYPE`"; note: "fn parameters are typed: `X: float`" |
| E0222 | a `fn` is named like a builtin | `` `X` is a builtin; a fn cannot take its name `` | label: "choose another name" |
| E0223 | a `fn` calls itself | `` fn `f` cannot call itself `` | label on the call: "recursive call"; note: "a fn is inlined at each call, so recursion would never end" |
| E0224 | a `fn` body ends in a named tail | `` fn `f` returns one value `` | label on the tail: "a named tail is for blocks with several outputs"; note: "end the body with one expression" |

Existing codes extended to functions:

- E0101: no `->`, or no type after it; a statement other than `let` in a body.
- E0103: a body with no result expression ("fn `f` has no result expression").
- E0201: a call to a later `fn`.
- E0203–E0206 and E0210: argument binding, as for builtins.
- E0207: a `fn` name, a parameter or a body `let` that redefines a name.
- E0211: a bare `fn` name used as a value.
- E0213: an unknown parameter type or return type.
- E0214: a top-level name used in a body.
- E0218: a block output named like a `fn`.
- E0219: two parameters with the same name.
- E0301: an argument, a default or the result that does not match its type.
- E0303 and E0304: checked per call, with "in this call to `f`".

#### 5.8.7 Formatting and the editor

**Formatting** **[default]**:

- **One-expression form.** It is printed on one line:
  `fn ring(p: vec2, r: float, w: float = 0.01) -> sdf = EXPR`.
  - It is never part of a run: its trailing comment does not align with those of
    the `let`s around it.
  - Consecutive one-line `fn`s are not separated by blank lines.
  - Past 90 columns, the parameters break one per line (indented 4, with a
    trailing comma), and `) -> TYPE = EXPR` goes on its own line. A long `|>` chain
    in the expression breaks as in a `let`.
- **Block-body form.** It is printed like a `block` item (§5.6):
  - the header `fn tile(p: vec2, n: int) -> vec2 {`, broken the same way when long;
  - the body, indented 4;
  - `}` alone at column 0;
  - one blank line between it and its neighbours.
- **Comments.** A comment inside a one-expression `fn` keeps that `fn` verbatim.
  Comments in a block-body `fn` are placed as in a block.
- fmt never converts between the two forms.
- Tests check idempotence, and identical IR before and after formatting.

**Editor** **[default]**:

- **Canvas.** A `fn` is not a node: the graph skips it, as it skips `set`.
- **Nodes that call a `fn`.** A `let` or `out` whose value calls a `fn` shows that
  `fn` as its operation, as for a builtin.
  - The node's tooltip shows the function's signature and `#[doc]`.
  - The node's menu has "go to fn `ring`", which selects the definition in the
    code pane.
- **Palette.** The add-node palette lists the file's `fn`s under the heading
  "functions". Choosing one inserts `let ring2 = ring(uv, 0.5)`, with the required
  arguments filled in by type, as for a builtin. The statement goes after the `fn`,
  so define-before-use holds.
- **Autocompletion.** It lists the `fn`s defined above the cursor, with the kind
  "fn" and the result type, in every scope where builtins are listed. Inside a
  call, it lists the function's argument names and shows its signature hint.
- **Help tooltips (#40).** In the code pane and the node editor, hovering a call's
  name or a `fn`'s own name shows the signature, such as
  `fn ring(p: vec2, r: float, w: float = 0.01) -> sdf`, then its `#[doc]`.
- **Go to definition.** In the code pane's NORMAL mode, `gd` jumps to the
  definition of the name under the cursor: a `fn`, a param, a `let` or a block.

## 6. Type system

### 6.1 Types

| Type | Components | Notes |
|---|---|---|
| `float` | 1 | |
| `int` | 1 | **Compile-time only** (octaves, counts, seeds, periods). Every `int` expression must constant-fold; coerces to `float`. |
| `vec2`, `vec3`, `vec4` | 2/3/4 | Component-wise arithmetic. |
| `color` | 4 | Linear RGBA. Nominally distinct from `vec4` so outputs know to sRGB-encode. |
| `sdf` | 1 | Signed distance in uv units (negative inside). |
| `stops` | – | Compile-time gradient list; only valid as a builtin argument. |
| enum idents | – | e.g. `basis=simplex`, `mode=multiply`; only valid as builtin arguments. |
| `field3d` | – | **v2.** 3D volumes (§16). |

### 6.2 Coercions (implicit, one step)

- `int → float`
- `float → vecN / color` (splat) — only where a generic `T` is being unified
- `sdf → float` (a distance *is* a number; the reverse requires `as_sdf(x)`)
- `vec4 ↔ color` unify to `color` (colour wins, so outputs stay colour-tagged)

Arithmetic: `T op T` and `T op float` / `float op T` for `T ∈ {float, vecN, color}`.
`sdf + float` and `sdf - float` stay `sdf` (offsetting a distance field is still a
distance field); `sdf * float` stays `sdf` (uniform scaling). `sdf + sdf` is an error
with a hint to use `union`, `smooth_union` or `min`. Anything producing an `sdf` is
promised to be a (bound on a) distance; the checker cannot prove Lipschitz bounds, so
this is a convention, documented per builtin.

### 6.3 Builtin signatures

Builtins are declared in a table (name, category, doc string, parameters with types
and defaults, return type, lowering function). The table drives: type checking, named
argument binding, error messages ("did you mean `octaves`?"), `isoline nodes`,
editor autocompletion, and generated docs. Parameter types:

- concrete type (`float`, `vec2`, …)
- generic `T` — numeric; all `T` params unify; a `float` splats into a vector `T`
- `const int` — must constant-fold
- `field` — passed *unevaluated* so the builtin can sample it at other coordinates
- enum — one of a fixed set of identifiers

## 7. IR and compiler pipeline

### 7.1 Passes

1. **Lex/parse** → AST with byte spans on every node. The parser recovers per
   statement (§5.3), so one typo yields one error, not twenty, and every other
   statement still parses. Checking runs only when there is no parse error.
2. **Resolve & check** → every expression gets a type; names resolve to params, lets
   or builtins; argument lists are bound against signatures. All diagnostics carry a
   primary span plus optional labelled secondary spans and notes.
3. **Lower** → scalar SSA IR. Vectors are *scalarised* (a `vec3` is three registers).
   Lets are lowered lazily and memoised per `(let, coordinate)` pair. `at()` lowers its
   field with a new coordinate pair.
4. **Optimise** — performed by the IR builder as it goes:
   - hash-consing: identical `(op, operands)` return the existing register (CSE);
   - constant folding using the *same* scalar functions as the CPU backend;
   - algebraic identities that are exact in IEEE f32 (`x*1`, `x+0` with care for
     `-0.0`, `x*0` is **not** folded because of NaN/inf);
   then a final **DCE** pass keeps only registers reachable from outputs and
   renumbers them densely.

### 7.2 IR shape

```rust
enum Op {
    Const(f32),
    CoordU, CoordV,               // the current pixel's uv
    Un(UnOp, Reg),                // neg abs floor ceil fract sqrt sin cos tan exp log sign round trunc
    Bin(BinOp, Reg, Reg),         // add sub mul div min max pow atan2 mod step
    Tern(TernOp, Reg, Reg, Reg),  // clamp mix smoothstep select(c>0 ? a : b)
    Intr(Intrinsic, [Reg; N]),    // hash, value, perlin, simplex, worley
}
struct Program { ops: Vec<Op>, outputs: Vec<Output { name, ty, regs }>, meta }
```

The IR is a flat list in topological order (SSA; a register is the index of the op
that defines it). It has no control flow. Every op returns exactly one `f32`.

Semantics are defined explicitly where WGSL builtins are loose: `clamp` is
`min(max(x, lo), hi)`, `smoothstep` is the polynomial written out (WGSL's is
undefined for `e0 ≥ e1`), `mod(x, y) = x - y*floor(x/y)`, `fract(x) = x - floor(x)`.

### 7.3 Why scalar SSA

- The CPU backend becomes a ~40-case batch interpreter over `f32` lanes — no vector
  types, trivially auto-vectorised by LLVM.
- WGSL codegen is a straight print of `let rN: f32 = …;`; drivers re-vectorise.
- Hash-consing on scalars finds more sharing than on vectors (e.g. `p.x` reuse).

## 8. Backends

### 8.1 GPU (isoline-gpu)

- **Headless wgpu**: request an adapter with `compatible_surface: None`; no window is
  ever created. Works with Vulkan/Metal/DX12, and with software adapters
  (lavapipe/WARP) on CI machines.
- Codegen emits one compute shader: a fixed **prelude** (hash + noise kernels, written
  once in WGSL) + `fn eval(u, v)` that writes every output's channels into one
  `array<f32>` storage buffer, planar per output.
- Workgroup 8×8. Large images are baked in row bands so a single binding stays under
  `max_storage_buffer_binding_size`.
- Shaders are cached by a hash of the WGSL source. The GPU bakes
  `Compiled::gpu_program` (§5.2), whose WGSL depends only on its structure: uniform
  slots are read from the uniform block (`P.u[i / 4][i % 4]`, packed four to a `vec4`
  as std140 requires) and written on every bake. A change to a non-structural param
  therefore only rewrites the uniform buffer and re-dispatches; a test counts pipeline
  creations (`Gpu::pipelines_created`), and `isoline build` reuses a pipeline across
  targets of one graph that differ only in such params (`gpu_pipelines` in its JSON
  `build-finished` message).
- Constants are emitted as `f`-suffixed literals printed in shortest round-trip form,
  so the GPU sees exactly the CPU's `f32` values. Non-finite constants (which WGSL
  cannot spell as literals) are passed in through the uniform block.
- Validation errors are captured with error scopes and reported as bake failures,
  never as panics.
- Measured (M3, RTX 4060 / Vulkan, release build): opening the adapter takes ~0.45 s and
  compiling the pipeline 0.03–0.9 s per graph (it grows with op count), while the bake
  itself takes milliseconds. For one-shot CLI bakes at ≤1024² the CPU backend is often
  faster end to end; the GPU wins for large sizes and for the editor, where the device
  and pipelines are reused. A persistent pipeline cache (`wgpu::PipelineCache` on disk)
  remains a possible mitigation for the first bake.
- Non-structural params are uniforms **[decided, #66]**; structural ones stay
  compile-time constants and recompile. Measured headlessly
  (`cargo run --release -p isoline-gpu --example param_drag`, RTX 4060 / Vulkan,
  `bricks_blocks` at 512², dragging `gap`): compile + bake per step went from a median
  of 210 ms (a new pipeline per value) to 7 ms (none); the language compile is 0.2 ms
  of that.
- **Bake timing and device health (#125, part 1).** `Gpu::bake_timed` and
  `Gpu::bake_staged_timed` return a `BakeTiming` with the bake split into pipeline
  lookup (cache hits and misses, compile time of the misses), upload (uniforms,
  weights, image textures), GPU (submit to done, per submission: each group of passes
  and each band of the main stage) and readback; the parts are disjoint wall-clock
  stretches, so they never sum to more than the total. To measure per submission,
  each submission is waited for before the next is recorded (the CPU-side recording
  between them is cheap). `Gpu::info` names the adapter, backend (Vulkan, DX12,
  Metal, GL) and whether it is a software adapter; `Gpu::cached_pipelines` counts
  the cache. wgpu's device-lost callback and uncaptured-error handler feed
  `Gpu::health` (ok, degraded with the last uncaptured error, or lost with a reason).
  A bake on a lost device fails at once with an error that says so. A lost device
  never recovers: callers drop the `Gpu` and create a new one, or call `Gpu::reset`,
  which does that in place (new adapter request, device and empty pipeline cache)
  and keeps the `with_*` settings. The editor's status, `session state` and a
  reset-GPU command use these in part 2.
- **One device per process [decided, #131].** A process opens one wgpu `Instance`
  and `Device`: `Gpu::shared()` returns a handle on it, opened lazily by the first
  call, and every caller uses it: the editor's preview worker, `:bake` and File →
  Export (`build::Baker`), `isoline watch` and `isoline mcp` across their builds, and
  the GPU tests. The pipeline cache is the device's, so it is shared too. A handle is
  cheap to clone; its `with_*` settings (memory budget, passes per submission) are
  its own, so two handles on one device can differ in them. `Gpu::new()` still opens
  a device of its own, for a caller that must not share one (the editor test that
  simulates a device loss, so the other tests' bakes keep theirs).
  - *Threads.* Bakes from several threads run concurrently on the shared device; they
    are not serialised. wgpu's device and queue are thread-safe and its error scopes
    are per thread, so each bake checks only its own errors, and the queue
    interleaves the submissions.
  - *Reset.* `Gpu::reset` on a shared handle (and `Gpu::reset_shared`) replaces the
    shared device for every handle in the process, with a new instance, device and
    empty pipeline cache. A handle looks the device up on each call, so the next bake
    anywhere uses the new one. A bake already running keeps the old device until it
    ends: it finishes on it, or, if that device is lost, fails cleanly with the
    lost-device error; the old device is dropped after it. The editor's automatic
    reset of a lost device and `:gpu-reset` / `isoline session gpu-reset` go through
    the preview worker's handle, so `:bake` and export get the new device as well.
  - *Counting pipelines.* `Gpu::pipelines_created` and `Gpu::cached_pipelines` count
    the shared device's, from every handle. A bake's own compiles are its
    `BakeTiming::cache_misses`; `isoline build` reports those for `gpu_pipelines`,
    and the tests count them instead of using a device of their own.
  - *Why.* Several devices in one process are what the stalls of #131 had in
    common: the editor held one for the preview and another per `:bake` / export, and
    each GPU test opened its own in parallel. The stalls never reproduced on demand;
    the before/after loop counts are in the #131 pull request.

### 8.2 CPU (isoline-cpu)

- The reference backend. Evaluates the IR over **batches of 64 pixels**: each register
  is a `[f32; 64]` lane array, each op is a tight loop. Rows are distributed across
  threads with rayon; results do not depend on scheduling.
- All transcendental functions go through the `libm` crate, never the platform libm,
  so output is identical on Linux/macOS/Windows/x86/ARM.
- No FMA contraction (Rust never contracts implicitly).

### 8.3 Keeping the backends in agreement

1. **Single source of semantics.** Builtins lower to IR once. Only intrinsics (≈5
   functions) are written twice; they use integer hashing and IEEE-exact operations
   (`+ - * floor`) wherever possible, with a fixed 8-direction gradient table instead
   of `sin/cos` of a hash.
2. **Cross-check tests.** Every example graph and every builtin's unit graph is baked
   on both backends and compared with a tolerance (`max |Δ| ≤ 1e-3` on normalised
   outputs; tighter on intrinsic-only tests). The GPU side also bakes each example's
   uniform program with randomised non-structural params against the CPU's canonical
   program. These tests run whenever an adapter is available (including software
   adapters) and are skipped with a notice otherwise.
3. **Golden images** are produced by the CPU backend only.

## 9. Determinism

| Scope | Guarantee |
|---|---|
| CPU backend, any machine/OS/thread count | **Bit-identical** f32 planes and encoded files. |
| GPU backend, same adapter + driver | Bit-identical (no atomics, no reductions, no races). |
| GPU vs CPU, or across GPU vendors | Equal within tolerance (§8.3), *not* bit-identical. |

Consequences: `isoline build --backend cpu` is the canonical mode for CI artefacts that
are committed or content-hashed; `--backend gpu` is for speed. The default is `auto`
(GPU if available, else CPU) for interactive use; the manifest can pin `backend = "cpu"`.

Rules that make this hold:
- No `fract(sin(x)*43758.5)`-style hashes; a PCG-derived integer hash on `u32`
  (wrapping arithmetic is identical in Rust and WGSL).
- Lattice coordinates are converted with `floor` then `i32`; periods applied with an
  integer Euclidean modulo.
- Seeds are integers: `seed_eff = (graph_seed * 7919 + cli_seed * 104729 + node_seed) mod 2^24`
  (kept below 2^24 so it is exact as an `f32` IR operand), then mixed by the hash.
- Pixel centres are `uv = ((x + 0.5) / w, (y + 0.5) / h)` computed identically.
- Quantisation: `q = floor(clamp(v, 0, 1) * (2^bits − 1) + 0.5)`; sRGB encoding via
  `libm::powf`.
- PNG/EXR writers are configured deterministically (fixed compression level, no
  timestamps or variable metadata).

## 10. Tiling

`set tile = true` (the default) makes every output periodic over `uv ∈ [0,1)²`.

- **Lattice noise** (value, perlin, worley): noises take the domain coordinate and a
  `freq`. With tiling on, `freq` must be a compile-time constant and is rounded to an
  integer `P` (warning if it changed); the kernel evaluates at `uv * P` and every
  lattice coordinate is wrapped `i mod P` before hashing. Since `uv → uv + 1` maps to
  `q → q + P`, the hashed lattice is identical and the noise tiles exactly.
- **Simplex**: uses a sheared triangular lattice (vertices at `(i − j/2, j)`) whose
  periods are `(1, 0)` and `(0, 2)`, so x-periods may be any integer and y-periods
  must be even. In tile mode `freq` is rounded to an even integer (with a warning)
  and lattice vertices are wrapped in unsheared space before hashing (the approach of
  Gustavson & McEwan's *psrdnoise*).
- **fBm and friends**: octave *i* uses `freq · lacunarityⁱ`, rounded per octave in
  tile mode. Integer lacunarity (the default, 2) keeps the intended spectrum.
- **Domain warping** stays tileable as long as the warp offset field is itself
  periodic (it is, if it is built from tileable nodes), because `q + offset(q)` shifts
  by the period when `q` does.
- **SDFs**: `repeat(p, n)` (domain repetition with integer `n`) is periodic by
  construction. Shapes that cross the tile border use `wrap(s)`: the minimum over the
  3×3 neighbour copies `s.at(uv + k)`. `bricks`/`cells` do their own neighbour-cell
  checks so per-cell shapes may overhang cells.
- **Finite differences** (`normal_from_height`, `curvature`, `ao_from_height`) sample
  the *function* at `uv ± ε`, which is periodic, so there are no seams — unlike image
  filters that need explicit wrap addressing.
- **Mips** (v2, with KTX2/DDS): generated with wrap addressing on tileable outputs.

With `set tile = false`, `freq` may be any (even non-constant) value and no wrapping
happens.

The editor's preview has a 2×2 / 3×3 "tile view" so seams are visible immediately, and
`isoline check --seams` (M3) measures the border discontinuity numerically.

## 11. Node catalogue

The full, generated reference is [`docs/nodes.md`](nodes.md) (`isoline nodes --markdown`;
a test keeps it in sync with the catalogue).

All noises return values in **[0, 1]** (approximately for gradient noises)
**[default]** — texture-friendly; `n * 2 - 1` gives the signed form.

### 11.1 MVP

| Category | Builtins |
|---|---|
| Domain | `uv`, `texel`, `at(f, q)`, `repeat(p, n)`, `cell_id(p, n)`, `rotate(p, angle)` |
| Noise | `value`, `perlin`, `simplex`, `worley`, `worley_f2`, `worley_edge`, `rand`, `curl`, `fbm`, `ridged`, `billow`, `warp(f, by)` |
| Patterns | `checker(p, n)`, `bricks(p, rows, cols, offset)`, `gradient_linear(p, angle)`, `gradient_radial(p, center)` |
| SDF primitives | `circle(p, r)`, `box(p, size)`, `segment(p, a, b)`, `ngon(p, r, n)` |
| SDF operators | `union`, `intersect`, `subtract`, `smooth_union`, `smooth_intersect`, `smooth_subtract`, `round`, `onion`, `wrap`, `as_sdf` |
| SDF → mask | `fill(s, soft)`, `outline(s, width, soft)` |
| Adjust | `remap`, `invert`, `posterize`, `levels`, `blend(a, b, mode, opacity)`, `gradient_map`, `grayscale`, `saturate` |
| Derived | `normal_from_height`, `curvature`, `ao_from_height` |
| Color (#98) | `rgb`, `rgba`, `srgb`, `srgba`, `rgb8`, `rgba8`, `hsv`, `hsva`, `hsl`, `hsla`, `gray`, `graya`, `hex("#…")` (§5.2) |
| Output | `pack(r, g, b, a)` |
| Math | `abs floor ceil fract sqrt sin cos tan exp log sign round min max clamp mix smoothstep step pow atan2 mod length distance dot normalize` |

### 11.2 Later

- 3D: `perlin3`, `worley3`, `simplex3`, tileable 3D noise (all axes wrapped), `field3d`
  slices and volume outputs (v2).
- Text glyph SDFs (`glyph(p, "A", size)`); the design is in §11.3.
- Flood fill / cell-id lookups (need multi-pass; a follow-up in §19.13).
  `distance_transform` of masks: built (§11.5, §19.5, #77).
- Image inputs: built (`image("x.png")`, §11.4, #70), in the catalogue's own
  **image** category (#97), where later image tools go too. **Texture-to-SDF** (a
  signed distance field from a mask image): **built** (#77), as
  `distance_transform(image("mask.png").a)` (`.r` for a greyscale mask), the exact
  EDT over the image read as a field, with no builtin of its own
  (`tests/passes/texture_sdf.isoline`).
- Erosion: built (§11.5, §19.5, #78): thermal and hydraulic, with the flow and
  deposition maps.
- User functions: built (§5.8, #68).

### 11.3 Shapes and scatter **[decided, #67]**

All shapes are exact signed distances in uv units, centred at the origin of `p`
like the MVP primitives, and lower to IR (no new intrinsic). "Up" is −v, the top of
the image.

| Builtin | Shape | Method |
|---|---|---|
| `ellipse(p, rx, ry)` | axis-aligned ellipse, semi-axes `rx`, `ry` | Nearest point by six fixed, trig-free iterations along the evolute (the "0xfaded" method); converges inside and outside and for circles. Within f32 noise of the exact distance (tested to 2e-5 against a brute-force reference) up to an aspect ratio of about 1:13; four steps left 1e-4 errors there. The sign comes from the implicit equation, not from the iteration. |
| `arc(p, r, angle, width)` | arc of the circle of radius `r`, spanning `angle` radians centred on +x, stroked with full `width` and round caps | Quilez's arc; `angle ≥ tau` is a full ring. |
| `bezier(p, a, b, c, width)` | quadratic bezier stroke from `a` to `c`, control point `b`, full `width` | Quilez's closed form (the closest parameter solves a cubic). Both branches of the cubic are computed and one is selected. When `b` is on the chord's midpoint the cubic degenerates and the curve is the segment `a..c`, which is used instead. |
| `star(p, r, points, inner)` | star with `points` (const int) points of radius `r`, one pointing up, inner vertices at `inner * r` | Fold into one sector, signed distance to its single edge. |
| `heart(p, r)` | upright heart about `2r` tall | Quilez's heart, flipped, centred and scaled. |

**Scatter.** `scatter(shape, density = 8, jitter = 1, rotation = 0, seed = 0, p = uv) -> sdf`
places copies of `shape` on a grid of `density` cells per axis over `p`. Each cell's
copy is moved by `(hash − 0.5) · jitter` cells and turned by a random angle in
±`rotation` radians (`pi` for any angle). The result is the minimum over the 3×3
neighbour cells, so it is exact while a copy reaches no further than
`(1 − jitter / 2) / density` from its centre. It tiles: `density` is a frequency
(rounded to an integer when tiling, with W0001, like a noise's `freq`), cells are
wrapped by the period before hashing, and positions are not.

How a shape is passed was the open design question. **Decision: a `field sdf`
argument**, the mechanism `at`, `wrap` and `normal_from_height` already use (§6.3).
`scatter` evaluates `shape` with `uv :=` each copy's local coordinate (origin at the
copy's centre, uv units, already rotated). So any expression is a shape:
`circle(uv, 0.02)`, a `let`, a block's output, and later a `fn` call
(`ring(uv, 0.03) |> scatter(density=6)`). `shape` comes first so that a shape pipes
into `scatter`; `p` comes last because it is rarely needed (a warped domain).
Rejected alternatives:

- a lambda argument: new syntax and a new kind of value, for what a field already
  expresses;
- a `fn` or block reference: needs function-typed values, and user functions are
  specified separately (§11.2);
- a fixed shape enum: a closed set, and the shapes' own parameters would have to be
  repeated as scatter parameters.

Kept minimal: no per-copy scale, colour or random value. Masks and colours come from
the result as usual (`|> fill`). The cost is nine evaluations of `shape` per pixel.

**Text glyphs (deferred).** `glyph(p, "A", size)` needs two things this change does
not add. First, string arguments to builtins: strings are only valid in attributes
today (§5.1), so the checker needs a `string` parameter kind; that is checker work and
is left to land after user functions. Second, an embedded font. The proposed design
uses no font-rasterising dependency and no bake. A small public-domain stroke font
(Hershey's simplex set) is stored as a const table of polyline points, and a glyph
lowers to the minimum of its segments' distances minus half the stroke width. That
is pure IR, so it tiles, both backends agree, and `"AB"` lays out at compile time. A
filled outline font could follow the same way: quadratic outlines from a TTF,
converted offline into a const table, with the distance from `bezier` and the sign
from a select-based crossing count. A typical glyph has about 20 curves, so this
costs more per pixel.

### 11.4 Image inputs **[built, #70]**

```text
image(path: string, p: vec2 = uv, space: auto|srgb|linear = auto,
      addr: auto|wrap|clamp = auto) -> color
```

`image("rock.png")` reads an image file as a colour field: linear RGBA, sampled at
`p` (so `image("rock.png", p=uv * 4)` repeats it four times, and `.at(q)` works as
for any field). `image("h.exr").r` is a float field; alpha is `.a`.

- **Paths** are string literals, relative to the graph's folder (absolute paths are
  used as written; the editor's untitled buffer resolves them against the current
  directory). Use `/` on every platform.
- **Path parameters** (#99) **[built]**. A builtin parameter that names a file has
  the kind `Path(exts)`: `image`'s `path` takes `png` and `exr`, and any later
  file-reading builtin declares its own. The checker treats it as a string; the
  editor uses the kind to know which strings are paths and which files its dialog
  shows. `isoline_lang::paths` holds the path arithmetic the editor and the CLI
  share, on text and the same on every host: `\` and `/` both separate, drive
  letters (`C:/`) and UNC shares (`//server/share`) are roots, drive letters and
  Windows names compare without case, `.` and `..` fold lexically, and paths are
  written with `/`. A file on another drive or share can only be written absolute.
  `isoline fmt --paths relative|absolute` rewrites every path argument of a graph
  relative to its folder or absolute (a file on another volume stays absolute).
- **Formats**: PNG at 8 or 16 bits per channel, any colour type (palettes and low bit
  depths are expanded, `tRNS` becomes alpha), and OpenEXR (half or float, the first
  layer; channels `R G B A`, or `Y`, or a single channel of any name). The file is
  recognised by its signature, not its extension. Greyscale fills R, G and B; a
  missing alpha is 1. PNG values are normalised to [0, 1]; EXR values are kept as
  they are, so a height outside [0, 1] survives.
- **Colour space** (`space`): `srgb` decodes R, G and B with the sRGB transfer
  function, `linear` keeps them; alpha is always linear. `auto` is `linear` for EXR
  and for a greyscale PNG without an `sRGB` or `iCCP` chunk, and `srgb` for every
  other PNG. This is how isoline writes its own outputs (colour PNGs are sRGB with
  an `sRGB` chunk, float PNGs are linear greyscale, §12), so a baked output reads
  back as written. The conversion runs once on the host, in `f32`, so every backend
  reads the same numbers.
- **Addressing** (`addr`): `wrap` treats the image as tileable (texel indices wrap
  with an integer modulo, so a wrapped image is exactly periodic and a graph that
  reads it at `uv` still tiles); `clamp` holds the edge texels. `auto` is `wrap` when
  the graph tiles (`set tile = true`, the default) and `clamp` otherwise, as for a
  pass (§19.3). An image that does not tile shows its seam under `wrap`; that is the
  image, not the sampler.
- **Filtering**: bilinear on the four nearest texel centres, exactly as a pass is
  read (§19.4), on its own `W×H` grid (texel `(i, j)` at `((i + 0.5)/W,
  (j + 0.5)/H)`). A bake at the image's size reads its texels exactly when the size
  is a power of two. The finite-difference builtins (`normal_from_height`,
  `curvature`) step at least one image texel, as for a pass.
- **IR.** An image is a pass of a new kind, `PassKind::Image`, whose texels are the
  decoded image instead of a computed program: `Res::Size(W, H)`, four channels, the
  chosen addressing. Reads are the ordinary `Op::Sample` / `Op::Load`, so the CPU
  samples it through `isoline_core::sample` (bit-identical across machines and
  thread counts) and the GPU uploads it once per bake as an `rgba32float` texture,
  bound and read like any pass texture (manual bilinear from `textureLoad`; within
  `1e-4` of the CPU on the cross-check graphs). The same file, colour space and
  addressing is one pass however often it is read; a graph without `image()` has
  exactly the IR it had before. `isoline ir` prints an image pass as
  `pass 0 · "rock.png" · 32×32 wrap · image 10b9e663556e90f2`, the last field being
  the content hash: FNV-1a 64 of the file's bytes and the colour space.
- **Loading.** The checker reads each image when it binds the call, through an
  `ImageLoader` given in `Options::images` (`isoline_io::FileLoader` in the CLI and
  the editor, which caches decoded files by path until their modification time or
  length changes). `Compiled::images` lists every file the graph reads, also the ones
  that failed, for the watchers.
- **Builds and watch** (§13). The build key hashes the IR text, which holds every
  image's content hash, so a changed image rebuilds its graph and an untouched one
  stays fresh. `isoline watch` also watches the folder of every image a graph reads
  (also one that does not exist yet) and rebuilds the graphs that read a file that
  changed, appeared or disappeared.
- **Editor.** The preview and the node thumbnails reload a changed image: while the
  graph reads images, the editor compares their files' modification time and length
  every 500 ms and recompiles when one changed (the loader then reads the new file).
  A thumbnail of a value that reads an image shows it (thumbnails still leave out
  values that read a computed pass, §19.9).
- **Diagnostics**:

| Code | When | Message | Labels and notes |
|---|---|---|---|
| E0227 | the file is missing, unreadable, not PNG/EXR, or corrupt; or images cannot be read here (no loader) | `` cannot read image `PATH` `` | label on the string: "no such file" / the decoder's message / "image inputs are not available here"; notes: "relative paths start at the graph's folder, DIR", "image() reads PNG (8 or 16 bits) and OpenEXR files" |
| E0311 | a string where a value is expected, or a non-string `path` | `` `path` of `image` must be a string `` · `` expected `T` for `P` of `F`, found a string `` · "a string is not a value" | label: "expected a file path, such as \"rock.png\"" / "a string is not a value" |

  A file that fails is reported once, at its first read.
- **Texture-to-SDF** **[built, #77]** is not a builtin of its own:
  `distance_transform(image("mask.png").r)` over a mask read with `image()` gives it
  (§11.2, §19.5). The image is a pass on its own grid; the distance transform's
  input pass samples it at the operator's grid (the bake size, or the `res` of the
  `pass` item). Tested against brute force over `tests/images/mask.png`
  (`isoline-cpu/tests/kernels.rs`) and on the GPU (`operator_examples_agree`).

### 11.5 Multi-pass **[built, #77, #78]**

The catalogue's **multi-pass** category: builtins that store a field on a grid and
read it back (§19). Each runs as one or more passes, and the language gains the
`pass` item that materialises any field (§19.3).

| Builtin | Spec | Example |
|---|---|---|
| `blur(f, radius, kind=gaussian\|box)` | §19.5, #77 | `examples/terrain.isoline`, `tests/passes/blur_mask.isoline` |
| `distance_transform(mask, threshold=0.5)` | §19.5, #77 | `examples/outline.isoline`, `tests/passes/texture_sdf.isoline` |
| `erode_thermal(h, steps, talus, rate, scale)` | §19.5, #78 | `examples/terrain.isoline`, `tests/passes/erosion.isoline` |
| `erode_hydraulic(h, steps, rain, …, seed)` | §19.5, #78 | `examples/terrain.isoline`, `tests/passes/erosion.isoline` |
| `erosion_flow`, `erosion_deposit` (same arguments) | §19.5, #78 | `examples/terrain.isoline`, `tests/passes/erosion.isoline` |

`examples/blur.isoline` builds a blur by hand from `pass` items and `at()`.

## 12. Outputs, formats and channel packing

Outputs are declared in the graph (`out NAME = expr`); how they are written is
decided by the manifest/CLI, so the *math* and the *packaging* diff separately.

Default encoding by type:

| Output type | Channels | PNG default | EXR |
|---|---|---|---|
| `float` | 1 (gray) | 16-bit linear | f32 |
| `sdf` | 1 (gray) | 16-bit, stored as `0.5 + d` **[default]** | f32, raw `d` |
| `vec2` | 2 → written as RG(B=0) | 8-bit linear | f32 |
| `vec3` | 3 | 8-bit linear | f32 |
| `vec4` | 4 | 8-bit linear | f32 |
| `color` | 4 (RGB if alpha ≡ 1) | 8-bit **sRGB** | f32 linear |

`pack(r=, g=, b=, a=)` is the first-class channel-packing node: each argument is a
`float` field; missing channels default to `0` (`a` defaults to `1`). Because packing
is just an expression, ORM/MRAO/whatever layout is a one-liner and the components can
also be emitted individually; CSE ensures shared work is computed once.

MVP formats: **PNG** (8/16-bit, gray/RGB/RGBA) and **OpenEXR** (f16/f32, gray/RGB/RGBA).
v2: **KTX2** and **DDS** with BC1/3/4/5/7 and ASTC (via an encoder crate such as
`intel_tex_2`/`basis-universal` bindings, behind a feature flag), mip chains.

File naming: `{out_dir}/{graph}_{output}.{ext}` by default, overridable per output.

Because distances are in uv units, `0.5 + d` maps every distance that fits inside the
texture into [0, 1], so an `sdf` output survives a 16-bit PNG with ~1.5e-5 uv precision
and the shape's edge sits at mid-grey. Use EXR for raw signed values. Files whose bytes
are unchanged are not rewritten, so build systems see no spurious modifications.

## 13. CLI

```text
isoline build [PATHS...]       bake graphs (files, dirs, or the manifest's targets)
        --size N | --size WxH
        --out DIR              (default: ./out or manifest out_dir)
        --backend auto|cpu|gpu
        --format png|exr       --bits 8|16|32
        --only NAME[,..]       bake a subset of outputs, or any top-level `let`,
                               param or block output (`terrain.height`)
        --param NAME=VALUE     override a param (repeatable): scale=8, offset=0.1,0.0,
                               tint=#ffcd75
        --seed N               global seed mixed into every node
        --message-format human|json
        --manifest FILE        use this manifest instead of searching for isoline.toml
        --force                bake even if the outputs are up to date
        --tile N | NxM         also write NAME.tiled.png, each output repeated (#100)
isoline fmt [PATHS...]         rewrite graphs in canonical form (§5.6)
        --check                don't write; exit 1 if a file would change
isoline check [PATHS...]       parse + type-check, print diagnostics (no bake)
        --seams                also measure border discontinuity per output (exit 1 on a seam)
isoline watch [PATHS...]       rebuild on change (debounced), keep going on errors
isoline ir FILE [--emit ir|wgsl]   dump the optimised IR or generated WGSL
isoline nodes [NAME]           list builtins / show a signature and docs
isoline nodes FILE [NAME]      list a graph's blocks and fns / show one (#100)
        --json                 JSON instead of text (also for builtins)
isoline lsp                    the language server on stdin/stdout (§14.5, #102)
isoline init                   write an isoline.toml and an example graph
isoline fmt PATHS... [--check] format graph files (M3)
isoline edit [FILE]            launch the editor (execs the isoline-editor binary)
isoline graph show|node|deps|users|doc FILE …   inspect a graph as the canvas does (§14.4)
isoline graph add|rm|rename|mv|wire|unwire|set|dup|promote|inline|collapse|preview FILE …
isoline graph apply FILE EDITS.json             edit it as the canvas does, all or nothing
        --json --dry-run --live
isoline session ls|state|events|select|focus|frame|open|preview|cursor|mode|
                mark|unmark|toast|snapshot|gpu-reset …  drive the running editor from outside (§14.6)
        --session PID|FILE --json      (mark, toast and graph … --live edits: --as NAME)
```

`--only` (also in `watch` and a target's `only`) takes an `out`'s name, or any other
value of the graph (#100): a top-level `let`, a param, or a block output written
`block.output` (a block with one output also by its own name). A plain name is an `out`
first, then a block output, a `let`, a param. When names clash, a prefix picks the kind:
`out:NAME`, `let:NAME` or `param:NAME` (`--only height,let:height` bakes both the `out`
and the `let` called `height`). The values that are not `out`s are lowered as a second
program (`isoline_lang::compile_with_extra_outputs`, the same lowering as the editor's
thumbnails, #86) at the target's size, seed and params, baked on the same backend, and
written like outputs: `<graph>_<name>.<ext>`, with `:` written as `-`
(`bricks_mask.m.png`, `bricks_let-height.png`), with `[target.outputs.NAME]` overrides
(keyed by the name as given), artefact lines and stamps as for an `out`. A baked `let`
is the same pixels as an `out` of the same value.

`--only` errors are usage errors (exit 2). They are printed as an error line, and with
`--message-format json` as a diagnostic: `{"type": "diagnostic", "severity": "error",
"code", "message", "file", "name", "valid_names": {"outputs", "lets", "params",
"block_outputs"}, "rendered"}`, where `primary` is `null` because the name comes from
the command line, not the source. The codes are in a range of their own for the CLI:

| Code | Meaning |
|---|---|
| E0901 | `--only` names no `out`, `let`, param or block output (or none of the prefix's kind) |
| E0902 | retired in #79: a value that reads a computed pass now bakes on its own, through its stages |

`isoline nodes FILE.isoline` lists the file's `block`s and `fn`s in source order, each
with its signature and `#[doc("…")]`; `isoline nodes FILE NAME` shows one, with its
line (an unknown name suggests the nearest one, usage error). A block's signature is
`block NAME(IN: TYPE = BINDING, …) -> OUT: TYPE`, a port type not written taken from the
checker when it gets that far; a `fn`'s is its header, defaults included. `--json` prints
`{"file", "nodes": [...]}` (or an array for one name), each node with `kind`, `name`,
`signature`, `doc`, `file`, `line`, and `inputs` / `outputs` (`name`, `type`,
`binding`) for a block or `params` (`name`, `type`, `default`) and `returns` for a
`fn`. A first argument ending in `.isoline` is a file; anything else is a builtin as
before (`--json` there prints `kind`, `name`, `category`, `signature`, `doc`).

`--tile NxM` (or `N`, each 1–16; also in `watch`) writes, next to each file, a
contact sheet `NAME.tiled.png` (`bricks_height.png` → `bricks_height.tiled.png`): the
baked output repeated N across and M down, encoded as PNG whatever the output's format
(at its bit depth when that is a PNG one), for checking seams by eye; `check --seams`
measures them. The sheets count as the target's files for its stamp, and the tile
count is part of the build key, so adding or changing `--tile` rebakes once.

A `--param` value is a number (`true`/`false` count as 1/0), comma-separated numbers
for a vector (`offset=0.1,0.0`), or a colour literal (`tint=#ffcd75`, sRGB, read like
one in the source). One number splats to every component; a `color` also takes three
or four linear components (alpha 1 when left out). Text that is none of these is a
usage error; a value with the wrong number of components for its param is E0308
("param `NAME` is `vec2` but the override has 3 values").

Exit codes: `0` success, `1` diagnostics (errors), `2` usage error, `3` I/O or GPU
failure. `--message-format json` prints one JSON object per diagnostic/artefact for
build-system integration.

Output style: aligned verb column (`compiled`, `baked`, `wrote`, `warning`, `error`)
coloured with a single accent, a progress bar only when stderr is a TTY, `NO_COLOR`
respected. Diagnostics render with source snippets and labelled spans:

```text
error[E0203]: unknown argument `octave` for `fbm`
   ╭─[examples/cells.isoline:4:32]
   │
 4 │ let warped = fbm(uv, freq=4, octave=5)
   │                              ───┬──
   │                                 ╰── did you mean `octaves`?
───╯
```

### 13.1 Project manifest (`isoline.toml`)

```toml
[project]
name    = "my-game-materials"
out_dir = "assets/textures/generated"

[defaults]
size    = 1024
backend = "cpu"        # canonical for committed artefacts
format  = "png"

[[target]]
graph = "materials/bricks.isoline"
size  = 2048
params = { rows = 10, gap = 0.02 }

  [target.outputs.height]
  format = "exr"
  bits   = 16

  [target.outputs.albedo]
  file   = "bricks_BaseColor.png"
```

A target's `params` take a number or boolean, an array of numbers for a vector
(`offset = [0.1, 0.0]`), or a string in `--param` syntax (`tint = "#ffcd75"`,
`offset = "0.1,0.0"`); anything else is a usage error naming the param.

`isoline build` with no paths builds every target in the nearest manifest (searching
upwards from the current directory). Paths given explicitly are baked with defaults
merged from the manifest, if any. Incremental builds (M5) skip targets whose
build key matches a stamp file and whose output files all exist; `--force` bakes
anyway. As built, the key is FNV-1a 64 over the isoline version, the *optimised IR*
(which already reflects the source, params, seed and size, so edits that do not change
the program, such as reformatting or comments, do not trigger a rebake), the
requested backend, and each output's path, format and bit depth. The IR names each
image input by its content hash (§11.4), so a changed image rebakes the graphs that
read it. Stamps live in
`<out_dir>/.isoline/<graph>.stamp`; a failed write removes the stamp.

The editor's File → Export… can write a graph's target ("remember settings", §14.3),
creating `isoline.toml` next to the graph when there is none, so `isoline build`
reproduces an export from the editor. It writes per-output settings as dotted keys
(`outputs.height.format = "exr"`), which read the same as `[target.outputs.height]`.

### 13.2 Watch mode

`isoline watch` watches graph files and the manifest, debounces 100 ms, rebuilds only
the affected targets, prints a one-line result per rebuild, and never exits on graph
errors. It also watches the image files each graph reads (§11.4), by their folders,
and rebuilds a graph when one of its images changes, appears or disappears.

## 14. Editor

`isoline-editor` is a node canvas over the text: the canvas, the params pane and the
code pane are three views of one `.isoline` buffer. This section describes the editor
on `main`; all of it is built (M7–M9 in §17). Known gaps and follow-ups are listed
with their issue numbers and belong to M10 · Polish (#39–#44).

### 14.1 Look and feel **[decided]**

The editor has two styles that share one palette and one monospace font (13 px):

- **Panes** (code, preview, params, diagnostics), the status line and the overlays
  keep the terminal/TUI look: box-drawing borders with the title inset in the top
  border, square corners, no shadows or gradients, dense rows, keyboard-first, a
  `:` command line and a Ctrl+P command palette. A focused pane draws its border and
  title in the accent colour. Slider rails read `━━━●───`, filled in the accent.
- **The node canvas** uses the "modern console" theme, inspired by n8n. It is the
  only place with rounded corners.

Colours are the constants in `crates/isoline-editor/src/theme.rs`:

| Constant | Value | Used for |
|---|---|---|
| `BG` | `#0c0c0c` | window and pane background |
| `PANEL` | `#121212` | widget fill, overlays |
| `BORDER` | `#3a3a3a` | pane borders |
| `TEXT` | `#c8c8c8` | text; the stripe of `let` and `block` nodes |
| `DIM` | `#6c6c6c` | secondary text, node subtitles; the stripe of the `uv` node |
| `ATTR` | `#3c3c3c` | `#[...]` attributes in the code pane and node editor, `#[` to the matching `]` (`DIM` at about 50%); on the cursor's line they are drawn in `DIM` (#94) |
| `ACCENT` | `#ffb000` | selection, focus, text cursor, highlighted wires and ports |
| `ERROR` | `#ff5f5f` | errors |
| `WARNING` | `#d7af5f` | warnings; the stripe of `param` nodes |
| `OK` | `#87af87` | success messages; the stripe of `out` nodes |
| `CANVAS_BG` | `#080808` | canvas field |
| `CANVAS_DOT` | `#2c2c2c` | canvas dot grid |
| `NODE_FILL` | `#1a1a1a` | node body |
| `NODE_BORDER` | `#363636` | node border |
| `PORT` | `#5a5a5a` | ports |
| `WIRE` | `#4a4a4a` | wires |

The canvas as built (#8–#17):

- **Field.** A near-black field (`CANVAS_BG`) with a dot grid (`CANVAS_DOT`). The
  dot pitch is 20 canvas units at 100% zoom, the same as the placement grid (§14.3).
  The pitch doubles whenever dots would be closer than 12 px on screen, and the dots
  fade as the view zooms out.
- **Nodes.** Dark-grey boxes (`NODE_FILL`) with 7-unit corners and a thin 1 px
  border (`NODE_BORDER`). A box is 32 units tall and at least 96 wide, wider for long
  names. The name is drawn inside the box, in `ACCENT` when the node's statement is
  under the code cursor. A monospace subtitle in `DIM` sits under the box: the
  function of a call node (`fbm`, `mix`), `expression` for any other `let`,
  `param int`, `out vec3`, or `input` for `uv`. Subtitles are hidden below 50%
  zoom.
- **Kind stripe.** A 3-unit stripe on the left edge shows the node kind: `param`
  `WARNING`, `out` `OK`, `uv` `DIM`, `let` and `block` `TEXT`.
- **Selection.** The border turns `ACCENT` (1 px) when a node is hovered, is a drop
  target, or is under the code cursor, and `ACCENT` at 2 px when it is in the canvas
  selection. The top-left corner reads `graph · N nodes · Z% · K selected`.
- **Ports.** Small round ports (radius 4.5 units), lit in `ACCENT` when hovered or
  in use. Every node shows all of its inputs and outputs (#85, open question 29).
  Block, call and expression nodes have a header with their name and one row per
  port below it: inputs on the left, outputs on the right, each coloured by its
  type (#9). `param`, `out` and `uv` nodes are compact, with at most one input
  port and one output port (and a value widget for params in the params pane).
  Nodes with diagnostics carry an error mark.
- **Call nodes** (#85) **[decided]**. A `let` whose value is one builtin or `fn`
  call (#68) has one input row per parameter of the function, in signature
  order, optional ones included: `let height = mix(cells, 1.0, add)` is titled
  `height`, subtitled `mix`, with rows `a`, `b`, `t` and its output. A **pipe**
  is a call whose first argument is the piped value: `x |> smoothstep(0.0, 0.6)`
  has rows `x`, `e0`, `e1`. A **chain** of pipes (`a |> f |> g`) and a method
  call are expressions. Builtin overloads are matched by the arguments
  (`args::params`). Each row shows its argument:
  - a single name (or `block.output`) as a **wire** into the row;
  - a literal as a **value widget** (#12): a drag-value, a colour swatch with the
    #50 picker, or, for an enum parameter (`basis=perlin`), a **dropdown** of its
    choices;
  - an omitted argument as its parameter's **default**, dimmed (an editable
    widget when it is a literal or a choice, else text such as ` = uv`). Editing
    it writes a named argument (`freq=8`); setting a value back to the default
    removes the argument again;
  - anything else (`uv + offset`) as a read-only **expression chip**, with a wire
    from every name it reads into that row; a double-click opens the node editor.
- **Expression nodes** (#85) **[decided]**. Any other `let` (operators, nested
  calls, pipe chains) is subtitled `expression`, not its outermost operator. It
  has one input row per distinct name its value reads (`a`, `b.out`), labelled
  with that name and wired to its source, and the node's hover tooltip shows
  the whole expression (#40).
- **Literal operands** (#94) **[decided]**. After its name rows, an expression
  node has one row per *literal operand* of its operator tree, labelled by
  position in source order (`a`, `b`, …, then `a1`, `b1`, … past 26), each with
  a value widget like a call argument's (`args::operands`). The rule:
  - the walk starts at the `let`'s value and goes only through binary
    operators, unary minus and parentheses;
  - a literal it reaches is an operand: a number, a colour, or `vec2`/`vec3`/
    `vec4` of (signed) number literals with no named arguments. Under a unary
    minus the operand is the literal itself (`-0.0` shows `0.0`); setting it to
    a negative value drops the minus rather than writing `--`;
  - anything else ends the walk, so literals inside it stay hidden: names,
    calls (and pipes and method calls), swizzles (`#f80.r`) and gradient stops.
    The `5` in `fbm(p, 5) * 2.0` is hidden; the `2.0` is row `a`.

  So `let expr = vec2(1.0, 0.0) + vec2(0.0, 0.0)` has rows `a` and `b`,
  `let negate = -0.0` row `a`, and `let multiply = curl2 * vec2(0.5, 0.5)` rows
  `curl2` and `a`. **Wiring** into an operand row replaces that literal with the
  source's name (`-0.0` → `-uv`, the source hoisted when it comes later), and
  the row becomes the source's name row. **Unwiring** a name row puts back the
  literal the wire replaced this session, else the zero of the source's type
  (`0.0`, `vec2(0.0, 0.0)`, …). A colour operand's swatch is its row's, not the
  node's swatch strip. The arithmetic presets and quick expressions (#87)
  insert exactly such literals, so their placeholders show as rows.
- **Wires.** Cubic beziers with horizontal tangents, from an output port to an input
  port, 1.5 px in the source type's colour, dimmed. Wires that touch the node under
  the code cursor are drawn on top, 2 px in `ACCENT`, as is the wire that follows the
  pointer while connecting.
- **Secondary wires** (#42, open question 30) **[decided]**. A wire that does not
  carry an image-varying field is *secondary*: one from a **param** (a constant) or
  from an **implicit value** (the `uv` node, and `texel` when it is drawn). Secondary
  wires are drawn **dashed** (6 on, 4 off at 100%) and dimmer: the same colour at a
  lower alpha, 1.2 px. Every other wire is solid, `.at()` lookups and plain `let` /
  `out` references included. Hover, highlight, selection and unplugging work the
  same on dashed wires; a highlighted one is drawn at full strength, still dashed.
  The classifier is `graph::secondary`.

- **On the nodes.** A round `+` on a hovered output port opens the add-node palette
  (#13). Block inputs and call arguments bound to a literal show an inline widget
  (#12, #85). Nodes marked `#[preview]` (blocks, call and expression lets, outs,
  vector and colour params; a block may name an output, `#[preview(name)]`) show a
  live thumbnail under the node (#14, #86). `#[collapsed]` blocks, call nodes and
  expression nodes fold their port rows into the header (#17).

- **`#[color]` and `#[doc]`** (#40, §5.7.1). A node with `#[color(#hex)]` takes the
  colour as its stripe (muted 15% towards `NODE_FILL`) and tints its header (a
  compact node's whole box) with 18% of it; an error stripe still wins. Its
  `#[doc("…")]` text ends the node's help tooltip (below). The node menu has
  "set colour…" (the compact colour picker of #50, under the node; a drag is one
  undo step), "clear colour" and "edit doc" (a one-line editor under the node:
  `Enter` sets, a blank text removes the attribute, `Esc` cancels). Each writes the
  attribute through `placement::set_attr`, in place when it exists, else in the
  first `#[...]` group or on a new line above, and is one undo step.

### 14.2 Layout

The canvas comes first: it fills the left 62% of the window, without a border. The
code pane is collapsible and docks at the bottom of the left column, taking 42% of
its height when open **[decided]**. It starts closed; `e` (NORMAL) or `Ctrl+E` (any
mode) toggles it, and hiding it leaves INSERT. `i`, `Enter` or a click on a
diagnostic opens it and enters INSERT. The preview, params and diagnostics panes are
stacked on the right, above a full-width status line.

```text
 graph · 12 nodes · 100%                          ┌─ preview: albedo ── 512² · tile 2×2 ─┐
 ·    ·    ·    ·    ·    ·    ·    ·    ·    ·   │                                      │
  ╭───────╮     ╭────────╮      ╭────────╮        │   ░░▒▒▓▓██▓▓▒▒░░  ░░▒▒▓▓██▓▓▒▒░░     │
  ▌uv     ●──┬─●▌b       ●───┬─●▌shape   ●──      │   ▒▒▓▓██▓▓▒▒░░▒▒  ▒▒▓▓██▓▓▒▒░░▒▒     │
  ╰───────╯  │  ╰────────╯   │  ╰────────╯        │   ▓▓██▓▓▒▒░░▒▒▓▓  ▓▓██▓▓▒▒░░▒▒▓▓     │
    input    │    bricks     │    round           │                                      │
             │  ╭────────╮   │                    │ [1]height [2]normal [3]albedo        │
             └─●▌chip    ●───┘                    └──────────────────────────────────────┘
                ╰────────╯                        ┌─ params ─────────────────────────────┐
                    *                             │ rows   8     ━━━━━━━●──────── int    │
 ·    ·    ·    ·    ·    ·    ·    ·    ·    ·   │ cols   4     ━━━●──────────── int    │
┌─ bricks.isoline ──────────────────── 24 lines ─┐│▸gap    0.030 ━━━━━━━━━●────── f32    │
│  5 let b = bricks(uv, rows=rows, …)            │└──────────────────────────────────────┘
│  6 let chip = fbm(uv, freq=16) * 0.04          │┌─ diagnostics ────────────────────────┐
│ ▌7 let shape = (b + chip) |> round(…)          ││ ok · 4 outputs · 212 ops             │
│  …                                             │└──────────────────────────────────────┘
└────────────────────────────────────────────────┘
 NORMAL │ bricks.isoline [+] │ ✓ 0 err 0 warn │ cpu 3.1ms │ 512² │ ln 7, col 12 │ :help
```

### 14.3 Interaction model

#### Text is the source of truth

- The code pane is a full editor with syntax colours and inline diagnostics. Every
  edit re-parses (debounced 120 ms) and re-bakes the preview on a worker thread. While
  the file has errors, the preview, output tabs, params and block thumbnails keep
  their last good state (read-only) until it compiles again.
- **Parse errors** (#49). The canvas follows the statements the parser recovered
  (§5.3): every statement that parsed is a node as usual, typed by a check of the
  recovered statements whose diagnostics are dropped (they would only cascade), and
  each broken statement is an **error node**: red stripe and border, its name (or
  `?`), and under it the first line of its text and its diagnostic. A later
  statement that references a broken `let`, `param` or `block` by name is wired to
  it. The healthy nodes can be moved, deleted, renamed and edited (in the node
  editor, collapse and preview); the error node can be moved (its `#[pos]` is kept
  when its attributes parsed), deleted, and opened in the node editor to fix it,
  which then follows it as the statement it becomes. An error node has no ports'
  widgets and no swatch strip. Deleting it resets what referred to it, as deleting
  any node does (#11), when the parser recovered its name: its references become
  the zero of their type (a wired block input its default). Wiring and adding
  nodes wait until the parse error is fixed, as do promote, inline, duplicate and
  rename of the error node, and the nodes' inline literal widgets and swatches
  (#12, #50) show as plain labels and colour chips, like the params pane, which is
  read-only. The colour swatches in the code pane and the node editor still work:
  they are text edits. A rename does not reach a reference inside the broken
  text. When the parser marks the file unrecovered,
  the canvas keeps the last good graph and positions, read-only, and the status
  line says so.
- The canvas is derived from the AST: one node per `param`, `let`, `out` and `block`,
  plus `uv` when it is referenced, with an edge for every name reference in a value.
  A block node has a typed port for each input and output, and a wire for every
  input bound to a name (#9).
- **Every canvas or params action is one text edit and one undo step.** The edit is
  computed against the spans of the last parse, applied to the buffer as a whole,
  and recorded in the shared history with a label (`moved mask`, `connected chip →
  mask`, `set rows`). So canvas edits show up in git exactly like hand edits: moving
  a node is a one-line diff (§5.7.1). Node moves are refused while the file has a
  parse error the parser could not recover from, so they are never written against
  stale spans. The block features below follow the same rule.

#### Modes and keys (built)

- **Modes (vim-ish).** `INSERT` while the code pane has focus; `Esc` → `NORMAL`.
  In NORMAL: `i` or `Enter` edit text, `a` after the cursor, `A` at the end of the
  line, `I` at its first non-blank, `o` / `O` on a new line below / above with the
  current line's indentation (#44; the new line and the text typed on it are one
  undo step), `:` command line, `Ctrl+P` command palette,
  `1`–`9` select output, `t` cycle tile view (1×1/2×2/3×3), `c` cycle channel
  (rgb/r/g/b/a), `j`/`k` select a param row (one per vector component), `h`/`l` decrement/increment
  (`H`/`L` ×10; arrow keys mirror these), `gg`/`G` first/last param, `Space` force
  re-bake, `f` fit the canvas, `e` show/hide the code pane, `?` help. In any mode:
  `Ctrl+S` save, `F5` bake, `Ctrl+Shift+E` export, `Ctrl+E` show/hide the code pane.
- **`Ctrl+`` ` (or `Ctrl+~`) toggles INSERT and NORMAL** (#44). From NORMAL it enters
  INSERT at the last cursor: in the code pane (shown if hidden), or in the node
  editor when one is open. In INSERT it leaves like `Esc`, except that a node editor
  stays open (paused; `i` or `Ctrl+`` ` resumes it, `Esc` closes it). egui reports
  both keys as `Key::Backtick` with Ctrl (Ctrl+~ adds Shift: `~` has no egui key, so
  egui-winit falls back to the physical key) and no text event.
- **Same-frame keys** (#27, #44). egui hands over a frame's input at once, so keys
  that change who has the keyboard split the frame (`keys.rs`): `i`, `Enter`, `a A I
  o O`, `Ctrl+`` ` and `:` stop NORMAL handling, and the rest of the frame goes to the
  text field that took the keyboard (the code pane, the node editor or the command
  line); `:w` typed in one burst runs `:w`. In INSERT, `Esc`, `Ctrl+`` ` and undo /
  redo wait until the text typed before them is in.
- **Line clipboard (VS Code style, #44).** In INSERT (code pane and node editor),
  `Ctrl+C` with nothing selected copies the cursor's whole line with its newline, and
  `Ctrl+X` cuts it. The editor remembers the text of that copy; a `Ctrl+V` of
  exactly that text pastes it above the cursor's line whatever the column, and the
  cursor stays on its text. Any other paste, or any copy with a selection, works as
  usual. A line cut or paste is one undo step.
- **Focused buttons** (#58). `Tab` moves the keyboard focus through a dialog's or a
  menu's buttons, and `Enter` or `Space` presses the focused one. In "save changes?"
  `Enter` saves only while no button has the focus. In NORMAL, a button that has
  the focus keeps `Enter` and `Space` from the NORMAL keys. In the add-node list and
  the command palette, hovering an entry selects it: the pointer and `↑` / `↓` move
  one selection (a list scrolled under a resting pointer keeps it), and `Enter`
  takes the selected entry.
- **Autocompletion and signature hints** (#57). In INSERT, in the code pane and the
  node editor, typing an identifier opens a list under the cursor; `Ctrl+Space`
  opens it on demand. It lists what may go there, ranked with the add-node
  palette's fuzzy scorer (`palette::score`): builtins; the params, lets, blocks and
  block outputs (`b.out`) defined before the statement (define-before-use); inside a
  block body only its inputs, its lets so far, builtins and implicit values (the
  closed scope, E0214); the implicit values `uv`, `texel`, `pi`, `tau`; keywords at
  the start of a statement (`let` alone in a body); attribute names after `#[`;
  after `b.` the outputs of block `b`; and, where an argument starts in a builtin
  call, its argument names not given yet (`freq=`, `octaves=`), listed first. Each
  entry shows its kind and type; the selected one shows its help tooltip (#40)
  beside the list. `↑` / `↓` move, `Tab` or `Enter` accept, `Esc` closes the list
  and stays in INSERT, typing filters it, and any other character or moving the
  cursor closes it; `Enter` inserts a newline when the list is closed, or when the
  selected entry is already what is written. `.` opens the list only after a
  block's name. (`Ctrl+N` / `Ctrl+P` from the issue are not list keys: they are New
  file (#48) and the command palette.) Accepting a builtin writes `name(` and its
  required arguments as placeholders, as the palette writes them (`mix(0.5, 0.5,
  0.5)`, `fbm()`), with the first one selected; after `.` or `|>` the receiver is
  the first argument, and with a `(` already after the word only the name is
  written. Accepting is one undo step; the list's state is not in the history.
  Inside a builtin call's parentheses a signature hint above the cursor shows its
  parameters (one line per overload), the current one in the accent colour,
  underlined. A list key typed after text in the same frame waits a frame
  (`keys::split_at_popup_key`), so `fb` then `Enter` in one burst accepts from the
  list `fb` filters. The list is keyboard-only. The context is classified from the
  tokens (it works while the statement does not parse); scope comes from the AST
  of the current text, types from the last compile (`Compiled::params`,
  `let_types`, `blocks`). The pure parts are in `isoline_edit::complete` (shared with `isoline lsp`, §14.5).
- **Canvas keys** (when no text field has the keyboard): `Tab` add a node at the
  cursor, `Enter` open the one selected node's editor, `F2` rename, `Ctrl+D`
  duplicate, `Del` delete. The `?` help lists every key and mouse action, grouped;
  a unit test checks it against the key handlers (#20).
- **Commands:** `:w`, `:e FILE`, `:q`, `:wq`, `:x`, `:q!`, `:e!`, `:bake [size]` (full-res
  bake to disk via the same code path as the CLI), `:export` (File → Export…, below),
  `:size N`, `:backend cpu|gpu|auto`, `:tile N`, `:fmt`, `:help`.

**The open file changed on disk (#103) [built]** (`reload.rs`). An agent using the
CLI, another editor or `git checkout` can rewrite the open `.isoline` file. The
editor polls its stamp (mtime and length) every 500 ms, like the image reload
(#70), and reads it once the stamp has held still for one more poll, so a write in
progress is not read half done. It then compares a content hash with the text it
last loaded or saved: its own saves, and writes of the same text, are no change.

- **No unsaved edits:** the buffer is replaced in place as one undo step labelled
  "external edit" (Ctrl+Z goes back to the previous text), and the status line
  says "reloaded: changed on disk". The canvas is keyed by node name, so the view,
  the selection and collapsed nodes stay; the code cursor and an open node editor
  are carried to the same line of the new text (`reload::map_offset`), and the
  node editor then follows its node by name where it still exists.
- **Unsaved edits:** a line-based three-way merge (`reload::merge`, diff3: base =
  the text last loaded or saved, ours = the buffer, theirs = the disk). Changes
  that don't touch the same lines merge as one "external edit" step and the
  buffer stays dirty against the disk's text. Where both sides changed the same
  (or adjacent) lines, a dialog asks: **keep mine** (the disk's text becomes the
  base; saving overwrites it), **take disk** (one undo step, so Ctrl+Z gets the
  buffer back) or **show diff** (buffer against disk, with context). It has no
  default: Esc only hides the diff, so neither side is lost silently.
- **Deleted or renamed away:** the buffer is kept, the title says
  `[deleted on disk]` and the status line says so; saving recreates the file. A
  file that comes back unchanged clears the mark.
- **Saving onto newer text:** a save to the open file first reads it; text other
  than last loaded or saved (a change the poll has not acted on yet) asks
  **overwrite / merge / cancel**. Merge runs the steps above and leaves the save
  to the user.

**File → Export… (#64).** `Ctrl+Shift+E`, the File menu or `:export` opens a dialog:
the folder (typed, or a native picker; empty means the graph's folder, and a relative
path is relative to it), the size (256–4096 or a typed `N` / `WxH`; default the
preview size), the backend (default the preview's), and a row per `out`: a checkbox
(all on), PNG or EXR, the bit depth (8/16 for PNG, 16/32 for EXR, starting at the
CLI's default for the output's type) and the file name (default `<graph>_<out>.<ext>`,
which follows a format change). Params are exported with the graph's values. The
export is `isoline build GRAPH --out DIR --size … --backend … --force` with the
manifest `isoline build` would find (for `[defaults]` such as `seed`), the dialog's
per-output choices applied to the resolved target as `--only` and
`[target.outputs]` entries, run by `isoline_cli::cmd::build` on a worker thread, so
its files are byte-identical to the CLI's (a test checks this for the starter
graph, a graph with passes and one reading images). A dirty or untitled buffer is
saved first ("Save and export"), as `:bake` bakes the saved file. The status line
shows progress, then the files, total size, time and folder, with an "open folder"
button; the diagnostics pane lists each file, or the build's errors. The export
cannot be cancelled once started (one bake is one call). **Remember settings** writes
the choices as the graph's `[[target]]` in the nearest `isoline.toml` from the
graph's folder up, or a new one next to the graph (§13.1): `size`, `backend`,
`out_dir`, `only`, and an `outputs.NAME.format` per output (with `bits` and `file`
only when they are not the defaults). An existing target for the graph is updated in
place (comments and other targets kept) and its `format`, `bits` and `params` are
removed, as the dialog's values replace them; the dialog says so when the target
overrides params. When the graph has a target, the dialog starts from it; later in
the session it starts from the last export of that graph. Enter exports and Esc
cancels (Enter in a text field too); a button focused with Tab takes Enter and
Space instead (#58).

`isoline-editor` is its own binary (eframe/egui 0.37, wgpu renderer). The CLI is also
a library (`isoline_cli::cmd::build`) and `:bake` calls it in-process with a
capturing terminal, so editor bakes and `isoline build` cannot diverge. Params
without a declared range get a slider range fixed when first seen. `:fmt` and save
both run `isoline fmt` (save skips it while the buffer has parse errors).

The graph model (nodes, ports, wires built from the text) and every structural
edit the canvas makes (wiring, rename, promote / inline, delete, duplicate,
placement, `uv` instances, quick expressions, literal widgets' parsers) live in
the `isoline-edit` crate, which has no egui dependency (#101). Each edit is a pure
function from text to text, so the CLI runs the same code as the canvas.

**Vector and colour params (#50).** The params pane shows one slider row per
component of a `vec2`/`vec3`/`vec4` param (labelled `x`, `y`, `z`, `w`; the declared
or guessed range is shared by every component), and a swatch for a `color` param that
opens a colour picker (with alpha when the literal has alpha digits). Moving a
component's slider rewrites only that argument of `vecN(a, b, …)`, so `vec2(gap, 0.0)`
keeps its reference to `gap`; any other value (a splat, an expression) is rewritten
as `vecN(…)` of the current components. Picking a colour rewrites the value as a
colour literal in the literal's form (see the colour picker below); a value that was
not a literal becomes `#rrggbb`. A slider drag or a picker drag is one undo step.

**Preview backend and param drags (#66).** The preview defaults to `auto`: the GPU when
an adapter opens, the CPU otherwise, as in the CLI (`:backend cpu|gpu|auto` overrides).
The CPU bakes the canonical program, the GPU the uniform one (§5.2). A slider drag is
still a text edit and a (sub-millisecond) compile, but for a non-structural param the
new `gpu_program` has the same structure, so the preview worker's long-lived device
reuses its pipeline and only rewrites the uniform buffer. A structural param's type
tag carries a `◆`, with a hover note that changing it rebuilds the pipeline.

#### Canvas (built)

- **Pan and zoom** (#8, #46). Drag with the right or middle button to pan; a right
  click without a drag still opens the context menu. The wheel or a pinch zooms
  around the cursor, clamped to 0.25–2×. `f`, or "fit view" in the right-click menu
  on empty canvas, fits every node in view without zooming past 100%; the view also
  fits when a file is opened. The view and session positions reset on `:e`.
- **Selection.** Clicking a node selects it alone and moves the code cursor to its
  statement; putting the code cursor in a statement (or on its attribute lines)
  highlights its node. Shift-click toggles a node in the selection. Dragging on
  empty canvas draws a selection box (#46) **[decided]**: a plain drag makes the
  nodes it touches the selection, Shift+drag **adds** them, and Ctrl+drag removes
  them (Shift wins when both are held). A click on empty canvas clears the
  selection.
- **Cursors and tooltips** (#46). Ports show a crosshair, node bodies a grab hand
  (grabbing while moving or panning), and a dragged wire over a port it can't take
  shows "not allowed". Every clickable widget (buttons, menu entries, toggles,
  output tabs, clickable labels) shows the pointing hand; labels are not
  text-selectable, so a clickable label takes clicks only. A port's tooltip (its
  type and what feeds it, or why a dragged wire can't go there) is drawn on a
  tooltip layer, above node text and the inline widgets.
- **Help tooltips** (#40). Hovering something shows what it is. The text comes from
  one pure function per item kind in `help.rs`, shared by the canvas, the code
  pane, the node editor and the palette:
  - a **builtin** (a node whose operation is one, a call in code, a palette entry):
    its signature with parameter names, types and defaults (one line per
    overload, one parameter per line when long), its doc string and category;
  - a **block**: its header signature, inputs with types and bindings (a wire by
    its source) and outputs, then its `#[doc]`;
  - a **param**: `param rows: int = 8 in 1..32`; a **`let` / `out`**: its type and
    expression, then the builtin it calls; each followed by its `#[doc]`;
  - **`uv`, `texel`, `pi`, `tau`**: what they mean.

  In the code pane and the node editor, an identifier shows the tooltip of what it
  names (a block's input inside its body or header shows that port; a body `let`,
  a named argument, a swizzle or anything in an attribute shows nothing), and a
  diagnostic's underline shows its message. Node tooltips wait for egui's hover
  delay with the pointer at rest on the node's body, sit on the tooltip layer, and
  never show while dragging, while a button is down or while a menu is open; a
  port's tooltip shows at once, as before.
- **Placement** (#10). Dragging a node moves it; if it is selected, the whole
  selection moves. On release each moved node snaps to the **20-unit grid**
  **[decided]** and its position is written as `#[pos(x, y)]` (integers, canvas
  units), all in one edit:
  - an existing `pos` is replaced in place;
  - otherwise `pos(x, y), ` is added to the front of the statement's first attribute
    group;
  - otherwise a `#[pos(x, y)]` line is inserted above the statement, with the same
    indentation.

  Nothing is written for a click or for a node whose snapped position is unchanged.
  Nodes without a `#[pos]` get a layered auto-layout (columns by dependency depth,
  `out`s in the last column) and keep that place for the session. The `uv` node has
  no statement, so its position is session-only.
- **Connect** (M5 semantics). Drag from a node's output port and drop it on another
  node, or drag from a plain node's input port and drop it on an output: the
  target's *source input* (found by following first operands: a call's first
  argument, so the start of a `|>` chain, or a binary operator's left side) is
  replaced by the dragged name. When the source is defined after the target it is
  hoisted above it, as for block inputs below. **Bypass**: right-click a node → "bypass X" replaces
  every reference to `X` in it with X's own source input (or a param's literal). The
  menu also has "go to definition". Anything that no longer type-checks is reported
  as usual.
- **Undo and redo** (#18). One history (`history.rs`) covers every edit to the
  buffer: param nudges (`h`/`l`), slider drags (one step per press-drag-release),
  node moves, wiring, `:fmt` and typing. Each step is a snapshot of the whole text
  and the cursor, with a label; the history keeps 200 steps and is cleared by `:e`.
  - Undo: `Ctrl+Z` (both modes), `u` (NORMAL). Redo: `Ctrl+Shift+Z` and `Ctrl+Y`
    (both modes), `Ctrl+R` (NORMAL). These keys are handled before the code pane,
    so egui's own text undo never touches the buffer.
  - Typing is coalesced into one step. A new step starts when the pause since the
    last keystroke is 1 s or more, the cursor moved since the last keystroke, typing
    switches between inserting and deleting, any other edit, undo or redo happens in
    between, or the editor leaves INSERT.
  - Undo and redo restore the cursor of that step, and the status line shows
    `undone · <label>` or `redone · <label>`.

#### Blocks on the canvas (built)

- **Graph model from blocks** (#9, #85): node kinds (block, call `let`,
  expression `let`, `param` source, `out` sink, `uv`), typed ports from block
  headers and function signatures, edges from input bindings and arguments, error
  marks.
- **Per-port wiring** (#11, #46, #85): drag an output port onto an input row to
  rewrite it: a block input's binding in the block header, a call argument in the
  call (only that argument; an omitted one is added as a named argument), or, on an
  expression node, every reference to that row's name in its value. While a wire
  is dragged, compatible inputs are ringed and incompatible ones dimmed, with the
  reason as a tooltip; the rule is the checker's, applied to a scratch copy of the
  edit. Dropping on the body of an expression node or an `out` keeps the M5
  connect rule; block and call bodies take no wire (open question 31). The text
  transforms for call arguments are `args.rs`.
  - **From an input.** Hovering an input port shows the same crosshair as an output.
    Dragging from an input that has no wire pulls a new wire out of it; outputs are
    then ringed or dimmed the same way, and dropping on one (or on the body of a
    node with a single output) connects it.
  - **Unplugging.** Dragging from a wired input row picks up the wire's end.
    Dropped on empty canvas, the wire is removed and the input reverts by the #11
    rules (a literal the connection replaced this session, else a wired param's
    value, else, for a call argument whose parameter has a default, the default:
    the argument is removed; else the zero value of the input's type). An
    expression row's references become a literal (below). Dropped on another
    input row that can take it, the wire moves there, in one edit. Anywhere else
    it snaps back.
  - **Esc** cancels any wire drag; nothing is written.
  - **Deleting wires** (#56). Clicking a wire selects it (within 5 px of its
    curve, when no node or port is under the pointer): it is drawn in `ACCENT`,
    and `Del` or `Backspace` removes it. Right-clicking a wire selects it and opens
    a menu with "disconnect" and "go to source"; right-clicking a connected input
    adds "disconnect" to the node's menu (one entry per wire, "disconnect `X`",
    for an input fed by several names). A block input or call argument reverts by
    the #11 rules above. A wire into a call argument's expression chip is unplugged
    inside that argument only. An expression row or an `out` (or `param`) input is
    **unplugged**: every
    reference to that source in the statement becomes a literal, by the rule for
    deleting a node (#17): a param's own value, else the zero of the source's type
    (`uv` becomes `vec2(0.0, 0.0)`). Dragging an `out`'s wire picks up its
    first wire (the source input's); dropped on empty canvas it is unplugged, on
    an output that output replaces it (the M5 connect), anywhere else it snaps
    back. Each removal is one undo step with a status message
    (`disconnected mask.d`, `disconnected chip → shape · = 0.0`).
  - **Order (hoisting).** When the source is defined after the input's statement,
    its definition moves to just above that statement, so the file stays
    define-before-use (§5.7.5): it goes with its attribute lines, and so does,
    recursively, everything it reads that is also defined after the target, in
    their original order. The status line names what moved. The wire is refused
    only when it would close a cycle.
- **Inline widgets** (#12, #85, #86): block inputs and call arguments bound to a
  number literal are drag-values (Shift for finer steps), `vec2(x, y)` literals
  with number components are typed boxes (#86), and colour literals are swatches
  with a colour picker. Enum arguments of builtins are dropdowns. Each change
  rewrites the literal's span, or adds or removes a named argument for a default
  (above); a whole drag is one undo step. Block inputs have no enum type, so they
  have no dropdowns.
- **Expression palette** (#85): the add-node palette lists `expression` and the
  arithmetic presets `add` (`a + b`), `subtract`, `multiply`, `divide`, `mod`,
  `negate`, `min`, `max` and `mix` under "expression". Each inserts
  `let add = 0.0 + 0.0`-style text with `0.0` placeholders, so it compiles (opened
  from a port, the first placeholder is the source), and opens the node editor on
  the new statement.
- **Quick expressions** (#87, `quick.rs`): a formula typed into the add-node
  palette is inserted as a `let`. `_` stands for the output the palette was opened
  from (its `+`, or a wire dropped on empty canvas).
  - *Mode.* A query with a standalone `_` (not part of a name such as
    `smooth_union`), an operator (`+ - * / %`) or a parenthesis is an expression:
    the top entry becomes `expression: <query>`, above any fuzzy matches. Anything
    else is the normal fuzzy search.
  - *`_` is the source.* Opened from an output, every `_` is replaced by its
    reference: `(_ + 7) / 4` from `add` inserts `let expr = (add + 7) / 4`, `_ * _`
    squares it, and a block output is written `name.out`, as wiring does.
  - *Omitted `_`.* A query with no `_` that starts with a binary operator (`*3+2`,
    `/ 4`, `- 0.5`, also `|> fbm(5, 7)`) gets `_` in front: `*3+2` from `add`
    inserts `let expr = add * 3 + 2`. A leading `-` is binary; negating the source
    is `-_`.
  - *Without a source* (opened on empty canvas), each `_` becomes a placeholder
    literal of the type its position needs: a call argument takes its parameter's
    type (a builtin's or the file's `fn`'s: `fbm(_, 5, 7)` gives
    `fbm(vec2(0.0, 0.0), 5, 7)`), anything else `0.0`. When that doesn't compile,
    the checker picks among `0.0`, `vec2(0.0, 0.0)`, `vec3(0.0, 0.0, 0.0)` and
    `#808080` (`_.y` gives `vec2(0.0, 0.0).y`). Vectors are written with every
    component because `vec2` takes two arguments. The node editor then opens with
    the first placeholder selected, to type over. A call's placeholder is also its
    argument row on the canvas, ready to wire into. In an expression node, a
    literal has no row (#85), so it is replaced by typing.
  - *Calls.* `fbm(_, 5, 7)` from `add` inserts `let fbm2 = fbm(add, 5, 7)`, a call
    node with `p` wired and `freq` / `octaves` editable; `_ |> fbm(5, 7)` inserts
    the same call as a pipe.
  - *Live check.* When the query changes, the palette inserts it into a scratch
    copy of the text and checks it; the entry shows the result type (`→ float`) or
    the new statement's first diagnostic, and the line under the list shows the
    statement. `Enter` (or a click) does nothing while it doesn't compile, so
    broken text is never inserted.
  - *Naming.* A single call (plain or one pipe) is named after its function
    (`fbm2`, by `unique_name`); anything else `expr`, `expr2`, …. F2 renames it.
  - *Placement and undo.* The `let` gets `#[pos]` at the palette's anchor (the
    drop point or click). It goes after the source's definition and after every
    top-level name or `fn` the expression reads, so define-before-use holds. The
    insert is one undo step.
  - `_` is palette-only syntax, substituted before insertion: the language never
    sees it, and a real identifier named `_` is unaffected.
- **Typing values** (#86). A single click on a number or `vec2` widget focuses it
  for typing with its text selected. A press that moves more than 4 px is a drag
  (a scrub) instead, even if it comes back; a release without moving is a click
  (`widgets::Press`). While a widget is typed into:
  - `Enter` commits, `Esc` cancels, and clicking away commits a valid value;
  - `Tab` / `Shift+Tab` commit and move to the next / previous widget of the same
    node, then of the next node (graph order, wrapping; colour swatches are typed
    as hex when reached this way, and a click on a swatch still opens the picker);
  - `↑` / `↓` nudge a number by one step and commit it: a float by the drag step
    for its magnitude (`widgets::quantum`), an int by 1; Shift ×0.1, Ctrl ×10
    (an int never steps by less than 1).

  Typed text is checked against the input's kind (`widgets::checked`): an int takes
  a whole number, a float any finite number (written with a decimal point), a
  colour a hex literal, a `vec2` `vec2(x, y)` or `x, y`. An invalid value turns red
  with the reason under the field and is not committed. Each commit is one undo
  step. The params pane works the same way: a click on a value (or a colour
  param's hex) types it, `Enter` sets it, `Esc` cancels. Call arguments type the
  same way, a dimmed default included (#85); an enum argument's dropdown is
  skipped by `Tab`.
- **A colour picker on every colour literal** (#50). Every colour literal written in
  the source (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) can be picked:
  - on a block input bound to the literal (`tint: color = #ffcd75`), as its inline
    widget (also for `vec4` and untyped inputs);
  - on a node, in a *swatch strip* along its bottom: one swatch per colour literal in
    the statement that has no input widget, in source order (`gradient_map` stops, a
    `color` param's value, `#fff` inside an expression or a block body). Colours in
    `#[...]` attributes are editor metadata and get no node swatch;
  - in the params pane, for a `color` param (above);
  - in the code pane and in the code editor open on a node, as a small swatch
    drawn in room left before the literal (attribute colours included); clicking
    it opens the picker under it. A pick in the node editor keeps it open.

  Every swatch opens the same compact picker: a title naming what is picked
  (`tint`, `albedo · colour 3`, `colour 19:54`), a saturation × value square, a hue
  bar beside a preview swatch (and an alpha bar under it for a literal with alpha
  digits), a hex field and 0–255 `r g b (a)` fields, and the colours already in the
  file as swatches to pick from. Hue and saturation survive dragging through grey
  or black. While one of its fields has the keyboard, NORMAL-mode keys go to it;
  Esc, `×` or a click elsewhere closes it (Esc in the node editor closes only the
  picker).

  Picking rewrites only that literal's span, keeping its form where it can: the
  short `#rgb` / `#rgba` form only if the new colour fits it (every byte `0xNN` with
  equal nibbles), else `#rrggbb`; alpha digits stay if the literal had them and are
  added when the colour becomes translucent (the picker shows alpha only for a
  literal with alpha digits); the letter case is kept. Each pick is one undo step,
  and a drag in the picker is coalesced into one, like a slider drag. A pick on a
  span that no longer holds a colour literal (a stale graph) is refused.
- **A picker on every colour constructor** (#98). A colour constructor call whose
  arguments are all literals (`rgb8(255, 136, 0)`, `hsv(0.1, 0.8, 0.9)`,
  `hex("#f80")`, …) is a colour like a literal, everywhere a literal is: a block
  input bound to it gets the swatch widget, its node (or the node it is nested in)
  a strip swatch, and the code pane, node editor and params pane a swatch before
  it. Picking writes the **same call back in its own form**: `rgb8` / `rgba8` as
  ints, the others as floats with at most 4 decimals (exact on 8-bit colours), `hsv`
  / `hsl` keeping their hue on a grey and their saturation on black, alpha only in
  the `…a` forms (the picker shows alpha for those), `hex("…")` keeping its literal's
  form inside the string. When an argument is wired or computed, the colour varies
  per pixel: the node's swatch reads "per-pixel" and has no picker; the literal rows
  (#85) stay editable.
- **Colour nodes from the palette** (#98): the builtins are under **color**, and its
  **hex** entry inserts `let color = #ffffff`, a plain colour node with its swatch.
- **Adding nodes** (#13): `+` on a hovered output port, or double-click / `Tab` on
  empty canvas, opens a fuzzy-search palette of builtins (by category) plus "empty
  block" and the file's `fn`s under "functions" (§5.8.7). The inserted item gets a fresh name and a `#[pos]` at the cursor; from a
  port, its first input that accepts the port is wired, and it goes right after the
  source's statement. **Dropping an output's wire on empty canvas** (#86) opens the
  same palette from that port, at the drop point: choosing an entry inserts it there
  (its `#[pos]` is the drop point, snapped) wired from the port, as one undo step;
  `Esc` or a click away closes it and nothing changes. Dropping on a node or a port
  works as before. Opened from a port, by `+` or a drop, the palette lists only the
  entries with an input that takes the port's type (`Entry::takes`, the checker's
  rule for builtin arguments; an empty block, an out and a `fn` take any wire, a
  param none); inserting still checks the wiring. The builtins are grouped by
  catalogue category; `image()` has its own **image** group, and **input** holds
  only the implicit values `uv` and `texel` (#97, below).
- **Params and outs from the palette** (#47): "param int" inserts
  `param count: int = 4 in 1..16` and "param float" inserts
  `param amount: float = 0.5 in 0.0..1.0`; "param vec2", "param vec3", "param vec4"
  and "param color" (#50) insert `param offset: vec2 = vec2(0.0, 0.0) in -1.0..1.0`,
  `param vector: vec3 = vec3(0.5, 0.5, 0.5) in 0.0..1.0`,
  `param vector: vec4 = vec4(0.5, 0.5, 0.5, 1.0) in 0.0..1.0` and
  `param tint: color = #ffffff`. Each goes after the last param (or at the end of
  the file), with a fresh name and `#[pos]` at the cursor; the rename editor then
  opens on the new param. "out" inserts `out output = SOURCE` when the palette was
  opened from an output port, else `out output = uv.x`, at the end of the file. A
  palette opened from a port (or a dropped wire) hides the params, which take no
  wire. The same
  entries are in the empty-canvas right-click menu, placed at the click.
- **Thumbnails** (#14, #33, #86): nodes with `#[preview]` show a small live
  thumbnail under them, baked as extra low-resolution outputs of the same program
  (`compile_with_extra_outputs`, whose targets are block outputs, top-level lets,
  params and outs). A block shows its first output (or the one named by
  `#[preview(name)]`); a plain `let`, an `out` and a `vec2` / `vec3` / `vec4` /
  `color` param show their value. Every one of these node kinds has "show preview" /
  "hide preview" in its menu, written to the text as `#[preview]` (one undo step).
  **All previews** can be hidden at once with `p` (NORMAL) or "hide all previews" in
  the empty-canvas menu: a view setting kept across runs with the pane sizes (#48),
  not written to the text. While previews are hidden, no thumbnail program is built,
  so nothing is baked for them; per-node `#[preview]`s stay as they are.
- **Per-node code** (#15, #47): double-click a node, or `Enter` on the one selected
  node, to open an editor on the canvas: a block's body (between `{` and `}`), or a
  plain `let`, `param` or `out`'s whole statement (one line; `Enter` closes it). The
  node's menu has "edit", which opens the whole statement (for a block, its header
  and body). Edits replace only that region, through the shared history: a burst of
  typing is one undo step, a parse error keeps the editor open (on the error node
  if the statement breaks, #49), and the code pane stays in sync.
- **Node editor panel** (#43): the panel goes below its node when there is room,
  else above, else beside it (clear of the output ports' `+`), so it never covers
  the node or its ports. It stays inside the canvas: its width counts the room of
  colour swatches (#50), and a line too long for the canvas wraps. It closes on
  `Esc`, `Enter` in a one-line editor, a click outside it, or another text field
  taking the keyboard. Losing the OS window's
  focus (alt-tab) keeps it open, and it takes the keyboard back when the window is
  focused again.
- **Promote to block / inline block** (#16): wrap a plain `let` in a block whose
  inputs are its free names, or inline a single-expression block. Both are refused
  unless the compiled IR is unchanged.
- **Node operations** (#17): rename (`F2`; updates every reference), duplicate
  (`Ctrl+D`; fresh name, `#[pos]` two grid cells away), delete (`Del`; inputs wired
  to it reset), toggle `#[collapsed]`; all also in the context menu, and duplicate
  and delete act on the whole selection.
- **Copy, cut and paste** (#105) **[built]** (`clip.rs`). On the canvas, `Ctrl+C`
  copies the selected nodes to the system clipboard as plain isoline text: each
  statement with its attribute lines (`pos`, `uv` instances, `preview`,
  `collapsed`, `color`, `doc`) in source order, a node without `#[pos]` given one
  at its corner, plus the `fn`s they call. `Ctrl+X` copies, then deletes: `uv`
  nodes by #108's rules, the rest by #17's, one undo step. When a text field has
  the keyboard (the code pane, a node editor), the keys keep their text meaning
  (#44). `Ctrl+V` parses the clipboard as statements ("clipboard isn't isoline"
  otherwise, nothing changes) and pastes them as one undo step:
  - **At the cursor, layout kept**: every `#[pos]` moves by one offset, so the
    group's top-left corner lands on the mouse (snapped; the view's centre when
    the mouse is off the canvas, the click point for the canvas menu's paste).
    `#[uv]` offsets are relative to their node and are kept.
  - **Names**: a name the file already has gets a fresh one (`a` → `a2`), and
    references among the pasted statements follow it, so the group stays wired
    to itself; a `let` and an `out` of one name keep sharing it. A `fn` the file
    has word for word is not pasted again; one with other text is renamed with
    its calls.
  - **Outside references**: a name the file has stays, and the paste is wired to
    it; one it lacks is unwired: the parameter's default (`freq=k` → `freq=4`) or a
    typed placeholder (`half(0.0)`; `t.h` as a whole), the first that compiles.
    The status line names them ("1 input unwired: k").
  - **Where**: the group goes after the last statement of the file it uses,
    else at the end, in its own order. The pasted nodes become the selection;
    pasting again pastes again, with new names. The result compiles with no more
    errors than before, or nothing changes and the error shows.
- **Path rows and files** (#99) **[built]** (`pathops.rs`, `isoline_lang::paths`,
  §11.4). A path argument's row shows the file name (red, with the read error on
  hover, when the file can't be read) and a **…** button. Hovering the name shows
  the whole path, in place of the node's help:
  - **…** opens the native dialog, filtered to the parameter's extensions, in the
    current file's folder (else the graph's). The pick is written relative to a
    saved graph's folder (`../art/rock.png`; absolute when on another drive or
    share), and absolute for an unsaved graph, with no prompt. One undo step; the
    image reloads from the new path (#70).
  - **Clicking the name** types the path as text (#86); Enter or a click away
    writes it, Esc cancels.
  - **Right-click on the row**: *choose file…*, and *make relative* or *make
    absolute*, whichever applies; *make relative* is disabled (with the reason)
    for an unsaved graph or a file on another volume.
  - **Every path**: File → *Make paths relative* / *Make paths absolute*, or
    `:paths relative|absolute`, rewrites every path argument as one undo step and
    says how many changed. An unsaved graph's relative paths start at the current
    directory.
  - **Save As into another folder rebases relative paths**, so they name the
    same files (relative again, or absolute when the new folder is on another
    volume), one undo step applied with the save; absolute paths are left alone.
  - **Dropping files** from the OS: on a path row, the file becomes its path; on
    the canvas, each `png` / `exr` file becomes `let NAME = image("…")` where it
    fell (stacked when several), NAME from the file's stem (`Rock Wall.png` →
    `rock_wall`, unique), the path written as for **…**; other files are skipped
    and named in the status line. One undo step; the new nodes are selected.
  - **Code pane**: with the cursor in a path string, `Ctrl+Shift+O` (NORMAL; it
    comes before the File menu's `Ctrl+O`) opens the same dialog and replaces the
    string; `:path relative|absolute|browse` does the same for that string. The
    hover on a path string says so.
- **Input instances** (#94, #108) **[decided]**. Every node of an implicit value
  (`uv`, `texel`) is an *instance* belonging to one consumer, the statement that
  reads it, so no source fans out long wires. **There is no shared node.** The
  text stays plain `uv`; where the instance sits is layout, stored on the consumer
  as `#[uv(dx, dy)]` (`#[texel(dx, dy)]`), at `(dx, dy)` from its own top-left
  corner (§5.7.1). One consumer has one instance per value, however often it reads
  it (`instances.rs`).
  - **Without the attribute** (old files, hand-written text) the consumer's
    instance is drawn at the default offset, `uv(-160, 0)`; nothing is written
    until it is moved. Auto-layout leaves room for it left of its consumer.
  - **New nodes** that read `uv` (palette entries, presets, quick expressions) get
    the attribute at that offset when inserted.
  - **Moving** an instance rewrites its offset; moving its consumer carries it
    along (no edit for the instance). Moves and instance edits are one undo step.
  - **Delete** (`Del` or the menu; box-deleting several too) deletes it: every
    reference of its consumer to `uv` is disconnected by the rules of removing that
    wire (#11, #56, #85): a call argument reverts to its default, so one whose
    default is `uv` (`fbm`'s `p`) is dropped and the row shows the dimmed default;
    another becomes the parameter's default or a typed placeholder
    (`length(vec2(0.0, 0.0))`); an expression operand becomes `vec2(0.0, 0.0)`,
    shown as a literal row (#94). The attribute is removed. One edit, one undo step,
    which restores both.
  - **An omitted argument** whose default is `uv` has no instance: it is a dimmed
    default row. Wiring a `uv` node into it writes `uv` and the attribute (below).
  - **Duplicate** (`Ctrl+D` or the menu) on an instance places a transient node
    (below) one step under it, saved once wired.
  - Wires dragged from an instance connect `uv`. Instances are keyed `uv@let a` by
    their owner, so they are selected and placed one by one.
  - **From the palette** (#97): `uv` and `texel` are entries under **input**.
    Choosing one places a *transient* node at the palette's anchor. It has no
    text: the canvas keeps it for the session only, draws it with the hint "wire
    me — not saved until connected", and it is gone on reload (or another file).
    `Ctrl+D` and `Del` copy and remove it like any node. **Wiring it** into an
    input writes `uv` into that argument (or binding) and saves the node on that
    consumer as `#[uv(dx, dy)]` where it stands: one edit, one undo step (the undo
    does not bring the transient node back). A consumer that already had its own
    `uv` node now has this one.
  - **On a vec2 input** (#97): a `+` on a hovered, unwired vec2 input, or a wire
    dragged out of one and dropped on empty canvas, opens the palette on that
    input. It lists the implicit values, `uv` first, and has no quick-expression
    row; choosing one adds a fresh node already wired in, as that consumer's own
    instance at the anchor, in one undo step. Inputs of other types open
    nothing, as before; quick expressions (#87) are unchanged.
- **Help and examples** (#20): the grouped `?` help, the README's block example and
  editor section, and block-form starters for `isoline init` and new editor buffers.

### 14.4 The graph from the command line (`isoline graph`, #101)

Everything the canvas does to a graph, an agent or a script can do with `isoline
graph`, without the GUI and without editing text by hand. The model and the edits are
the `isoline-edit` crate (§15), shared with the editor: each edit command calls the
same function as the canvas action it mirrors, so the bytes written are the same.

**Naming nodes.** A node is named as in the text. `KIND:NAME` picks one of a `let`
and an `out` that share a name (`out:height`; a bare name means the statement, not the
`out`). An implicit value's own node (#94) is `uv@CONSUMER`. A port is `NODE.PORT`:
an input row by the label the canvas shows (a call's parameter, a block input, an
expression's name or literal operand `a`, `b`, …), an output by its name.

**Queries** print text, or with `--json` one JSON object on stdout:

| Command | Result |
|---|---|
| `graph show FILE` | `nodes`, `wires`, `fns`, `diagnostics` |
| `graph node FILE NAME` | one node: as in `nodes`, plus `code`, `span`, `help`, `deps`, `users` |
| `graph deps FILE NAME [--depth N]` / `users` | `nodes`: `{name, kind, depth}`, breadth first, upstream / downstream |
| `graph doc FILE NAME` | `found` (`node`, `fn`, `builtin`, `implicit`) and `text`: the editor's hover help |

A node in JSON:

```json
{"name": "mask", "kind": "block", "subtitle": "", "form": "block",
 "pos": [600, 80], "collapsed": false, "preview": true, "error": false,
 "doc": "…", "color": "#rrggbbaa", "op": "worley",
 "inputs": [{"name": "d", "type": "sdf",
             "binding": {"kind": "wire", "from": ["shape.s"]}},
            {"name": "soft", "type": "float",
             "binding": {"kind": "value", "text": "0.004", "from": []}}],
 "outputs": [{"name": "m", "type": "float"}],
 "instance": {"of": "uv", "consumer": "height", "offset": [-160, 0], "written": true},
 "broken": {"text": "…", "message": "…"}}
```

`kind` is the statement keyword, `uv` / `texel` for an implicit value, or `error` for a
statement that does not parse (#49, with `broken`). `form` is `compact`, `block`,
`call` or `expr` (#85). `preview` is `null`, `true`, or the output `#[preview(o)]`
names. `binding.kind` is `wire`, `value` (a literal or expression written there),
`default` (an omitted call argument), `expr` (a read-only chip, with the names it
reads in `from`) or `none`. `op`, `doc`, `color`, `instance` and `broken` appear only
when they apply; `type` is `null` when the checker does not know it. A wire is
`{from, output, to, input, secondary}`; diagnostics are the `check --message-format
json` objects.

**Edits**, each one canvas action:

| Command | Editor action (`isoline-edit` call) |
|---|---|
| `add FILE ENTRY [--name N] [--at X,Y] [--from NODE[.OUT]]` | the palette: a palette entry by its listed name (`fbm`, `empty block`, `param float`, `out`, `multiply`, a `fn`), or a quick expression (`'(_ + 7) / 4'`); its own `uv` node (`palette::insert` / `quick::insert`, `instances::with_own`). Without `--at` it goes in free space right of `--from`, else right of the graph (`placement::free_spot`) |
| `rm FILE NAME…` | delete: readers get a literal default; `uv@C` deletes an implicit node (`refactor::delete`, `instances::delete`) |
| `rename FILE NAME NEW` | rename, scope-aware (`refactor::rename`) |
| `mv FILE NAME X,Y` | drag, snapped to the grid (`placement::set_positions`, `instances::apply`) |
| `wire FILE SRC[.OUT] DST[.INPUT]` | drop a wire on an input row, or on a plain node's body; `uv` / `texel` as SRC gives DST its own node (`actions::wire`) |
| `unwire FILE DST[.INPUT] [--from SRC]` | remove that wire: the input reverts by the #11 / #56 rules (`actions::remove_wire`, `actions::wire`) |
| `set FILE DST.INPUT VALUE` | an inline widget: numbers, `x, y` / `vec2(x, y)` and colours are checked as the widget checks them (`literal::checked`, `actions::set_value`) |
| `dup FILE NAME` | duplicate (`refactor::duplicate`) |
| `promote FILE NAME` / `inline FILE NAME` | promote a `let` to a block / inline a block (`refactor::promote`, `refactor::inline`) |
| `materialise FILE NAME` / `dematerialise FILE NAME` | turn a `let` into a `pass` / a `pass` into a plain `let`, dropping its settings (`passes::materialise`, `passes::make_plain`, #79) |
| `collapse FILE NAME [--off]` | `#[collapsed]` (`placement::set_flag`) |
| `preview FILE NAME [--output O] [--off]` | `#[preview]` (`placement::set_preview`) |
| `apply FILE EDITS.json` | several of the above, in order |

Every edit writes formatted text (when the file was formatted) that compiles with no
more errors than before, or writes nothing and exits 1 with the reason (and the new
diagnostics). `--dry-run` prints a unified diff instead of writing. `--json` prints
`{"schema": 1, "ok": true, "file", "written", "edits": [{op, label, note}], "new",
"changed", "removed", "diagnostics"}` (and `diff` with `--dry-run`): `label` is the
editor's undo label (`connected gap → mask.soft`); `new`, `changed` and `removed` are
statement names (`out:NAME` for an `out`).

`graph apply` reads a JSON list of edits (or `{"edits": […]}`; `-` is stdin). Each is
an object with `op` and the command's arguments by name, applied to the result of the
previous one; if any fails, or the result would not compile, nothing is written and the
error names it (`"edit": 1`, 0-based):

```json
[{"op": "add", "entry": "fbm", "name": "detail", "at": [880, 400], "from": "mask"},
 {"op": "rename", "node": "mask", "to": "cutout"},
 {"op": "wire", "from": "gap", "to": "cutout.soft"},
 {"op": "unwire", "to": "cutout.soft", "from": "gap"},
 {"op": "set", "to": "detail.octaves", "value": "6"},
 {"op": "mv", "node": "detail", "at": [880, 520]},
 {"op": "rm", "nodes": ["detail"]},
 {"op": "dup", "node": "shape"}, {"op": "promote", "node": "height"},
 {"op": "inline", "node": "height"},
 {"op": "collapse", "node": "shape", "on": true},
 {"op": "preview", "node": "shape", "output": "s", "on": false}]
```

**Errors** with `--json` are `{"schema": 1, "ok": false, "type": "error", "message",
…}` on stdout (with `edit` and `op` for a refused edit, `diagnostics` for a result that
would not compile). Exit codes are §13's: 1 an edit refused, 2 a usage error (an
unknown node in a query), 3 a file that can't be read or written.

The schema is versioned: a change that removes or renames a field bumps `schema`; new
fields may appear without a bump.

The editor keeps some session state the CLI does not: the literal a wire replaced
(#94) is put back when the editor unwires it in the same session; the CLI starts each
command with none, so unwiring reverts to the default. Transient `uv` nodes (#97) exist
only in the editor.

### 14.5 Language server (`isoline lsp`, #102)

`isoline lsp` is a Language Server Protocol server on stdin/stdout, so other editors
(VS Code, Neovim, Zed, …) get what the code pane has. It lives in the `isoline-lsp`
crate, built on `lsp-server` and `lsp-types` (the scaffold rust-analyzer uses:
synchronous, with no async runtime). Every answer comes from code the editor and the
CLI already share. Nothing is reimplemented for the protocol:

| LSP request | From |
|---|---|
| `publishDiagnostics` | `isoline_lang::compile`: each diagnostic at its primary span, with its code (`E0213`), the label and notes in the message, and secondary labels as related information |
| `completion` | `isoline_edit::complete` (#57): the code pane's `site`, `candidates`, `rank` and `insert`. A builtin writes its required arguments, and with snippet support the first one is a tab stop. Each entry's documentation is its help tooltip (`tip`) |
| `signatureHelp` | `complete::hint`: one signature per overload (or the file's `fn`), with the current parameter |
| `hover` | `help::ident` (#40), the signature as code |
| `definition` | the item's own name, or `help::definition` (`gd`) |
| `references` | `refactor::refs` for a param, `let`, block or pass; a `fn`'s calls by token |
| `prepareRename`, `rename` | `refactor::rename` (#17), refused with its reason (a taken, keyword, builtin or swizzle name, or new errors); a `fn` renames its calls, with the same checks |
| `formatting` | `isoline_lang::fmt::format`; a file that does not parse gets no edits |
| `documentColor`, `colorPresentation` | `literal::colours` (#50, #98): colour literals and colour constructor calls with literal arguments. The picked colour is written back in the same form (`Hex::write`: `rgb8(…)` stays `rgb8(…)`, `#F80` keeps its case and length), with a plain literal as a second choice for a call |
| `documentSymbol` | the file's items with their kind and type; a block's inputs and outputs as children |

Documents are synced whole (`TextDocumentSyncKind::FULL`) and compiled on every
change: graphs are small, and a full compile is what the editor does per keystroke.
`image()` inputs are read relative to the document's folder with the CLI's cached
loader, so a missing file is a diagnostic. Completion types names from the last text
that compiled, as the code pane does. Positions are UTF-16 columns, the protocol's
default. Rename and formatting return one edit for the changed middle of the text (the
common prefix and suffix are kept), so the client's cursor and folds survive.

The completion logic moved from `isoline-editor` into `isoline_edit::complete` for this
(a mechanical move). The editor keeps the egui popup, its keys and the hint drawing.

`editors/vscode` is a minimal, unpublished VS Code extension: a TextMate grammar
(keywords, types, numbers, colour literals, strings, `#[...]` attributes, comments), a
language configuration (brackets, `//` comments), and a `vscode-languageclient` client
that starts `isoline lsp` (`isoline.server.path`). Its TypeScript is built with
`npm run compile` and is not part of the Cargo build or tests.

### 14.6 The live session (`isoline session`, `graph --live`, #104, #122)

An external program (a script, an agent, a file watcher, a second terminal, a test
harness, …) works **alongside** the user in the running editor: it sees what they see,
points things out, drives the view and makes live edits, through ordinary commands
that print text or one JSON object (`--json`), or by speaking the protocol below
directly. It polls; nothing streams.

**Transport.** Each `isoline-editor` listens on a local endpoint only: a named pipe on
Windows, a Unix socket elsewhere. There is no network listener. It writes a session
file `<pid>.json` with `{"protocol", "pid", "file", "endpoint", "token", "started"}`
into a per-user directory: `%LOCALAPPDATA%\isoline\sessions` on Windows,
`$XDG_RUNTIME_DIR/isoline` (else `~/.local/state/isoline/sessions`, mode `0700`,
files `0600`) elsewhere; `ISOLINE_SESSION_DIR` overrides it. The token is 128 random
bits from the OS, and every request carries it (compared in constant time). Closing
the editor, or switching external access off, removes the file; `isoline session ls` prunes the
files of editors that died. A command picks its editor from `--session PID|FILE`,
else (for `graph … --live`) the editor with FILE open, else the only one running.

**Protocol (version 1).** One request per connection, one line of JSON each way:

```text
→ {"v": 1, "token": "…", "cmd": "state", "args": {…}, "as": "claude"}
← {"v": 1, "ok": true, …fields}
← {"v": 1, "ok": false, "error": {"code": "…", "message": "…", …}}
```

`"as"` (#122) is optional: who the request is from. It names the undo step of an
`edit` (`claude: set mask.soft`), a `mark` (its `actor`, drawn as `claude: label`), a
`toast` (shown as `claude: text`) and their events' `actor`; without it they say
`external`. A name is 1 to 32 printable characters: no control characters (newlines,
tabs), no invisible formatting ones (zero-width, bidi overrides), not all spaces, and
not `user` (the person at the editor); a bad one is refused with `usage` before the
command runs, and the CLI checks `--as` the same way before it connects. It is only a
label: the token is still the only gate, and the permission applies to every caller.

**Versioning.** `"v"` changes only for a change that would break a client or an editor
that speaks the same number. An optional field, like `"as"`, keeps it at 1: an editor
that predates the field ignores it (and labels the edit as it always did), and a
request without it means what it did before. A request of another `"v"` gets
`"code": "version"`; a wrong token `"token"`. Other
codes: `bad_request`, `unknown_command`, `usage` (bad arguments), `not_found` (no such
node, output or mark), `permission`, `refused` (an edit that fails or would not
compile), `conflict` (the user is typing there), `stale` (`revision` moved on),
`busy` (the UI thread did not answer in 15 s), `failed`. The CLI exits 2 for `usage`,
`not_found` and `unknown_command`; 3 when it can't reach an editor; 1 otherwise.

| `cmd` | `args` | answers |
|---|---|---|
| `hello` | | `pid`, `file`, `editor`, `protocol`, `permission`, `counter` |
| `state` | | `file`, `dirty`, `revision`, `counter`, `permission`, `mode` (`normal`/`insert`), `focus` (`canvas`, `code`, `node_editor`, `params`, `palette`, `command`, `help`), `selection` `{nodes, wire}`, `hover` `{node, input?/output?}`, `code` `{open, cursor {line, col}, selection {from, to, text}}`, `node_editors` `[{node, kind, paused}]`, `canvas` `{zoom, visible {x, y, w, h}, on_screen}`, `preview` `{output, outputs, channel, tile, size}`, `diagnostics` `[{severity, code, message, line, col}]`, `marks`, `bake` (below; `null` before the first bake) |
| `events` | `since`, `wait` (s, ≤ 60) | `counter`, `events` `[{id, kind, actor?, time, …}]` |
| `text` | | `text`, `file`, `revision` (the buffer, unsaved edits included) |
| `select` | `nodes` | `selection` |
| `focus` | `node` | selects it and frames it |
| `frame` | `what`: `all` \| `selection` | |
| `open` | `node` | opens its node editor |
| `preview` | `output` | shows that output in the preview pane |
| `cursor` | `line`, `col` (1-based) | `cursor` |
| `mode` | `mode`: `normal` \| `insert` | |
| `mark` | `nodes`, or `code` `{from: [l, c], to: [l, c]}`; `label`, `ttl` (s) | `mark` `{id, label, actor, …}` |
| `unmark` | `id` (a number or `"all"`) | `removed` |
| `toast` | `text` | (shown as `NAME: text`) |
| `gpu-reset` | | `reset: "requested"`, `generation`: drops the preview's GPU device and re-bakes on a new one (below) |
| `snapshot` | `what`: `preview` \| `canvas` \| `node`; `node`, `out` (absolute path) | `path`, `width`, `height` |
| `edit` | `edits` (the `graph apply` list, §14.4), `revision`? | `edits` `[{op, label, note}]`, `label`, `new`, `changed`, `removed`, `changed_text`, `diagnostics` |

Nodes are named as `isoline graph` names them (`out:NAME`, `uv@NODE`). Event kinds:
`selection`, `mode`, `focus`, `edit` (`actor` `user`, or the caller's `"as"` name else
`external`; `revision`, the undo `label`), `saved`, `reloaded` (#103; a reload is not an
`edit`), `opened`, `mark` (`actor` as for `edit`), `toast` (`actor`, `text`),
`permission`. The counter numbers them; the log keeps the last 1000 (an older `since`
sees `"truncated": true` on its first event). `hello` and `events` are answered on the
endpoint's own thread, so a long poll never waits on the editor's frame; every other
command runs on the UI thread between frames.

**Live edits.** `graph <edit> … --live` and `graph apply … --live` send the edits
(`Edit::to_json`, the `graph apply` format) to the editor, which runs the same code as
the CLI (`graph::edit::apply`) on its **buffer**: all or nothing, formatted when the
buffer was, refused with the diagnostics if the result has new errors. A change is one
undo step labelled `external: <labels>` (`NAME: <labels>` with `--as NAME`), shown in
the status line. While the user is in
INSERT, an edit that changes, removes or inserts between the lines of their selection
(their cursor's line; the whole region of an open node editor) is refused with
`conflict`; edits elsewhere go through, and the user's cursor and selection stay on
their text (`reload::map_offset`). `open`, `cursor` and `mode normal` are refused while
the user is in INSERT too: they would take the keyboard. `graph` queries with `--live`
read the buffer (`text`); `--dry-run --live` prints the diff against it.

**Bake timing and the GPU (#125).** `state`'s `bake` object is the last preview bake,
as the status bar's bake-time tooltip shows it: `backend` (`cpu`/`gpu`), `generation`,
`ms`; `timing`, on the GPU, `isoline_gpu::BakeTiming` (`pipeline_ms`, `compile_ms`,
`cache_hits`, `cache_misses`, `upload_ms`, `gpu_ms`, `readback_ms`, `submissions`,
`total_ms`) plus `open_ms` (`Gpu::new()`, on the first GPU bake and the first after a
reset: a few hundred ms) and `other_ms`, the remainder (`bakeinfo::parts`: buffers and
textures, encoding, validation, the pass cache), so `open_ms + pipeline_ms + upload_ms +
gpu_ms + readback_ms + other_ms = ms` and the tooltip's lines, one part each, add up to
its total; `passes` `{run, cached}` (the pass cache, §19.9); `thumbs_ms`; `gpu`
`{adapter, backend, device_type, driver, software, cached_pipelines, health, health_detail?,
resets}`; `slow`; `error`. `ISOLINE_PROFILE=1` logs one line per bake to stderr with the
same fields. After each GPU bake the preview worker reads `Gpu::health()`: `degraded`
(uncaptured wgpu errors) adds a diagnostics line; `lost` shows in the status line, and
the next bake drops the device and opens a new one by itself, saying so. `gpu-reset`
(also `:gpu-reset` and the palette) does that on request: it drops the worker's `Gpu`,
its pipeline cache and the GPU pass cache (textures of the old device; the CPU pass
cache stays), then re-bakes, as a relaunch would. **Slow-bake hint:** 3 or more GPU bakes
in a row of one program structure (`preview::same_structure`: the same stages, any
uniform values), each over 3 s, put "bakes are slow … reset the GPU?" in the status
line (`bakeinfo::SlowBakes`); a quick bake, a CPU bake or a reset ends the run.

**User control.** The status bar shows `○ external: edits` (`●` while a caller spoke in
the last 30 s; `external: read-only`, `external: off`). A click cycles **allow edits → read-only → off**, saved per user with
the pane sizes (allow edits until changed). Read-only answers `hello`, `state`,
`events`, `text` and `snapshot` and refuses everything else (`permission`); off closes
the endpoint and removes the session file (turning it back on makes a new token).
Marks are drawn in the session colour (an outline around nodes, an underline in the
code pane, each with `NAME: label`); toasts show at the bottom right for 5 s, as
`NAME: text`.

**Code.** `crates/isoline-session` holds the protocol (`Core::handle`: the checks and
`events`), the session files, the endpoint (`interprocess`) and the client.
`isoline-editor`'s `session` module is the window-free editor side (`Agent` and the
`Host` trait; its tests drive a headless host over a real `Document` and `History`),
and `app/agent.rs` is `App` as a `Host`.

### 14.7 MCP (`isoline mcp`, #123)

`isoline mcp` is an MCP server over stdin/stdout, so that clients that speak MCP
rather than run commands can use the CLI and, through it, the live session (§14.6). It
is a thin adapter: the CLI comes first, and a capability exists in MCP only because a
command has it. There is no network transport.

**Tools are commands.** The tool list is derived from the clap command tree
(`isoline_cli::cli::Cli`), one tool per leaf of `check`, `build`, `fmt`, `nodes`,
`graph` and `session`, named by its path (`graph set` → `graph_set`, `session
gpu-reset` → `session_gpu_reset`); `watch` (never returns), `ir` (no JSON), `lsp`,
`mcp`, `init` and `edit` are left out. Each argument becomes a property of the input
schema: an option by its flag (`--dry-run` → `dry_run`, `--as` → `as`, `--param` →
`param`), a positional by its name (`file`, `names`), unless a positional already has
that name (`fmt --paths` → `path_mode`). A switch is a boolean, a repeatable or
multi-value argument an array, a `ValueEnum` a string `enum`, numbers `integer` or
`number` by their parser; the help text is the description. The JSON switch
(`--json`, `--message-format json`) is always passed and not exposed, nor is
`nodes --markdown`.

**Same code path.** A call is turned back into the command's argument list (options,
then `--` and the positionals in order), parsed by clap, and run in-process by
`cli::run`, the function `main` calls, on a blocking thread, with its output captured:
every command prints through `isoline_cli::out` (`out!`/`outln!`/`errln!` and `Term`),
which writes to a thread-local buffer inside `out::capture` and to stdout/stderr
otherwise. So nothing a command prints reaches the protocol's stdout, and there is no
second implementation to drift. `graph apply` refuses `-` (stdin) here.

**Results.** Success: the command's stdout as text, and as `structuredContent` (its one
JSON object, or `{"messages": [...]}` when it printed several lines, as `build` and
`check` of several files do). A non-zero exit: `isError` with `structuredContent`
`{"ok": false, "code", "message", "exit_code", "output"}`; `code` is the editor's
`error.code` (§14.6), else the first error diagnostic's code, else `diagnostics`,
`usage` or `io` for exit 1, 2, 3. Bad arguments (an unknown property, a missing
positional, a value clap rejects) are `usage` tool errors with clap's message; an
unknown tool is a JSON-RPC `invalid_params` error. `session_snapshot` adds the PNG at
`path` as image content. `session_events` clamps `wait` to 30 s
(`mcp::MAX_EVENTS_WAIT`), under the editor's 60 s and the request timeouts of MCP
clients.

**`--as`.** Commands that take `--as` default it to the client's name
(`clientInfo.name` from `initialize`, or the request's `_meta` client info in protocol
versions without `initialize`), made valid by `isoline_session::sanitize_actor`:
control and invisible characters become spaces, spaces collapse, the ends are trimmed
and the name cut to 32 characters; a name that is still invalid (empty, `user`) is
dropped, and the caller is `external`. On `graph` edits it is passed only with
`live`, as the CLI requires. An `as` argument overrides it.

**SDK.** The protocol is the official Rust SDK, `rmcp` (server + stdio transport; the
handler implements `list_tools` and `call_tool` by hand over the derived table) on a
tokio runtime that exists only inside `isoline mcp`.

**Tests.** `crates/isoline-cli/tests/mcp.rs`: an MCP client speaking raw JSON-RPC to an
in-process server over an in-memory pipe (`initialize`, `tools/list`, `check`, a
`graph_set` with `dry_run`, refused edits, diagnostics and usage errors); and to the
`isoline mcp` binary next to the stand-in editor of `tests/session.rs`, for the session
tools, the client name as `--as`, the snapshot image and editor error codes.

## 15. Workspace layout

```text
isoline/
├─ Cargo.toml                 workspace
├─ crates/
│  ├─ isoline-core/           types, scalar IR, builder (CSE + folding), DCE, scalar semantics,
│  │                          reference noise intrinsics (shared by the folder and the CPU backend)
│  ├─ isoline-lang/           lexer, parser, AST, diagnostics, builtin catalogue, checker, lowering
│  ├─ isoline-cpu/            batch IR evaluator, rayon baking
│  ├─ isoline-gpu/            headless wgpu context, WGSL codegen + prelude, banded bake
│  ├─ isoline-io/             PNG/EXR writers, encodings, packing, manifest model
│  ├─ isoline-edit/           graph model + structural text edits (no egui), shared by
│  │                          the editor and `isoline graph`
│  ├─ isoline-lsp/            the language server (`isoline lsp`, §14.5)
│  ├─ isoline-session/        the live session: protocol, endpoint, client (§14.6)
│  ├─ isoline-cli/            `isoline` binary: build/check/watch/ir/nodes/init/lsp/mcp
│  └─ isoline-editor/         `isoline-editor` binary: egui TUI-styled editor
├─ editors/vscode/            minimal VS Code extension: TextMate grammar + LSP client
├─ examples/                  sample graphs (also used by tests)
├─ tests/golden/              golden PNGs (CPU backend), regenerated with ISOLINE_BLESS=1
├─ docs/DESIGN.md
└─ .github/workflows/ci.yml   fmt, clippy -D warnings, test (GPU tests skip w/o adapter)
```

Dependency direction: `core ← lang ← {cpu, gpu} ← io ← {cli, editor}` (io depends on
core only; cli/editor depend on everything). Nothing below `cli`/`editor` depends on
a windowing crate, so the headless path never links winit.

## 16. Testing

- **Unit tests**: lexer/parser (including error recovery and span accuracy),
  checker diagnostics (snapshot of rendered messages), IR folding/CSE/DCE.
- **Intrinsic tests**: periodicity (`f(u) == f(u + 1)` exactly, in tile mode) for
  every lattice noise; value-range checks; hash avalanche sanity.
- **Golden images**: each `examples/*.isoline` is baked at 128² by the CPU backend and
  compared byte-for-byte with `tests/golden/*.png`. `ISOLINE_BLESS=1 cargo test`
  regenerates them; diffs are visible in PR review because they are images.
- **CPU/GPU cross-check**: same graphs on the GPU, tolerance compare (§8.3).
- **Seam tests**: for every example, the left/right and top/bottom border columns are
  compared against the opposite border's neighbour to assert tileability.
- **CLI tests**: run the binary on fixtures, assert exit codes and files written.
- **Determinism test**: bake twice with different rayon thread counts; compare hashes.

## 17. Roadmap

| Milestone | Content |
|---|---|
| **M0** Design | This document, licences, contributing guide. |
| **M1** ✓ Language | Workspace, CI, lexer, parser, diagnostics, checker, IR + optimiser, `isoline check`, `isoline ir`. |
| **M2** ✓ CPU bake | Noise intrinsics, CPU evaluator, PNG/EXR, `isoline build`, examples, golden + seam tests. |
| **M3** ✓ GPU bake | WGSL codegen, headless wgpu, banded bakes, cross-check tests, `--backend`, `isoline nodes`, manifest, watch. |
| **M4** ✓ Editor | TUI-styled egui editor: text pane, live preview, params, graph view, status line, command palette. |
| **M5** ✓ Polish (MVP release 0.1) | `fmt`, incremental builds, JSON messages, graph-pane wiring edits, docs site generated from the catalogue. |
| **M6** ✓ Blocks | `block` items and `#[...]` attributes (§5.7): spec #2, parser #3, checker (closed scope, bindings, outputs) #4, lowering by inlining #5, `fmt` #6, a block-form example with golden tests #7. |
| **M7** ✓ Node canvas | The graph pane becomes a node canvas: canvas, pan/zoom and theme #8, graph model and typed ports built from blocks #9, free placement persisted as `#[pos]` #10, wiring by editing input bindings #11, inline widgets for literal inputs #12, a node palette #13, `#[preview]` thumbnails #14. |
| **M8** ✓ Per-node code | Edit a block's code on its node #15, promote a `let` to a block / inline a block #16, node operations (rename, duplicate, delete, collapse) #17, one undo history across canvas, node editors and code pane #18. |
| **M9** ✓ Docs & examples | §14 rewritten for the node canvas (#19); README, editor help and examples for blocks (#20). |
| **M10** ✓ Polish | Follow-ups from M6–M9: `:` command line dropping keys typed in the same frame #39, drawing `#[color]` and `#[doc]` #40, canvas performance with ~200 nodes #41, dashed secondary wires #42, the on-node code panel covering ports and closing on focus loss #43, mode and line keys #44 (vim `a`, `A`, `I`, `o`, `O`; Ctrl+` toggles INSERT; VS Code line copy, cut and paste; #39 merged into it), Enter on the focused dialog button and hover selection in the palettes #58, INSERT-mode autocompletion and signature hints #57, deleting wires (select + Del, right-click disconnect, unplugging plain inputs) #56. |
| **M11** ✓ Editor UX | Feedback from using the editor: right-drag pan, drag to box-select, cursors, tooltips, wiring from and unplugging inputs, hoisting #46; editing the whole node, params and outs from the palette #47; File menu, standard shortcuts and resizable panes #48; an editable canvas during parse errors #49; vector and colour params, and a colour picker on every colour literal #50. |
| **v2** | 3D volumes and tileable 3D noise, KTX2/DDS/BCn/ASTC, mips, scatter, user functions, multi-pass ops (blur, distance transform, erosion; spec §19, #69). |
| **v3** | Engine integrations: Unity ScriptedImporter and Godot import plugin reading `.isoline` directly (via the CLI or a C ABI), Unreal via CLI commandlet. |

## 18. Open questions

Decisions the owner should confirm; the default in **bold** is what is implemented.

1. **File extension** — *confirmed*: **`.isoline`** vs `.isl` (clashes with Inno Setup) vs `.iso`
   (clashes with disk images).
2. **Noise range** — *confirmed*: **[0,1]** (texture-friendly) vs signed [-1,1] (math-friendly)?
3. **Tiling default** — *confirmed*: **on** for every graph, or opt-in?
4. **Seeds** — *confirmed*: per-node seeds are **explicit** (`seed=` defaults to 0, so two identical
   `perlin(uv)` calls are identical). Alternative: derive default seeds from the `let`
   name, which is stable under edits elsewhere but surprising when renaming.
5. **Coordinate convention**: **origin top-left, v down** (image/DirectX/most engines)
   vs math convention y-up.
6. **Normal map convention** — *confirmed*: **OpenGL (Y+)** by default with `flip_y=true` for DirectX?
7. **Params as compile-time constants vs uniforms** — *decided (#66)*: both. Structural
   params (those whose value shapes the IR) stay constants; the rest are uniform slots
   in the GPU's program, while the CPU keeps folding every param (§5.2, §8.1).
8. **Accent colour** — *confirmed* — for the editor/CLI: **amber `#ffb000`**, or green `#5fd75f`?
9. **Multi-pass operators** — *decided (#69, §19)*. Blur, distance transform and
   erosion break the "one function of uv" model. Decided: an explicit top-level
   `pass` item that bakes a field to an intermediate texture at a declared
   resolution and exposes it as a sampled field, plus multi-pass builtins that
   create passes implicitly (decisions in §19.12).
10. **Editor as subcommand vs separate binary**: MVP ships **`isoline-editor`
    separately** so the CLI never links windowing code; `isoline edit` could exec it.
11. **Licensing of example assets/golden images**: same dual licence as code (**yes**)?
12. **Argument order of `smoothstep`/`step`**: **value first** (`smoothstep(x, e0, e1)`,
    `step(x, edge)`) so they read naturally in pipes (`h |> smoothstep(0.2, 0.8)`), unlike
    GLSL's `smoothstep(e0, e1, x)`. Alternative: GLSL order, at the cost of the pipe example.
13. **`round` overloading**: `round(s: sdf, r)` is the SDF corner-rounding operator and
    `round(x)` is the math function; the overload is picked by the type of the first
    argument. Alternative: rename the SDF operator (`rounded`, `inflate`).
14. **SDF primitives are centred at the origin of `p`** (**math convention**:
    `circle(uv - 0.5, 0.3)`, `repeat(uv, 4)` returns cell-local coordinates centred on 0).
    Alternative: centre at (0.5, 0.5) with an explicit `center=` argument.
15. **`normal_from_height` scale**: slopes are measured in uv units and multiplied by
    `0.01 * strength` (**resolution-independent**). Alternative: per-pixel differences,
    which match some DCC tools but make normals flatter at higher resolutions.
16. **`rand(p)`** hashes the integer cell `floor(p)` (**cell noise**: `rand(cell_id(uv, n))`,
    or `rand(uv / texel)` for per-pixel white noise). Alternative: hash the float bits.
17. **SDF outputs in PNG** are stored as **`0.5 + d`** (uv units). Alternative: a
    configurable spread (`0.5 - d / spread`, as in font SDF atlases), or clamping raw `d`.
18. **Editor preview backend** — *decided (#66)*: **`auto`** (GPU when available, else
    CPU), as in the CLI. With non-structural params as uniforms, a slider move no
    longer rebuilds the pipeline (§14). `:backend cpu|gpu|auto` overrides.
19. **MSRV 1.95**, raised from 1.85 because eframe/egui 0.37 (the editor) require it.
    Alternative: pin an older egui to keep a lower MSRV for the CLI crates only.
20. **`:bake` refuses unsaved buffers** ("`:w` first") because it runs the exact CLI
    path, which reads the file. Alternative: save automatically before baking.
21. **Graph wiring semantics** — *resolved by blocks (M6, §5.7).* Per-port wiring
    arrives through block inputs: each input of a `block` is a port, and connecting a
    wire rewrites that input's binding in the header (#11). The M5 rules (connect
    replaces the target's *source input*, bypass splices a node's input into its
    users, §14.3) remain for plain `let`s.
22. **Attribute problems are warnings** (W0005–W0007), so editor metadata can never
    stop a bake. Alternative: make malformed arguments of known attributes (W0006) an
    error.
23. **Unconnected block inputs** parse and are a checker error (E0220), so a wire can
    be removed on the canvas without producing a parse error. Alternative: require a
    binding in the grammar.
24. **Body `let`s are read greedily**: a tail starting with `-`, or with `(expr)`
    after a `let` whose value ends in a name, is absorbed into that `let`, which shows up as
    E0103 with a note (§5.3). Alternatives: make newlines end a body `let`, or
    require `;` after body `let`s (Rust-style).
25. **Define-before-use for blocks** (§5.7.5); order-independent wiring with cycle
    detection is future work.
26. **Canvas grid** — *decided (#10)*: moved nodes snap to a **20-unit grid**, the
    same pitch as the dot grid at 100%, and `#[pos]` is written as integers (§14.3).
    Alternative: a finer grid, or a modifier key that places a node without snapping.
27. **Box-select modifier** — *decided (#46, replacing #10)*: as in n8n, a **plain
    left-drag on empty canvas** draws the selection box and makes the nodes it
    touches the selection; **Shift+drag adds** to it and **Ctrl+drag removes** from
    it. **Right-drag or middle-drag pans**; a right click without a drag still opens
    the context menu (§14.3). Earlier (#10), Shift+drag added and a plain drag
    panned. Alternative: Space+drag to pan.
28. **Code pane placement** — *decided (#8)*: the code pane is **collapsible, docked
    at the bottom of the left column** under the canvas, closed by default; `e` /
    `Ctrl+E` toggle it and `i` / `Enter` open it (§14.2).
29. **Every input and output shows** — *decided (#85, reversing #9)*: a call `let`
    has one row per parameter of its function, with a wire, a value widget, a
    dimmed default or a read-only expression chip in each; any other `let` is an
    **expression node** subtitled `expression`, with one row per distinct name it
    reads (§14.1). A pipe `x |> f(…)` is a call whose first argument is `x`; a
    chain of pipes is an expression. Only `param`, `out` and `uv` nodes stay
    **compact**. Earlier (#9) every plain `let` was compact, with one input port
    carrying every name it referenced and the outermost operator as its subtitle,
    so a single argument could not be wired or edited on the canvas. Any `let`, `out`
    or vector / colour `param` node can show a `#[preview]` thumbnail under it, as a
    block does (#86).
30. **Secondary wires** — *decided (#42)*: a wire is secondary when it does not carry
    an image-varying field, that is, when its source is a **param** or an
    **implicit value** (`uv`, `texel`, and `pi` / `tau` if they are ever drawn as
    nodes). Secondary wires are **dashed and dimmer**; every other wire, including
    `.at()` lookups, field-taking builtins and plain `let` / `out` references, stays
    solid (§14.1). Alternative: also dash `.at()` lookups, which read a field at
    other coordinates rather than pass it through.
31. **M5 wiring rules after #11 and #85** — *decided (#11, #85)*: per-port wiring
    applies to **every input row**: a block input's binding, a call node's argument
    (only that argument), or every reference to an expression row's name. Dropping
    on the body of an expression node or an `out` keeps the M5 rule (it rewrites
    the name it references through its *source input*, the first operand followed
    down from its value); a block or call node takes wires only on its rows.
    Bypass stays in the node's menu. A wire from an output dropped on **empty
    canvas** opens the add-node palette there, from that port (#86).
32. **Undo history** — *decided (#18)*: **one history** for the canvas, params and
    code pane, of whole-text snapshots with the cursor, capped at **200 steps**;
    typing is coalesced, with a **1 s** pause ending a step (§14.3). The history is
    not saved and `:e` clears it. Alternative: span-based diffs instead of snapshots
    if large files make snapshots too costly.
33. **User functions** (#68, §5.8): calls are **inlined by the checker**, so a call
    lowers to the IR of its body written out; there are **no generics** (every
    parameter and the result has a concrete type); a `fn` may call only `fn`s
    **defined above it**, so recursion is impossible; and constness (E0303/E0304)
    is checked **per call**, against the real arguments, rather than once at the
    definition. Alternatives: generic `T` parameters like builtins'; a `const`
    marker on parameters so constness can be checked once at the definition.

## 19. Multi-pass operators and `pass` (v2 spec, #69)

Status: **implemented** (the staged IR and the CPU runner landed in #74, the `pass`
item in #75, GPU stages in #76, `blur` and `distance_transform` in #77, erosion in
#78, the editor in #79, and examples, goldens and docs in #80). The owner accepted every default
proposed in this spec (2026-11-21); they are marked **[decided]** and listed in
§19.12. Implementation issues follow §19.11. This section answers open question 9.

### 19.1 Problem

Every isoline value is a field: a pure function of `uv` that the compiler inlines
into one shader (§5.4, §7). `at()` and the `field` builtins (`normal_from_height`,
`wrap`) read a field at a few *other* coordinates by re-evaluating it there, which is
cheap when the number of taps is small and fixed. Some operators do not fit:

- **Blur** reads hundreds of taps per pixel. Written with `at()`, a blur of a blur
  costs taps², and every tap re-evaluates the whole input field.
- **Distance transform** of a mask needs the nearest boundary pixel anywhere in the
  image: a global search, not a local stencil.
- **Erosion** and **flood fill** are iterative: step *n* reads the whole state of
  step *n − 1*.

These need a field's *values* stored on a grid and read back. The proposal adds that
as one explicit mechanism, the **pass**, and builds the operators on top of it. A
pass is a deliberate exception to goal 2 (§2, "math-first"): use one when the
operator is non-local by nature, not to blur away aliasing that an analytic form
would avoid. Iteration stays inside builtins (`steps=`), so the language still has no
loops (§2, non-goals).

### 19.2 Model

A **pass** is a field that has been *materialised*: its expression is evaluated once
at the pixel centres of its own grid (resolution `R×R`, addressing `wrap` or
`clamp`), stored as `f32`, and later code reads it by **sampling** (bilinear, §19.4).
Reading a pass gives a field like any other: it can be used in `let`s, block inputs,
`at()`, `field` arguments and outputs.

A compiled graph becomes a **stage DAG**: each pass is a stage that must finish
before any stage that samples it, and the outputs are the final stage. A graph with
no pass has exactly one stage, and its IR is exactly today's `Program`, so every
existing example, golden image and stamp is unchanged **[decided]**.

Two ways create a pass:

1. **Explicitly**, with a `pass` item (§19.3): name a field, pick its resolution and
   addressing, see it as a node on the canvas.
2. **Implicitly**, through a **multi-pass builtin** (`blur`, `distance_transform`,
   `erode_*`, §19.5). Each one desugars to passes: its `field` input is materialised,
   the operator's kernels run on that grid, and the result is a pass that the call
   site samples. So `let b = blur(h, 0.01)` just works, at the bake size.

**Coordinates.** A pass's expression is evaluated with `uv` bound to *its own* pixel
centres, not to the coordinate of whoever reads it. `at()` therefore changes *where a
pass is sampled*, never what is inside it: `blur(h, r).at(q)` reads the blurred
texture at `q`, which is the blurred field's value at `q`, as the math says.
`blur(h.at(q), r)` is a different thing: the blur of the warped field. Field
arguments already follow this rule (`normal_from_height(h).at(q)` samples `h` around
`q`), so passes add no new rule for `at()`.

**Identity.** Passes are hash-consed like IR ops: two passes with the same input IR,
kernel, arguments, resolution and addressing are one pass. Two `blur(h, 0.01)` calls,
or a block that inlines the same blur twice, compute it once.

### 19.3 Syntax

```text
pass NAME [: TYPE] = EXPR [with SETTING ("," SETTING)*]
SETTING := "res" "=" ( EXPR | "auto" ) | "addr" "=" ( "wrap" | "clamp" )
```

`pass` and `with` become keywords (§5.1 gains them when this is implemented; no
builtin, argument name, enum value or example uses either word). `with` ends the
expression the way `in` ends a `param`'s value, so the greedy-expression rule (§5.3)
is unaffected. Attributes work as on any item.

```text
param strength = 0.6 in 0.0..1.0

let h = ridged(uv, freq=6, octaves=6)

#[pos(300, 80), preview]
pass eroded = erode_hydraulic(h, steps=120, seed=3) with res=512

#[pos(300, 200)]
pass sharp = h + 0.5 * (h - blur(h, 0.004))       // unsharp mask, at the bake size

out height = mix(h, eroded, strength)
out normal = normal_from_height(eroded, strength=3.0)
out flow = erosion_flow(h, steps=120, seed=3) // same simulation, shared (§19.2)
```

- **`res`**: a constant `int` (params allowed; it is structural under #66) in
  `16..=16384`, giving a square `R×R` grid, or `auto` **[decided]**: the
  current bake size (`W×H` when not square; the editor's preview size in the editor).
  Distances and radii are in uv units everywhere, so an `auto` pass looks the same at
  every size, only sharper.
- **`addr`**: `wrap` when the graph tiles (`set tile = true`, the default), else
  `clamp` **[decided]**. `addr = clamp` in a tiled graph is a warning
  ("pass `NAME` uses clamp addressing in a tiled graph; the output may not tile").
- **Type**: the expression's type (`float`, `vecN`, `color`, `sdf`), stored with 1–4
  channels. `stops` and enum values cannot be passed (E0306, as for a `let`). A pass
  whose expression does not depend on `uv` is a warning ("pass `NAME` is constant")
  and compiles to the constant.
- **Where**: `pass` items are **top-level only** **[decided]**. In a block body
  they are E0101, like `param` and `out`, and a `fn` body (§5.8) cannot hold one either.
  Multi-pass *builtins* are allowed everywhere a builtin is: in block bodies, `fn`
  bodies and inside `at()`.
- **Inside a pass**, `texel` is the pass's texel (`1/R`) **[decided]**, so
  `rand(uv / texel)` is per pass pixel.
- **Resolution of builtins**: a multi-pass builtin that is the whole value of a
  `pass` item runs at that item's `res`. Any other call runs at `auto`, except the
  erosion builtins, whose default grid is **512²** **[decided]**, because a
  simulation's result depends on its resolution (§19.5) and the preview and the
  final bake should agree.
- **`fmt`**: `with` stays on the statement's line, and settings print as
  `res=512, addr=clamp` in source order (like named arguments). A line over 90
  columns breaks before `with`, indented 4. A `pass` item shares the
  run of the items around it, like a `let`.

Diagnostics (#75):

| Code | When | Message | Labels and notes |
|---|---|---|---|
| E0101 | `pass` in a block or `fn` body; `with` after another statement | `` expected `let` or the block's output expression, found `pass` `` · `` expected the end of the statement, found `with` `` | note: "a block body contains only `let`s and its output expression" · "settings (`with res=…`) are only allowed on `pass`" |
| E0225 | unknown setting | `` unknown setting `X` for pass `P` `` | label: "not a pass setting"; note: "did you mean `res`?" when close, else "pass settings are `res` and `addr`" |
| E0226 | a setting given twice | `` setting `X` is given twice `` | label: "given again here"; secondary: "first given here" |
| E0309 | `res` is not a constant `int` or `auto`, or is out of range | `` `res` must be a constant `int` or `auto` `` · `` `res` = N is out of range `` | label: "this depends on `uv`" / "this is `float`" / "not in 16..=16384"; note: "for example `res=512` for a 512² grid, or `res=auto` for the bake size" / "a pass grid is 16² to 16384²" |
| E0310 | `addr` is not `wrap` or `clamp` | `` `addr` must be `wrap` or `clamp` `` | label: "did you mean `clamp`?" when close, else "not an addressing mode" with a note on both modes |
| W0008 | `addr=clamp` in a tiled graph | `` pass `P` uses clamp addressing in a tiled graph; the output may not tile `` | label: "clamp addressing"; note: "use `addr=wrap`, or `set tile = false` if the graph does not tile" |
| W0009 | the value does not vary over `uv` | `` pass `P` is constant `` | label: "this does not depend on `uv`"; notes: "it compiles to the constant; …", "use `let P` instead" |

A pass whose value folds in the checker is W0009 there and becomes a plain `let`;
one that is constant only after lowering (`perlin(vec2(0.3, 0.7))`) is W0009 from
lowering and also has no stage. `stops` and enum values cannot be passed (E0306, as
for a `let`). A pass larger than the GPU adapter allows is a bake failure (exit 3)
that names the pass, its size and the limit, and suggests `--backend cpu` or a
smaller `res` (with the GPU stages, #76).

**As implemented (#75).** The AST has `StmtKind::Pass`, with its settings in
`Stmt::pass` (`PassSettings`: the `with` span and each `name=value`). The checker
resolves the settings into `CheckedPass` (`Checked::passes`) and binds the name to
`TKind::Pass`, so a pass is read wherever a `let` is: in `let`s, block input
bindings, `fn` arguments, `at()` and outputs. The params in `res` are structural.
Lowering registers a pass the first time something reads it (`Builder::eval_pass`,
with `uv` at the pass's texel centres and `texel` set to its grid), and each read is
`Builder::read` from the current stage's grid: a `Load` for an `auto` pass read at
`uv` by an `auto` stage, a `Sample` otherwise. A `let` is lowered once per stage
grid and `texel`, so a `let` that uses `texel` means each stage's own. `normal_from_height`
and `curvature` take their step as at least one texel of every pass the field reads
(§19.4). `Compiled::staged` and `gpu_staged` hold the stage DAG; `program` and
`gpu_program` stay its `main`, so a graph without passes compiles exactly as before
(same IR, same text for `isoline ir`, same stamps). `isoline build` and the editor's
preview bake graphs with passes through their stages on either backend
(`isoline_cpu::bake_staged`, `Gpu::bake_staged`, §19.7), and `isoline ir --emit wgsl`
prints one shader per stage. Thumbnails and `isoline build --only` values that read a
pass bake through their stages too (#79, §19.9).
Graphs with passes are examples like any other (`examples/blur.isoline`, with goldens
in `tests/golden/`), so the example-wide tests (goldens, seams, the GPU cross-check,
`fmt`, the editor's) bake them through their stages; `tests/passes/` keeps only graphs
that need test inputs (`image.isoline` reads `tests/images/`).

### 19.4 Semantics

- **Grid.** A pass of `W×H` stores texel `(i, j)` at `uv = ((i + 0.5)/W, (j + 0.5)/H)`,
  computed exactly as output pixels are (§9).
- **Sampling** is bilinear on the four nearest texel centres. The weights are
  computed in `f32` by explicit arithmetic on both backends; the GPU never uses a
  hardware sampler, whose interpolation weights are low-precision fixed point on
  common hardware and would break the cross-check. `wrap` maps texel indices with an
  integer Euclidean modulo, so a wrapped pass is exactly periodic; `clamp` clamps
  them to the edge. Bicubic sampling is a later option (`filter=cubic`).
- **Aligned reads.** When the reader's coordinate is the unmodified `uv` and the
  reader's grid equals the pass's grid (an `auto` pass read by the outputs), the
  compiler emits a direct texel load. Without this, `(x + 0.5)/W · W − 0.5` is not
  always exactly `x` in `f32`, and reading a pass would blur it slightly.
- **Precision**: `f32` throughout, on both backends. No `f16` intermediates
  **[decided]**; an opt-in `format=f16` setting can come later if memory matters.
- **Derivatives of a pass.** A bilinear field has piecewise-constant slopes, so
  `normal_from_height` of a pass shows the grid when its step is smaller than the
  pass texel. The finite-difference builtins clamp their step to at least one pass
  texel when the field they difference reads a pass (lowering knows this). This is
  the only place where passes change how an existing builtin lowers, and only for
  graphs that use passes.
- **Params** reach a pass exactly as they reach any field. Operator arguments split
  as in #66: **structural** ones (`steps`, `kind`, `res`, `addr`) shape the stage DAG
  and recompile; the rest (`radius`, `talus`, `rain`, …) are ordinary values and,
  once #66 lands, uniforms. A kernel whose loop length depends on a non-structural
  argument (the blur's tap count) reads the length from the uniform, so dragging a
  blur radius re-dispatches without recompiling.
- **Seeds**: an operator that needs randomness (rain in hydraulic erosion) takes
  `seed=` and hashes `seed_eff` (§9) with the step number and the texel's integer
  coordinates. There is no RNG state, so the result does not depend on scheduling.
- **Determinism** (§9 holds unchanged):
  - **CPU, bit-identical** on every machine and thread count. Every kernel computes
    each texel in a fixed order (taps summed from `−r` to `r`; EDT lines processed
    sequentially), transcendental functions go through `libm`, and nothing is
    reduced across threads: rayon splits rows or columns, never a sum.
  - **GPU, bit-identical on one adapter and driver.** Kernels are gather-only: each
    invocation writes only its own texel, iterative kernels ping-pong between two
    textures, and nothing uses atomics. This rules out droplet erosion (§19.10).
  - **CPU vs GPU**: within tolerance, as today (§19.8).

### 19.5 First operators

All radii and distances are in uv units; `R` is the pass resolution, `N = R²` texels
and `r_px = radius · R`. Costs are estimates for an 8-core CPU and a mid-range GPU.

| Builtin | Returns | Algorithm | Stages | Cost |
|---|---|---|---|---|
| `blur(f: field T, radius: float, kind = gaussian\|box)` | `T` (`sdf` → `float`) | Separable direct convolution, horizontal then vertical. `gaussian`: σ = radius/3, truncated at `radius`, weights normalised to sum 1. `box`: uniform over `[−radius, radius]`, with linearly weighted end taps so the width varies smoothly. | input pass + 2 | `2 · (2·r_px + 1)` taps per texel. 2048² with radius 0.03 (r_px ≈ 61) is ≈ 1 G taps: ~0.3–0.6 s CPU, a few ms GPU. |
| `distance_transform(mask: field float, threshold: float = 0.5)` | `sdf` | Exact Euclidean distance transform (Felzenszwalb–Huttenlocher lower envelope of parabolas), separable: columns then rows, once for the inside texels and once for the outside ones; `d = (d_out − d_in) / R` in uv units, negative inside (`mask ≥ threshold`). With `wrap`, each line is processed as a periodic line (three copies, the middle one kept). | input pass + 2 | `O(N)` in total, ×3 with `wrap`. On the GPU one invocation per line (`R` invocations of `O(R)` each): ~10–20 ms at 2048². |
| `erode_thermal(h: field float, steps: const int, talus: float = 0.6, rate: float = 0.5, scale: float = 0.1)` | `float` | Grid thermal weathering, in gather form. Each step, every texel computes its outflow to the 8 neighbours whose slope (`Δh · scale / texel`, where `scale` is the height in uv that 1.0 stands for) exceeds `talus`; then every texel subtracts its outflow and adds its neighbours' outflow towards it. | input pass + 2 per step | `≈ 2 · 9 · N` reads per step. 512² × 200 steps: ~0.2 s CPU, ~10 ms GPU. |
| `erode_hydraulic(h: field float, steps: const int, rain = 0.01, capacity = 1.0, dissolve = 0.3, deposit = 0.3, evaporate = 0.015, scale = 0.1, seed = 0)` | `float` (eroded height) | Virtual-pipe shallow-water model (Mei, Decaudin & Hu 2007; Šťava et al. 2008) on the grid. Per step: rain (hash-jittered per texel and step), outflow flux on 4 pipes, water and velocity update, erosion or deposition against a transport capacity `∝ slope · \|v\|`, semi-Lagrangian sediment advection, evaporation. | input pass + 3 per step (as built, #78) | State is 8 planes in two four-channel textures (terrain, water, sediment, accumulated flow; 4 fluxes); the velocity is recomputed from the fluxes. Measured (#78) at 512² × 200 steps: ~1.8 s CPU (20 threads), ~1.6 s GPU (RTX 4060, mostly per-pass overhead); 2048² costs 16× the work. |
| `erosion_flow(…)`, `erosion_deposit(…)` (same arguments as `erode_hydraulic`) | `float` | The same simulation, returning accumulated water flow and net deposition. Hash-consing makes them share one simulation with the height (§19.2). | shared | free once the height is computed |

Notes:

- **Resolution dependence.** Blur and the distance transform converge as `R` grows,
  because their arguments are in uv. Erosion does not: a step moves material about
  one texel, so the same `steps` at a higher `R` erodes less in uv terms. Hence the
  fixed 512² default for erosion, and `with res=…` to choose another.
- **Large blurs** cost `O(r_px)` per texel. v1 caps `r_px` at 512 (above that, an
  error names the pass and suggests a lower `res`) **[decided]**. Automatic
  downsampling (blur at `R/2ᵏ`, then upsample) is a later optimisation.
- **Flood fill and connected components** (§11.2) fit the same kernel model
  (iterative label propagation with pointer jumping, gather-only) but are not in
  the first set.
- Kernels are hand-written on both backends, like the noise intrinsics (§8.3): the
  IR has no control flow and cannot express them. Each kernel is small and has its
  own unit tests and cross-check graph.

**As implemented (#77): `blur` and `distance_transform`.**

- **Builtins.** Both are in the catalogue's **multi-pass** category.
  `blur(f: field T, radius: const float, kind = gaussian|box) -> T` (`sdf` →
  `float`) and `distance_transform(mask: field float, threshold: const float = 0.5)
  -> sdf`. `radius` and `threshold` must fold to constants (E0303 otherwise); params
  are allowed and stay *uniform* (not structural), so dragging them re-runs the
  kernels on the same pipelines. `kind` is an enum and so structural.
- **Stages.** A call lowers its field argument as an `Eval` pass named `NAME.in` on
  the operator's grid, then the kernel passes: `NAME.x` and `NAME` (`PassKind::Blur`,
  one per axis) or `NAME.columns` and `NAME` (`PassKind::EdtColumns`,
  `PassKind::EdtRows`), all on that grid with its addressing. `NAME` is the builtin's
  name, or the `pass` item's when the call is the item's whole value; then the
  operator runs at the item's `res`/`addr` and its result *is* the pass (no copy).
  Otherwise the grid is `auto` with the graph's addressing. An input that is
  exactly an aligned read of a pass on the same grid (`blur(p, r)` of a `pass p`)
  reuses that pass. A constant input folds: a blur to the constant, a distance
  transform to `±√2`. Kernel arguments are `Scalar::Const` or `Scalar::Slot` (a
  uniform slot), passed to the builder as registers (`Builder::kernel_pass`,
  `Kernel`). Calls in block and `fn` bodies and under `at()` work like any builtin.
- **Blur.** `r_px = radius · n` along each axis (`n` = W or H). Taps run from `−m`
  to `m` in that order with weights `isoline_core::kernel::blur_weights`: `gaussian`
  is `exp(−k²/2σ²)` with `σ = r_px/3`, `box` is 1, for `|k| ≤ floor(r_px)`, plus one
  tap at `floor(r_px) + 1` scaled by the fraction of `r_px`, so the result changes
  continuously with the radius (also for `box`, the "linearly weighted end taps").
  Weights are normalised in `f64` on the host and uploaded to the GPU as a storage
  buffer. A radius over 512 texels of the grid is **E0312** (`` the blur radius of
  `NAME` is N texels; the limit is 512 ``, label "R uv at GRID", note: a smaller
  radius or a `pass` item with a lower `res`); lowering reports it, so the graph
  has no program. The kernels also clamp `r_px` to 512, for a uniform radius
  changed without recompiling.
- **Distance transform.** Exact and separable, but not Felzenszwalb–Huttenlocher:
  1. *Columns* (one invocation per column on the GPU): each texel gets the distance
     in texels to the nearest texel of the *other* class in its column, negative
     inside, `±1e9` when the column has none. One linear sweep writes each run of
     one class from its two ends; with `wrap` the line starts at a class boundary
     and is periodic.
  2. *Rows* (one invocation per texel): the nearest texel of the other class in the
     grid, `min over x′ of (Δx/W)² + (a(x′)/H)²`, where `a(x′)` is column `x′`'s
     distance (0 when `(x′, y)` is itself of the other class), searched outwards from
     `x` until `(k/W)²` is no better than the best candidate (periodic under `wrap`).
  The result is `±(√best − 0.5/max(W, H))`, negative inside (`mask ≥ threshold`; NaN
  is outside): shifted by half a texel so the zero level lies on the texel edges
  between the classes and the slope near the edge is 1. A grid of one class gives
  `±√2` everywhere. Distances are Euclidean in uv, so non-square grids are handled
  exactly. Both backends run this same algorithm: gather-only, no scratch memory,
  and an exact minimum, so they differ only by `f32` rounding (well under `1e-3`).
  The row stage costs `O(d)` per texel for a distance of `d` texels, so `O(N·d̄)` in
  all rather than `O(N)`: cheap for masks whose shapes are not far apart, slower for
  a few shapes in a large empty grid. A lower-envelope (Felzenszwalb–Huttenlocher)
  row stage on the CPU is a later optimisation; it needs per-line scratch memory,
  which the GPU's one-invocation-per-line form would need for every line at once.
- **Tests.** `isoline-cpu/tests/kernels.rs` checks both operators against
  brute-force references on small square and non-square grids, wrapped and clamped
  (and the weights against an independent formula), plus seams, thread-count
  determinism, uniform arguments, one-class masks, a disc against its circle sdf,
  and texture-to-SDF over `tests/images/mask.png`. `isoline-gpu/tests/crosscheck.rs`
  (`operators_agree`, `operator_params_reuse_their_pipelines`,
  `operator_examples_agree`) bakes them on both backends within `1e-3`.
  `isoline-lang/tests/operators.rs` covers lowering. The examples are
  `tests/passes/blur_mask.isoline` and `tests/passes/texture_sdf.isoline`, with
  goldens; they move to `examples/` with the other pass graphs (#91).

**As implemented (#78): erosion.**

- **Builtins** (multi-pass category). `erode_thermal(h: field float, steps: const
  int, talus = 0.6, rate = 0.5, scale = 0.1) -> float`;
  `erode_hydraulic(h: field float, steps: const int, rain = 0.01, capacity = 1.0,
  dissolve = 0.3, deposit = 0.3, evaporate = 0.015, scale = 0.1, seed = 0) ->
  float`, and its siblings `erosion_flow` and `erosion_deposit` with the same
  parameters. `steps` and `seed` are structural (they shape the stage DAG and the
  rain hash); every other argument must fold to a constant (E0303 otherwise) and
  is a uniform when it comes from a param, so dragging `talus` or `rain` re-runs
  the kernels on the same pipelines.
- **Every step is passes of the stage DAG**, not a loop inside one pass: two per
  thermal step (`PassKind::Thermal`, stages `Outflow` and `Apply`) and three per
  hydraulic step (`PassKind::Hydraulic`, stages `Flux`, `Erode` and `Advect`). So
  the GPU records them into #91's submissions of at most 16 passes (the watchdog
  and cancel points of §19.7 come for free), `budget::check` counts their textures
  like any others, and the CPU frees each step's textures after the next step.
  `isoline ir` prints one header line per step pass (`pass 3 ·
  erode_thermal.1.outflow · 512² wrap · thermal outflow talus=0.6 rate=0.5
  scale=0.1 ← pass 2`).
- **Grid.** Outside a `pass` item the simulation runs on 512² with the graph's
  addressing (§19.12, item 3); as the whole value of a `pass` item it runs on the
  item's `res` and `addr`. The input is lowered on that grid as `NAME.in` (thermal
  reuses an aligned read of a pass on the same grid, as the blur does; hydraulic
  makes its four-channel start state from it). With `wrap`
  every neighbour index is taken modulo the grid, so the result tiles; with `clamp`
  a neighbour outside the grid does not exist (no material or water crosses the
  edge).
- **Thermal**, per step: *Outflow* reads the height and writes `(h, k)`. Each of
  the 8 neighbours `i` whose drop exceeds the talus has an excess `e_i = h − h_i −
  t_i`, where `t_i = talus · dist_i / scale` (`dist_i` in uv: `1/W`, `1/H` or the
  diagonal); the texel sends `rate/2 · max e_i` in all, split in proportion to the
  `e_i`, so `k = rate/2 · max e / Σ e`. *Apply* reads `(h, k)` and writes `h − k ·
  Σ e + Σ_n k_n · e_n→self`. Material is conserved exactly up to rounding.
- **Hydraulic** (after Mei, Decaudin & Hu 2007), state `(b, d, s, a)` (terrain,
  water, suspended sediment, accumulated flow) and flux `(L, R, T, B)`, both
  `rgba32float`, everything in the units of `h` with one texel as the horizontal
  unit and one step as the time unit:
  1. *Flux* (reads the state and the previous flux; none before the first step):
     rain `d₁ = d + rain · (0.5 + j)` with `j = hash3(x, y, seed + step ·
     0x9e3779b9)` in `[0, 1)` (§19.4, "Seeds"), then for each pipe `f = max(0,
     0.9 · f_old + 0.5 · Δsurface)`, scaled down so no more than `d₁` leaves. The
     0.9 damps sloshing, so standing water settles instead of digging pits.
  2. *Erode* (reads the state and the new flux): `d₂ = max(0, d₁ + inflow −
     outflow)`; velocity `v = W / d₂` (`W` the mean net flux through the texel's
     two faces per axis, Mei et al.), each component clamped to ±1 texel per step,
     0 below a depth of `1e-5`; capacity `C = capacity · max(sin α, 0.05) · |v| ·
     min(d₂, 0.01)` with `tan α` the terrain's slope (`scale` converts it to uv);
     below capacity it dissolves `dissolve · (C − s)` into the water, above it
     deposits `deposit · (s − C)`; `a += |W|`.
  3. *Advect* (reads the eroded state and the flux): the sediment is read back
     along `v` (bilinear, the state's addressing) and the water keeps `1 −
     evaporate`.
  The builtins read the final state: `erode_hydraulic` its `b`, `erosion_flow` its
  `a / (steps · rain)` (about 1 where only the texel's own rain passes, the number
  of texels draining through it along channels), `erosion_deposit` its `b` minus
  the input (positive where sediment settled). With identical arguments the three
  build identical passes, so hash-consing (§19.2) runs one simulation for all of
  them; as `pass` items each gets a one-channel pass of its own, read aligned from
  the state. A constant input folds: the height to itself, flow and deposition to 0.
- **Ranges.** **E0313** (`` `rate` = 1.5 is out of range for `erode_thermal` ``,
  with the label "not in 0..=1" / "must be at least 0" / "must be more than 0" and
  a note) when a constant (or a param's current value) is outside its range:
  `steps` in `1..=2000`, `rate`, `dissolve`, `deposit` and `evaporate` in `0..=1`,
  `talus`, `rain` and `capacity` at least 0, `scale` more than 0. Lowering reports
  it, so the graph has no program. The kernels also clamp (`isoline_core::erosion`),
  for a uniform changed without recompiling.
- **Code.** The per-texel arithmetic and the host-computed constants
  (`erosion::Thermal`, `erosion::Hydraulic`) live in `isoline_core::erosion`; the
  CPU runs those functions (`isoline_cpu::kernels::{thermal, hydraulic}`, rayon over
  rows), and `kernel_erosion.wgsl` with `kernel_thermal.wgsl` /
  `kernel_hydraulic.wgsl` repeat them in WGSL with the constants as the uniform
  block `Ep` (binding 0), the output at 1, the state at 2 and the flux at 3 (the
  state again before the first step, unread).
- **Tests.** `isoline-core` unit tests (mass, talus, rain, flux limits);
  `isoline-cpu/tests/erosion.rs` (thermal conserves material and flattens slopes,
  the hydraulic state stays finite and non-negative, the siblings read one
  simulation, thread-count determinism at 1 and 7 threads, uniform against folded
  arguments, seams); `isoline-lang/tests/erosion.rs` (lowering, grids, sharing,
  structural params, E0313); `isoline-gpu/src/budget.rs`
  (`erosion_steps_are_passes_in_submissions_and_the_budget`);
  `isoline-gpu/tests/crosscheck.rs`: `erosion_steps_agree` (8 steps, wrap and
  clamp, square and not, `pass` items and the 512² default) within `max |Δ| ≤
  1e-3`, `erosion_examples_agree` (the erosion example and
  `examples/terrain.isoline`) within mean `1e-3` and max `1e-2` (§19.12, item 12),
  and `erosion_params_reuse_their_pipelines`. On an RTX 4060 (Vulkan) the
  8-step graphs differ by at most `1.7e-4` and the example by `4.3e-4` (mean
  `3.5e-7`). The example is `tests/passes/erosion.isoline`, with goldens.
- **Cost.** The GPU time of a long simulation is mostly per-pass overhead (a bind
  group and a uniform buffer per pass, and a wait per submission of 16 passes),
  not arithmetic; batching more steps into one submission is a later optimisation.

### 19.6 IR and pipeline

```rust
struct Staged { passes: Vec<Pass>, main: Program }  // passes in topological order
struct Pass {
    res: Res,                 // Fixed(u32) | Auto (resolved to W×H at bake time)
    addr: Addr,               // Wrap | Clamp
    channels: u8,
    kind: PassKind,
}
enum PassKind {
    Eval(Program),            // pointwise: today's evaluator over the pass grid
    Blur { src: PassId, kind: BlurKind, radius: Value },
    Edt { src: PassId, threshold: Value },
    Thermal { src: PassId, steps: u32, args: ThermalArgs },
    Hydraulic { src: PassId, steps: u32, seed: u32, args: HydraulicArgs },
}
// New ops in a Program:
Op::Sample { pass: PassId, chan: u8, u: Reg, v: Reg }  // bilinear, with the pass's addressing
Op::Load   { pass: PassId, chan: u8 }                  // aligned read (§19.4)
```

- `Eval` programs may sample earlier passes. Every `Program` goes through the same
  hash-consing, folding and DCE, and passes are deduplicated by a hash of `(kind,
  inputs, res, addr)`. DCE also runs over the stage DAG: `--only` and thumbnails
  compute only the passes they reach.
- Lowering a multi-pass builtin lowers its `field` argument as an `Eval` pass, adds
  the operator's pass, and emits `Sample` at the current coordinate. Lowering a
  `pass` item does the same with its expression.
- `isoline ir` prints each pass as a header (`pass 2 · eroded · 512² wrap ·
  hydraulic(steps=120) ← pass 1`) followed by its program. `--emit wgsl` prints one
  shader per stage.
- **As implemented (#74).** `isoline_core::ir` has `Staged`, `Pass`, `PassKind::Eval`,
  `Res` and `Op::Sample` / `Op::Load`; sampling lives in `isoline_core::sample`
  (`Texture`, `Addr`), which image inputs can reuse. One `Builder` builds every stage:
  `eval_pass` registers (and hash-conses) a pass, `read` emits a `Load` when the read is
  aligned and a `Sample` otherwise, and `finish_staged` runs DCE per stage and over the
  DAG. Every stage's program carries the same uniform slots, so all stages share one
  uniform block. `Load` reads the texel that contains the coordinate
  (`floor(u·W)`, with the pass's addressing), which at a pixel centre of the same grid
  is exactly that pixel. The CPU runner is `isoline_cpu::bake_staged`.

### 19.7 Backends

**CPU (isoline-cpu).**

- Stages run in order with a barrier between them. Inside a stage, rows (columns for
  the vertical blur and the EDT's column pass) are split across rayon as today.
  `Eval` stages use the existing 64-lane batch evaluator, which gains `Sample` and
  `Load`.
- A pass is a whole `f32` plane per channel. There is no banding, because a pass is
  read at random positions. Each pass is freed after its last reader (liveness over
  the DAG), so peak memory is the largest live set, not the sum: 16 MiB per channel
  at 2048², and about 9 × 1 MiB (plus ping-pong copies) for a 512² hydraulic
  simulation.

**GPU (isoline-gpu).**

- Each stage is one or more compute dispatches recorded into a command encoder.
  `Eval` stages are generated WGSL like today's shader, with sampled passes bound as
  `texture_2d<f32>` and read with `textureLoad` (manual bilinear, §19.4). Operator
  kernels are fixed WGSL in the prelude. Iterative kernels ping-pong between two
  textures.
- Intermediates are `r32float` or `rgba32float` textures (`vec2` and `vec3` padded to
  four channels), written as storage textures. Both formats allow storage writes and
  unfiltered loads in core WebGPU, so no optional feature is needed. Textures rather
  than storage buffers, because a 2D texture has no `max_storage_buffer_binding_size`
  cap. Its limit is `max_texture_dimension_2d`, which the device requests at the
  adapter's maximum (the default limit is 8192; 16384 is common on desktop GPUs).
- **Binding limits.** A stage may sample at most 16 textures
  (`max_sampled_textures_per_shader_stage`) and write at most 4
  (`max_storage_textures_per_shader_stage`; the hydraulic state fits 2 `rgba32float`
  textures, #78). A stage that samples more passes than the adapter binds, or a pass grid
  larger than `max_texture_dimension_2d`, fails the GPU bake before it starts with an
  error naming the pass and suggesting `--backend cpu` **[decided, #91]**; the compiler
  does not split such stages (§19.12, item 17).
- **The output stage is still banded** exactly as today (§8.1): it writes the output
  storage buffer in row bands and samples whole pass textures. Pass stages are not
  banded, but long iterative kernels are split into several **submissions** (16 steps
  each **[decided]**) to stay under the OS GPU watchdog (2 s on Windows) and to give
  the editor a point at which to cancel.
- **Operator kernels (#77).** `blur` and the distance transform's two stages are
  fixed WGSL (`kernels.wgsl` with `kernel_blur.wgsl` / `kernel_edt.wgsl`, the
  output format substituted). They bind a small uniform block of their own (`Kp`:
  grid size, tap count, addressing, axis, `1/W`, `1/H`, shift, threshold) at
  binding 0, the output storage texture at 1, the input texture at 2 and, for the
  blur, the host's weights as a read-only storage buffer at 3. Each is one dispatch
  and one submission, cached by WGSL hash and entry point like every stage.
- Memory is estimated before the bake from the live passes. Over a budget derived
  from the adapter, the bake fails with a message naming the largest passes instead
  of running out of memory.
- Pipelines are cached per stage by WGSL hash, as today. Under #66 all stages share
  the one params uniform buffer, and the Gaussian weights are a small storage buffer
  written by the host (§19.8).
- **As implemented (#76).** `Gpu::bake_staged` runs each pass as one dispatch and one
  submission into a texture on its own grid, then bakes the main stage in bands as
  before; a graph without passes goes through `Gpu::bake` unchanged (same WGSL, byte for
  byte). `wgsl::generate_stage` emits a stage's shader: a pass stage writes
  `texture_storage_2d<r32float|rgba32float, write>` (binding 1) at every texel, its
  `uv` computed from `textureDimensions` of that texture; every stage binds the passes
  it reads as `texture_2d<f32>` (unfilterable, binding 2 onwards in pass order, through
  the reusable `sampled_texture_entry`). The helpers in `sample.wgsl` mirror
  `isoline_core::sample`: `floor`, then a saturating conversion to `i32` written out
  (`≥ 2³¹` gives `i32::MAX`, `≤ −2³¹` gives `i32::MIN`, NaN, detected from its bits,
  gives `0`), Euclidean modulo or clamp, and the neighbour index `i + 1` computed from
  the addressed index so it cannot overflow `i32` (the CPU uses `i64`). Bind group and
  pipeline layouts are cached by (target, texture count), pipelines by WGSL hash, so a
  param change on a pass graph creates no pipeline. A pass larger than
  `max_texture_dimension_2d`, or a stage that reads more than
  `max_sampled_textures_per_shader_stage` passes, fails the bake with a message naming
  it (§19.12, item 17).
  **Differences from the CPU.** Texel addressing is exact. The arithmetic is the same
  `f32` sequence, but WGSL division is not correctly rounded (it enters through `uv`)
  and GPU compilers may fuse `u·W − 0.5` and the `mix` steps into FMAs, so weights can
  differ by a few ulps; the hand-built cross-check graphs agree within `1e-4`, and
  reads at extreme coordinates (`±1e30`, `±∞`, NaN) within `1e-3` on texels that differ
  by at least 1. A coordinate exactly on a texel boundary may floor to the other side
  on the other backend; bilinear sampling is continuous there, so the difference stays
  within the same bound. Aligned `Load`s are robust to it (the coordinate sits half a
  texel from any boundary).
- **As implemented (#91).** Passes are recorded into GPU submissions of at most 16
  passes (`budget::PASSES_PER_SUBMISSION`); the output is the same bit for bit as one
  submission (tested on a 40-pass chain against 1, 3, 7, 16 and unlimited passes per
  submission). A pass texture is dropped once the submission of its last reader is
  submitted. Before anything is allocated, `budget::check` (pure, unit-tested) checks
  the limits above and estimates the peak memory: for each submission, the textures
  alive from their writer's submission to their last reader's, plus the output stage's
  two band buffers (storage and readback) with the textures it samples. wgpu does not
  report an adapter's memory, so the budget is 4 GiB on a discrete GPU and 2 GiB
  otherwise, overridden by `ISOLINE_GPU_MEMORY_MIB` (or `Gpu::with_memory_budget`).
  Over it, the bake fails naming the submission at the peak and its three largest
  passes (size, format, bytes), and suggests a smaller size or `res`, `--backend cpu`,
  or a larger budget. An out-of-memory error that still happens inside wgpu names the
  submission's passes. An iterative kernel's steps are passes of the DAG (#78,
  §19.5), so they count here like any other pass.

### 19.8 Keeping the backends in agreement

- **The same algorithm on both backends** for every operator: no JFA on the GPU
  against an exact EDT on the CPU. Gaussian weights are computed once on the host
  with `libm::expf` in a fixed order and uploaded, so both backends use identical
  weights.
- **Cross-check (§8.3).** The tolerance `max |Δ| ≤ 1e-3` holds for blur and the
  distance transform. Iterative kernels amplify `f32` differences (GPU compilers may
  fuse `a * b + c` into an FMA, and WGSL division is not correctly rounded), so
  erosion is cross-checked on unit graphs with 8 steps at `1e-3`, and on full
  examples at mean `|Δ| ≤ 1e-3` and `max |Δ| ≤ 1e-2` **[decided]**.
- **Golden images** stay CPU-only. Existing goldens are unchanged by construction (no
  passes means the same `Program`). New examples (`tests/passes/erosion.isoline`,
  `tests/passes/blur_mask.isoline`) get new goldens. Seam tests apply as usual: a wrapped
  pass is exactly periodic, so outputs still tile. The determinism test (two thread
  counts) covers every pass kernel.

### 19.9 Interactions

- **Blocks.** A block body may call multi-pass builtins. Inlining (§5.7.6) turns them
  into passes like any other call, so a block graph still lowers to the same staged
  IR as its flat form. `mask.at(q)` re-evaluates the block at `q`; for a pass inside
  it, that means sampling at `q` (§19.2). `pass` items are top-level, so a block that
  needs a chosen resolution reads a top-level pass through an input.
- **`fn`.** Calls are expanded at each call site. A multi-pass builtin in a `fn` body
  gives one pass per distinct input, and identical calls share one by hash-consing.
  A `fn` cannot declare a `pass` item (§19.3).
- **Incremental builds (§13).** The build key hashes the whole staged program (every
  pass's kind, arguments, resolution and addressing, and every program) instead of
  the single program. A graph without passes hashes exactly as today, so existing
  stamps stay valid. Within one `isoline build` run, targets that produce an
  identical pass (same graph, params and size) reuse it from memory. There is no
  on-disk pass cache in v1 **[decided]**.
- **Editor preview.** The preview worker keeps the last result of every pass, keyed
  by its hash plus the values of the params that reach it. A slider that does not
  reach a pass re-runs only the output stage, so tweaking a gradient map over an
  eroded terrain does not re-run the erosion. A long pass shows its progress in the
  status line (`erode 48/120`) and is cancelled by the next edit at a submission
  boundary (or every 16 steps on the CPU); the preview keeps its last good image
  meanwhile. `:size` recomputes `auto` passes only.
- **Thumbnails** (#14) are extra low-resolution outputs of the final stage. They read
  the passes already computed for the preview, so a thumbnail never recomputes a
  pass. A `pass` node with `#[preview]` shows its texture, downsampled.
- **Canvas.** A `pass` item is a compact node with its own kind stripe (a new theme
  constant `PASS`, a muted blue such as `#5f87af`) and the subtitle `pass 512² wrap`
  or `pass auto`. A `let` or block that calls a multi-pass builtin gets a small `▦`
  mark in its header, and its tooltip says that the call is materialised and at what
  size. The palette gains "pass", which inserts `pass NAME = SOURCE` from a port. The
  node menu gains "materialise as pass" and "make plain let", which swap the keyword
  (one text edit, one undo step; unlike promote and inline, the IR changes, so they
  are not refused for that). Wires from a pass are solid, since it is image-varying
  (§14.1).
- **Uniforms (#66).** Pass resolution, addressing, `steps` and the blur's `kind` are
  structural; every other operator argument becomes a uniform. A pass whose inputs did
  not change is not recomputed, even when its pipeline is reused.
- **As implemented (#79).**
  - *Runner hooks.* `isoline_core::stages` holds the pure rules: `pass_keys` gives
    each pass a key from its IR, the values of the uniform slots it reads (by value,
    not slot index), its grid with `auto` resolved, addressing, channels, its image's
    hash and the keys of the passes it reads; `plan` picks the passes a bake runs
    when some are already at hand (a kept pass also spares everything only it
    reads). Both runners take a `StageHooks` (`isoline_cpu::bake_staged_with`,
    `Gpu::bake_staged_with`): `cached` offers kept textures, `computed` hands back
    new ones, and `proceed` is called before each pass (each GPU submission) and
    before the output stage, and may stop the bake there (`None`). The GPU runner
    waits for each submission before the next `proceed`, so progress is work done.
    A dispatch is never stopped half-way.
  - *Pass cache.* The preview worker keeps one LRU cache per backend (CPU planes,
    GPU textures), shared by the preview and the thumbnails, capped at 512 MiB of
    textures each (`passcache::CAP`); a texture over the cap is not kept. The
    thumbnails' program is lowered at the thumbnail size, so its `auto` passes are
    recomputed there (a few thousand texels) while fixed-grid passes come from the
    preview's bake. Nothing is invalidated explicitly: a relevant edit changes the
    key, and stale entries age out.
  - *Progress and cancel.* The status line shows `pass 3/7 · NAME` and a `✕` while a
    bake runs passes; a newer job or `:cancel` (or the `✕`) stops it at the next
    boundary, the passes already computed stay cached, and the preview keeps its last
    image. After a bake it shows how many passes ran and how many were cached. Bake
    timing is measured in one place, `preview::bake` (`Timing`).
  - *Canvas.* `pass` nodes have the `theme::PASS` stripe (`#5a6e96`, since `BLOCK`
    already uses `#5f87af`) and the subtitle `pass RES ADDR` (`pass 512² clamp`,
    `pass auto wrap`; the addressing default shown when not written). The `▦` mark
    and its tooltip come from the builtin registry (`Category::Pass`), so new
    multi-pass builtins get them unchanged. The node menu's "materialise as pass" /
    "make plain let" are `isoline_edit::passes::{materialise, make_plain}` (also
    `isoline graph materialise|dematerialise NAME`): one text edit and one undo step,
    refused when the graph has errors or the result would not compile; making a pass
    plain drops its `with` settings. The palette's "pass" inserts `pass stored =
    SOURCE`.

### 19.10 Alternatives considered

1. **Taps through `at()` only** (no passes). This works for small fixed stencils and
   is how the derived builtins already work, but blur cost multiplies with nesting,
   every tap re-evaluates the input, and the distance transform and erosion cannot be
   written at all.
2. **Implicit passes only** (multi-pass builtins, no `pass` item). Less syntax, but
   the resolution cannot be chosen, the cost is invisible on the canvas, and there is
   no way to cache an expensive field that is sampled many times.
3. **A `bake(f, res=…, addr=…)` builtin** instead of the `pass` item. No new keywords,
   and it nests anywhere. Not the default because a pass is a stage boundary with a
   real cost, and a top-level item makes that visible in text and on the canvas,
   gives it a name for `isoline ir` and the status line, and keeps `res` out of
   argument lists. A close second.
4. **Settings as attributes** (`#[res(512)] let x = …`). Attributes never change the
   IR (§5.7.1); resolution does.
5. **Hardware texture sampling** on the GPU. Its fixed-point filter weights exceed
   the cross-check tolerance; manual bilinear from `textureLoad` costs four loads.
6. **Jump flooding** for the distance transform. Fast and simple on the GPU, but
   approximate and a different algorithm from the CPU's exact EDT; the exact
   separable EDT is fast enough on both.
7. **Droplet (particle) hydraulic erosion.** The classic look, but droplets scatter
   writes: atomics and races on the GPU and a serial loop on the CPU, so neither
   determinism guarantee would hold.
8. **Round-tripping through files** (bake, then read back with a future `image()`).
   Manual, and breaks "one graph, one build".

### 19.11 Implementation outline

Implementation issues to file, in this order:

1. Staged IR, `Sample` / `Load`, and the CPU stage runner.
2. The `pass` item: lexer, parser, checker, lowering, `fmt`, diagnostics.
3. GPU stages and intermediate textures.
4. `blur`, then `distance_transform`.
5. `erode_thermal`, then `erode_hydraulic` with its sibling maps.
6. Editor: pass cache, progress and cancel, the `PASS` node kind, the materialise
   toggle.
7. Examples, goldens, cross-check graphs, and docs (`docs/nodes.md`, §11).

All seven are done (#74–#80). The examples are `examples/blur.isoline` (a blur by
hand), `examples/terrain.isoline` (blurred and eroded) and
`examples/outline.isoline` (distance-transform outlines); graphs that read test
images are in `tests/passes/`. Every operator has a cross-check graph in
`isoline-gpu/tests/crosscheck.rs`: `operators_agree` (blur, distance transform),
`erosion_steps_agree` (the four erosion builtins), and the examples themselves.

### 19.12 Decisions

The owner accepted every recommended default (2026-11-21). Each item is **[decided]**;
the alternatives are kept as notes (see also §19.10).

1. **Construct** **[decided]**: an explicit top-level `pass` item *and* multi-pass
   builtins that create implicit passes (§19.2). Alternatives: a `bake(f, res=…)`
   builtin (§19.10, item 3); implicit passes only (item 2).
2. **Settings syntax** **[decided]**: `pass x = EXPR with res=512, addr=clamp`,
   adding the keywords `pass` and `with`. Alternatives: a call-like header
   (`pass(res=512) x = …`); settings as attributes, rejected because attributes never
   change the IR (§19.10, item 4).
3. **Default resolution** **[decided]**: `auto` (the bake size) for `pass` items,
   `blur` and `distance_transform`; a fixed **512²** for erosion builtins outside a
   `pass` item. Alternative: `auto` for erosion too, which makes the preview and the
   final bake erode differently.
4. **Default addressing** **[decided]**: `wrap` in tiled graphs, `clamp` otherwise,
   with a warning for `clamp` in a tiled graph. Alternative: always `clamp` unless
   asked, which breaks tiling by default.
5. **Sampling** **[decided]**: bilinear with `f32` weights computed by hand on both
   backends, exact aligned reads, and finite differences clamped to one pass texel;
   bicubic later. Alternative: the GPU's hardware sampler (§19.10, item 5).
6. **Storage** **[decided]**: `f32` only: planes on the CPU, `r32float` /
   `rgba32float` textures on the GPU; no `f16` in v1. Alternatives: storage buffers
   on the GPU (capped by `max_storage_buffer_binding_size`); an opt-in `f16` format
   to save memory.
7. **`texel` inside a pass** **[decided]** is the pass's texel. Alternative: keep it
   the bake's texel everywhere.
8. **Scope** **[decided]**: `pass` items are top-level only; multi-pass builtins are
   allowed anywhere, including block and `fn` bodies. Alternative: `pass` items in
   block bodies too.
9. **Distance transform** **[decided]**: an exact separable EDT on both backends;
   signed, negative inside, in uv units. Alternative: jump flooding (§19.10, item 6).
10. **Erosion** **[decided]**: grid-based thermal (gather form) and virtual-pipe
    hydraulic; flow and deposition maps as sibling builtins that share the
    simulation. Alternatives: droplet erosion (§19.10, item 7); one builtin
    returning a `vec3` of height, flow and deposition.
11. **Blur** **[decided]**: `radius` in uv (σ = radius/3 for Gaussian),
    host-computed weights, `r_px` capped at 512 in v1, no automatic downsampling
    yet. Alternatives: radius in pixels; weights computed in the shader (they would
    differ slightly between backends).
12. **Cross-check for iterative kernels** **[decided]**: 8-step unit graphs at
    `max |Δ| ≤ 1e-3`; full examples at mean `≤ 1e-3` and max `≤ 1e-2`. Alternative:
    the usual `max |Δ| ≤ 1e-3` everywhere, which long simulations are unlikely to
    meet.
13. **Caching** **[decided]**: pass results are cached in memory in the editor and
    within one `isoline build` run; no on-disk pass cache in v1. Alternative: an
    on-disk cache (`<out_dir>/.isoline/passes/`) keyed by the pass hash.
14. **GPU submissions** **[decided]**: 16 steps per submission, for the watchdog and
    for cancelling. Alternative: one submission per pass, which risks the watchdog
    on large simulations.
15. **Canvas** **[decided]**: a `PASS` kind stripe (muted blue), a `▦` mark on nodes
    that call multi-pass builtins, and a "materialise as pass" toggle. Alternative:
    no distinct node kind, with passes shown as plain `let` nodes.
16. **Order** **[decided]**: implement after #66 (uniforms), so operator arguments
    are uniforms from the start; blur and the distance transform first, erosion
    second. Alternative: implement before #66, with operator arguments as
    compile-time constants at first.
17. **Oversize stages** **[decided, #91]**: a stage that samples more passes than the
    adapter binds (at least 16), or a pass grid over `max_texture_dimension_2d`, is a
    GPU bake error naming the pass, raised before the bake starts; the CPU backend
    bakes it. The compiler does not split it. Splitting a wide stage exactly needs
    intermediate passes on the reader's own grid holding the sampled values, read back
    with aligned loads: more memory and passes for graphs that hand-written examples
    do not reach. Splitting an oversized grid needs tiled textures and a tile lookup
    in every read. Alternative: the compiler's split, as first specified, if real
    graphs hit the limits.

### 19.13 Follow-ups

Every item of §19.12 is decided and built; none is left open. What the decisions
deferred is listed here, to be filed as issues when a graph needs it:

- **Bicubic sampling** (`filter=cubic`) for passes (item 5, §19.4).
- **`f16` storage** (`format=f16`) to halve pass memory (item 6, §19.4).
- **Blur by downsampling** (blur at `R/2ᵏ`, then upsample), lifting the 512-texel
  cap on `r_px` (item 11, §19.5).
- **A row stage on the CPU** for separable kernels, with per-line scratch memory
  (§19.5).
- **Batching more erosion steps per GPU submission** than 16 (item 14, §19.5).
- **An on-disk pass cache** keyed by the pass hash (item 13, §19.9).
- **Splitting oversized stages** in the compiler (item 17).
- **Flood fill and cell-id lookups**, the iterative operators of §19.1 that are not
  built yet (§11.2).
