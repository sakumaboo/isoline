# Contributing to isoline

Thanks for your interest! isoline is early (0.1 MVP); the design lives in
[`docs/DESIGN.md`](docs/DESIGN.md). Please read it before proposing larger changes.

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
   [`docs/nodes.md`](docs/nodes.md) with
   `ISOLINE_BLESS=1 cargo test -p isoline-cli nodes_doc` (a test fails if it is stale).

Graphs in `examples/` must be formatted (`isoline fmt examples`); a test checks this.

## Commit messages

Short imperative subject line (≤ 72 chars), body explaining *why*.

## Licence

isoline is dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
