# Contributing to isoline

Thanks for your interest! isoline is early (0.1, pre-release). The design, with the
architecture and the reasons behind it, lives in [`docs/design/`](docs/design/overview.md).
Please read it before proposing larger changes.

## Ground rules

- **Graphs are code.** Anything the editor can do must be expressible as a text edit
  to a `.isoline` file.
- **Headless first.** Nothing below `isoline-cli`/`isoline-editor` may depend on a
  windowing crate. `isoline build` must work with no display and no GPU.
- **Determinism.** The CPU backend must stay bit-identical across platforms: use
  `libm` for transcendental functions, integer hashes (never `sin`-based hashes), and
  no data-dependent parallel reductions.
- **One semantics.** New builtins should lower to IR in `isoline-lang`. Only add a new
  *intrinsic* (implemented twice: Rust in `isoline-core/src/noise.rs`, WGSL in
  `isoline-gpu/src/prelude.wgsl`) when a builtin genuinely cannot be expressed in IR,
  and add a CPU/GPU cross-check test.

## Workflow

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

GPU tests run when a wgpu adapter is available and are skipped otherwise.
Golden images live in `tests/golden/`; if you intentionally change output, regenerate
them with `ISOLINE_BLESS=1 cargo test -p isoline-cli --test golden` and include the
updated PNGs in your PR so reviewers can see the visual diff.

## Adding a builtin

1. Add an entry to the catalogue in `crates/isoline-lang/src/builtins.rs` (signature,
   doc string, category, lowering function).
2. Add an example or unit graph exercising it, and a periodicity test if it is a
   pattern or noise.
3. Run `isoline nodes <name>` to check the generated docs read well, then regenerate
   [`docs/reference/builtins.md`](docs/reference/builtins.md) with
   `ISOLINE_BLESS=1 cargo test -p isoline-cli nodes_doc` (a test fails if it is stale).

Graphs in `examples/` must be formatted (`isoline fmt examples`); a test checks this.

### The logo

`examples/logo.isoline` is the logo. The images made from it are checked in, so
regenerate them after changing it (the build names files `logo_<output>.png`):

```console
$ isoline build examples/logo.isoline --size 512 --out out/logo512
$ isoline build examples/logo.isoline --size 256 --out out/logo256
$ isoline build examples/logo.isoline --size 64 --out out/logo64
```

