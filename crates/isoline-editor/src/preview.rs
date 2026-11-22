//! Background preview baking. The UI thread sends the latest program; the
//! worker always bakes the newest job only (older ones are dropped), so typing
//! never queues up stale work. Node thumbnails (#14) are baked on the same
//! worker right after the main preview, so they never compete with it; while
//! newer work waits they re-bake at most every [`thumbs::THROTTLE`].
//!
//! The CPU bakes the canonical program, the GPU its uniform form
//! ([`isoline_lang::Compiled::gpu_program`]). The GPU device lives on this
//! worker for the whole session, so its pipeline cache does too: a param drag
//! that leaves the program's structure alone (a non-structural param, docs/
//! DESIGN.md §5.2) only rewrites the uniform buffer and re-dispatches.
//!
//! A graph with passes (docs/DESIGN.md §19) previews on the CPU until the
//! GPU backend has stages (#76).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use isoline_core::{Baked, Staged};
use isoline_lang::Extra;

use crate::commands::PreviewBackend;
use crate::thumbs;

pub struct Job {
    pub generation: u64,
    /// The canonical program (baked on the CPU), with its passes.
    pub program: Arc<Staged>,
    /// The same with non-structural params as uniforms (baked on the GPU).
    pub gpu_program: Arc<Staged>,
    pub size: u32,
    pub backend: PreviewBackend,
    /// The thumbnail programs, baked at [`thumbs::SIZE`]² after the main one.
    pub thumbs: Option<Arc<Extra>>,
}

/// A finished thumbnail bake.
pub struct ThumbsDone {
    pub baked: Result<Baked, String>,
    pub elapsed: Duration,
}

pub struct Done {
    pub generation: u64,
    pub baked: Result<Baked, String>,
    /// Backend actually used.
    pub backend: PreviewBackend,
    pub elapsed: Duration,
    /// One-off message, e.g. the GPU adapter name or a fallback notice.
    pub note: Option<String>,
}

pub struct Preview {
    tx: Sender<Job>,
    rx: Receiver<Done>,
    thumbs: Receiver<ThumbsDone>,
}

impl Preview {
    /// Start the worker. `wake` is called after each result (to request a repaint).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Preview {
        let (tx, jobs) = channel::<Job>();
        let (done, rx) = channel::<Done>();
        let (thumbs_done, thumbs) = channel::<ThumbsDone>();
        std::thread::Builder::new()
            .name("isoline-preview".into())
            .spawn(move || worker(jobs, done, thumbs_done, wake))
            .expect("spawn preview thread");
        Preview { tx, rx, thumbs }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// The newest finished result, if any arrived since the last call.
    pub fn poll(&self) -> Option<Done> {
        self.rx.try_iter().last()
    }

    /// The newest finished thumbnail bake, if any arrived since the last call.
    pub fn poll_thumbs(&self) -> Option<ThumbsDone> {
        self.thumbs.try_iter().last()
    }
}

type GpuSlot = Option<Result<isoline_gpu::Gpu, String>>;

/// Bake at `size`² on `backend`: `program` on the CPU, `gpu_program` on the
/// GPU, falling back to the CPU. Returns the result, the backend used and a
/// one-off note (GPU adapter or fallback). A graph without passes bakes
/// exactly as a single [`Program`]; one with passes runs its stages on
/// either backend (docs/DESIGN.md §19.7).
fn bake(
    gpu: &mut GpuSlot,
    backend: PreviewBackend,
    program: &Staged,
    gpu_program: &Staged,
    size: u32,
) -> (Result<Baked, String>, PreviewBackend, Option<String>) {
    let mut note = None;
    match backend {
        PreviewBackend::Cpu => (
            Ok(isoline_cpu::bake_staged(program, size, size)),
            PreviewBackend::Cpu,
            None,
        ),
        PreviewBackend::Gpu | PreviewBackend::Auto => {
            // `None` = not tried yet; `Some(Err)` = unavailable, don't retry.
            let g = gpu.get_or_insert_with(|| {
                let r = isoline_gpu::Gpu::new().map_err(|e| e.to_string());
                note = Some(match &r {
                    Ok(g) => format!("gpu: {}", g.adapter_name()),
                    Err(e) => format!("no GPU ({e}); previewing on the CPU"),
                });
                r
            });
            match g {
                Ok(g) => (
                    g.bake_staged(gpu_program, size, size)
                        .map_err(|e| e.to_string()),
                    PreviewBackend::Gpu,
                    note,
                ),
                Err(_) => (
                    Ok(isoline_cpu::bake_staged(program, size, size)),
                    PreviewBackend::Cpu,
                    note,
                ),
            }
        }
    }
}

