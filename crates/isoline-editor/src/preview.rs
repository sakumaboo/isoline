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
//! **Compiling in the background** (#138). Before a GPU bake the worker
//! asks whether its pipelines are cached ([`isoline_gpu::Gpu::needs_compile`]).
//! When one is not, a side thread compiles them
//! ([`isoline_gpu::Gpu::compile_staged`]) while the worker holds the job and
//! the preview keeps its last image, with "compiling… n s"
//! ([`Preview::poll_compile`]). A newer job takes the held one's place: if
//! its pipelines are cached it bakes at once (the compile goes on and only
//! fills the cache); if not, it waits for the compile in flight, and its own
//! starts next. Only one compile runs at a time, and only the newest job's
//! is ever started: a driver compile cannot be interrupted, so stale
//! structures are never queued behind it. Most edits never compile: a
//! literal or non-structural param edit only rewrites uniforms
//! (docs/design/compiler.md). Thumbnails compile the same way, without the
//! indicator.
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
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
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
    /// The preview's `(W, H)`, not always square (#148).
    pub size: (u32, u32),
    pub backend: PreviewBackend,
    /// The thumbnail programs, baked at [`thumbs::size_for`] the preview's
    /// size after the main one.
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
    compile: Receiver<Option<CompileWait>>,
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
        let (compile_tx, compile) = channel::<Option<CompileWait>>();
        let cancel = Arc::new(AtomicU64::new(0));
        let reset = Arc::new(AtomicBool::new(false));
        let ch = Channels {
            jobs,
            done,
            thumbs: thumbs_done,
            progress: progress_tx,
            compile: compile_tx,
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
            compile,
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

    /// The newest change of the compile wait, if any arrived since the last
    /// call: `Some(Some(w))` when the preview's newest job started waiting
    /// for a pipeline compile, `Some(None)` when it stopped (baked, failed,
    /// or replaced by a job that needs none).
    pub fn poll_compile(&self) -> Option<Option<CompileWait>> {
        self.compile.try_iter().last()
    }
}

/// The preview's newest job waits for its GPU pipelines to compile
/// ([`Preview::poll_compile`], #138).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompileWait {
    pub generation: u64,
    pub since: Instant,
}