Then copy `out/logo512/logo_dark.png`, `logo_light.png` and `logo_icon.png` to
`docs/img/logo-dark.png`, `logo-light.png` and `logo-icon.png`;
`out/logo256/logo_icon.png` to `crates/isoline-editor/assets/icon.png` (the
editor's window icon); and `out/logo64/logo_icon.png` to `docs/theme/favicon.png`
(the docs site's favicon).

The Windows exe icon, `crates/isoline-editor/assets/isoline.ico`, packs the
`icon` output at six sizes. The `build.rs` of `isoline-cli` and
`isoline-editor` embeds it in `isoline.exe` and `isoline-editor.exe` (on
Windows targets only; it needs a resource compiler, which the Visual Studio C++
build tools include). Render the sizes, then pack them with the dev-only
`pack_ico` example:

```console
$ for n in 16 24 32 48 64 256; do isoline build examples/logo.isoline --size $n --out out/ico$n; done
$ cargo run -p isoline-editor --example pack_ico -- crates/isoline-editor/assets/isoline.ico out/ico{16,24,32,48,64,256}/logo_icon.png
```

A test checks that the icon's 256 px entry is the same image as `icon.png`.

## Documentation

The docs are Markdown in [`docs/`](docs/README.md), built into a site with
[mdBook](https://rust-lang.github.io/mdBook/): `mdbook serve docs` previews it.
They have four parts: a tutorial (`getting-started.md`), task guides (`guides/`),
reference pages (`reference/`) and the design (`design/`). Add a new page to
`docs/SUMMARY.md`.

- **Generated pages** are never edited by hand. A test fails when one is stale;
  regenerate them with:
  - `reference/builtins.md`: `ISOLINE_BLESS=1 cargo test -p isoline-cli nodes_doc`
    (from the builtin catalogue);
  - `reference/cli.md`: `ISOLINE_BLESS=1 cargo test -p isoline-cli cli_doc` (from the
    clap command tree, so a new flag's help text is its documentation);
  - `reference/editor-keys.md`: `ISOLINE_BLESS=1 cargo test -p isoline-editor editor_keys_doc`
    (from the editor's `HELP` table).
- **Snippets are checked** (`crates/isoline-cli/tests/docs.rs`). An ```` ```isoline ````
  block whose first line is `// examples/X.isoline …` must be that example word for
  word; one that starts `// from examples/X.isoline` must be a run of lines from it;
  any other must compile. Write anything else (grammar, diagnostics, partial code)
  as ```` ```text ````.
- **Links are checked**: relative links and their `#anchors` must resolve, and a link
  from `docs/` must stay inside `docs/` (link to the rest of the repository with a
  GitHub URL). CI also builds the book and checks its links.
- **Style**: plain, direct sentences, one term per concept, and examples that
  actually run.

## Blocks and the editor: where the tests are

- **Parser:** unit tests at the bottom of `crates/isoline-lang/src/parser.rs`
  (`single_output_block`, error recovery inside bodies, …); block tokens in
  `lexer.rs`.
- **Checker:** `crates/isoline-lang/tests/blocks.rs` covers the closed scope, output
  references, every block diagnostic, attribute warnings, `Compiled`'s per-block
  info and error locality. `tests/check.rs` covers attributes in general.
- **Lowering:** the second half of `tests/blocks.rs`. Blocks are inlined, so **a block
  graph and its flat equivalent must lower to identical IR** (outputs included);
  the `*_lowers_to_identical_ir` tests assert that, and any lowering change must keep
  it.
- **Goldens:** `examples/bricks_blocks.isoline` has no goldens of its own. The
  golden test (`crates/isoline-cli/tests/golden.rs`) maps `X_blocks` to `X` when
  `examples/X.isoline` exists and checks it against `tests/golden/bricks_*.png`, so
  identical IR has to bake to identical pixels. The GPU cross-check
  (`isoline-gpu/tests/crosscheck.rs`) covers it too. A new `foo_blocks` example
  shares `foo`'s goldens by the same rule.
- **`fmt`:** tests in `crates/isoline-lang/src/fmt.rs` check that formatting is
  idempotent and keeps the compiled program, on every example and on block
  fixtures (squashed and sprawled variants must come back to the canonical text).
  The `isoline init` starter (`crates/isoline-cli/src/cmd/init.rs`) and the
  editor's new-file `STARTER` (`crates/isoline-editor/src/doc.rs`) are tested the
  same way: no diagnostics, already formatted, blocks with `#[pos]` and a
  `#[preview]`.
- **Editor:** the logic is kept out of egui in pure modules with their own unit
  tests: `refactor.rs` (promote, inline, rename, duplicate, delete), `placement.rs`
  (`#[pos]`, `#[preview]`, `#[collapsed]` edits), `ports.rs` and `wiring.rs`
  (wiring as text edits), `widgets.rs` (literal widgets), `palette.rs` (add-node
  insertion), `nodecode.rs` (on-node editor regions), `history.rs` (undo), `keys.rs`
  (same-frame key splitting, tested with synthetic events), `graph.rs` and the pure
  parts of `canvas.rs` (layout, hit-testing, fit). `app.rs` has a test that checks
  the `?` help against the key handlers: a new key binding needs a `HELP` row.
- **GUI checks** are manual. Run `cargo run -p isoline-editor -- <a copy of an
  example>` and drive the window with synthetic input (on Windows, `SendInput`
  aimed at the editor's window found by its process id), then compare screenshots.
  Run one GUI session at a time: synthetic input goes to whichever window has
  focus, so two sessions interfere. Never point it at a file in `examples/`.

## Commit messages

Short imperative subject line (≤ 72 chars), body explaining *why*.

## Licence

isoline is dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
