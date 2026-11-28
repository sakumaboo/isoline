//! Where the preview's bake time goes, and the GPU it ran on (#125): the
//! status line's tooltip, `isoline session state`'s `bake` object, the
//! `ISOLINE_PROFILE=1` line per bake, the GPU health line in diagnostics, and
//! the slow-bake hint ([`SlowBakes`], [`slow_hint`]). All pure, from what the preview
//! worker reports ([`preview::Done`]).

use std::time::Duration;

#[cfg(doc)]
use isoline_gpu::BakeTiming;
use isoline_gpu::GpuHealth;
use serde_json::{Value, json};

use crate::commands::PreviewBackend;
use crate::preview::{self, Device, Timing};

/// A bake slower than this counts towards the slow-bake hint.
pub const SLOW: Duration = Duration::from_secs(3);
/// This many slow bakes in a row of one structure show the hint.
pub const SLOW_RUN: u32 = 3;

/// The slow-bake rule (#141): [`SLOW_RUN`] or more GPU bakes in a row, each
/// over [`SLOW`] in all (opening the device, compiling shaders and running
/// them), show the hint ([`slow_hint`]). What it suggests depends on where
/// the time went: a compile-bound bake ([`compile_bound`], #137) points at
/// the slow compile, which a GPU reset does not help; any other suggests a
/// reset, for a device that has turned slow (#125: 40–50 s bakes cured by a
/// relaunch). CPU bakes don't count: a GPU reset does not help them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlowBakes {
    /// Slow bakes in a row.
    run: u32,
}

impl SlowBakes {
    /// Record a finished main bake: on `backend`, taking `elapsed` in all.
    /// Returns the length of the slow run when the hint should show.
    pub fn record(&mut self, backend: PreviewBackend, elapsed: Duration) -> Option<u32> {
        self.run = match (backend == PreviewBackend::Gpu, elapsed > SLOW) {
            (true, true) => self.run + 1,
            // A quick bake, or a CPU one, ends the run.
            _ => 0,
        };
        (self.run >= SLOW_RUN).then_some(self.run)
    }

    /// After a GPU reset or a failed bake: start counting again.
    pub fn clear(&mut self) {
        self.run = 0;
    }
}

/// A GPU bake that spent at least this long compiling pipelines, and at
/// least [`COMPILE_RATIO`] times its GPU time, is compile-bound.
pub const COMPILE_BOUND: Duration = Duration::from_secs(1);
pub const COMPILE_RATIO: u32 = 4;

/// The compile time of a compile-bound bake ([`COMPILE_BOUND`]), or `None`.
/// Its time went into compiling a new program's shaders, once, which a GPU
/// reset does not help (#137); the status line and the tooltip say so
/// instead of suggesting one.
pub fn compile_bound(t: &Timing) -> Option<Duration> {
    let g = t.gpu.as_ref()?;
    (g.compile >= COMPILE_BOUND && g.compile >= g.gpu * COMPILE_RATIO).then_some(g.compile)
}

/// What the status line and tooltip say about a compile-bound bake.
pub fn compile_note(compile: Duration) -> String {
    format!("shader compile took {:.1} s", compile.as_secs_f64())
}

/// What to do about a compile-bound bake: the tooltip's line, and the end of
/// the slow-bake hint.
pub const COMPILE_ADVICE: &str =
    "a heavy input read at many offsets makes a large shader (warning W0010): make it a `pass`";

/// What to do about a slow bake that is not compile-bound.
pub const RESET_ADVICE: &str = "slow or stuck? :gpu-reset opens a new GPU device";

/// The status message of the slow-bake hint, after `run` slow bakes in a
/// row, the last of them timed `t`. It gives the advice the tooltip does
/// for that bake.
pub fn slow_hint(run: u32, t: &Timing) -> String {
    let head = format!(
        "bakes are slow ({:.0} s, {run} in a row)",
        t.elapsed.as_secs_f64()
    );
    match compile_bound(t) {
        Some(c) => format!("{head}: {} · {COMPILE_ADVICE}", compile_note(c)),
        None => format!("{head} · reset the GPU? (:gpu-reset)"),
    }
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e4).round() / 10.0
}

fn fmt(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1e3)
}

/// `ok`, `degraded` or `lost`.
pub fn health_name(h: &GpuHealth) -> &'static str {
    match h {
        GpuHealth::Ok => "ok",
        GpuHealth::Degraded { .. } => "degraded",
        GpuHealth::Lost { .. } => "lost",
    }
}