struct Channels {
    jobs: Receiver<Job>,
    done: Sender<Done>,
    thumbs: Sender<ThumbsDone>,
    progress: Sender<Progress>,
    compile: Sender<Option<CompileWait>>,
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
    /// Opening (or resetting) the device took this long, and ended then;
    /// the next bake reports it ([`Timing::open`]).
    opened: Option<(Duration, Instant)>,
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
            opened: None,
        }
    }

    /// The GPU to bake on with `backend`: replaced first when a reset is
    /// pending, opened on first use (both timed for the next bake's
    /// [`Timing::open`]). `None` on the CPU backend or without a GPU.
    fn gpu_for(&mut self, backend: PreviewBackend) -> Option<isoline_gpu::Gpu> {
        // A reset replaces the device whatever the backend, so `:bake` and
        // export get the new one too.
        if std::mem::take(&mut self.reset_pending)
            && let Some(Ok(g)) = &mut self.gpu
        {
            let o = Instant::now();
            let r = g.reset();
            self.opened = Some((o.elapsed(), Instant::now()));
            if let Err(e) = r {
                self.gpu = Some(Err(e.to_string()));
            }
        }
        if backend == PreviewBackend::Cpu {
            return None;
        }
        let g = self.gpu.get_or_insert_with(|| {
            let o = Instant::now();
            let r = isoline_gpu::Gpu::shared().map_err(|e| e.to_string());
            self.opened = Some((o.elapsed(), Instant::now()));
            r
        });
        g.as_ref().ok().cloned()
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

/// Bake at `size` (W, H) on `backend`: `program` on the CPU, `gpu_program` on the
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
    (w, h): (u32, u32),
    control: Control,
) -> Done {
    let t = Instant::now();
    let mut note = None;
    let use_gpu = state.gpu_for(backend).is_some();
    // Opened by this bake, or for it just before (the worker's compile
    // check): either way part of its time.
    let (open, before) = match state.opened.take() {
        Some((d, end)) if end < t => (Some(d), d),
        Some((d, _)) => (Some(d), Duration::ZERO),
        None => (None, Duration::ZERO),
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
            (w, h),
            isoline_gpu::budget::texture_bytes,
            &mut *control,
        );
        let (outcome, timing) = match g.bake_staged_with_timed(gpu_program, w, h, &mut hooks) {
            Ok(Some((b, t))) => (Outcome::Baked(b), Some(t)),
            Ok(None) => (Outcome::Cancelled, None),
            Err(e) => (Outcome::Failed(e.to_string()), None),
        };
        let counts = hooks.counts(gpu_program);
        (outcome, PreviewBackend::Gpu, counts, timing)
    } else {
        let mut hooks =
            passcache::Hooks::new(&mut state.cpu_passes, program, (w, h), cpu_bytes, control);
        let outcome = match isoline_cpu::bake_staged_with(program, w, h, &mut hooks) {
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
        elapsed: t.elapsed() + before,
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

/// How often the worker looks for new jobs while a compile runs.
const COMPILE_POLL: Duration = Duration::from_millis(15);

/// A pipeline compile running on its side thread
/// ([`isoline_gpu::Gpu::compile_staged`]).
struct InFlight {
    /// The program whose pipelines it compiles.
    program: Arc<Staged>,
    started: Instant,
    done: Receiver<Result<BakeTiming, String>>,
}

impl InFlight {
    fn start(gpu: isoline_gpu::Gpu, program: Arc<Staged>) -> InFlight {
        let (tx, done) = channel();
        let p = program.clone();
        std::thread::Builder::new()
            .name("isoline-compile".into())
            .spawn(move || {
                let _ = tx.send(gpu.compile_staged(&p).map_err(|e| e.to_string()));
            })
            .expect("spawn compile thread");
        InFlight {
            program,
            started: Instant::now(),
            done,
        }
    }
}

/// A finished compile, until the first bake of its structure reports it
/// (so that bake's timing shows the compile it waited for).
struct Compiled {
    program: Arc<Staged>,
    timing: BakeTiming,
}

/// Add a background compile's lookups to the bake that waited for it.
fn add_compile(timing: &mut Timing, c: &BakeTiming) {
    timing.elapsed += c.total;
    if let Some(g) = &mut timing.gpu {
        g.total += c.total;
        g.pipeline += c.pipeline;
        g.compile += c.compile;
        g.cache_hits = g.cache_hits.saturating_sub(c.cache_misses);
        g.cache_misses += c.cache_misses;
    }
}

/// The thumbnails of a main bake, until they are baked: its generation,
/// backend and programs.
/// The thumbnails to bake next: generation, backend, program and size.
type ThumbsDue = Option<(u64, PreviewBackend, Arc<Extra>, (u32, u32))>;

fn worker(ch: Channels, wake: impl Fn()) {
    let mut state = State::new();
    // The newest main job not baked yet: just taken, or held while its
    // pipelines compile.
    let mut job: Option<Job> = None;
    // A job taken off the queue during a bake.
    let mut next: Option<Job> = None;
    let mut thumbs_due: ThumbsDue = None;
    let mut last_thumbs: Option<Instant> = None;
    // The last main bake's GPU program, for `Timing::same_structure`.
    let mut previous: Option<Arc<Staged>> = None;
    let mut inflight: Option<InFlight> = None;
    let mut compiled: Option<Compiled> = None;
    // What the UI was last told about the compile wait.
    let mut told: Option<CompileWait> = None;
    let tell = |w: Option<CompileWait>, told: &mut Option<CompileWait>| {
        if w != *told {
            *told = w;
            let _ = ch.compile.send(w);
            wake();
        }
    };
    loop {
        // Wait for work: a job, or the compile in flight to end.
        let idle = job.is_none() && next.is_none() && thumbs_due.is_none();
        if idle && inflight.is_none() {
            match ch.jobs.recv() {
                Ok(j) => next = Some(j),
                Err(_) => return,
            }
        } else if inflight.is_some() && next.is_none() {
            match ch.jobs.recv_timeout(COMPILE_POLL) {
                Ok(j) => next = Some(j),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        // Skip to the newest job; it replaces a held one.
        if let Some(newer) = ch.jobs.try_iter().last() {
            next = Some(newer);
        }
        if let Some(j) = next.take() {
            job = Some(j);
        }
        // Did the compile in flight end?
        let ended = inflight.as_ref().and_then(|f| f.done.try_recv().ok());
        if let Some(r) = ended {
            let f = inflight.take().expect("a compile in flight");
            match r {
                Ok(timing) => {
                    compiled = Some(Compiled {
                        program: f.program,
                        timing,
                    })
                }
                // The job that waited for it fails as its bake would.
                Err(e) => {
                    if let Some(j) = job.take_if(|j| same_structure(&j.gpu_program, &f.program)) {
                        tell(None, &mut told);
                        let timing = Timing {
                            elapsed: f.started.elapsed(),
                            ..Timing::default()
                        };
                        if !report(&ch, &wake, j.generation, Outcome::Failed(e), timing) {
                            return;
                        }
                    }
                }
            }
        }
        // The user stopped the held job (:cancel).
        if let Some(j) = job.take_if(|j| ch.cancel.load(Ordering::Relaxed) > j.generation) {
            tell(None, &mut told);
            if !report(
                &ch,
                &wake,
                j.generation,
                Outcome::Cancelled,
                Timing::default(),
            ) {
                return;
            }
            continue;
        }
        if let Some(j) = job.take() {
            state.prepare(ch.reset.swap(false, Ordering::Relaxed));
            // Its pipelines first, off this thread, when they are not cached.
            if let Some(g) = state.gpu_for(j.backend)
                && g.needs_compile(&j.gpu_program)
            {
                // A job that replaces a waiting one goes on waiting from
                // when the wait began.
                let since = told.map_or_else(Instant::now, |w| w.since);
                if inflight.is_none() {
                    inflight = Some(InFlight::start(g, j.gpu_program.clone()));
                }
                let wait = CompileWait {
                    generation: j.generation,
                    since,
                };
                tell(Some(wait), &mut told);
                job = Some(j);
                // Meanwhile, the last bake's thumbnails (below).
            } else {
                tell(None, &mut told);
                if !bake_main(
                    &ch,
                    &wake,
                    &mut state,
                    j,
                    &mut next,
                    &mut previous,
                    &mut compiled,
                    &mut thumbs_due,
                ) {
                    return;
                }
                // While newer work waits (a slider drag), keep the main
                // preview first and refresh thumbnails only every THROTTLE.
                if let Some(newer) = ch.jobs.try_iter().last() {
                    next = Some(newer);
                }
                if next.is_some() && last_thumbs.is_some_and(|l| l.elapsed() < thumbs::THROTTLE) {
                    thumbs_due = None;
                }
                continue;
            }
        }
        let Some((generation, backend, extra, size)) = thumbs_due.take() else {
            continue;
        };
        // Thumbnail pipelines compile in the background too (one compile
        // at a time; the main job's comes first).
        if let Some(g) = state.gpu_for(backend)
            && g.needs_compile(&extra.gpu_program)
        {
            if inflight.is_none() {
                inflight = Some(InFlight::start(g, Arc::new(extra.gpu_program.clone())));
            }
            thumbs_due = Some((generation, backend, extra, size));
            continue;
        }
        // Thumbnails read the passes the preview kept; a newer job or the
        // user stops them.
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
            backend,
            &extra.program,
            &extra.gpu_program,
            size,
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

/// Report a main job that ended without a bake (a failed compile, a
/// cancel). Returns `false` when the editor is gone.
fn report(
    ch: &Channels,
    wake: &impl Fn(),
    generation: u64,
    outcome: Outcome,
    timing: Timing,
) -> bool {
    let msg = Done {
        generation,
        outcome,
        backend: PreviewBackend::Gpu,
        timing,
        note: None,
        device: None,
    };
    if ch.done.send(msg).is_err() {
        return false;
    }
    wake();
    true
}

/// Bake main job `job` and report it; its thumbnails become due. Returns
/// `false` when the editor is gone.
#[allow(clippy::too_many_arguments)]
fn bake_main(
    ch: &Channels,
    wake: &impl Fn(),
    state: &mut State,
    job: Job,
    next: &mut Option<Job>,
    previous: &mut Option<Arc<Staged>>,
    compiled: &mut Option<Compiled>,
    thumbs_due: &mut ThumbsDue,
) -> bool {
    let generation = job.generation;
    // A newer job, or the user, stops the bake between passes.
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
        if let Some(newer) = ch.jobs.try_iter().last() {
            *next = Some(newer);
        }
        next.is_none() && ch.cancel.load(Ordering::Relaxed) <= generation
    };
    let mut msg = bake(
        state,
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
    // The compile this structure waited for counts in its first bake.
    if msg.backend == PreviewBackend::Gpu
        && let Some(c) = compiled.take_if(|c| same_structure(&c.program, &job.gpu_program))
    {
        add_compile(&mut msg.timing, &c.timing);
    }
    *previous = Some(job.gpu_program.clone());
    let cancelled = matches!(msg.outcome, Outcome::Cancelled);
    if ch.done.send(msg).is_err() {
        return false;
    }
    wake();
    *thumbs_due = match (&job.thumbs, cancelled) {
        (Some(extra), false) => Some((
            generation,
            job.backend,
            extra.clone(),
            thumbs::size_for(job.size),
        )),
        _ => None,
    };
    true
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
        let d = bake(state, backend, program, gpu_program, (size, size), control);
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
            (8, 8),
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
            (8, 8),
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
            (8, 8),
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
            size: (8, 8),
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

    /// A graph of its own per run (the seed is structural, so the driver's
    /// shader cache has never seen it), heavy enough to take a while to
    /// compile, with `k` as a scrubbable literal.
    fn heavy(seed: u64, k: f64) -> Job {
        let src = format!(
            "let h = fbm(uv, freq=6, octaves=7, basis=worley, seed={seed}) * {k:?}
             out a = h + fbm(uv, freq=9, octaves=6, seed={seed}) * 0.3
             out n = normal_from_height(h, strength=3.0)"
        );
        let c = compiled(&src);
        Job {
            generation: 0,
            program: Arc::new(c.staged.unwrap()),
            gpu_program: Arc::new(c.gpu_staged.unwrap()),
            size: (32, 32),
            backend: PreviewBackend::Gpu,
            thumbs: None,
        }
    }

    /// On a GPU (skipped without one): a job whose pipeline is not cached
    /// waits for a background compile, said so through `poll_compile`, and
    /// its bake reports the compile; a newer job with a cached pipeline
    /// bakes without waiting for it; a literal edit compiles nothing (#138).
    #[test]
    fn a_new_pipeline_compiles_in_the_background() {
        if isoline_gpu::Gpu::shared().is_err() {
            eprintln!("a_new_pipeline_compiles_in_the_background: SKIPPED, no GPU");
            return;
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos() as u64
            % 1_000_000
            + 1000;
        let at = |generation, mut j: Job| {
            j.generation = generation;
            j
        };
        let p = Preview::spawn(|| {});
        let wait = |p: &Preview| loop {
            if let Some(d) = p.poll() {
                return d;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        // A new structure: the worker holds it and says it is compiling.
        p.submit(at(0, heavy(seed, 0.5)));
        let w = loop {
            if let Some(Some(w)) = p.poll_compile() {
                break w;
            }
            assert!(p.poll().is_none(), "baked before compiling");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(w.generation, 0);
        let d = wait(&p);
        assert_eq!(d.generation, 0);
        let t = d.timing.gpu.expect("a GPU bake");
        assert!(t.cache_misses >= 1 && t.compile > Duration::ZERO, "{t}");
        assert_eq!(p.poll_compile(), Some(None), "the wait ended");
        // A new literal value: the same pipeline, no wait.
        p.submit(at(1, heavy(seed, 0.75)));
        let d = wait(&p);
        assert_eq!(d.generation, 1);
        assert_eq!(d.timing.gpu.unwrap().cache_misses, 0);
        assert_eq!(p.poll_compile(), None, "never waited");
        // A structural edit starts a compile; the edit after it (back to
        // a cached structure) supersedes it and bakes at once.
        p.submit(at(2, heavy(seed + 1, 0.75)));
        while p.poll_compile().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        p.submit(at(3, heavy(seed, 0.6)));
        let d = wait(&p);
        assert_eq!(d.generation, 3, "the held job was superseded");
        assert_eq!(d.timing.gpu.unwrap().cache_misses, 0);
        assert_eq!(p.poll_compile(), Some(None));
    }
}
