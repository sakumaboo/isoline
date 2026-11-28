//! One tiny GPU bake on every wgpu backend this machine has (#144), so a
//! backend that crashes the process (DX12 once did, in a `dxcompiler.dll`
//! from `PATH`) fails a test instead of hiding behind the default backend.
//!
//! Each backend bakes in a child process (this test binary, re-run with
//! `WGPU_BACKEND` set and only [`child_bake`] selected), so a crash fails
//! that backend's check rather than killing the test binary. A backend with
//! no adapter on this machine is skipped.

use std::process::Command;

use isoline_lang::{Options, compile};

/// Set in the child: the backend to bake on.
const CHILD: &str = "ISOLINE_TEST_BACKEND_CHILD";

const SRC: &str = "\
let shape = circle(fract(uv * 3) - 0.5, 0.3)
out mask = shape + (fbm(uv, freq=8, octaves=3) - 0.5) * 0.03 |> fill(soft=0.004)
out albedo = mix(#1d2b53, #ffa300, shape |> fill(soft=0.01))
";

/// What the child printed last: `BAKED <backend> <adapter>`, or `SKIPPED
/// <why>` when the backend has no adapter here.
fn verdict(stdout: &str) -> Option<&str> {
    // libtest prints `test child_bake ... ` on the same line first.
    stdout.lines().rev().find_map(|l| {
        ["BAKED ", "SKIPPED "]
            .iter()
            .find_map(|k| l.find(k).map(|i| &l[i..]))
    })
}

#[test]
fn every_available_backend_bakes() {
    let exe = std::env::current_exe().unwrap();
    let mut failures = Vec::new();
    let mut baked = Vec::new();
    for backend in ["vulkan", "dx12", "metal", "gl"] {
        let out = Command::new(&exe)
            .args(["child_bake", "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, backend)
            .env("WGPU_BACKEND", backend)
            .env_remove("WGPU_ADAPTER_NAME")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        match (out.status.success(), verdict(&stdout)) {
            (true, Some(v)) if v.starts_with("SKIPPED ") => {
                eprintln!("backends: {backend}: {v}");
            }
            (true, Some(v)) => {
                eprintln!("backends: {backend}: {v}");
                baked.push(backend);
            }
            _ => failures.push(format!(
                "{backend}: the child exited with {} (a crash is a negative or NTSTATUS code)\n\
                 --- stdout\n{stdout}\n--- stderr\n{stderr}",
                out.status
            )),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    eprintln!("backends: baked on {baked:?}");
}

/// The child half of [`every_available_backend_bakes`]: does nothing
/// unless that test started it.
#[test]
fn child_bake() {
    let Ok(backend) = std::env::var(CHILD) else {
        return;
    };
    let g = match isoline_gpu::Gpu::new() {
        Ok(g) => g,
        Err(e) => {
            println!("SKIPPED no {backend} adapter: {e}");
            return;
        }
    };
    let info = g.info();
    assert_eq!(
        info.backend.to_lowercase(),
        backend,
        "WGPU_BACKEND={backend} opened another backend: {info:?}"
    );
    let (w, h) = (16, 12);
    let c = compile(
        SRC,
        &Options {
            width: w,
            height: h,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    let p = c.program.unwrap();
    let cpu = isoline_cpu::bake(&p, w, h);
    let gpu = g.bake(&p, w, h).expect("gpu bake");
    let worst = cpu
        .data
        .iter()
        .zip(&gpu.data)
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    assert!(
        worst <= 1e-3,
        "{backend}: max |Δ| = {worst} against the CPU"
    );
    let compiler = info.shader_compiler.as_deref().unwrap_or("-");
    println!(
        "BAKED {backend} {} (shader compiler: {compiler}, max |Δ| {worst:e})",
        info.adapter
    );
}
