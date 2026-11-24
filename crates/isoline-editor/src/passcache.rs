//! The editor's pass cache (docs/design/passes.md, #79): the results of
//! passes from earlier bakes, so an edit re-runs only the passes it reaches.
//!
//! - **Keys** are [`isoline_core::stages::pass_keys`]: a pass's IR, the
//!   values of the uniform slots it reads, its grid (`auto` resolved to the
//!   bake size), addressing, the image it decodes and the keys of the passes
//!   it reads. An edit that changes none of these for a pass (a slider that
//!   only reaches the output stage, a colour after an eroded terrain) finds
//!   it here; an edit that does gets a new key, so nothing is ever stale. A
//!   `:size` change re-keys only the `auto` passes.
//! - **Shared** by the preview and the thumbnails: both bake on the preview
//!   worker through one cache per backend. A fixed-grid pass (`res=512`, the
//!   erosion builtins' 512²) has the same key in both, so a thumbnail reads
//!   it from the preview's bake; an `auto` pass is keyed at the thumbnail
//!   size, a few thousand texels, and recomputed there.
//! - **Bounded**: each cache holds at most [`CAP`] bytes of textures (CPU
//!   planes, or GPU textures with `vec2` / `vec3` padded to four channels).
//!   Past it, the least recently used entries are evicted; a single texture
//!   larger than the cap is not kept at all.

use std::collections::HashMap;

use isoline_core::{Progress, StageHooks, Staged};

/// The most texture memory one cache keeps: 512 MiB, about 32 one-channel
/// 2048² passes or 128 at 1024².
pub const CAP: u64 = 512 * 1024 * 1024;

struct Entry<T> {
    value: T,
    bytes: u64,
    /// When it was last read or written ([`PassCache::tick`]).
    used: u64,
}

/// Pass results by key, least recently used evicted past a byte cap.
pub struct PassCache<T> {
    cap: u64,
    bytes: u64,
    tick: u64,
    entries: HashMap<u64, Entry<T>>,
}

impl<T: Clone> PassCache<T> {
    pub fn new(cap: u64) -> PassCache<T> {
        PassCache {
            cap,
            bytes: 0,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    /// The result kept for `key`, now the most recently used.
    pub fn get(&mut self, key: u64) -> Option<T> {
        self.tick += 1;
        let e = self.entries.get_mut(&key)?;
        e.used = self.tick;
        Some(e.value.clone())
    }

    /// Keep `value` (`bytes` large) for `key`, evicting the least recently
    /// used entries to stay within the cap. Not kept if it alone is over.
    pub fn insert(&mut self, key: u64, value: T, bytes: u64) {
        self.tick += 1;
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.bytes;
        }
        if bytes > self.cap {
            return;
        }
        while self.bytes + bytes > self.cap {
            let Some((&k, _)) = self.entries.iter().min_by_key(|(_, e)| e.used) else {
                break;
            };
            let e = self.entries.remove(&k).expect("present");
            self.bytes -= e.bytes;
        }
        self.bytes += bytes;
        self.entries.insert(
            key,
            Entry {
                value,
                bytes,
                used: self.tick,
            },
        );
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    /// The bytes kept.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    #[cfg(test)]
    pub fn contains(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }
}

/// What a staged bake did with the cache, for the status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassCounts {
    /// Passes computed.
    pub run: usize,
    /// Passes read from the cache.
    pub reused: usize,
}

/// [`StageHooks`] over a [`PassCache`] for one bake of `staged` at
/// `width × height`: reads and fills the cache, counts, and asks `control`
/// before each step whether to go on (it sees the progress).
pub struct Hooks<'a, T, C> {
    pub cache: &'a mut PassCache<T>,
    keys: Vec<u64>,
    /// Bytes of each pass's texture.
    sizes: Vec<u64>,
    /// Passes the cache had, as offered to the runner.
    have: Vec<bool>,
    run: usize,
    control: C,
}

