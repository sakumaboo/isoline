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

let cells  = worley(uv, freq=scale, jitter=0.9)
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
- Strings: `"…"`, with the escapes `\"` and `\\` only and no newlines. Strings
  are only valid as attribute arguments (`#[doc("…")]`); anywhere else the parser
  reports `expected an expression, found string`.
- Keywords: `param let out set in block fn`.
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
changes meaning.

### 5.2 Statements

```text
param NAME [: TYPE] = EXPR [in LO..HI]    // tweakable constant, overridable from CLI/manifest
let   NAME [: TYPE] = EXPR                // named sub-expression (a field over uv)
out   NAME [: TYPE] = EXPR                // an output texture
set   NAME = EXPR                         // graph setting: tile, seed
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
stmt     := param | let | out | set | block | fn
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

let b      = bricks(uv, rows=rows, cols=cols, offset=0.5)       // sdf, per-brick local
let chip   = fbm(uv, freq=16, octaves=4) * 0.04
let shape  = (b + chip) |> round(0.01)
let mask   = shape |> fill(soft=0.004)
let height = mask * (0.85 + 0.15 * perlin(uv, freq=24))

out height = height
out normal = normal_from_height(height, strength=3.0)
out albedo = gradient_map(height, [0.0: #2b1d14, 0.6: #8a4b2f, 1.0: #c47a52])
out orm    = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

### 5.6 Formatting

`isoline fmt` (M2 stretch / M3) produces canonical text: one statement per line,
aligned `=` within a block of consecutive statements, `|>` chains broken one per line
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
  `=`-alignment run of the statements around it.
- **Header** on one line when it fits in 90 columns:
  `block mask(d: sdf = shape, soft: float = 0.004) -> m: float {`. Inputs print as
  `name: type = binding` (`name = binding`, `name: type` when parts are absent).
  Past 90 columns, one input per line, indented 4 spaces, with a trailing comma, and
  `) -> outputs {` on its own line. If that line is still longer than 90 columns, the
  output list breaks the same way. Inputs are never aligned on `=` (a moved wire
  should change one line, not the whole header).
- **Outputs** keep the form they were written in (`-> m` or `-> (m)`; a plain or a
  one-entry named tail); fmt does not convert between them.
- **Body** indented 4 spaces. Body `let`s follow the top-level rules: `=` aligned
  within a run, trailing comments aligned, `|>` chains broken past 90 columns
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
| `preview`, `preview(name)` | none; on a block, optionally one bare name of its outputs | Show a preview thumbnail on the node (#14): of output `name`, else the block's first output (#33). An unknown output name is W0006 (`` attribute `preview` expects an output of `B` ``, on the name) and the first output is shown; any other argument is W0006 as usual. |
| `collapsed` | none | Draw the node collapsed to its header. |
| `color(#hex)` | one colour literal (any of the four forms) | Node header tint. |
| `doc("…")` | one string | Description shown as the node's tooltip and in hover help. |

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
| W0005 | unknown attribute | `` unknown attribute `X` `` | label: "did you mean `pos`?" when close, else "ignored"; note: "known attributes: `pos`, `preview`, `collapsed`, `color`, `doc`" |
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
param gap       = 0.03 in 0.0..0.1

set seed = 7

#[pos(40, 80), doc("Chipped brick distance field")]
block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf {
    let b    = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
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
out orm    = pack(r=1.0 - 0.3 * (1.0 - mask), g=mix(0.9, 0.6, mask), b=0.0)
```

The equivalent flat form is the current example: inline each block, substituting
inputs by their bindings (`rows` → the param `rows`, `d` → `shape`, `soft` →
`0.004`). Both lower to identical IR (§5.7.6).

```text
let b      = bricks(uv, rows=rows, cols=cols, offset=0.5, gap=gap)
let chip   = fbm(uv, freq=16, octaves=4) * 0.04
let shape  = (b + chip) |> round(0.01)
let mask   = shape |> fill(soft=0.004)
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

let warp   = curl(uv, freq=3) * 0.02
let warped = terrain.height.at(uv + warp)      // re-evaluates terrain at uv + warp

out height = warped
out coast  = terrain.coast
out normal = normal_from_height(warped, strength=2.0)
```

`terrain.at(uv + warp)` or `out h = terrain` would be E0216; `terrain.heigth` is
E0215 ("did you mean `height`?"). Flat equivalent:

```text
let terrain_h     = ridged(uv, freq=scale, octaves=5)
let terrain_coast = terrain_h |> smoothstep(0.45 - 0.02, 0.45 + 0.02)
let warp          = curl(uv, freq=3) * 0.02
let warped        = terrain_h.at(uv + warp)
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
  - It is never part of an `=`-alignment run: it does not pad the `let`s around it,
    and they do not pad it.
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
| Output | `pack(r, g, b, a)`, `rgb`, `rgba` |
| Math | `abs floor ceil fract sqrt sin cos tan exp log sign round min max clamp mix smoothstep step pow atan2 mod length distance dot normalize` |

### 11.2 Later

- 3D: `perlin3`, `worley3`, `simplex3`, tileable 3D noise (all axes wrapped), `field3d`
  slices and volume outputs (v2).
- Text glyph SDFs (`glyph(p, "A", size)`); the design is in §11.3.
- Flood fill / cell-id lookups, `distance_transform` of masks (needs multi-pass).
- Image inputs (`image("x.png")`) and texture-to-SDF.
- Erosion (iterative, multi-pass — needs a pass graph, see open questions).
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
        --only OUTPUT[,..]     bake a subset of outputs
        --param NAME=VALUE     override a param (repeatable): scale=8, offset=0.1,0.0,
                               tint=#ffcd75
        --seed N               global seed mixed into every node
        --message-format human|json
        --manifest FILE        use this manifest instead of searching for isoline.toml
        --force                bake even if the outputs are up to date
isoline fmt [PATHS...]         rewrite graphs in canonical form (§5.6)
        --check                don't write; exit 1 if a file would change
isoline check [PATHS...]       parse + type-check, print diagnostics (no bake)
        --seams                also measure border discontinuity per output (exit 1 on a seam)
isoline watch [PATHS...]       rebuild on change (debounced), keep going on errors
isoline ir FILE [--emit ir|wgsl]   dump the optimised IR or generated WGSL
isoline nodes [NAME]           list builtins / show a signature and docs
isoline init                   write an isoline.toml and an example graph
isoline fmt PATHS... [--check] format graph files (M3)
isoline edit [FILE]            launch the editor (execs the isoline-editor binary)
```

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
requested backend, and each output's path, format and bit depth. Stamps live in
`<out_dir>/.isoline/<graph>.stamp`; a failed write removes the stamp.

### 13.2 Watch mode

`isoline watch` watches graph files and the manifest, debounces 100 ms, rebuilds only
the affected targets, prints a one-line result per rebuild, and never exits on graph
errors.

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
  operation (`fbm`, `*`), `let` when there is none, `param int`, `out vec3`, or
  `input` for `uv`. Subtitles are hidden below 50% zoom.
- **Kind stripe.** A 3-unit stripe on the left edge shows the node kind: `param`
  `WARNING`, `out` `OK`, `uv` `DIM`, `let` and `block` `TEXT`.
- **Selection.** The border turns `ACCENT` (1 px) when a node is hovered, is a drop
  target, or is under the code cursor, and `ACCENT` at 2 px when it is in the canvas
  selection. The top-left corner reads `graph · N nodes · Z% · K selected`.
- **Ports.** Small round ports (radius 4.5 units), lit in `ACCENT` when hovered or
  in use. A block node has a header with its name and one row per port below it:
  inputs on the left, outputs on the right, each coloured by its type (#9). Plain
  `let`, `param`, `out` and `uv` nodes are compact, with at most one input port and
  one output port (open question 29). Nodes with diagnostics carry an error mark.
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
  (#13). Block inputs bound to a literal show an inline widget (#12). Blocks marked
  `#[preview]` (or `#[preview(name)]`) show a live thumbnail under the node (#14).
  `#[collapsed]` blocks fold their port rows into the header (#17).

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
  `Ctrl+S` save, `F5` bake, `Ctrl+E` show/hide the code pane.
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
  `let_types`, `blocks`). The pure parts are in `complete.rs`.
- **Canvas keys** (when no text field has the keyboard): `Tab` add a node at the
  cursor, `Enter` open the one selected node's editor, `F2` rename, `Ctrl+D`
  duplicate, `Del` delete. The `?` help lists every key and mouse action, grouped;
  a unit test checks it against the key handlers (#20).
- **Commands:** `:w`, `:e FILE`, `:q`, `:wq`, `:x`, `:q!`, `:e!`, `:bake [size]` (full-res
  bake to disk via the same code path as the CLI), `:size N`, `:backend cpu|gpu|auto`,
  `:tile N`, `:fmt`, `:help`.

`isoline-editor` is its own binary (eframe/egui 0.37, wgpu renderer). The CLI is also
a library (`isoline_cli::cmd::build`) and `:bake` calls it in-process with a
capturing terminal, so editor bakes and `isoline build` cannot diverge. Params
without a declared range get a slider range fixed when first seen. `:fmt` and save
both run `isoline fmt` (save skips it while the buffer has parse errors).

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

- **Graph model from blocks** (#9): node kinds (block, compact plain `let`, `param`
  source, `out` sink, `uv`), typed ports from block headers, edges from input
  bindings, error marks.
- **Per-port wiring** (#11, #46): drag an output port onto a block input port to
  rewrite that input's binding in the block header. While a wire is dragged,
  compatible inputs are ringed and incompatible ones dimmed, with the reason as a
  tooltip; the rule is the checker's, applied to a scratch copy of the edit. Plain
  `let` and `out` nodes keep the M5 connect/bypass rules (open question 31).
  - **From an input.** Hovering an input port shows the same crosshair as an output.
    Dragging from an input that has no wire pulls a new wire out of it; outputs are
    then ringed or dimmed the same way, and dropping on one (or on the body of a
    node with a single output) connects it.
  - **Unplugging.** Dragging from a wired block input picks up the wire's end.
    Dropped on empty canvas, the wire is removed and the input reverts to a literal
    by the #11 rules (a literal the connection replaced this session, else a wired
    param's value, else the zero value of the input's type). Dropped on another
    block input that can take it, the wire moves there, in one edit. Anywhere else
    it snaps back.
  - **Esc** cancels any wire drag; nothing is written.
  - **Deleting wires** (#56). Clicking a wire selects it (within 5 px of its
    curve, when no node or port is under the pointer): it is drawn in `ACCENT`,
    and `Del` or `Backspace` removes it. Right-clicking a wire selects it and opens
    a menu with "disconnect" and "go to source"; right-clicking a connected input
    adds "disconnect" to the node's menu (one entry per wire, "disconnect `X`",
    for a plain input fed by several names). A block input reverts by the #11 rules
    above. A plain `let` / `out` (or `param`) input is **unplugged**: every
    reference to that source in the statement becomes a literal, by the rule for
    deleting a node (#17): a param's own value, else the zero of the source's type
    (`uv` becomes `vec2(0.0, 0.0)`). Dragging a plain input's wire picks up its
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
- **Inline widgets** (#12): block inputs bound to a number literal are drag-values
  (Shift for finer steps; double-click to type a value), and colour literals are
  swatches with a colour picker. Each change rewrites the literal's span; a whole
  drag is one undo step. Block inputs have no enum type, so there are no dropdowns.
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
- **Adding nodes** (#13): `+` on a hovered output port, or double-click / `Tab` on
  empty canvas, opens a fuzzy-search palette of builtins (by category) plus "empty
  block" and the file's `fn`s under "functions" (§5.8.7). The inserted item gets a fresh name and a `#[pos]` at the cursor; from a
  port, its first input that accepts the port is wired, and it goes right after the
  source's statement.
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
  palette opened from a port hides the params, which take no wire. The same
  entries are in the empty-canvas right-click menu, placed at the click.
- **Thumbnails** (#14, #33): blocks with `#[preview]` show a small live thumbnail of
  their first output (or the one named by `#[preview(name)]`), baked as extra
  low-resolution outputs of the same program. The node's menu toggles it.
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
- **Help and examples** (#20): the grouped `?` help, the README's block example and
  editor section, and block-form starters for `isoline init` and new editor buffers.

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
│  ├─ isoline-cli/            `isoline` binary: build/check/watch/ir/nodes/init
│  └─ isoline-editor/         `isoline-editor` binary: egui TUI-styled editor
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
| **v2** | 3D volumes and tileable 3D noise, KTX2/DDS/BCn/ASTC, mips, scatter, user functions, multi-pass ops (blur, distance transform, erosion). |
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
9. **Multi-pass operators** (blur, distance transform, erosion) break the "one
   function of uv" model. Proposal for v2: an explicit `pass` construct that bakes a
   field to an intermediate texture at a declared resolution and exposes it as a
   sampled field.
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
29. **Compact nodes for plain `let`s** — *decided (#9)*: plain `let`, `param`, `out`
    and `uv` nodes are **compact**: a small box with the name and a subtitle (the
    operation, or `param int` / `out vec3` / `input`), with at most one input port
    and one output port (§14.1). The expression itself is shown in the node editor
    and the hover tooltip (#40), not on the node.
30. **Secondary wires** — *decided (#42)*: a wire is secondary when it does not carry
    an image-varying field, that is, when its source is a **param** or an
    **implicit value** (`uv`, `texel`, and `pi` / `tau` if they are ever drawn as
    nodes). Secondary wires are **dashed and dimmer**; every other wire, including
    `.at()` lookups, field-taking builtins and plain `let` / `out` references, stays
    solid (§14.1). Alternative: also dash `.at()` lookups, which read a field at
    other coordinates rather than pass it through.
31. **M5 wiring rules after #11** — *decided (#11)*: per-port wiring applies to
    **block inputs** only: dropping a wire on a block input rewrites that input's
    binding in the header. Plain `let` and `out` nodes keep the M5 rules: dropping on
    one rewrites the name it references through its *source input* (the first
    operand, followed down from its value), and bypass stays in the node's menu.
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
