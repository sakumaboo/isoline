//! Headless benchmark for #66: a param "drag" (a run of new values for one
//! param) on `examples/bricks_blocks.isoline`, each step compiled and baked
//! at 512² on the GPU, as the editor preview does.
//!
//! - **before**: the canonical program, where the param is folded into the
//!   ops, so every new value is new WGSL and a new pipeline;
//! - **after**: the uniform program (`Compiled::gpu_program`), where a
//!   non-structural param is a uniform slot, so the pipeline is reused.
//!
//! ```sh
//! cargo run --release -p isoline-gpu --example param_drag [-- PARAM STEPS SIZE]
//! ```

use std::time::{Duration, Instant};

use isoline_gpu::Gpu;
use isoline_lang::{Options, compile};

fn main() {
    let mut args = std::env::args().skip(1);
    let param = args.next().unwrap_or_else(|| "gap".into());
    let steps: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(30);
    let size: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(512);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/bricks_blocks.isoline"
    );
    let src = std::fs::read_to_string(path).expect("read bricks_blocks");
    let g = Gpu::shared().expect("a GPU adapter");
    println!("adapter: {}", g.adapter_name());
    println!("graph: bricks_blocks · {size}² · drag `{param}` over {steps} values");

    let opts = |v: f64| Options {
        width: size,
        height: size,
        params: vec![(param.clone(), vec![v])],
        ..Options::default()
    };
    let first = compile(&src, &opts(0.03));
    let info = first
        .params
        .iter()
        .find(|p| p.name == param)
        .unwrap_or_else(|| panic!("no param `{param}`"));
    println!("`{param}` is structural: {}", info.structural);
    let value = |i: usize| 0.01 + 0.08 * i as f64 / steps as f64;

    for (label, uniform) in [("before (folded)", false), ("after (uniforms)", true)] {
        // Warm up: the first bake of a structure pays for its pipeline in
        // both modes (the editor pays it once, when the file opens).
        let warm = compile(&src, &opts(0.5 * value(0)));
        let p = if uniform {
            warm.gpu_program.unwrap()
        } else {
            warm.program.unwrap()
        };
        g.bake(&p, size, size).unwrap();
        let created = g.pipelines_created();
        let (mut tc, mut tb) = (Vec::new(), Vec::new());
        for i in 0..steps {
            let t = Instant::now();
            let c = compile(&src, &opts(value(i)));
            let p = if uniform {
                c.gpu_program.unwrap()
            } else {
                c.program.unwrap()
            };
            tc.push(t.elapsed());
            let t = Instant::now();
            g.bake(&p, size, size).unwrap();
            tb.push(t.elapsed());
        }
        let step: Vec<Duration> = tc.iter().zip(&tb).map(|(a, b)| *a + *b).collect();
        println!(
            "{label:<17} compile {} · bake {} · step {} · pipelines built {}",
            stats(&tc),
            stats(&tb),
            stats(&step),
            g.pipelines_created() - created
        );
    }
    let c = compile(&src, &opts(0.03));
    let p = c.program.unwrap();
    let t = Instant::now();
    for _ in 0..5 {
        isoline_cpu::bake(&p, size, size);
    }
    println!("cpu bake (reference) mean {:.1} ms", ms(t.elapsed()) / 5.0);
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
