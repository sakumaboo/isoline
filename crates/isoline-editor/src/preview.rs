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
//! docs/design/compiler.md) only rewrites the uniform buffer and re-dispatches.
//!
//! **Passes** (docs/design/passes.md, #79). A graph with passes bakes through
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
//! [`bake`] is the one place bakes are timed ([`Timing`]); a GPU bake also
//! reports where its time went ([`isoline_gpu::BakeTiming`]) and the device
//! it ran on ([`Device`]).
//!
//! **The GPU** is the process's shared device ([`isoline_gpu::Gpu::shared`],
//! docs/design/backends.md), which `:bake` and File → Export use too.
//!
//! **GPU health and reset** (#125). After each GPU bake the worker reads the
//! device's [`GpuHealth`]. A lost device is replaced before the next main
//! bake (an automatic reset, reported in [`Done::note`]);
//! [`Preview::reset_gpu`] asks for the same thing (`:gpu-reset`, `isoline
//! session gpu-reset`). A reset replaces the shared device and its pipeline
//! cache for everything in the editor, and drops the GPU pass cache (its
//! textures belong to the old device); the CPU pass cache stays.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use isoline_core::{Baked, Pass, PassKind, Staged, Texture};
use isoline_gpu::{BakeTiming, GpuHealth, GpuInfo, wgpu};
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    pub elapsed: Duration,
    /// Opening the GPU device, when this bake did (the first GPU bake, and
    /// the first after a reset): part of [`Self::elapsed`], outside
    /// [`Self::gpu`].
    pub open: Option<Duration>,
    /// Passes computed and passes read from the cache (zero for a graph
    /// without passes).
    pub passes: PassCounts,
    /// Where a GPU bake's time went (`None` on the CPU, or when the GPU
    /// bake failed or was stopped).
    pub gpu: Option<BakeTiming>,
    /// The program has the structure of the previous main bake's: the same
    /// stages, whatever their uniform values (set by the worker on main
    /// bakes, for the slow-bake hint).
    pub same_structure: bool,
}

/// The GPU device a bake ran on, as it was after the bake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub info: GpuInfo,
    /// Compute pipelines in the device's cache.
    pub cached_pipelines: usize,
    pub health: GpuHealth,
    /// Devices dropped and reopened this session (asked for, or after a
    /// loss).
    pub resets: u64,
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
    /// One-off message, e.g. the GPU adapter name, a fallback notice or a
    /// reset.
    pub note: Option<String>,
    /// The GPU device, when the bake ran on one.
    pub device: Option<Device>,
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
    /// A GPU reset asked for and not yet done.
    reset: Arc<AtomicBool>,
}

