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
//! **Passes** (docs/DESIGN.md §19.9, #79). A graph with passes bakes through
//! its stages on either backend, with the worker in the loop:
//!
//! - pass results are kept in a [`PassCache`] per backend, shared by the
//!   preview and the thumbnails, so an edit re-runs only the passes it
//!   reaches (see [`crate::passcache`] for the keys and the memory cap);
//! - before each pass (each GPU submission) the worker reports progress
//!   ([`Progress`], shown in the status line) and checks for a newer job or
//!   a [`Preview::cancel`]; either stops the bake there, keeping the passes
//!   already computed, and the preview keeps its last good image.
//!
//! [`bake`] is the one place bakes are timed ([`Timing`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use isoline_core::{Baked, Staged, Texture};
use isoline_gpu::wgpu;
use isoline_lang::Extra;

use crate::commands::PreviewBackend;
use crate::passcache::{self, PassCache, PassCounts};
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

/// How a bake went.
#[derive(Debug)]
pub enum Outcome {
    Baked(Baked),
    Failed(String),
    /// Stopped between passes, by a newer job or [`Preview::cancel`].
    Cancelled,
}

/// How long a bake took and what it ran. Every bake is measured by
/// [`bake`], and only there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    pub elapsed: Duration,
    /// Passes computed and passes read from the cache (zero for a graph
    /// without passes).
    pub passes: PassCounts,
}

/// A finished thumbnail bake.
pub struct ThumbsDone {
    pub baked: Result<Baked, String>,
    pub elapsed: Duration,
}

pub struct Done {
    pub generation: u64,
    pub outcome: Outcome,
    /// Backend actually used.
    pub backend: PreviewBackend,
    pub timing: Timing,
    /// One-off message, e.g. the GPU adapter name or a fallback notice.
    pub note: Option<String>,
}

/// The main bake of job `generation` is about to run a pass (`pass`) or its
/// output stage (`pass: None`), with `done` of `total` passes run so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub generation: u64,
    pub done: usize,
    pub total: usize,
    pub pass: Option<String>,
}

pub struct Preview {
    tx: Sender<Job>,
    rx: Receiver<Done>,
    thumbs: Receiver<ThumbsDone>,
    progress: Receiver<Progress>,
    /// Jobs below this generation are cancelled (0: none; generations
    /// start at 0).
    cancel: Arc<AtomicU64>,
}

impl Preview {
    /// Start the worker. `wake` is called after each result (to request a repaint).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Preview {
        let (tx, jobs) = channel::<Job>();
        let (done, rx) = channel::<Done>();
        let (thumbs_done, thumbs) = channel::<ThumbsDone>();
        let (progress_tx, progress) = channel::<Progress>();
        let cancel = Arc::new(AtomicU64::new(0));
        let ch = Channels {
            jobs,
            done,
            thumbs: thumbs_done,
            progress: progress_tx,
            cancel: cancel.clone(),
        };
        std::thread::Builder::new()
            .name("isoline-preview".into())
            .spawn(move || worker(ch, wake))
            .expect("spawn preview thread");
        Preview {
            tx,
            rx,
            thumbs,
            progress,
            cancel,
        }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// Stop the bake of every job up to `generation` at its next pass
    /// boundary (`:cancel`).
    pub fn cancel(&self, generation: u64) {
        self.cancel.fetch_max(generation + 1, Ordering::Relaxed);
    }

    /// The newest finished result, if any arrived since the last call.
    pub fn poll(&self) -> Option<Done> {
        self.rx.try_iter().last()
    }

    /// The newest finished thumbnail bake, if any arrived since the last call.
    pub fn poll_thumbs(&self) -> Option<ThumbsDone> {
        self.thumbs.try_iter().last()
    }

    /// The newest progress report, if any arrived since the last call.
    pub fn poll_progress(&self) -> Option<Progress> {
        self.progress.try_iter().last()
    }
}

struct Channels {
    jobs: Receiver<Job>,
    done: Sender<Done>,
    thumbs: Sender<ThumbsDone>,
    progress: Sender<Progress>,
    cancel: Arc<AtomicU64>,
}