/// The diagnostics line for a GPU that is not ok, if any.
pub fn health_line(h: &GpuHealth) -> Option<String> {
    match h {
        GpuHealth::Ok => None,
        GpuHealth::Degraded { .. } => Some(format!(
            "gpu: {h} · if previews turn slow or wrong, :gpu-reset"
        )),
        GpuHealth::Lost { .. } => Some(format!(
            "gpu: {h} · the next bake opens a new device (or :gpu-reset now)"
        )),
    }
}

/// The adapter in one line: `NVIDIA GeForce RTX 4060 · Vulkan · discrete`,
/// flagging a software adapter.
pub fn adapter_line(d: &Device) -> String {
    let i = &d.info;
    let mut s = format!("{} · {} · {}", i.adapter, i.backend, i.device_type);
    if i.software {
        s += " · SOFTWARE adapter (CPU emulation, much slower than a GPU)";
    }
    s
}

/// What [`Part::Other`] holds: the rest of the bake, so that the parts
/// always add up to its total.
pub const OTHER: &str = "buffers and textures, encoding, validation, the pass cache";

/// One part of a bake's time ([`parts`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Opening the GPU device (the first GPU bake, and after a reset).
    Open(Duration),
    /// Looking up every stage's pipeline, `compile` of it compiling the
    /// `misses`.
    Pipelines {
        time: Duration,
        hits: u32,
        misses: u32,
        compile: Duration,
    },
    Upload(Duration),
    /// GPU execution, in `submissions`.
    Gpu {
        time: Duration,
        submissions: usize,
    },
    Readback(Duration),
    /// The whole bake on the CPU (or a GPU bake that failed or stopped),
    /// besides opening the device.
    Bake(Duration),
    /// The rest ([`OTHER`]).
    Other(Duration),
}

impl Part {
    pub fn time(&self) -> Duration {
        match *self {
            Part::Open(t)
            | Part::Upload(t)
            | Part::Readback(t)
            | Part::Bake(t)
            | Part::Other(t)
            | Part::Pipelines { time: t, .. }
            | Part::Gpu { time: t, .. } => t,
        }
    }
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Part::Open(t) => write!(f, "opening the GPU device {}", fmt(*t)),
            Part::Pipelines {
                time,
                hits,
                misses,
                compile,
            } => write!(
                f,
                "pipelines {} ({hits} cached, {misses} compiled in {})",
                fmt(*time),
                fmt(*compile)
            ),
            Part::Upload(t) => write!(f, "upload {}", fmt(*t)),
            Part::Gpu { time, submissions } => write!(
                f,
                "GPU {} in {submissions} submission{}",
                fmt(*time),
                if *submissions == 1 { "" } else { "s" }
            ),
            Part::Readback(t) => write!(f, "readback {}", fmt(*t)),
            Part::Bake(t) => write!(f, "bake {}", fmt(*t)),
            Part::Other(t) => write!(f, "other {} ({OTHER})", fmt(*t)),
        }
    }
}

/// Where a bake's [`Timing::elapsed`] went, part by part; the parts add up
/// to it exactly. `None` when there is nothing to break down (a CPU bake
/// that opened no device). [`Part::Other`] is the remainder: inside the GPU
/// bake its buffers and textures, command encoding, validation and the
/// pass cache's lookups; outside it the worker's pass-cache bookkeeping.
pub fn parts(t: &Timing) -> Option<Vec<Part>> {
    let mut v: Vec<Part> = t.open.map(Part::Open).into_iter().collect();
    match &t.gpu {
        Some(g) => {
            v.push(Part::Pipelines {
                time: g.pipeline,
                hits: g.cache_hits,
                misses: g.cache_misses,
                compile: g.compile,
            });
            v.push(Part::Upload(g.upload));
            v.push(Part::Gpu {
                time: g.gpu,
                submissions: g.submissions.len(),
            });
            v.push(Part::Readback(g.readback));
        }
        None if v.is_empty() => return None,
        None => {}
    }
    let sum: Duration = v.iter().map(Part::time).sum();
    let rest = t.elapsed.saturating_sub(sum);
    v.push(if t.gpu.is_some() {
        Part::Other(rest)
    } else {
        Part::Bake(rest)
    });
    Some(v)
}

