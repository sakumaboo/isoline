//! The GPU stage runner with the caller in the loop (docs/design/passes.md,
//! #79): kept pass textures are reused bit for bit, progress is reported per
//! submission, and a bake can stop between submissions. Skipped without a
//! GPU adapter.

use std::sync::OnceLock;

use isoline_core::stages::pass_keys;
use isoline_core::{Progress, StageHooks, Staged};
use isoline_gpu::Gpu;
use isoline_lang::{Options, compile};

/// The process's shared device (docs/design/backends.md), as every test uses.
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| match Gpu::shared() {
        Ok(g) => {
            eprintln!("hooks: using {}", g.adapter_name());
            Some(g.with_passes_per_submission(1))
        }
        Err(e) => {
            eprintln!("hooks: SKIPPED, no GPU adapter: {e}");
            None
        }
    })
    .as_ref()
}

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
    c.gpu_staged.unwrap()
}

const BLUR: &str = "param r = 0.05 in 0.0..0.1
let h = fbm(uv, freq=4)
pass soft = blur(h, r)
out o = soft + 0.1 * h";

#[derive(Default)]
struct Keep {
    keys: Vec<u64>,
    kept: Vec<(u64, wgpu::Texture)>,
    computed: Vec<usize>,
    proceeds: usize,
    stop_at: Option<usize>,
}

impl StageHooks<wgpu::Texture> for Keep {
    fn cached(&mut self, pass: usize) -> Option<wgpu::Texture> {
        let key = self.keys[pass];
        self.kept
            .iter()
            .find(|(k, _)| *k == key)
            .map(|t| t.1.clone())
    }

    fn computed(&mut self, pass: usize, texture: &wgpu::Texture) {
        self.computed.push(pass);
        self.kept.push((self.keys[pass], texture.clone()));
    }

    fn proceed(&mut self, _: Progress<'_>) -> bool {
        self.proceeds += 1;
        self.stop_at != Some(self.proceeds)
    }
}

#[test]
fn kept_textures_are_reused_and_a_bake_stops_between_submissions() {
    let Some(g) = gpu() else { return };
    let s = staged(BLUR, 32);
    let n = s.passes.len();
    let want = g.bake_staged(&s, 32, 32).unwrap();
    let keys = pass_keys(&s, 32, 32);
    let mut hooks = Keep {
        keys: keys.clone(),
        ..Keep::default()
    };
    assert_eq!(
        g.bake_staged_with(&s, 32, 32, &mut hooks).unwrap(),
        Some(want.clone())
    );
    assert_eq!(hooks.computed, (0..n).collect::<Vec<_>>());
    // One submission per pass here, plus the output stage.
    assert_eq!(hooks.proceeds, n + 1);
    hooks.computed.clear();
    assert_eq!(
        g.bake_staged_with(&s, 32, 32, &mut hooks).unwrap(),
        Some(want.clone())
    );
    assert!(hooks.computed.is_empty(), "nothing reruns");
    for stop in 1..=n + 1 {
        let mut hooks = Keep {
            keys: keys.clone(),
            stop_at: Some(stop),
            ..Keep::default()
        };
        assert_eq!(g.bake_staged_with(&s, 32, 32, &mut hooks).unwrap(), None);
        assert_eq!(hooks.computed.len(), stop - 1);
        hooks.stop_at = None;
        hooks.computed.clear();
        let got = g.bake_staged_with(&s, 32, 32, &mut hooks).unwrap();
        assert_eq!(got, Some(want.clone()), "resumed after stopping at {stop}");
        assert_eq!(hooks.computed.len(), n - (stop - 1));
    }
}