type GpuSlot = Option<Result<isoline_gpu::Gpu, String>>;

/// What the worker keeps between bakes: the GPU and the pass caches.
struct State {
    gpu: GpuSlot,
    cpu_passes: PassCache<Texture>,
    gpu_passes: PassCache<wgpu::Texture>,
}

impl State {
    fn new() -> State {
        State {
            gpu: None,
            cpu_passes: PassCache::new(passcache::CAP),
            gpu_passes: PassCache::new(passcache::CAP),
        }
    }
}

fn cpu_bytes(w: u32, h: u32, channels: u8) -> u64 {
    w as u64 * h as u64 * channels as u64 * 4
}

/// The bake's side of the worker: reports progress before each pass and
/// says whether to stop.
type Control<'a> = &'a mut dyn FnMut(isoline_core::Progress<'_>) -> bool;

/// Bake at `size`² on `backend`: `program` on the CPU, `gpu_program` on the
/// GPU, falling back to the CPU, through the pass caches in `state`, with
/// `control` asked before each pass. Returns the outcome, the backend used,
/// how long it took and a one-off note (GPU adapter or fallback). A graph
/// without passes bakes exactly as a single [`isoline_core::Program`].
fn bake(
    state: &mut State,
    backend: PreviewBackend,
    program: &Staged,
    gpu_program: &Staged,
    size: u32,
    control: Control,
) -> (Outcome, PreviewBackend, Timing, Option<String>) {
    let t = Instant::now();
    let mut note = None;
    let use_gpu = match backend {
        PreviewBackend::Cpu => false,
        PreviewBackend::Gpu | PreviewBackend::Auto => {
            // `None` = not tried yet; `Some(Err)` = unavailable, don't retry.
            let g = state.gpu.get_or_insert_with(|| {
                let r = isoline_gpu::Gpu::new().map_err(|e| e.to_string());
                note = Some(match &r {
                    Ok(g) => format!("gpu: {}", g.adapter_name()),
                    Err(e) => format!("no GPU ({e}); previewing on the CPU"),
                });
                r
            });
            g.is_ok()
        }
    };
    let (outcome, used, passes) = if let (true, Some(Ok(g))) = (use_gpu, &state.gpu) {
        let mut hooks = passcache::Hooks::new(
            &mut state.gpu_passes,
            gpu_program,
            (size, size),
            isoline_gpu::budget::texture_bytes,
            &mut *control,
        );
        let outcome = match g.bake_staged_with(gpu_program, size, size, &mut hooks) {
            Ok(Some(b)) => Outcome::Baked(b),
            Ok(None) => Outcome::Cancelled,
            Err(e) => Outcome::Failed(e.to_string()),
        };
        (outcome, PreviewBackend::Gpu, hooks.counts(gpu_program))
    } else {
        let mut hooks = passcache::Hooks::new(
            &mut state.cpu_passes,
            program,
            (size, size),
            cpu_bytes,
            control,
        );
        let outcome = match isoline_cpu::bake_staged_with(program, size, size, &mut hooks) {
            Some(b) => Outcome::Baked(b),
            None => Outcome::Cancelled,
        };
        (outcome, PreviewBackend::Cpu, hooks.counts(program))
    };
    let timing = Timing {
        elapsed: t.elapsed(),
        passes,
    };
    (outcome, used, timing, note)
}

fn worker(ch: Channels, wake: impl Fn()) {
    let mut state = State::new();
    // A job taken off the queue while deciding whether to bake thumbnails,
    // or while a bake was running.
    let mut next: Option<Job> = None;
    let mut last_thumbs: Option<Instant> = None;
    loop {
        let mut job = match next.take() {
            Some(j) => j,
            None => match ch.jobs.recv() {
                Ok(j) => j,
                Err(_) => return,
            },
        };
        // Skip to the newest job.
        while let Ok(newer) = ch.jobs.try_recv() {
            job = newer;
        }
        let generation = job.generation;
        // A newer job, or the user, stops the bake between passes.
        let stopped = |next: &mut Option<Job>| {
            if let Some(newer) = ch.jobs.try_iter().last() {
                *next = Some(newer);
            }
            next.is_some() || ch.cancel.load(Ordering::Relaxed) > generation
        };
        let mut control = |p: isoline_core::Progress<'_>| {
            // Only a bake with passes to run reports progress.
            if p.total > 0 {
                let _ = ch.progress.send(Progress {
                    generation,
                    done: p.done,
                    total: p.total,
                    pass: p.next.map(str::to_string),
                });
                wake();
            }
            !stopped(&mut next)
        };
        let (outcome, backend, timing, note) = bake(
            &mut state,
            job.backend,
            &job.program,
            &job.gpu_program,
            job.size,
            &mut control,
        );
        let cancelled = matches!(outcome, Outcome::Cancelled);
        let msg = Done {
            generation,
            outcome,
            backend,
            timing,
            note,
        };
        if ch.done.send(msg).is_err() {
            return;
        }
        wake();
        let Some(extra) = &job.thumbs else {
            continue;
        };
        if cancelled {
            continue;
        }
        // While newer work waits (a slider drag), keep the main preview first
        // and refresh thumbnails only every THROTTLE.
        if let Some(newer) = ch.jobs.try_iter().last() {
            next = Some(newer);
        }
        if next.is_some() && last_thumbs.is_some_and(|l| l.elapsed() < thumbs::THROTTLE) {
            continue;
        }
        // Thumbnails read the passes the preview kept; the job waiting in
        // `next` does not stop them, a newer one or the user does.
        let mut control = |_: isoline_core::Progress<'_>| {
            if let Some(newer) = ch.jobs.try_iter().last() {
                next = Some(newer);
                return false;
            }
            ch.cancel.load(Ordering::Relaxed) <= generation
        };
        let (outcome, _, timing, _) = bake(
            &mut state,
            job.backend,
            &extra.program,
            &extra.gpu_program,
            thumbs::SIZE,
            &mut control,
        );
        last_thumbs = Some(Instant::now());
        let baked = match outcome {
            Outcome::Baked(b) => Ok(b),
            Outcome::Failed(e) => Err(e),
            Outcome::Cancelled => continue,
        };
        let msg = ThumbsDone {
            baked,
            elapsed: timing.elapsed,
        };
        if ch.thumbs.send(msg).is_err() {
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

    fn go(_: isoline_core::Progress<'_>) -> bool {
        true
    }

    fn baked(o: Outcome) -> Baked {
        match o {
            Outcome::Baked(b) => b,
            o => panic!("{o:?}"),
        }
    }

    fn no_gpu() -> State {
        State {
            gpu: Some(Err("none".into())),
            ..State::new()
        }
    }

    #[test]
    fn the_cpu_bakes_the_canonical_program() {
        let (a, b) = pair();
        let mut state = State::new();
        let (o, used, _, note) = bake(
            &mut state,
            PreviewBackend::Cpu,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        assert_eq!(baked(o), isoline_cpu::bake(&a, 8, 8));
        assert_eq!(used, PreviewBackend::Cpu);
        assert!(
            note.is_none() && state.gpu.is_none(),
            "the GPU is never opened"
        );
    }

    #[test]
    fn auto_falls_back_to_the_cpu_without_a_gpu() {
        let (a, b) = pair();
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let mut state = no_gpu();
            let (o, used, _, _) = bake(&mut state, backend, &st(&a), &st(&b), 8, &mut go);
            assert_eq!(baked(o), isoline_cpu::bake(&a, 8, 8));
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
        let mut state = State::new();
        let (o, used, _, note) = bake(&mut state, PreviewBackend::Cpu, &s, &g, 8, &mut go);
        assert_eq!(baked(o), want);
        assert_eq!(used, PreviewBackend::Cpu);
        assert!(
            note.is_none() && state.gpu.is_none(),
            "the GPU is never opened"
        );
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let (o, used, _, _) = bake(&mut state, backend, &s, &g, 8, &mut go);
            let b = baked(o);
            if used == PreviewBackend::Cpu {
                assert_eq!(b, want);
                continue;
            }
            for (x, y) in want.data.iter().zip(&b.data) {
                assert!((x - y).abs() <= 1e-3, "{backend:?}: {x} vs {y}");
            }
        }
        // Without a GPU, both fall back to the CPU.
        let mut none = no_gpu();
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let (o, used, _, _) = bake(&mut none, backend, &s, &g, 8, &mut go);
            assert_eq!((baked(o), used), (want.clone(), PreviewBackend::Cpu));
        }
    }

    /// The worker's bake reuses kept passes, reports them in its timing,
    /// and stops when told to, keeping what it computed.
    #[test]
    fn bakes_reuse_passes_report_progress_and_stop() {
        let c = compiled("let h = fbm(uv, freq=3)\npass s = blur(h, 0.05)\nout o = s");
        let (s, g) = (c.staged.unwrap(), c.gpu_staged.unwrap());
        let want = isoline_cpu::bake_staged(&s, 16, 16);
        let mut state = no_gpu();
        // Stopped before the second pass.
        let mut seen = Vec::new();
        let mut stop = |p: isoline_core::Progress<'_>| {
            seen.push((p.done, p.total));
            p.done < 1
        };
        let (o, _, t, _) = bake(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut stop);
        assert!(matches!(o, Outcome::Cancelled), "{o:?}");
        assert_eq!(seen, vec![(0, 3), (1, 3)]);
        assert_eq!(t.passes, PassCounts { run: 1, reused: 0 });
        // Resumed: the first pass comes from the cache.
        let (o, _, t, _) = bake(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut go);
        assert_eq!(baked(o), want);
        assert_eq!(t.passes, PassCounts { run: 2, reused: 1 });
        // Again: nothing runs.
        let (o, _, t, _) = bake(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut go);
        assert_eq!(baked(o), want);
        assert_eq!(t.passes, PassCounts { run: 0, reused: 1 });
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
        let mut state = State::new();
        let mut images = Vec::new();
        for gap in [0.02, 0.06, 0.09] {
            let c = compiled(&src(gap));
            let (p, g) = (c.program.unwrap(), c.gpu_program.unwrap());
            let (o, used, _, _) = bake(
                &mut state,
                PreviewBackend::Auto,
                &st(&p),
                &st(&g),
                32,
                &mut go,
            );
            if used == PreviewBackend::Cpu {
                eprintln!("auto_reuses_the_gpu_pipeline: SKIPPED, no GPU");
                return;
            }
            let b = baked(o);
            assert_ne!(images.last(), Some(&b), "gap = {gap}");
            images.push(b);
            let Some(Ok(dev)) = &state.gpu else {
                unreachable!()
            };
            assert_eq!(dev.pipelines_created(), 1, "gap = {gap}");
        }
    }
    /// Generations start at 0: the first job is not taken for cancelled, and
    /// `cancel(g)` stops `g` and nothing after it.
    #[test]
    fn the_first_job_bakes_and_cancel_stops_only_up_to_its_generation() {
        let c = compiled(
            "pass p = fbm(uv) with res=16
out o = p.at(uv * 2)",
        );
        let s = Arc::new(c.staged.unwrap());
        let job = |generation| Job {
            generation,
            program: s.clone(),
            gpu_program: s.clone(),
            size: 8,
            backend: PreviewBackend::Cpu,
            thumbs: None,
        };
        let wait = |p: &Preview| loop {
            if let Some(d) = p.poll() {
                return d;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let p = Preview::spawn(|| {});
        p.submit(job(0));
        let d = wait(&p);
        assert!(matches!(d.outcome, Outcome::Baked(_)), "{:?}", d.outcome);
        p.cancel(1);
        p.submit(job(1));
        let d = wait(&p);
        assert!(matches!(d.outcome, Outcome::Cancelled), "{:?}", d.outcome);
        p.submit(job(2));
        let d = wait(&p);
        assert!(matches!(d.outcome, Outcome::Baked(_)), "{:?}", d.outcome);
    }
}