fn worker(
    jobs: Receiver<Job>,
    done: Sender<Done>,
    thumbs_done: Sender<ThumbsDone>,
    wake: impl Fn(),
) {
    let mut gpu: GpuSlot = None;
    // A job taken off the queue while deciding whether to bake thumbnails.
    let mut next: Option<Job> = None;
    let mut last_thumbs: Option<Instant> = None;
    loop {
        let mut job = match next.take() {
            Some(j) => j,
            None => match jobs.recv() {
                Ok(j) => j,
                Err(_) => return,
            },
        };
        // Skip to the newest job.
        while let Ok(newer) = jobs.try_recv() {
            job = newer;
        }
        let t = Instant::now();
        let (baked, backend, note) = bake(
            &mut gpu,
            job.backend,
            &job.program,
            &job.gpu_program,
            job.size,
        );
        let msg = Done {
            generation: job.generation,
            baked,
            backend,
            elapsed: t.elapsed(),
            note,
        };
        if done.send(msg).is_err() {
            return;
        }
        wake();
        let Some(extra) = &job.thumbs else {
            continue;
        };
        // While newer work waits (a slider drag), keep the main preview first
        // and refresh thumbnails only every THROTTLE.
        next = jobs.try_iter().last();
        if next.is_some() && last_thumbs.is_some_and(|l| l.elapsed() < thumbs::THROTTLE) {
            continue;
        }
        let t = Instant::now();
        // Thumbnails never read a pass: each is a single stage.
        let (baked, _, _) = bake(
            &mut gpu,
            job.backend,
            &extra.program.clone().into(),
            &extra.gpu_program.clone().into(),
            thumbs::SIZE,
        );
        last_thumbs = Some(Instant::now());
        let msg = ThumbsDone {
            baked,
            elapsed: t.elapsed(),
        };
        if thumbs_done.send(msg).is_err() {
            return;
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::Program;

    fn compiled(src: &str) -> isoline_lang::Compiled {
        let c = crate::doc::compile_at(src, 16);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        c
    }

    /// Two programs with different images, to tell which one was baked.
    fn pair() -> (Program, Program) {
        let a = compiled("out o = uv.x").program.unwrap();
        let b = compiled("out o = uv.y").program.unwrap();
        (a, b)
    }

    fn st(p: &Program) -> Staged {
        p.clone().into()
    }

    #[test]
    fn the_cpu_bakes_the_canonical_program() {
        let (a, b) = pair();
        let mut gpu: GpuSlot = None;
        let (baked, used, note) = bake(&mut gpu, PreviewBackend::Cpu, &st(&a), &st(&b), 8);
        assert_eq!(baked.unwrap(), isoline_cpu::bake(&a, 8, 8));
        assert_eq!(used, PreviewBackend::Cpu);
        assert!(note.is_none() && gpu.is_none(), "the GPU is never opened");
    }

    #[test]
    fn auto_falls_back_to_the_cpu_without_a_gpu() {
        let (a, b) = pair();
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let mut gpu: GpuSlot = Some(Err("none".into()));
            let (baked, used, _) = bake(&mut gpu, backend, &st(&a), &st(&b), 8);
            assert_eq!(baked.unwrap(), isoline_cpu::bake(&a, 8, 8));
            assert_eq!(used, PreviewBackend::Cpu);
        }
    }

    /// A graph with passes previews on the CPU when asked, and through its
    /// stages on the GPU otherwise (falling back to the CPU without one).
    #[test]
    fn graphs_with_passes_preview_on_either_backend() {
        let c = compiled(
            "pass p = fbm(uv) with res=16
out o = p.at(uv * 2)",
        );
        let (s, g) = (c.staged.unwrap(), c.gpu_staged.unwrap());
        assert_eq!(s.passes.len(), 1);
        let want = isoline_cpu::bake_staged(&s, 8, 8);
        let mut gpu: GpuSlot = None;
        let (baked, used, note) = bake(&mut gpu, PreviewBackend::Cpu, &s, &g, 8);
        assert_eq!(baked.unwrap(), want);
        assert_eq!(used, PreviewBackend::Cpu);
        assert!(note.is_none() && gpu.is_none(), "the GPU is never opened");
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let (baked, used, _) = bake(&mut gpu, backend, &s, &g, 8);
            let baked = baked.unwrap();
            if used == PreviewBackend::Cpu {
                assert_eq!(baked, want);
                continue;
            }
            for (x, y) in want.data.iter().zip(&baked.data) {
                assert!((x - y).abs() <= 1e-3, "{backend:?}: {x} vs {y}");
            }
        }
        // Without a GPU, both fall back to the CPU.
        let mut none: GpuSlot = Some(Err("none".into()));
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let (baked, used, _) = bake(&mut none, backend, &s, &g, 8);
            assert_eq!((baked.unwrap(), used), (want.clone(), PreviewBackend::Cpu));
        }
    }

    /// On a GPU (skipped without one): `auto` bakes the uniform program, and
    /// a non-structural param change re-dispatches on the same pipeline.
    #[test]
    fn auto_reuses_the_gpu_pipeline_across_param_changes() {
        let src = |gap: f64| {
            format!(
                "param gap = {gap} in 0.0..0.1\nout m = bricks(uv, rows=4, cols=2, gap=gap) |> fill(soft=0.004)\n"
            )
        };
        let mut gpu: GpuSlot = None;
        let mut images = Vec::new();
        for gap in [0.02, 0.06, 0.09] {
            let c = compiled(&src(gap));
            let (p, g) = (c.program.unwrap(), c.gpu_program.unwrap());
            let (baked, used, _) = bake(&mut gpu, PreviewBackend::Auto, &st(&p), &st(&g), 32);
            if used == PreviewBackend::Cpu {
                eprintln!("auto_reuses_the_gpu_pipeline: SKIPPED, no GPU");
                return;
            }
            let baked = baked.unwrap();
            assert_ne!(images.last(), Some(&baked), "gap = {gap}");
            images.push(baked);
            let Some(Ok(dev)) = &gpu else { unreachable!() };
            assert_eq!(dev.pipelines_created(), 1, "gap = {gap}");
        }
    }
}
