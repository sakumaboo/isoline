# The compiler

How a `.isoline` file becomes a program. The language itself is specified in
[the language reference](../reference/language.md).

## Pipeline

1. **Lex and parse** into an AST with byte spans on every node. The parser recovers
   per statement, so one typo gives one error and every other statement still
   parses (below). Checking runs only when there is no parse error.
2. **Resolve and check.** Every expression gets a type, names resolve to params,
   lets, passes, blocks, `fn`s or builtins, and argument lists are bound against
   signatures. Diagnostics carry a primary span, labelled secondary spans and notes.
3. **Lower** to scalar SSA IR. Vectors are *scalarised*: a `vec3` is three registers.
   Lets are lowered lazily and memoised per `(let, coordinate)` pair, and `at()` lowers
   its field again with a new coordinate pair.
4. **Optimise**, done by the IR builder as it goes:
   - hash-consing: an identical `(op, operands)` returns the existing register (CSE);
   - constant folding, with the *same* scalar functions as the CPU backend;
   - algebraic identities that are exact in IEEE `f32` (`x*1`, `x+0` with care for
     `-0.0`; `x*0` is **not** folded, because of NaN and infinity);

   then a final **DCE** pass keeps only registers reachable from outputs and
   renumbers them densely.

### Parse recovery

At top level the parser recovers per statement. After an error it skips to the next
statement start: a statement keyword or `#[` that is the first token on its line,
outside any `{ }` opened while skipping. A `block` keyword (with any `#[...]` groups
before it) always counts, because bodies cannot nest. Inside a body it recovers at
`let` or at the closing `}`.

The AST keeps every statement that parsed, plus an **error item** for each broken
span (`File::errors`): its text from the first `#[` to the last token before the
parser resumed, its keyword and name when it got that far, its attributes when they
parsed, its diagnostic, and its place among the statements. The editor draws these
as error nodes. A file without errors has no error items, and a keyword in the
middle of a broken line (such as `out` in `fbm(uv, out=3)`) does not start a bogus
second statement.

Recovery can misread a file in two ways, and then it marks the file *unrecovered* so
that tools do not edit through the AST: a `{` that is never closed hides statements,
or a block body that is never closed takes in a `let` that starts a line with no
indent.

### Builtin catalogue

Builtins are declared in one table (`isoline-lang/src/builtins.rs`): name, category,
doc string, parameters with kinds and defaults, return type and lowering function.
The table drives type checking, named argument binding, "did you mean …?" messages,
`isoline nodes`, editor completion and the generated [Builtins](../reference/builtins.md)
page. A builtin parameter is a concrete type, a generic `T`, a `const` value, a
`field` (passed unevaluated so the builtin can sample it at other coordinates), an
enum, a `string`, or a `Path(exts)` (a string that names a file with one of those
extensions; the editor uses it for its file dialog).

## IR

```rust
enum Op {
    Const(f32),
    CoordU, CoordV,               // the current pixel's uv
    Un(UnOp, Reg),                // neg abs floor ceil fract sqrt sin cos tan exp log sign round trunc
    Bin(BinOp, Reg, Reg),         // add sub mul div min max pow atan2 mod step
    Tern(TernOp, Reg, Reg, Reg),  // clamp mix smoothstep select(c>0 ? a : b)
    Intr(Intrinsic, [Reg; N]),    // hash, value, perlin, simplex, worley
    Param(u32),                   // a uniform slot (below)
    Sample { .. }, Load { .. },   // reads of a pass (see Passes)
}
struct Program { ops: Vec<Op>, outputs: Vec<Output { name, ty, regs }>, meta }
```

The IR is a flat list in topological order: SSA, where a register is the index of the
op that defines it. It has no control flow, and every op returns exactly one `f32`.

Semantics are defined explicitly where WGSL's builtins are loose: `clamp` is
`min(max(x, lo), hi)`; `smoothstep` is the polynomial written out (WGSL's is undefined
for `e0 ≥ e1`); `mod(x, y) = x - y*floor(x/y)`; `fract(x) = x - floor(x)`.

**Why scalar SSA:**

- the CPU backend is a small batch interpreter over `f32` lanes, with no vector types,
  which LLVM vectorises;
