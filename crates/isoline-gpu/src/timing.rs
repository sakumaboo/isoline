//! Where a bake's time goes ([`BakeTiming`], issue #125).
//!
//! Every part is wall-clock time on the calling thread, measured around
//! disjoint stretches of the bake, so the parts never add up to more than
//! [`BakeTiming::total`]; the rest ([`BakeTiming::other`]) is validation,
//! the budget check, allocation and command encoding.

use std::fmt;
use std::ops::Range;
use std::time::Duration;

/// One GPU submission of a bake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submission {
    /// The passes with these indices (into `Staged::passes`), recorded into
    /// one submission (docs/design/passes.md).
    Passes(Range<usize>),
    /// A band of the main stage: `rows` rows from row `y0`.
    Band { y0: u32, rows: u32 },
}

/// How long one submission took on the GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionTiming {
    pub submission: Submission,
    /// From `submit` until the GPU finished it.
    pub gpu: Duration,
}

/// The time a bake took, by part. Returned by [`crate::Gpu::bake_timed`] and
/// [`crate::Gpu::bake_staged_timed`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BakeTiming {
    /// The whole bake, from the call to its return.
    pub total: Duration,
    /// Looking up every stage's pipeline in the cache, including compiling
    /// it on a miss.
    pub pipeline: Duration,
    /// The part of [`Self::pipeline`] spent compiling the misses.
    pub compile: Duration,
    /// Stages whose pipeline was already cached.
    pub cache_hits: u32,
    /// Stages whose pipeline was compiled by this bake.
    pub cache_misses: u32,
    /// Writing uniforms, kernel weights and image textures to the queue.
    /// (wgpu stages these writes; the copy to the GPU itself runs with the
    /// next submission and counts in [`Self::gpu`].)
    pub upload: Duration,
    /// Submit to done, over every submission ([`Self::submissions`]).
    pub gpu: Duration,
    /// Mapping each band's staging buffer and copying it out.
    pub readback: Duration,
    /// Each submission in order: the pass submissions, then the main stage's
    /// bands.
    pub submissions: Vec<SubmissionTiming>,
}

impl BakeTiming {
    pub(crate) fn add_submission(&mut self, submission: Submission, gpu: Duration) {
        self.gpu += gpu;
        self.submissions.push(SubmissionTiming { submission, gpu });
    }

    /// The sum of the measured parts (pipeline, upload, GPU, readback).
    pub fn parts(&self) -> Duration {
        self.pipeline + self.upload + self.gpu + self.readback
    }

    /// The rest of [`Self::total`]: validation, allocation, encoding.
    pub fn other(&self) -> Duration {
        self.total.saturating_sub(self.parts())
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1e3)
}

impl fmt::Display for BakeTiming {
    /// e.g. `total 12.3 ms: pipeline 0.9 ms (2 hits, 1 miss, compile 0.8 ms),
    /// upload 0.1 ms, GPU 9.6 ms in 3 submissions, readback 1.2 ms, other 0.5 ms`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plural =
            |n: u32, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        write!(
            f,
            "total {}: pipeline {} ({}, {}, compile {}), upload {}, GPU {} in {}, readback {}, other {}",
            ms(self.total),
            ms(self.pipeline),
            plural(self.cache_hits, "hit", "hits"),
            plural(self.cache_misses, "miss", "misses"),
            ms(self.compile),
            ms(self.upload),
            ms(self.gpu),
            plural(self.submissions.len() as u32, "submission", "submissions"),
            ms(self.readback),
            ms(self.other()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_other() {
        let mut t = BakeTiming {
            total: Duration::from_millis(20),
            pipeline: Duration::from_millis(3),
            compile: Duration::from_millis(2),
            cache_hits: 1,
            cache_misses: 1,
            upload: Duration::from_millis(1),
            readback: Duration::from_millis(2),
            ..Default::default()
        };
        t.add_submission(
            Submission::Band { y0: 0, rows: 8 },
            Duration::from_millis(10),
        );
        assert_eq!(t.gpu, Duration::from_millis(10));
        assert_eq!(t.parts(), Duration::from_millis(16));
        assert_eq!(t.other(), Duration::from_millis(4));
        assert_eq!(
            t.to_string(),
            "total 20.0 ms: pipeline 3.0 ms (1 hit, 1 miss, compile 2.0 ms), upload 1.0 ms, \
             GPU 10.0 ms in 1 submission, readback 2.0 ms, other 4.0 ms"
        );
    }
}
