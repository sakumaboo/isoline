//! The CPU stage runner with the caller in the loop (docs/design/passes.md,
//! #79): kept passes are reused bit for bit, progress is reported per pass,
//! and a bake can stop between passes.

use isoline_core::stages::pass_keys;
use isoline_core::{Progress, StageHooks, Staged, Texture};
use isoline_lang::{Options, compile};

fn staged(src: &str, size: u32) -> Staged {
    let c = compile(
        src,
        &Options {
            width: size,
            height: size,
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    c.staged.unwrap()
}

const BLUR: &str = "let h = fbm(uv, freq=4)
pass soft = blur(h, 0.05)
out o = soft + 0.1 * h";

/// Keeps every computed pass by key, and records what happened.
#[derive(Default)]
struct Keep {
    keys: Vec<u64>,
    kept: Vec<(u64, Texture)>,
    computed: Vec<usize>,
    progress: Vec<(usize, usize, Option<String>)>,
    /// Stop when asked to proceed for the `n`th time.
    stop_at: Option<usize>,
}

impl StageHooks<Texture> for Keep {
    fn cached(&mut self, pass: usize) -> Option<Texture> {
        let key = self.keys[pass];
        self.kept
            .iter()
            .find(|(k, _)| *k == key)
            .map(|t| t.1.clone())
    }

    fn computed(&mut self, pass: usize, texture: &Texture) {
        self.computed.push(pass);
        self.kept.push((self.keys[pass], texture.clone()));
    }

    fn proceed(&mut self, p: Progress<'_>) -> bool {
        self.progress
            .push((p.done, p.total, p.next.map(str::to_string)));
        self.stop_at != Some(self.progress.len())
    }
}

#[test]
fn kept_passes_are_reused_bit_for_bit() {
    let s = staged(BLUR, 32);
    let want = isoline_cpu::bake_staged(&s, 32, 32);
    let mut hooks = Keep {
        keys: pass_keys(&s, 32, 32),
        ..Keep::default()
    };
    let first = isoline_cpu::bake_staged_with(&s, 32, 32, &mut hooks).unwrap();
    assert_eq!(first, want);
    let n = s.passes.len();
    assert_eq!(hooks.computed, (0..n).collect::<Vec<_>>());
    // One report before each pass and one before the output stage.
    assert_eq!(hooks.progress.len(), n + 1);
    assert_eq!(hooks.progress[0], (0, n, Some(s.passes[0].name.clone())));
    assert_eq!(hooks.progress[n], (n, n, None));
    // Again: nothing runs, and the image is the same.
    hooks.computed.clear();
    hooks.progress.clear();
    let again = isoline_cpu::bake_staged_with(&s, 32, 32, &mut hooks).unwrap();
    assert_eq!(again, want);
    assert!(hooks.computed.is_empty());
    assert_eq!(hooks.progress, vec![(0, 0, None)]);
}

/// A change that only reaches the output stage reruns no pass; one that
/// reaches the blur reruns the blurs but not their source.
#[test]
fn edits_rerun_only_the_passes_they_reach() {
    let mut hooks = Keep::default();
    let bake = |src: &str, hooks: &mut Keep| {
        let s = staged(src, 32);
        hooks.keys = pass_keys(&s, 32, 32);
        hooks.computed.clear();
        let got = isoline_cpu::bake_staged_with(&s, 32, 32, hooks).unwrap();
        assert_eq!(got, isoline_cpu::bake_staged(&s, 32, 32), "{src}");
        hooks
            .computed
            .iter()
            .map(|&k| s.passes[k].name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(bake(BLUR, &mut hooks).len(), 3);
    let out_only = BLUR.replace("0.1 * h", "0.3 * h");
    assert!(bake(&out_only, &mut hooks).is_empty());
    let radius = BLUR.replace("0.05", "0.08");
    let rerun = bake(&radius, &mut hooks);
    assert_eq!(rerun.len(), 2, "{rerun:?}");
}

#[test]
fn a_bake_stops_between_passes() {
    let s = staged(BLUR, 32);
    let n = s.passes.len();
    for stop in 1..=n + 1 {
        let mut hooks = Keep {
            keys: pass_keys(&s, 32, 32),
            stop_at: Some(stop),
            ..Keep::default()
        };
        assert!(isoline_cpu::bake_staged_with(&s, 32, 32, &mut hooks).is_none());
        // The passes before the stop were computed and handed over.
        assert_eq!(hooks.computed.len(), stop - 1);
        // So the next bake resumes from them.
        hooks.stop_at = None;
        hooks.computed.clear();
        let got = isoline_cpu::bake_staged_with(&s, 32, 32, &mut hooks).unwrap();
        assert_eq!(got, isoline_cpu::bake_staged(&s, 32, 32));
        assert_eq!(hooks.computed.len(), n - (stop - 1));
    }
}