impl<'a, T, C> Hooks<'a, T, C>
where
    T: Clone,
    C: FnMut(Progress<'_>) -> bool,
{
    /// `bytes(width, height, channels)` is a texture's size on the backend.
    pub fn new(
        cache: &'a mut PassCache<T>,
        staged: &Staged,
        (width, height): (u32, u32),
        bytes: impl Fn(u32, u32, u8) -> u64,
        control: C,
    ) -> Self {
        let sizes = staged
            .passes
            .iter()
            .map(|p| {
                let (w, h) = p.res.size(width, height);
                bytes(w, h, p.channels)
            })
            .collect();
        Hooks {
            cache,
            keys: isoline_core::stages::pass_keys(staged, width, height),
            sizes,
            have: vec![false; staged.passes.len()],
            run: 0,
            control,
        }
    }

    /// What the bake of `staged` did: the passes it computed, and those it
    /// read from the cache.
    pub fn counts(&self, staged: &Staged) -> PassCounts {
        let plan = isoline_core::stages::plan(staged, &self.have);
        PassCounts {
            run: self.run,
            reused: plan.reuse.iter().filter(|&&r| r).count(),
        }
    }
}

impl<T, C> StageHooks<T> for Hooks<'_, T, C>
where
    T: Clone,
    C: FnMut(Progress<'_>) -> bool,
{
    fn cached(&mut self, pass: usize) -> Option<T> {
        let t = self.cache.get(self.keys[pass]);
        self.have[pass] = t.is_some();
        t
    }

    fn computed(&mut self, pass: usize, texture: &T) {
        self.run += 1;
        self.cache
            .insert(self.keys[pass], texture.clone(), self.sizes[pass]);
    }

    fn proceed(&mut self, progress: Progress<'_>) -> bool {
        (self.control)(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::Texture;

    fn compiled(src: &str, size: u32) -> isoline_lang::Compiled {
        let c = crate::doc::compile_at(src, size);
        assert!(!c.has_errors(), "{:?}", c.diagnostics);
        c
    }

    #[test]
    fn evicts_the_least_recently_used_past_the_cap() {
        let mut c: PassCache<u32> = PassCache::new(100);
        c.insert(1, 10, 40);
        c.insert(2, 20, 40);
        assert_eq!((c.len(), c.bytes()), (2, 80));
        // Reading 1 makes 2 the least recently used.
        assert_eq!(c.get(1), Some(10));
        c.insert(3, 30, 40);
        assert!(c.contains(1) && !c.contains(2) && c.contains(3));
        assert_eq!(c.bytes(), 80);
        // Replacing an entry frees its old size first.
        c.insert(3, 31, 60);
        assert_eq!((c.get(3), c.bytes()), (Some(31), 100));
        // A texture over the cap is not kept, and evicts nothing.
        c.insert(4, 40, 101);
        assert!(!c.contains(4));
        assert_eq!(c.bytes(), 100);
        // Anything else is kept by evicting as much as it takes.
        c.insert(5, 50, 100);
        assert_eq!((c.len(), c.bytes()), (1, 100));
        assert_eq!(c.get(9), None);
    }

    fn cpu_bytes(w: u32, h: u32, ch: u8) -> u64 {
        w as u64 * h as u64 * ch as u64 * 4
    }

    /// Bake `src` at `size` through `cache`; the passes it computed.
    fn bake(cache: &mut PassCache<Texture>, src: &str, size: u32) -> PassCounts {
        let c = compiled(src, size);
        let s = c.staged.unwrap();
        let mut hooks = Hooks::new(cache, &s, (size, size), cpu_bytes, |_| true);
        let got = isoline_cpu::bake_staged_with(&s, size, size, &mut hooks).unwrap();
        let counts = hooks.counts(&s);
        assert_eq!(got, isoline_cpu::bake_staged(&s, size, size), "{src}");
        counts
    }

    const SRC: &str = "param gain = 0.5 in 0.0..1.0
param r = 0.04 in 0.0..0.1
let h = fbm(uv, freq=4)
pass soft = blur(h, r)
out o = soft * gain";

    /// The invalidation rules, end to end through the CPU runner: only an
    /// edit that reaches a pass reruns it.
    #[test]
    fn only_edits_that_reach_a_pass_rerun_it() {
        let mut cache = PassCache::new(CAP);
        assert_eq!(bake(&mut cache, SRC, 32).run, 3);
        // Unchanged: nothing runs.
        assert_eq!(bake(&mut cache, SRC, 32), PassCounts { run: 0, reused: 1 });
        // A param that only reaches the output stage.
        let gain = SRC.replace("gain = 0.5", "gain = 0.7");
        assert_eq!(bake(&mut cache, &gain, 32).run, 0);
        // A comment, a reformat, a rename: the IR is the same.
        let renamed = format!("// edited\n{}", SRC.replace("soft", "smooth"));
        assert_eq!(bake(&mut cache, &renamed, 32).run, 0);
        // The blur radius reruns the two blur passes, not their source.
        let radius = SRC.replace("r = 0.04", "r = 0.06");
        assert_eq!(bake(&mut cache, &radius, 32).run, 2);
        // The source reruns everything downstream of it.
        let freq = SRC.replace("freq=4", "freq=5");
        assert_eq!(bake(&mut cache, &freq, 32).run, 3);
        // A new size reruns `auto` passes; going back finds the old ones.
        assert_eq!(bake(&mut cache, SRC, 16).run, 3);
        assert_eq!(bake(&mut cache, SRC, 32).run, 0);
    }

    /// A fixed-grid pass does not depend on the bake size, so a bake at
    /// another size (a thumbnail) reuses it.
    #[test]
    fn fixed_grid_passes_are_shared_across_sizes() {
        let src = "pass p = fbm(uv, freq=3) with res=32\nout o = p.at(uv * 2)";
        let mut cache = PassCache::new(CAP);
        assert_eq!(bake(&mut cache, src, 64).run, 1);
        assert_eq!(bake(&mut cache, src, 8).run, 0);
    }

    /// A cache too small for the whole chain still gives the right image,
    /// recomputing what it could not keep.
    #[test]
    fn a_small_cache_still_bakes_correctly() {
        let mut cache = PassCache::new(cpu_bytes(32, 32, 1));
        assert_eq!(bake(&mut cache, SRC, 32).run, 3);
        assert_eq!(cache.len(), 1, "only the newest pass fits");
        // The final blur is kept: nothing reruns.
        assert_eq!(bake(&mut cache, SRC, 32).run, 0);
    }
}