- WGSL code generation is a straight print of `let rN: f32 = …;`, and drivers
  re-vectorise;
- hash-consing on scalars finds more sharing than on vectors (`p.x` reused alone).

## Blocks and functions

**The checker inlines blocks.** It turns every input, body `let` and output into an
ordinary typed let (`TKind::Let`): an input's value is its binding, checked in the
enclosing scope; a body `let` is itself; an output's value is its tail component.
References inside the body resolve to those lets. Lowering is unchanged: since lets
are lowered lazily and memoised per `(let, coordinate)`, each block output is
computed once per coordinate however often it is used, and `at()` lowers it again at
the new coordinate. A block graph and its flat equivalent therefore lower to
**identical IR** (`isoline ir` prints the same text), and the `*_lowers_to_identical_ir`
tests assert it. The golden test relies on it too: `X_blocks.isoline` is compared
with `X`'s goldens.

Why inlining: blocks exist for the editor (ports, thumbnails, encapsulation), and
inlining gives them that without a second evaluation rule. `at()`, field-taking
builtins and passes treat block outputs exactly like lets.

The parser produces `Call { style: Method { parens: false } }` for `a.b` when `b` is
not a swizzle; the checker reads it as an output selection when `args[0]` names a
block. Output names may not be swizzles, builtins or `fn`s, so selection is decided
by the name alone.

**The checker inlines `fn` calls** the same way. At each call the arguments (and
defaults used) become typed lets, the body is checked again in the closed scope with
the parameters bound to those lets, and the call's value is the result coerced to the
return type. A call therefore lowers to the IR of the body written out by hand, and a
test asserts it (`ring(uv - 0.5, 0.3)` against `circle(uv - 0.5, 0.3) |> onion(0.01)`).
The body is also checked once at the definition, with each parameter a non-constant
value of its type, to report name, scope and type errors once; errors that depend on
argument values (E0303, E0304) are reported per call. Why per call: constness then
works as if the call were written out, without a `const` marker on parameters. A
`fn` may call only earlier `fn`s, so inlining always terminates.

## Params as uniforms

