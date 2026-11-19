//! Background preview baking. The UI thread sends the latest program; the
//! worker always bakes the newest job only (older ones are dropped), so typing
//! never queues up stale work.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use isoline_core::{Baked, Program};

use crate::commands::PreviewBackend;

pub struct Job {
    pub generation: u64,
    pub program: Arc<Program>,
    pub size: u32,
    pub backend: PreviewBackend,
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
}

impl Preview {
    /// Start the worker. `wake` is called after each result (to request a repaint).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Preview {
        let (tx, jobs) = channel::<Job>();
        let (done, rx) = channel::<Done>();
        std::thread::Builder::new()
            .name("isoline-preview".into())
            .spawn(move || worker(jobs, done, wake))
            .expect("spawn preview thread");
        Preview { tx, rx }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// The newest finished result, if any arrived since the last call.
    pub fn poll(&self) -> Option<Done> {
        self.rx.try_iter().last()
    }
}

fn worker(jobs: Receiver<Job>, done: Sender<Done>, wake: impl Fn()) {
    // `None` = not tried yet; `Some(Err)` = unavailable, don't retry.
    let mut gpu: Option<Result<isoline_gpu::Gpu, String>> = None;
    while let Ok(mut job) = jobs.recv() {
        // Skip to the newest job.
        while let Ok(newer) = jobs.try_recv() {
            job = newer;
        }
        let mut note = None;
        let t = Instant::now();
        let (baked, backend) = match job.backend {
            PreviewBackend::Cpu => (
                Ok(isoline_cpu::bake(&job.program, job.size, job.size)),
                PreviewBackend::Cpu,
            ),
            PreviewBackend::Gpu => {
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
                        g.bake(&job.program, job.size, job.size)
                            .map_err(|e| e.to_string()),
                        PreviewBackend::Gpu,
                    ),
                    Err(_) => (
                        Ok(isoline_cpu::bake(&job.program, job.size, job.size)),
                        PreviewBackend::Cpu,
                    ),
                }
            }
        };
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
    }
}
