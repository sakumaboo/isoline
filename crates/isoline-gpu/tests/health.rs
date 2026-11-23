//! Device loss (issue #125): a lost device is reported by `Gpu::health`, a
//! bake on it fails at once, and `Gpu::reset` recovers. The loss is
//! simulated by destroying the device. Skipped with a notice when no GPU
//! adapter is available.

use isoline_core::{Builder, Output, Staged, Type};
use isoline_gpu::{Gpu, GpuHealth};

fn program() -> isoline_core::Program {
    let mut b = Builder::new();
    let u = b.coord_u();
    let v = b.coord_v();
    b.finish(vec![Output {
        name: "uv".into(),
        ty: Type::Vec2,
        regs: vec![u, v],
    }])
}

#[test]
fn a_lost_device_fails_fast_and_reset_recovers() {
    let mut g = match Gpu::new() {
        Ok(g) => g.with_passes_per_submission(3).with_memory_budget(64 << 20),
        Err(e) => {
            eprintln!("health: SKIPPED, no GPU adapter: {e}");
            return;
        }
    };
    let p = program();
    assert_eq!(g.health(), GpuHealth::Ok);
    let before = g.bake(&p, 16, 16).unwrap();
    assert_eq!(g.cached_pipelines(), 1);

    g.simulate_device_loss();
    let h = g.health();
    assert!(h.is_lost(), "{h:?}");
    assert!(h.to_string().contains("destroyed"), "{h}");
    let start = std::time::Instant::now();
    let e = g.bake(&p, 16, 16).unwrap_err().to_string();
    assert!(e.contains("lost") && e.contains("Gpu::reset"), "{e}");
    let e = g
        .bake_staged(&Staged::from(p.clone()), 16, 16)
        .unwrap_err()
        .to_string();
    assert!(e.contains("lost"), "{e}");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));

    g.reset().unwrap();
    assert_eq!(g.health(), GpuHealth::Ok);
    // The settings survive, the cache starts empty.
    assert_eq!(g.memory_budget(), 64 << 20);
    assert_eq!(g.bake_limits().per_submission, 3);
    assert_eq!(g.cached_pipelines(), 0);
    let after = g.bake(&p, 16, 16).unwrap();
    assert_eq!(before.data, after.data);
}
