//! Background preview baking. The UI thread sends the latest program; the
//! worker always bakes the newest job only (older ones are dropped), so typing
//! never queues up stale work. Node thumbnails (#14) are baked on the same
//! worker right after the main preview, so they never compete with it; while
//! newer work waits they re-bake at most every [`thumbs::THROTTLE`].

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use isoline_core::{Baked, Program};

use crate::commands::PreviewBackend;
use crate::thumbs;

pub struct Job {
    pub generation: u64,
    pub program: Arc<Program>,
    pub size: u32,
    pub backend: PreviewBackend,
    /// The thumbnail program, baked at [`thumbs::SIZE`]² after the main one.
    pub thumbs: Option<Arc<Program>>,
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

/// Bake `program` at `size`² on `backend`, falling back to the CPU. Returns
/// the result, the backend used and a one-off note (GPU adapter or fallback).
fn bake(
    gpu: &mut GpuSlot,
    backend: PreviewBackend,
    program: &Program,
    size: u32,
) -> (Result<Baked, String>, PreviewBackend, Option<String>) {
    let mut note = None;
    match backend {
        PreviewBackend::Cpu => (
            Ok(isoline_cpu::bake(program, size, size)),
            PreviewBackend::Cpu,
            None,
        ),
        PreviewBackend::Gpu => {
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
                    g.bake(program, size, size).map_err(|e| e.to_string()),
                    PreviewBackend::Gpu,
                    note,
                ),
                Err(_) => (
                    Ok(isoline_cpu::bake(program, size, size)),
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
        let (baked, backend, note) = bake(&mut gpu, job.backend, &job.program, job.size);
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
        let Some(program) = &job.thumbs else {
            continue;
        };
        // While newer work waits (a slider drag), keep the main preview first
        // and refresh thumbnails only every THROTTLE.
        next = jobs.try_iter().last();
        if next.is_some() && last_thumbs.is_some_and(|l| l.elapsed() < thumbs::THROTTLE) {
            continue;
        }
        let t = Instant::now();
        let (baked, _, _) = bake(&mut gpu, job.backend, program, thumbs::SIZE);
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