impl Preview {
    /// Start the worker. `wake` is called after each result (to request a repaint).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Preview {
        let (tx, jobs) = channel::<Job>();
        let (done, rx) = channel::<Done>();
        let (thumbs_done, thumbs) = channel::<ThumbsDone>();
        let (progress_tx, progress) = channel::<Progress>();
        let cancel = Arc::new(AtomicU64::new(0));
        let reset = Arc::new(AtomicBool::new(false));
        let ch = Channels {
            jobs,
            done,
            thumbs: thumbs_done,
            progress: progress_tx,
            cancel: cancel.clone(),
            reset: reset.clone(),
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
            reset,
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

    /// Drop the GPU device, its pipeline cache and the GPU pass cache before
    /// the next main bake, which opens a new device (`:gpu-reset`, #125).
    /// Submit a job to have one.
    pub fn reset_gpu(&self) {
        self.reset.store(true, Ordering::Relaxed);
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
    reset: Arc<AtomicBool>,
}

type GpuSlot = Option<Result<isoline_gpu::Gpu, String>>;

/// What the worker keeps between bakes: the GPU and the pass caches.
struct State {
    /// `None` = not opened yet; `Some(Err)` = unavailable, not tried again
    /// until a reset.
    gpu: GpuSlot,
    /// Reset the device before the next bake ([`State::prepare`]).
    reset_pending: bool,
    cpu_passes: PassCache<Texture>,
    gpu_passes: PassCache<wgpu::Texture>,
    /// GPU resets so far ([`Device::resets`]).
    resets: u64,
    /// Why the GPU was last reset, until a bake reports it.
    reset_why: Option<String>,
}

impl State {
    fn new() -> State {
        State {
            gpu: None,
            reset_pending: false,
            cpu_passes: PassCache::new(passcache::CAP),
            gpu_passes: PassCache::new(passcache::CAP),
            resets: 0,
            reset_why: None,
        }
    }

    /// Before a main bake: when `asked` to or when the device is lost, drop
    /// the pass textures made on it and have the next bake replace it (for
    /// every user of the shared device). A GPU that failed to open is tried
    /// again after a reset; one never opened is left to the next GPU bake.
    fn prepare(&mut self, asked: bool) {
        let lost = match &self.gpu {
            Some(Ok(g)) => match g.health() {
                GpuHealth::Lost { reason, .. } => Some(reason),
                _ => None,
            },
            _ => None,
        };
        let why = match (asked, lost) {
            (true, _) => "as asked".to_string(),
            (false, Some(reason)) => format!("the device was lost: {reason}"),
            (false, None) => return,
        };
        // The textures first: they belong to the old device.
        self.gpu_passes = PassCache::new(passcache::CAP);
        match self.gpu {
            Some(Ok(_)) => self.reset_pending = true,
            _ => self.gpu = None,
        }
        self.resets += 1;
        self.reset_why = Some(why);
    }
}

/// Do two staged programs have the same structure: the same stages,
/// whatever their uniform values ([`isoline_core::Program::same_structure`])?
/// Such programs bake on the same GPU pipelines.
pub fn same_structure(a: &Staged, b: &Staged) -> bool {
    let pass = |p: &Pass, q: &Pass| {
        p.name == q.name
            && p.res == q.res
            && p.addr == q.addr
            && p.channels == q.channels
            && match (&p.kind, &q.kind) {
                (PassKind::Eval(x), PassKind::Eval(y)) => x.same_structure(y),
                (x, y) => x == y,
            }
    };
    a.main.same_structure(&b.main)
        && a.passes.len() == b.passes.len()
        && a.passes.iter().zip(&b.passes).all(|(p, q)| pass(p, q))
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
/// how long it took, a one-off note (GPU adapter, fallback or reset) and the
/// GPU device, as a [`Done`] of generation 0 (the caller sets it). A graph
/// without passes bakes exactly as a single [`isoline_core::Program`].
fn bake(
    state: &mut State,
    backend: PreviewBackend,
    program: &Staged,
    gpu_program: &Staged,
    size: u32,
    control: Control,
) -> Done {
    let t = Instant::now();
    let mut note = None;
    let mut open = None;
    // A reset replaces the device whatever the backend, so `:bake` and
    // export get the new one too.
    if std::mem::take(&mut state.reset_pending)
        && let Some(Ok(g)) = &mut state.gpu
    {
        let o = Instant::now();
        let r = g.reset();
        open = Some(o.elapsed());
        if let Err(e) = r {
            state.gpu = Some(Err(e.to_string()));
        }
    }
    let use_gpu = match backend {
        PreviewBackend::Cpu => false,
        PreviewBackend::Gpu | PreviewBackend::Auto => {
            let g = state.gpu.get_or_insert_with(|| {
                let o = Instant::now();
                let r = isoline_gpu::Gpu::shared().map_err(|e| e.to_string());
                open = Some(o.elapsed());
                r
            });
            g.is_ok()
        }
    };
    // Say which device the preview is on when it changes: on the first GPU
    // bake, and after a reset.
    if open.is_some() || state.reset_why.is_some() {
        let now = match &state.gpu {
            Some(Ok(g)) => Some(format!("gpu: {}", g.adapter_name())),
            Some(Err(e)) => Some(format!("no GPU ({e}); previewing on the CPU")),
            None => None,
        };
        note = match (state.reset_why.take(), now) {
            (Some(w), Some(now)) => Some(format!("GPU reset ({w}) · {now}")),
            // Reset while previewing on the CPU, before any GPU bake.
            (Some(w), None) => Some(format!(
                "GPU reset ({w}); the next GPU preview opens a device"
            )),
            (None, now) => now,
        };
    }
    let (outcome, used, passes, gpu) = if let (true, Some(Ok(g))) = (use_gpu, &state.gpu) {
        let mut hooks = passcache::Hooks::new(
            &mut state.gpu_passes,
            gpu_program,
            (size, size),
            isoline_gpu::budget::texture_bytes,
            &mut *control,
        );
        let (outcome, timing) = match g.bake_staged_with_timed(gpu_program, size, size, &mut hooks)
        {
            Ok(Some((b, t))) => (Outcome::Baked(b), Some(t)),
            Ok(None) => (Outcome::Cancelled, None),
            Err(e) => (Outcome::Failed(e.to_string()), None),
        };
        let counts = hooks.counts(gpu_program);
        (outcome, PreviewBackend::Gpu, counts, timing)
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
        (outcome, PreviewBackend::Cpu, hooks.counts(program), None)
    };
    let device = match (&state.gpu, used) {
        (Some(Ok(g)), PreviewBackend::Gpu) => Some(Device {
            info: g.info(),
            cached_pipelines: g.cached_pipelines(),
            health: g.health(),
            resets: state.resets,
        }),
        _ => None,
    };
    let timing = Timing {
        elapsed: t.elapsed(),
        open,
        passes,
        gpu,
        same_structure: false,
    };
    Done {
        generation: 0,
        outcome,
        backend: used,
        timing,
        note,
        device,
    }
}

fn worker(ch: Channels, wake: impl Fn()) {
    let mut state = State::new();
    // A job taken off the queue while deciding whether to bake thumbnails,
    // or while a bake was running.
    let mut next: Option<Job> = None;
    let mut last_thumbs: Option<Instant> = None;
    // The last main bake's GPU program, for `Timing::same_structure`.
    let mut previous: Option<Arc<Staged>> = None;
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
        state.prepare(ch.reset.swap(false, Ordering::Relaxed));
        let mut msg = bake(
            &mut state,
            job.backend,
            &job.program,
            &job.gpu_program,
            job.size,
            &mut control,
        );
        msg.generation = generation;
        msg.timing.same_structure = previous
            .as_ref()
            .is_some_and(|p| same_structure(p, &job.gpu_program));
        previous = Some(job.gpu_program.clone());
        let cancelled = matches!(msg.outcome, Outcome::Cancelled);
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
        let Done {
            outcome, timing, ..
        } = bake(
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

    /// [`bake`], as a tuple.
    fn run(
        state: &mut State,
        backend: PreviewBackend,
        program: &Staged,
        gpu_program: &Staged,
        size: u32,
        control: Control,
    ) -> (Outcome, PreviewBackend, Timing, Option<String>) {
        let d = bake(state, backend, program, gpu_program, size, control);
        (d.outcome, d.backend, d.timing, d.note)
    }

    /// Programs differing only in uniform values have the same structure;
    /// a structural edit or an added pass does not.
    #[test]
    fn same_structure_ignores_uniform_values() {
        let gpu = |src: &str| compiled(src).gpu_staged.unwrap();
        let a = gpu(
            "param k = 0.2 in 0.0..1.0\npass p = fbm(uv) * k with res=16\nout o = p.at(uv) + k",
        );
        let b = gpu(
            "param k = 0.7 in 0.0..1.0\npass p = fbm(uv) * k with res=16\nout o = p.at(uv) + k",
        );
        assert_ne!(a, b);
        assert!(same_structure(&a, &b));
        let c = gpu(
            "param k = 0.2 in 0.0..1.0\npass p = fbm(uv) * k with res=16\nout o = p.at(uv) - k",
        );
        assert!(!same_structure(&a, &c));
        let d = gpu(
            "param k = 0.2 in 0.0..1.0\npass p = fbm(uv) * k with res=32\nout o = p.at(uv) + k",
        );
        assert!(!same_structure(&a, &d));
        let e = gpu("out o = uv.x");
        assert!(same_structure(&e, &e) && !same_structure(&a, &e));
    }

    /// A reset asked for drops the GPU slot (also a failed one, so it is
    /// tried again) and the GPU pass cache, counts itself, and the next bake
    /// says so; without one, `prepare` changes nothing.
    #[test]
    fn a_reset_drops_the_gpu_and_the_next_bake_reports_it() {
        let (a, b) = pair();
        let mut state = no_gpu();
        state.prepare(false);
        assert!(matches!(state.gpu, Some(Err(_))) && state.resets == 0);
        state.prepare(true);
        assert!(state.gpu.is_none() && state.resets == 1);
        // On the CPU, the note says the GPU reopens later.
        let (_, _, _, note) = run(
            &mut state,
            PreviewBackend::Cpu,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        let note = note.unwrap();
        assert!(note.starts_with("GPU reset (as asked)"), "{note}");
        // Reported once.
        let (_, _, _, note) = run(
            &mut state,
            PreviewBackend::Cpu,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        assert_eq!(note, None);
    }

    /// On a GPU (skipped without one): a lost device is reported in the
    /// bake's health, and the next main bake opens a new device, saying so.
    #[test]
    fn a_lost_gpu_is_reset_before_the_next_bake() {
        let (a, b) = pair();
        // A device of its own: losing the shared one would fail the other
        // tests' bakes.
        let g = match isoline_gpu::Gpu::new() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("a_lost_gpu_is_reset: SKIPPED, no GPU: {e}");
                return;
            }
        };
        let mut state = State {
            gpu: Some(Ok(g)),
            ..State::new()
        };
        let d = bake(
            &mut state,
            PreviewBackend::Auto,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        let dev = d.device.unwrap();
        assert_eq!((dev.health, dev.resets), (GpuHealth::Ok, 0));
        assert!(dev.cached_pipelines >= 1 && d.timing.gpu.is_some());
        // Nothing was opened: the device was there.
        assert_eq!(d.timing.open, None);
        eprintln!(
            "first bake: {:?}",
            crate::bakeinfo::parts(&d.timing).unwrap()
        );
        let Some(Ok(g)) = &state.gpu else {
            unreachable!()
        };
        g.simulate_device_loss();
        let d = bake(
            &mut state,
            PreviewBackend::Auto,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        assert!(matches!(d.outcome, Outcome::Failed(_)), "{:?}", d.outcome);
        assert!(d.device.unwrap().health.is_lost());
        // The same device: nothing opened.
        assert_eq!(d.timing.open, None);
        state.prepare(false);
        assert!(state.reset_pending && state.resets == 1);
        let d = bake(
            &mut state,
            PreviewBackend::Auto,
            &st(&a),
            &st(&b),
            8,
            &mut go,
        );
        assert!(matches!(d.outcome, Outcome::Baked(_)), "{:?}", d.outcome);
        let note = d.note.unwrap();
        assert!(note.starts_with("GPU reset (the device was lost"), "{note}");
        let dev = d.device.unwrap();
        assert_eq!((dev.health, dev.resets), (GpuHealth::Ok, 1));
        assert!(d.timing.open.is_some());
        eprintln!(
            "after the reset: {:?}",
            crate::bakeinfo::parts(&d.timing).unwrap()
        );
    }

    #[test]
    fn the_cpu_bakes_the_canonical_program() {
        let (a, b) = pair();
        let mut state = State::new();
        let (o, used, _, note) = run(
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
            let (o, used, _, _) = run(&mut state, backend, &st(&a), &st(&b), 8, &mut go);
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
        let (o, used, _, note) = run(&mut state, PreviewBackend::Cpu, &s, &g, 8, &mut go);
        assert_eq!(baked(o), want);
        assert_eq!(used, PreviewBackend::Cpu);
        assert!(
            note.is_none() && state.gpu.is_none(),
            "the GPU is never opened"
        );
        for backend in [PreviewBackend::Auto, PreviewBackend::Gpu] {
            let (o, used, _, _) = run(&mut state, backend, &s, &g, 8, &mut go);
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
            let (o, used, _, _) = run(&mut none, backend, &s, &g, 8, &mut go);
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
        let (o, _, t, _) = run(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut stop);
        assert!(matches!(o, Outcome::Cancelled), "{o:?}");
        assert_eq!(seen, vec![(0, 3), (1, 3)]);
        assert_eq!(t.passes, PassCounts { run: 1, reused: 0 });
        // Resumed: the first pass comes from the cache.
        let (o, _, t, _) = run(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut go);
        assert_eq!(baked(o), want);
        assert_eq!(t.passes, PassCounts { run: 2, reused: 1 });
        // Again: nothing runs.
        let (o, _, t, _) = run(&mut state, PreviewBackend::Auto, &s, &g, 16, &mut go);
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
            let (o, used, timing, _) = run(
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
            // The shared device's cache may hold it from another test:
            // after the first bake, at least, nothing is compiled.
            if images.len() > 1 {
                let t = timing.gpu.unwrap();
                assert_eq!(t.cache_misses, 0, "gap = {gap}");
            }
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
