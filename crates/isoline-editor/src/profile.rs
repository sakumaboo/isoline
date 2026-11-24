//! Frame timing behind `ISOLINE_PROFILE=1` (#41; the same switch logs one
//! line per preview bake, #125, see `crate::bakeinfo`). Once a second while frames
//! are drawn, one line goes to stderr: the frame count, and the mean and
//! worst time of `App::ui` and of eframe's whole CPU frame (`ui` plus
//! tessellation and painting, as `IntegrationInfo::cpu_usage` reports it for
//! the frame before). An idle editor draws no frames, so prints nothing; a
//! line after a quiet spell covers the whole spell.

use std::time::{Duration, Instant};

/// Running totals for one reporting window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub frames: u32,
    pub ui_sum: Duration,
    pub ui_max: Duration,
    pub cpu_sum: Duration,
    pub cpu_max: Duration,
    pub cpu_frames: u32,
}

impl Stats {
    pub fn add(&mut self, ui: Duration, cpu: Option<f32>) {
        self.frames += 1;
        self.ui_sum += ui;
        self.ui_max = self.ui_max.max(ui);
        if let Some(c) = cpu {
            let c = Duration::from_secs_f32(c.max(0.0));
            self.cpu_frames += 1;
            self.cpu_sum += c;
            self.cpu_max = self.cpu_max.max(c);
        }
    }

    /// The report line for a window of `span`.
    pub fn line(&self, span: Duration) -> String {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let mean = |sum: Duration, n: u32| if n == 0 { 0.0 } else { ms(sum) / n as f64 };
        format!(
            "isoline profile: {} frames in {:.2}s · ui mean {:.2} ms max {:.2} ms · cpu frame mean {:.2} ms max {:.2} ms",
            self.frames,
            span.as_secs_f64(),
            mean(self.ui_sum, self.frames),
            ms(self.ui_max),
            mean(self.cpu_sum, self.cpu_frames),
            ms(self.cpu_max),
        )
    }
}

pub struct Profile {
    on: bool,
    start: Instant,
    since: Instant,
    stats: Stats,
}

impl Profile {
    pub fn from_env() -> Profile {
        Profile {
            on: std::env::var("ISOLINE_PROFILE").is_ok_and(|v| v == "1"),
            start: Instant::now(),
            since: Instant::now(),
            stats: Stats::default(),
        }
    }

    pub fn off() -> Profile {
        Profile {
            on: false,
            start: Instant::now(),
            since: Instant::now(),
            stats: Stats::default(),
        }
    }

    /// Whether `ISOLINE_PROFILE=1` is set (also logs one line per preview
    /// bake, #125).
    pub fn on(&self) -> bool {
        self.on
    }

    /// Time `f` as one frame's `ui`; `cpu` is the frame before's CPU time.
    pub fn frame<T>(&mut self, cpu: Option<f32>, f: impl FnOnce() -> T) -> T {
        if !self.on {
            return f();
        }
        let start = Instant::now();
        let r = f();
        self.stats.add(start.elapsed(), cpu);
        let span = self.since.elapsed();
        if span >= Duration::from_secs(1) {
            let t = self.start.elapsed().as_secs_f64();
            eprintln!("t={t:.1}s {}", self.stats.line(span));
            self.stats = Stats::default();
            self.since = Instant::now();
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_keep_means_and_worst_frames() {
        let mut s = Stats::default();
        s.add(Duration::from_millis(2), Some(0.004));
        s.add(Duration::from_millis(6), None);
        assert_eq!(s.frames, 2);
        assert_eq!(s.ui_max, Duration::from_millis(6));
        assert_eq!(s.cpu_frames, 1);
        let line = s.line(Duration::from_secs(1));
        assert!(line.contains("2 frames"), "{line}");
        assert!(line.contains("ui mean 4.00 ms max 6.00 ms"), "{line}");
        assert!(line.contains("cpu frame mean 4.00 ms"), "{line}");
    }
}