/// The status line's bake-time tooltip: one part per line, so none wraps.
pub fn tooltip(
    backend: PreviewBackend,
    generation: u64,
    t: &Timing,
    thumbs: Option<Duration>,
    device: Option<&Device>,
) -> String {
    let mut lines = vec![format!(
        "preview bake (generation {generation}) on the {}: {}",
        match backend {
            PreviewBackend::Cpu => "CPU",
            _ => "GPU",
        },
        fmt(t.elapsed)
    )];
    for p in parts(t).into_iter().flatten() {
        lines.push(format!("  {p}"));
    }
    let p = t.passes;
    if p.run + p.reused > 0 {
        lines.push(format!(
            "passes: {} run, {} from the pass cache",
            p.run, p.reused
        ));
    }
    if let Some(th) = thumbs {
        lines.push(format!("thumbnails: {} (after the bake)", fmt(th)));
    }
    if let Some(d) = device {
        lines.push(format!("adapter: {}", adapter_line(d)));
        if !d.info.driver.is_empty() {
            lines.push(format!("driver: {}", d.info.driver));
        }
        lines.push(format!(
            "pipelines cached: {} · health: {} · resets: {}",
            d.cached_pipelines, d.health, d.resets
        ));
    }
    match compile_bound(t) {
        Some(c) => {
            lines.push(format!(
                "{}: a new program's shaders compile once, and a GPU reset does not help",
                compile_note(c)
            ));
            lines.push(COMPILE_ADVICE.into());
        }
        None => lines.push(RESET_ADVICE.into()),
    }
    lines.join(
        "
",
    )
}

/// `timing` in `state`: the GPU bake's parts, plus `open_ms` and `other_ms`
/// as in [`parts`], so `open_ms + pipeline_ms + upload_ms + gpu_ms +
/// readback_ms + other_ms` is the bake's `ms`. `total_ms` is the GPU bake
/// alone ([`BakeTiming::total`]).
fn timing_json(t: &Timing) -> Value {
    let rest = parts(t)
        .and_then(|v| v.last().map(Part::time))
        .unwrap_or_default();
    match &t.gpu {
        Some(g) => json!({
            "total_ms": ms(g.total),
            "open_ms": t.open.map(ms),
            "pipeline_ms": ms(g.pipeline),
            "compile_ms": ms(g.compile),
            "cache_hits": g.cache_hits,
            "cache_misses": g.cache_misses,
            "upload_ms": ms(g.upload),
            "gpu_ms": ms(g.gpu),
            "readback_ms": ms(g.readback),
            "other_ms": ms(rest),
            "submissions": g.submissions.len(),
        }),
        None => match t.open {
            Some(o) => json!({"open_ms": ms(o), "bake_ms": ms(rest)}),
            None => Value::Null,
        },
    }
}

/// The device as `state` reports it.
pub fn device_json(d: &Device) -> Value {
    let i = &d.info;
    let mut v = json!({
        "adapter": i.adapter,
        "backend": i.backend,
        "device_type": i.device_type,
        "driver": i.driver,
        "software": i.software,
        "cached_pipelines": d.cached_pipelines,
        "health": health_name(&d.health),
        "resets": d.resets,
    });
    if !d.health.is_ok() {
        v["health_detail"] = json!(d.health.to_string());
    }
    v
}

/// What `state`'s `bake` object says about the last bake.
pub struct Report<'a> {
    pub backend: PreviewBackend,
    pub generation: u64,
    pub timing: &'a Timing,
    pub thumbs: Option<Duration>,
    pub device: Option<&'a Device>,
    /// The slow-bake hint's run, while it shows.
    pub slow: Option<u32>,
    pub error: Option<&'a str>,
}

/// `isoline session state`'s `bake` object: the tooltip's fields.
pub fn bake_json(r: &Report) -> Value {
    let t = r.timing;
    json!({
        "backend": r.backend.name(),
        "generation": r.generation,
        "ms": ms(t.elapsed),
        "timing": timing_json(t),
        "passes": {"run": t.passes.run, "cached": t.passes.reused},
        "thumbs_ms": r.thumbs.map(ms),
        "gpu": r.device.map(device_json),
        "slow": r.slow,
        "hint": r.slow.map(|n| slow_hint(n, t)),
        "compile": compile_bound(t).map(compile_note),
        "error": r.error,
    })
}

