//! Headless benchmark for #138: a literal "scrub" (a run of new values for
//! one number written in the graph) baked on the GPU at 512², as the editor
//! preview does: each step edits the source text, compiles it and bakes its
//! uniform program ([`isoline_lang::Compiled::gpu_staged`]).
//!
//! Before #138 every new value was new WGSL and a new pipeline; since, an
//! editable literal is a uniform slot, so the pipeline is reused and only
//! the uniform buffer changes (docs/design/compiler.md).
//!
//! ```sh
//! cargo run --release -p isoline-gpu --example literal_drag -- FILE NEEDLE [STEPS SIZE]
//! ```
//!
//! `NEEDLE` is the text of the literal to scrub, as written (`0.035`); its
//! first occurrence is replaced with values around it (`name=0.5`: the
//! number after the `=`). An integer (`octaves=5`) counts up instead: a
//! structural edit, for comparison.

use std::time::{Duration, Instant};

use isoline_gpu::Gpu;
use isoline_lang::{Options, compile};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("a graph file");
    let needle = args.next().expect("the literal to scrub, as written");
    let steps: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(10);
    let size: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(512);
    let src = std::fs::read_to_string(&path).expect("read the graph");
    // `name=5`: the literal after the `=`.
    let skip = needle.find('=').map_or(0, |i| i + 1);
    let at = src.find(&needle).expect("the literal is in the file") + skip;
    let needle = needle[skip..].to_string();
    let base: f64 = needle.parse().expect("the needle is a number");
    let int = !needle.contains('.');
    let g = Gpu::shared().expect("a GPU adapter");
    println!("adapter: {}", g.adapter_name());
    println!("graph: {path} · {size}² · scrub `{needle}` over {steps} new values");
    let opts = Options {
        width: size,
        height: size,
        ..Options::default()
    };
    let with = |v: f64| {
        let mut s = src.clone();
        let text = if int {
            format!("{}", v as i64)
        } else {
            format!("{v:?}")
        };
        s.replace_range(at..at + needle.len(), &text);
        s
    };
    // The first bake pays for every pipeline (the editor pays it once, when
    // the file opens).
    let c = compile(&src, &opts);
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    let t = Instant::now();
    let (_, first) = g
        .bake_staged_timed(c.gpu_staged.as_ref().unwrap(), size, size)
        .unwrap();
    println!(
        "first bake {:.0} ms (compile {:.0} ms, {} pipelines)",
        ms(t.elapsed()),
        ms(first.compile),
        first.cache_misses
    );
    let (mut step, mut compile_ms, mut gpu, mut misses) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for i in 0..steps {
        // New values each step, never seen before.
        let v = if int {
            base + (i + 1) as f64
        } else {
            base * (1.0 + 0.013 * (i + 1) as f64)
        };
        let t = Instant::now();
        let c = compile(&with(v), &opts);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        let (_, timing) = g
            .bake_staged_timed(c.gpu_staged.as_ref().unwrap(), size, size)
            .unwrap();
        step.push(t.elapsed());
        compile_ms.push(timing.compile);
        gpu.push(timing.gpu);
        misses += timing.cache_misses;
    }
    println!(
        "new value: step {} · shader compile {} · gpu {} · cache misses {misses} over {steps} steps",
        stats(&step),
        stats(&compile_ms),
        stats(&gpu),
    );
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// `median / max` in ms.
fn stats(v: &[Duration]) -> String {
    let mut s: Vec<f64> = v.iter().map(|d| ms(*d)).collect();
    s.sort_by(f64::total_cmp);
    format!("{:.1}/{:.1} ms", s[s.len() / 2], s[s.len() - 1])
}