A param is **structural** when its value shapes the program: it reaches an argument
that lowering needs at compile time (`octaves`, `lacunarity`, `gain`, a `seed`, the
corners of `ngon` and `star`, a frequency while `tile` is on, since that is rounded to
a period, a pass's `res`, `steps`), a setting, or the value of another structural
param. Constness is followed through lets, block ports and `fn` call sites, so a
param passed through a `fn` into `octaves` is structural, while the same `fn` called
with a literal leaves it alone. Every other param is *non-structural*.
`Compiled::params[i].structural` says which, and the editor marks structural params
with `◆`.

Lowering produces two programs from one check:

- `Compiled::program`, the **canonical** program, with every param folded. The CPU
  bakes it, and golden images and build stamps use it.
- `Compiled::gpu_program`, where each non-structural param, and each constant
  sub-expression of them (`gap * 0.5`), is an `Op::Param(i)` load of a **uniform
  slot** holding the value the checker folded. Everything else folds as usual. The
  slots hold exactly the canonical program's constants, so both programs compute the
  same values bit for bit on the CPU (tested over every example with randomised
  params). Where a constant only enables a shortcut (`fill`'s hard edge at
  `soft = 0`, `scatter`'s rotation by 0), the uniform form handles any value at run
  time.

Two `gpu_program`s that differ only in non-structural params have the same ops and
outputs (`Program::same_structure`), so the GPU reuses their pipeline. Why: a slider
drag used to compile a new pipeline per value (a median of 210 ms per step, measured
on `bricks_blocks` at 512²); with uniforms it is 7 ms, of which the language compile is
0.2 ms.

### Literals as uniforms

Literals written in the source get the same treatment (#138), since editing them is
what sliders, scrubbing and agents' `graph set` do most:

- The checker marks a number written in the source as `TKind::Literal`, known by its
  span. The numbers it makes itself (a builtin's default argument, `pi`, `true`)
  stay `TKind::Number` and always fold.
- In `gpu_program`, a non-structural literal, a colour literal and `hex`'s text are
  uniform slots, keyed by span rather than value, so a new value keeps every slot
  where it was. A constant expression of literals and params (`0.5 * gap`) is one
  slot, as for params. An opaque colour's alpha stays a constant 1, so a gradient of
  opaque stops is exactly opaque as in the canonical program.
- **The rule is one place:** a literal or param is structural exactly when
  `Lowerer::konst` reads its value, which a builtin does for an argument it needs
  while lowering (the list above). Settings, a pass's `res` and enums such as `basis`
  never reach the IR as values, so they are structure anyway. `lower_uniform` lowers
  until no new structural literal or param turns up, and
  `Compiled::structural_literals` lists the spans of the structural literals.
- **A cap:** a program has at most `lower::MAX_UNIFORMS` (4088) slots, so its
  uniform block fits in 16 KiB, the smallest uniform binding wgpu's downlevel limits
  allow. Past it, values are compiled in again, and editing them recompiles.
- The canonical program is unchanged, and so are golden images. The uniform program
  computes the same values bit for bit on the CPU (tested over every example, with
  every float literal moved too), and the GPU's within the cross-check bound.

Measured on an RTX 4060 at 512² (`cargo run --release -p isoline-gpu --example
literal_drag -- FILE LITERAL`), a new literal value went from 490 ms to 4 ms on the
`isoline init` example and from 550–600 ms to 5 ms on `tests/multitap/mossy.isoline`,
with no pipeline compiled. A structural edit (`octaves`) costs what it did, about
0.6–0.7 s, as does the GPU's own time (2–3 ms). The editor compiles such a pipeline in
the background ([Editor](editor.md)).

## Image inputs

An image is a pass of its own kind, `PassKind::Image`, whose texels are the decoded
file instead of a computed program: `Res::Size(W, H)`, four channels, the chosen
addressing. Reads are the ordinary `Op::Sample` and `Op::Load`, so the CPU samples it
through `isoline_core::sample` and the GPU uploads it once per bake as an
`rgba32float` texture, read with manual bilinear filtering like any pass (within
`1e-4` of the CPU). The same file, colour space and addressing is one pass however
often it is read. `isoline ir` prints an image pass as
`pass 0 · "rock.png" · 32×32 wrap · image 10b9e663556e90f2`, the last field being the
content hash (FNV-1a 64 of the file's bytes and the colour space). Colour-space
conversion runs once, on the host, in `f32`, so every backend reads the same numbers.

The checker reads each image when it binds the call, through an `ImageLoader` given
in `Options::images` (`isoline_io::FileLoader` in the CLI and the editor, which caches
decoded files by path until their modification time or length changes).
`Compiled::images` lists every file the graph reads, including ones that failed, for
the watchers. `isoline_lang::paths` holds the path arithmetic shared by the editor
and the CLI, on text and the same on every host: `\` and `/` both separate, drive
letters and UNC shares are roots, drive letters and Windows names compare without
case, `.` and `..` fold lexically, and paths are written with `/`.

## Colours

The colour constructors are lowered with existing IR ops, so the backends need
nothing new. The same formulas are written once more as plain Rust in
`isoline_lang::color`, which the editor's picker uses, and tests keep the two equal.

## Builtin implementations

All shapes are exact signed distances that lower to IR, with no new intrinsic:

| Builtin | Method |
|---|---|
| `ellipse` | Nearest point by six fixed, trig-free iterations along the evolute; converges inside, outside and for circles, within `2e-5` of a brute-force reference up to an aspect ratio of about 1:13. The sign comes from the implicit equation. |
| `arc` | Quilez's arc; `angle ≥ tau` is a full ring. |
| `bezier` | Quilez's closed form (the closest parameter solves a cubic); both branches are computed and one selected. A control point on the chord's midpoint degenerates the cubic, so the segment is used instead. |
| `star` | Fold into one sector, then the signed distance to its single edge. |
| `heart` | Quilez's heart, flipped, centred and scaled. |

`scatter` takes its shape as a `field sdf` argument, the mechanism that `at`, `wrap`
and `normal_from_height` already use, and evaluates it with `uv` bound to each copy's
local coordinate. Why a field: a lambda would need new syntax and a new kind of
value, a function reference would need function-typed values, and a fixed enum of
shapes would be closed and repeat each shape's parameters.