/// The `ISOLINE_PROFILE=1` line of one bake.
pub fn profile_line(d: &preview::Done) -> String {
    let t = &d.timing;
    let mut s = format!(
        "isoline bake: generation {} on {} in {}",
        d.generation,
        d.backend.name(),
        fmt(t.elapsed)
    );
    if t.passes.run + t.passes.reused > 0 {
        s += &format!(" · passes {} run {} cached", t.passes.run, t.passes.reused);
    }
    for p in parts(t).into_iter().flatten() {
        s += &format!(" · {p}");
    }
    if let Some(dev) = &d.device {
        s += &format!(
            " · {} · {} pipelines cached · health {}",
            adapter_line(dev),
            dev.cached_pipelines,
            health_name(&dev.health)
        );
    }
    match &d.outcome {
        preview::Outcome::Baked(_) => {}
        preview::Outcome::Failed(e) => s += &format!(" · failed: {e}"),
        preview::Outcome::Cancelled => s += " · cancelled",
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passcache::PassCounts;
    use isoline_gpu::{BakeTiming, GpuInfo, Submission};

    const GPU: PreviewBackend = PreviewBackend::Gpu;

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// #141: the whole bake counts, compiles included, whatever its
    /// structure.
    #[test]
    fn three_slow_bakes_in_a_row_show_the_hint() {
        let mut s = SlowBakes::default();
        assert_eq!(s.record(GPU, secs(40.0)), None);
        assert_eq!(s.record(GPU, secs(41.0)), None);
        assert_eq!(s.record(GPU, secs(45.0)), Some(3));
        assert_eq!(s.record(GPU, secs(45.0)), Some(4));
        // A quick bake ends it.
        assert_eq!(s.record(GPU, secs(0.2)), None);
        assert_eq!(s.record(GPU, secs(4.0)), None);
        assert_eq!(s.record(GPU, secs(4.0)), None);
        assert_eq!(s.record(GPU, secs(4.0)), Some(3));
        // Exactly 3 s is not slow.
        let mut s = SlowBakes::default();
        for _ in 0..5 {
            assert_eq!(s.record(GPU, SLOW), None);
        }
        // CPU bakes never show it.
        for _ in 0..5 {
            assert_eq!(s.record(PreviewBackend::Cpu, secs(10.0)), None);
        }
        // Nor after a reset, until the run builds up again.
        let mut s = SlowBakes::default();
        for _ in 0..3 {
            s.record(GPU, secs(10.0));
        }
        s.clear();
        assert_eq!(s.record(GPU, secs(10.0)), None);
        // Not compile-bound: a reset.
        let mut t = timing();
        t.elapsed = secs(42.4);
        t.gpu.as_mut().unwrap().gpu = secs(42.0);
        assert_eq!(
            slow_hint(3, &t),
            "bakes are slow (42 s, 3 in a row) · reset the GPU? (:gpu-reset)"
        );
        // Compile-bound (the UX test's 19 s compiles): the compile, as the
        // tooltip says, and no reset.
        let g = t.gpu.as_mut().unwrap();
        g.compile = secs(18.5);
        g.pipeline = secs(18.6);
        g.gpu = secs(0.2);
        t.elapsed = secs(19.0);
        let hint = slow_hint(3, &t);
        assert_eq!(
            hint,
            format!(
                "bakes are slow (19 s, 3 in a row): shader compile took 18.5 s · {COMPILE_ADVICE}"
            )
        );
        let tip = tooltip(GPU, 1, &t, None, None);
        assert!(tip.contains(&compile_note(secs(18.5))), "{tip}");
        assert!(tip.contains(COMPILE_ADVICE), "{tip}");
        assert!(!hint.contains("gpu-reset") && !tip.contains("gpu-reset"));
        let json = bake_json(&Report {
            backend: GPU,
            generation: 1,
            timing: &t,
            thumbs: None,
            device: None,
            slow: Some(3),
            error: None,
        });
        assert_eq!(json["hint"], hint);
    }

    #[test]
    fn a_compile_bound_bake_says_so_instead_of_suggesting_a_reset() {
        let mut t = timing();
        assert_eq!(compile_bound(&t), None);
        let tip = tooltip(GPU, 1, &t, None, None);
        assert!(tip.ends_with(":gpu-reset opens a new GPU device"), "{tip}");
        // #137: 19 s compiling, 0.3 s on the GPU.
        let g = t.gpu.as_mut().unwrap();
        g.compile = secs(19.2);
        g.pipeline = secs(19.3);
        g.gpu = secs(0.3);
        t.elapsed = secs(20.0);
        assert_eq!(compile_bound(&t), Some(secs(19.2)));
        let tip = tooltip(GPU, 1, &t, None, None);
        assert!(tip.contains("shader compile took 19.2 s"), "{tip}");
        assert!(!tip.contains(":gpu-reset"), "{tip}");
        let json = bake_json(&Report {
            backend: GPU,
            generation: 1,
            timing: &t,
            thumbs: None,
            device: None,
            slow: None,
            error: None,
        });
        assert_eq!(json["compile"], "shader compile took 19.2 s");
        // Under a second, or not well above the GPU time: not compile-bound.
        t.gpu.as_mut().unwrap().compile = secs(0.9);
        assert_eq!(compile_bound(&t), None);
        let g = t.gpu.as_mut().unwrap();
        g.compile = secs(2.0);
        g.gpu = secs(1.0);
        assert_eq!(compile_bound(&t), None);
        // CPU bakes never are.
        t.gpu = None;
        assert_eq!(compile_bound(&t), None);
    }

    fn device(software: bool, health: GpuHealth) -> Device {
        Device {
            info: GpuInfo {
                adapter: "Test GPU".into(),
                backend: "Vulkan",
                device_type: if software { "cpu" } else { "discrete" },
                driver: "drv 1.2".into(),
                software,
                shader_compiler: None,
                chosen_by: "default".into(),
            },
            cached_pipelines: 7,
            health,
            resets: 1,
        }
    }

    fn timing() -> Timing {
        let mut g = BakeTiming {
            total: Duration::from_millis(20),
            pipeline: Duration::from_millis(3),
            compile: Duration::from_millis(2),
            cache_hits: 2,
            cache_misses: 1,
            upload: Duration::from_millis(1),
            readback: Duration::from_millis(2),
            ..Default::default()
        };
        g.gpu = Duration::from_millis(10);
        g.submissions.push(isoline_gpu::SubmissionTiming {
            submission: Submission::Band { y0: 0, rows: 8 },
            gpu: g.gpu,
        });
        Timing {
            elapsed: Duration::from_millis(21),
            open: None,
            passes: PassCounts { run: 2, reused: 3 },
            gpu: Some(g),
            same_structure: true,
        }
    }

    #[test]
    fn the_tooltip_breaks_the_bake_down_and_flags_software_adapters() {
        let t = timing();
        let d = device(false, GpuHealth::Ok);
        let tip = tooltip(GPU, 12, &t, Some(Duration::from_millis(5)), Some(&d));
        for want in [
            "preview bake (generation 12) on the GPU: 21.0 ms",
            "pipelines 3.0 ms (2 cached, 1 compiled in 2.0 ms)",
            "
  upload 1.0 ms
  GPU 10.0 ms in 1 submission
  readback 2.0 ms
",
            // The rest of the 21 ms, inside the GPU bake (4 ms) and out (1 ms).
            "
  other 5.0 ms (buffers and textures",
            "passes: 2 run, 3 from the pass cache",
            "thumbnails: 5.0 ms",
            "adapter: Test GPU · Vulkan · discrete",
            "driver: drv 1.2",
            "pipelines cached: 7 · health: ok · resets: 1",
            ":gpu-reset",
        ] {
            assert!(tip.contains(want), "{want:?} in\n{tip}");
        }
        assert!(!tip.contains("SOFTWARE"));
        let sw = device(true, GpuHealth::Ok);
        let tip = tooltip(GPU, 12, &t, None, Some(&sw));
        assert!(tip.contains("cpu · SOFTWARE adapter"), "{tip}");
        assert!(!tip.contains("thumbnails"));
        // A CPU bake: no GPU parts, no adapter.
        let cpu = Timing {
            gpu: None,
            passes: PassCounts::default(),
            ..timing()
        };
        let tip = tooltip(PreviewBackend::Cpu, 3, &cpu, None, None);
        assert_eq!(
            tip,
            "preview bake (generation 3) on the CPU: 21.0 ms\nslow or stuck? :gpu-reset opens a new GPU device"
        );
    }

    #[test]
    fn the_parts_always_add_up_to_the_bake() {
        let total = |t: &Timing| parts(t).unwrap().iter().map(Part::time).sum::<Duration>();
        // The first bake after a reset also opens the device.
        let t = Timing {
            elapsed: Duration::from_millis(102),
            open: Some(Duration::from_millis(54)),
            ..timing()
        };
        let p = parts(&t).unwrap();
        assert_eq!(p[0], Part::Open(Duration::from_millis(54)));
        assert_eq!(p.last(), Some(&Part::Other(Duration::from_millis(32))));
        assert_eq!(total(&t), t.elapsed);
        let tip = tooltip(GPU, 0, &t, None, None);
        assert!(
            tip.contains(
                "
  opening the GPU device 54.0 ms
"
            ),
            "{tip}"
        );
        let v = bake_json(&Report {
            backend: GPU,
            generation: 0,
            timing: &t,
            thumbs: None,
            device: None,
            slow: None,
            error: None,
        });
        let sum: f64 = [
            "open_ms",
            "pipeline_ms",
            "upload_ms",
            "gpu_ms",
            "readback_ms",
            "other_ms",
        ]
        .iter()
        .map(|k| v["timing"][k].as_f64().unwrap())
        .sum();
        assert_eq!(sum, 102.0);
        assert_eq!(total(&timing()), timing().elapsed);
        // No device: a CPU bake has nothing to break down...
        let cpu = Timing {
            gpu: None,
            ..timing()
        };
        assert_eq!(parts(&cpu), None);
        // ...unless it tried to open one first.
        let cpu = Timing {
            open: Some(Duration::from_millis(8)),
            ..cpu
        };
        assert_eq!(
            parts(&cpu).unwrap(),
            vec![
                Part::Open(Duration::from_millis(8)),
                Part::Bake(Duration::from_millis(13))
            ]
        );
        // A clock that disagrees never makes a part negative.
        let odd = Timing {
            elapsed: Duration::from_millis(10),
            ..timing()
        };
        assert_eq!(
            parts(&odd).unwrap().last(),
            Some(&Part::Other(Duration::ZERO))
        );
    }

    #[test]
    fn state_reports_the_same_fields() {
        let t = timing();
        let d = device(
            false,
            GpuHealth::Degraded {
                errors: 2,
                last_error: "oops".into(),
            },
        );
        let v = bake_json(&Report {
            backend: GPU,
            generation: 12,
            timing: &t,
            thumbs: Some(Duration::from_micros(5200)),
            device: Some(&d),
            slow: Some(3),
            error: None,
        });
        assert_eq!(v["backend"], "gpu");
        assert_eq!(v["generation"], 12);
        assert_eq!(v["ms"], 21.0);
        assert_eq!(v["timing"]["cache_hits"], 2);
        assert_eq!(v["timing"]["cache_misses"], 1);
        assert_eq!(v["timing"]["gpu_ms"], 10.0);
        assert_eq!(v["timing"]["other_ms"], 5.0);
        assert_eq!(v["timing"]["total_ms"], 20.0);
        assert_eq!(v["timing"]["open_ms"], Value::Null);
        assert_eq!(v["timing"]["submissions"], 1);
        assert_eq!(v["passes"], json!({"run": 2, "cached": 3}));
        assert_eq!(v["thumbs_ms"], 5.2);
        assert_eq!(v["gpu"]["adapter"], "Test GPU");
        assert_eq!(v["gpu"]["backend"], "Vulkan");
        assert_eq!(v["gpu"]["software"], false);
        assert_eq!(v["gpu"]["cached_pipelines"], 7);
        assert_eq!(v["gpu"]["health"], "degraded");
        assert_eq!(
            v["gpu"]["health_detail"],
            "2 uncaptured GPU errors, last: oops"
        );
        assert_eq!(v["gpu"]["resets"], 1);
        assert_eq!(v["slow"], 3);
        assert_eq!(v["error"], Value::Null);
    }

    #[test]
    fn health_lines_and_the_profile_line() {
        assert_eq!(health_line(&GpuHealth::Ok), None);
        let lost = GpuHealth::Lost {
            reason: "driver or device error".into(),
            last_error: None,
        };
        let l = health_line(&lost).unwrap();
        assert!(
            l.contains("GPU device lost") && l.contains("next bake"),
            "{l}"
        );
        let done = preview::Done {
            generation: 4,
            outcome: preview::Outcome::Failed("boom".into()),
            backend: GPU,
            timing: timing(),
            note: None,
            device: Some(device(false, lost)),
        };
        let line = profile_line(&done);
        for want in [
            "isoline bake: generation 4 on gpu in 21.0 ms",
            "passes 2 run 3 cached",
            "pipelines 3.0 ms (2 cached, 1 compiled in 2.0 ms) · upload 1.0 ms",
            "other 5.0 ms",
            "Test GPU · Vulkan · discrete · 7 pipelines cached · health lost",
            "failed: boom",
        ] {
            assert!(line.contains(want), "{want:?} in {line}");
        }
        assert!(!line.contains('\n'));
    }
}
