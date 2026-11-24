//! The checks before a staged bake (docs/design/passes.md): pass grids and
//! bindings against the device's limits, and the GPU memory the bake needs
//! against a budget. All pure arithmetic over the [`Staged`] program, so it
//! is tested without a GPU.
//!
//! **Lifetimes.** Passes run in submissions of at most
//! [`PASSES_PER_SUBMISSION`] passes ([`submissions`]), then the output
//! stage runs in row bands. A pass texture is created in the submission of
//! the pass that writes it and freed once the submission of its last reader
//! has been submitted, so it is counted in every submission from its
//! writer's to its last reader's. The output stage's two band buffers
//! (storage and readback) are counted with the textures it samples. The
//! estimate is the peak over the submissions: what the bake allocates, not
//! what the driver adds (alignment, compiled pipelines).
//!
//! **Budget.** wgpu does not report how much memory an adapter has, so the
//! default budget is set by its type ([`default_budget`]), and
//! `ISOLINE_GPU_MEMORY_MIB` (or [`crate::Gpu::with_memory_budget`])
//! overrides it.

use std::ops::Range;

use isoline_core::Staged;

/// The most passes recorded into one GPU submission (docs/design/passes.md), so a
/// long chain stays under the OS GPU watchdog (2 s on Windows).
pub const PASSES_PER_SUBMISSION: usize = 16;

/// The environment variable that overrides the memory budget, in MiB.
pub const BUDGET_ENV: &str = "ISOLINE_GPU_MEMORY_MIB";

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The default memory budget for an adapter of type `ty`: 4 GiB on a
/// discrete GPU, 2 GiB on anything else (integrated GPUs share system
/// memory; software adapters such as lavapipe and WARP use it directly).
pub fn default_budget(ty: wgpu::DeviceType) -> u64 {
    match ty {
        wgpu::DeviceType::DiscreteGpu => 4 * GIB,
        _ => 2 * GIB,
    }
}

/// The budget set by `value`, the contents of [`BUDGET_ENV`]: a whole
/// number of MiB, at least 1. `None` when unset or empty.
pub fn budget_from_env(value: Option<&str>) -> Result<Option<u64>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match v.parse::<u64>() {
        Ok(mib) if mib > 0 => Ok(Some(mib.saturating_mul(MIB))),
        _ => Err(format!(
            "{BUDGET_ENV}={v} is not a size in MiB (a whole number, such as 4096)"
        )),
    }
}

/// Bytes per texel of a pass texture of `channels` planes: `r32float` for
/// one, else `rgba32float` (`vec2` and `vec3` padded to four).
pub fn texel_bytes(channels: u8) -> u64 {
    if channels == 1 { 4 } else { 16 }
}

/// The size of a `width × height` pass texture of `channels` planes.
pub fn texture_bytes(width: u32, height: u32, channels: u8) -> u64 {
    width as u64 * height as u64 * texel_bytes(channels)
}

/// The format name of a pass texture, for messages.
fn format_name(channels: u8) -> &'static str {
    if channels == 1 {
        "r32float"
    } else {
        "rgba32float"
    }
}

/// The passes `0..passes` cut into submissions of at most `per` passes
/// each, in order (`per` 0 counts as 1).
pub fn submissions(passes: usize, per: usize) -> Vec<Range<usize>> {
    let per = per.max(1);
    (0..passes)
        .step_by(per)
        .map(|s| s..(s + per).min(passes))
        .collect()
}

/// How many rows of `row_bytes` each the output stage writes per band, with
/// at most `max_binding` bytes bound at once; `None` if one row is over.
pub fn band_rows(row_bytes: u64, max_binding: u64, height: u32) -> Option<u32> {
    if row_bytes > max_binding {
        return None;
    }
    let rows = (max_binding / row_bytes.max(1)).min(height as u64).max(1);
    Some(rows as u32)
}

/// The output stage's buffers: a storage band and its readback copy.
pub fn main_bytes(channels: usize, width: u32, height: u32, max_binding: u64) -> u64 {
    let row = channels as u64 * width as u64 * 4;
    match band_rows(row, max_binding, height) {
        Some(rows) => 2 * row * rows as u64,
        None => 0,
    }
}

/// One pass texture as the estimate sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassTexture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    /// The stage that writes it: the pass's own index.
    pub first: usize,
    /// The last stage that reads it (`passes.len()` is the output stage);
    /// `first` when nothing does.
    pub last: usize,
}

impl PassTexture {
    pub fn bytes(&self) -> u64 {
        texture_bytes(self.width, self.height, self.channels)
    }

    /// The textures of `staged`'s passes at a bake of `width × height`.
    pub fn of(staged: &Staged, width: u32, height: u32) -> Vec<PassTexture> {
        let last = staged.last_use();
        staged
            .passes
            .iter()
            .enumerate()
            .map(|(k, p)| {
                let (w, h) = p.res.size(width, height);
                PassTexture {
                    name: p.name.clone(),
                    width: w,
                    height: h,
                    channels: p.channels,
                    first: k,
                    last: last[k].max(k),
                }
            })
            .collect()
    }

    fn describe(&self) -> String {
        format!(
            "`{}` {}×{} {} ({})",
            self.name,
            self.width,
            self.height,
            format_name(self.channels),
            fmt_bytes(self.bytes())
        )
    }
}

/// The peak of a bake's GPU memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peak {
    /// Bytes allocated at the peak.
    pub bytes: u64,
    /// The submission at the peak: an index into the pass submissions, or
    /// their count for the output stage.
    pub submission: usize,
    /// The passes alive at the peak, largest first (ties in pass order).
    pub live: Vec<usize>,
}

/// The peak memory of a bake whose passes run in `groups` (from
/// [`submissions`]), then the output stage with `main_bytes` of buffers.
pub fn peak(textures: &[PassTexture], groups: &[Range<usize>], main_bytes: u64) -> Peak {
    let n = textures.len();
    // The submission a stage runs in; the output stage is the last.
    let group_of = |stage: usize| {
        groups
            .iter()
            .position(|g| g.contains(&stage))
            .unwrap_or(groups.len())
    };
    let spans: Vec<(usize, usize)> = textures
        .iter()
        .map(|t| (group_of(t.first), group_of(t.last.min(n))))
        .collect();
    let mut best = Peak {
        bytes: 0,
        submission: 0,
        live: Vec::new(),
    };
    for g in 0..=groups.len() {
        let mut live: Vec<usize> = (0..n)
            .filter(|&k| spans[k].0 <= g && g <= spans[k].1)
            .collect();
        let mut bytes: u64 = live.iter().map(|&k| textures[k].bytes()).sum();
        if g == groups.len() {
            bytes += main_bytes;
        }
        if bytes > best.bytes || g == 0 {
            live.sort_by_key(|&k| std::cmp::Reverse(textures[k].bytes()));
            best = Peak {
                bytes,
                submission: g,
                live,
            };
        }
    }
    best
}

/// What the checks compare a bake with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `max_texture_dimension_2d`.
    pub max_texture_dimension: u32,
    /// `max_sampled_textures_per_shader_stage`.
    pub max_sampled_textures: u32,
    /// Bytes of storage the output stage may bind at once.
    pub max_binding: u64,
    /// The memory budget, in bytes.
    pub budget: u64,
    /// Passes per submission ([`PASSES_PER_SUBMISSION`]).
    pub per_submission: usize,
}

/// Check a bake of `staged` at `width × height` against `limits`, before
/// anything is allocated: every pass grid fits a texture, every stage binds
/// few enough passes, and the peak memory is within the budget. Fails with a
/// message naming the pass (or, over the budget, the largest live passes).
pub fn check(staged: &Staged, width: u32, height: u32, limits: &Limits) -> Result<Peak, String> {
    let textures = PassTexture::of(staged, width, height);
    let max_dim = limits.max_texture_dimension;
    if let Some(t) = textures
        .iter()
        .find(|t| t.width > max_dim || t.height > max_dim)
    {
        return Err(format!(
            "pass `{}` is {}×{}, larger than this GPU allows ({max_dim}×{max_dim}); \
             use --backend cpu or a smaller res",
            t.name, t.width, t.height
        ));
    }
    let max_tex = limits.max_sampled_textures as usize;
    for stage in 0..=staged.passes.len() {
        let n = staged.stage_reads(stage).len();
        if n > max_tex {
            let name = staged
                .passes
                .get(stage)
                .map_or("the output stage".to_string(), |p| {
                    format!("pass `{}`", p.name)
                });
            return Err(format!(
                "{name} reads {n} passes; this GPU binds at most {max_tex} per stage \
                 (use --backend cpu, or read fewer passes in one stage)"
            ));
        }
    }
    let groups = submissions(textures.len(), limits.per_submission);
    let main = main_bytes(
        staged.main.channel_count(),
        width,
        height,
        limits.max_binding,
    );
    let p = peak(&textures, &groups, main);
    if p.bytes > limits.budget {
        let at = match groups.get(p.submission) {
            Some(g) => format!(
                "while running passes `{}`–`{}`",
                textures[g.start].name,
                textures[g.end - 1].name
            ),
            None => "while baking the outputs".to_string(),
        };
        let largest: Vec<String> = p
            .live
            .iter()
            .take(3)
            .map(|&k| textures[k].describe())
            .collect();
        let largest = if largest.is_empty() {
            String::new()
        } else {
            format!("; the largest passes then: {}", largest.join(", "))
        };
        return Err(format!(
            "this bake needs about {} of GPU memory at its peak ({at}), over the {} budget{largest}; \
             bake at a smaller size or pass res, use --backend cpu, or raise the budget with \
             {BUDGET_ENV}",
            fmt_bytes(p.bytes),
            fmt_bytes(limits.budget)
        ));
    }
    Ok(p)
}

/// `1.5 GiB`, `256 MiB`, `12 KiB`, `100 B`.
pub fn fmt_bytes(b: u64) -> String {
    let (unit, name) = if b >= GIB {
        (GIB, "GiB")
    } else if b >= MIB {
        (MIB, "MiB")
    } else if b >= 1 << 10 {
        (1 << 10, "KiB")
    } else {
        return format!("{b} B");
    };
    let x = b as f64 / unit as f64;
    if b.is_multiple_of(unit) {
        format!("{x:.0} {name}")
    } else {
        format!("{x:.1} {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isoline_core::{Addr, Builder, Output, Res, Type};

    fn tex(name: &str, side: u32, channels: u8, first: usize, last: usize) -> PassTexture {
        PassTexture {
            name: name.into(),
            width: side,
            height: side,
            channels,
            first,
            last,
        }
    }

    fn limits(budget: u64) -> Limits {
        Limits {
            max_texture_dimension: 8192,
            max_sampled_textures: 16,
            max_binding: 128 * MIB,
            budget,
            per_submission: PASSES_PER_SUBMISSION,
        }
    }

    /// A chain of `n` passes of `res`, each sampling the one before; main
    /// reads the last (or, with `all`, every pass).
    fn chain(n: usize, res: Res, channels: u8, all: bool) -> Staged {
        let mut b = Builder::new();
        let u = b.coord_u();
        let v = b.coord_v();
        let ty = [Type::Float, Type::Vec2, Type::Vec3, Type::Vec4][channels as usize - 1];
        let mut prev = None;
        let mut passes = Vec::new();
        for k in 0..n {
            let x = match prev {
                Some(p) => b.sample(p, 0, u, v),
                None => u,
            };
            let regs = vec![x; channels as usize];
            let p = b.eval_pass(&format!("p{k}"), ty, regs, res, Addr::Wrap);
            passes.push(p);
            prev = Some(p);
        }
        let reads: Vec<u32> = if all {
            passes.clone()
        } else {
            prev.into_iter().collect()
        };
        let outs = reads
            .iter()
            .map(|&p| {
                let r = b.sample(p, 0, v, u);
                Output {
                    name: format!("o{p}"),
                    ty: Type::Float,
                    regs: vec![r],
                }
            })
            .collect();
        b.finish_staged(outs)
    }

    #[test]
    fn texture_sizes() {
        assert_eq!(texture_bytes(1024, 1024, 1), 4 * MIB);
        assert_eq!(texture_bytes(1024, 1024, 2), 16 * MIB);
        assert_eq!(texture_bytes(1024, 1024, 3), 16 * MIB);
        assert_eq!(texture_bytes(16384, 16384, 4), 4 * GIB);
        assert_eq!(texture_bytes(0, 7, 4), 0);
    }

    #[test]
    fn submissions_hold_at_most_sixteen_passes() {
        assert_eq!(submissions(0, 16), Vec::<Range<usize>>::new());
        assert_eq!(submissions(3, 16), vec![0..3]);
        assert_eq!(submissions(16, 16), vec![0..16]);
        assert_eq!(submissions(17, 16), vec![0..16, 16..17]);
        assert_eq!(submissions(40, 16), vec![0..16, 16..32, 32..40]);
        assert_eq!(submissions(3, 1), vec![0..1, 1..2, 2..3]);
        assert_eq!(submissions(2, 0), vec![0..1, 1..2]);
        let g = submissions(1000, 16);
        assert!(g.iter().all(|r| r.len() <= 16 && !r.is_empty()));
        assert_eq!(g.iter().map(|r| r.len()).sum::<usize>(), 1000);
    }

    #[test]
    fn bands_and_main_buffers() {
        // 4 channels × 100 px × 4 bytes = 1600 bytes a row.
        assert_eq!(band_rows(1600, 16_000, 50), Some(10));
        assert_eq!(band_rows(1600, 1_000_000, 50), Some(50));
        assert_eq!(band_rows(1600, 1600, 50), Some(1));
        assert_eq!(band_rows(1601 * 2, 1600, 50), None);
        assert_eq!(main_bytes(4, 100, 50, 16_000), 2 * 16_000);
        assert_eq!(main_bytes(1, 100, 50, MIB), 2 * 400 * 50);
    }

    #[test]
    fn a_chain_keeps_two_passes_alive_when_submitted_one_at_a_time() {
        // p0 → p1 → p2 → main: each pass is read only by the next stage.
        let t: Vec<_> = (0..3)
            .map(|k| tex(&format!("p{k}"), 1024, 1, k, k + 1))
            .collect();
        let one = submissions(3, 1);
        let p = peak(&t, &one, 0);
        assert_eq!(p.bytes, 8 * MIB);
        assert_eq!(p.submission, 1);
        // In one submission nothing is freed until it is submitted.
        let p = peak(&t, &submissions(3, 16), 0);
        assert_eq!(p.bytes, 12 * MIB);
        assert_eq!(p.submission, 0);
        assert_eq!(p.live, [0, 1, 2]);
        // The output stage adds its buffers to the textures it reads.
        let p = peak(&t, &one, 9 * MIB);
        assert_eq!(
            (p.bytes, p.submission, p.live.clone()),
            (13 * MIB, 3, vec![2])
        );
    }

    #[test]
    fn a_pass_read_late_stays_alive_and_unread_passes_are_freed() {
        // p0 is read by main; p1 by nobody; p2 by main.
        let t = vec![
            tex("big", 2048, 4, 0, 3),
            tex("unread", 1024, 1, 1, 1),
            tex("small", 256, 1, 2, 3),
        ];
        let p = peak(&t, &submissions(3, 1), 0);
        assert_eq!(p.bytes, 64 * MIB + 4 * MIB);
        assert_eq!(p.live, [0, 1]);
        let p = peak(&t, &submissions(3, 1), 100 * MIB);
        assert_eq!(p.bytes, 64 * MIB + 256 * KIB + 100 * MIB);
        assert_eq!(p.live, [0, 2], "largest first");
        // An empty program needs nothing.
        assert_eq!(peak(&[], &[], 0).bytes, 0);
    }

    const KIB: u64 = 1 << 10;

    #[test]
    fn staged_programs_give_their_textures() {
        let s = chain(3, Res::Auto, 3, false);
        let t = PassTexture::of(&s, 300, 200);
        assert_eq!(t.len(), 3);
        assert_eq!(
            (t[0].width, t[0].height, t[0].bytes()),
            (300, 200, 300 * 200 * 16)
        );
        assert_eq!(
            t.iter().map(|t| (t.first, t.last)).collect::<Vec<_>>(),
            [(0, 1), (1, 2), (2, 3)]
        );
        let s = chain(2, Res::Fixed(64), 1, true);
        let t = PassTexture::of(&s, 300, 200);
        assert_eq!((t[0].width, t[0].last), (64, 2));
    }

    #[test]
    fn a_bake_over_the_budget_names_the_largest_passes() {
        // A chain of four 2048² rgba32float passes (64 MiB each), in one
        // submission: all four are alive until it is submitted.
        let s = chain(4, Res::Fixed(2048), 4, false);
        let ok = check(&s, 64, 64, &limits(GIB)).unwrap();
        assert_eq!((ok.bytes, ok.submission), (256 * MIB, 0));
        let e = check(&s, 64, 64, &limits(200 * MIB)).unwrap_err();
        assert!(e.contains("about 256 MiB"), "{e}");
        assert!(e.contains("over the 200 MiB budget"), "{e}");
        assert!(e.contains("while running passes `p0`–`p3`"), "{e}");
        assert!(
            e.contains("`p0` 2048×2048 rgba32float (64 MiB), `p1` "),
            "{e}"
        );
        assert!(!e.contains("`p3` 2048") && e.contains(BUDGET_ENV), "{e}");
        // One pass per submission frees each pass after its reader.
        let one = |budget| Limits {
            per_submission: 1,
            ..limits(budget)
        };
        let ok = check(&s, 64, 64, &one(200 * MIB)).unwrap();
        assert_eq!(
            (ok.bytes, ok.submission, ok.live),
            (128 * MIB, 1, vec![0, 1])
        );
        // Read by the output stage, every pass is alive at the end.
        let s = chain(4, Res::Fixed(2048), 4, true);
        let e = check(&s, 64, 64, &one(200 * MIB)).unwrap_err();
        assert!(e.contains("while baking the outputs"), "{e}");
    }

    #[test]
    fn the_output_buffers_count_against_the_budget() {
        // 1000 × 1000 × 1 channel: 4 MB of rows, bound whole.
        let s = chain(1, Res::Fixed(16), 1, false);
        let need = 2 * 4 * 1000 * 1000 + 16 * 16 * 4;
        assert_eq!(check(&s, 1000, 1000, &limits(need)).unwrap().bytes, need);
        let e = check(&s, 1000, 1000, &limits(need - 1)).unwrap_err();
        assert!(e.contains("while baking the outputs"), "{e}");
    }

    #[test]
    fn device_limits_are_checked_first() {
        let s = chain(2, Res::Fixed(10_000), 1, false);
        let e = check(&s, 64, 64, &limits(u64::MAX)).unwrap_err();
        assert!(
            e.contains("pass `p0` is 10000×10000") && e.contains("8192×8192"),
            "{e}"
        );
        let s = chain(3, Res::Fixed(8), 1, true);
        let l = Limits {
            max_sampled_textures: 2,
            ..limits(GIB)
        };
        let e = check(&s, 64, 64, &l).unwrap_err();
        assert!(e.starts_with("the output stage reads 3 passes"), "{e}");
    }

    #[test]
    fn budgets() {
        assert_eq!(default_budget(wgpu::DeviceType::DiscreteGpu), 4 * GIB);
        assert_eq!(default_budget(wgpu::DeviceType::Cpu), 2 * GIB);
        assert_eq!(default_budget(wgpu::DeviceType::IntegratedGpu), 2 * GIB);
        assert_eq!(budget_from_env(None), Ok(None));
        assert_eq!(budget_from_env(Some(" ")), Ok(None));
        assert_eq!(budget_from_env(Some("512")), Ok(Some(512 * MIB)));
        assert_eq!(budget_from_env(Some(" 8192 ")), Ok(Some(8 * GIB)));
        for bad in ["0", "-1", "1.5", "4G", "lots"] {
            let e = budget_from_env(Some(bad)).unwrap_err();
            assert!(e.contains(BUDGET_ENV), "{e}");
        }
    }

    /// Every erosion step is passes of the DAG (docs/design/passes.md), so a long
    /// simulation is cut into submissions and its textures count against
    /// the budget like any others.
    #[test]
    fn erosion_steps_are_passes_in_submissions_and_the_budget() {
        let src = "let f = fbm(uv, freq=3)
                   pass e = erode_hydraulic(f, steps=40) with res=2048
out o = e";
        let c = isoline_lang::compile(
            src,
            &isoline_lang::Options {
                width: 64,
                height: 64,
                ..isoline_lang::Options::default()
            },
        );
        let s = c.staged.unwrap();
        // The input, three passes per step, and the item's own pass.
        assert_eq!(s.passes.len(), 1 + 3 * 40 + 1);
        assert_eq!(submissions(s.passes.len(), PASSES_PER_SUBMISSION).len(), 8);
        // A 2048² state or flux texture is 64 MiB; a submission writes 16 of
        // them and keeps the state and flux it started from.
        let p = check(&s, 64, 64, &limits(4 * GIB)).unwrap();
        assert_eq!(p.bytes, 18 * 64 * MIB, "{p:?}");
        let e = check(&s, 64, 64, &limits(GIB)).unwrap_err();
        assert!(
            e.starts_with("this bake needs about 1.1 GiB of GPU memory at its peak (while running"),
            "{e}"
        );
        assert!(
            e.contains("passes `e.") && e.contains("2048×2048 rgba32float (64 MiB)"),
            "{e}"
        );
        // The same simulation at 256² fits easily.
        let small = isoline_lang::compile(
            &src.replace("2048", "256"),
            &isoline_lang::Options::default(),
        );
        assert!(check(&small.staged.unwrap(), 64, 64, &limits(64 * MIB)).is_ok());
    }

    #[test]
    fn byte_counts_read_well() {
        assert_eq!(fmt_bytes(100), "100 B");
        assert_eq!(fmt_bytes(12 * KIB), "12 KiB");
        assert_eq!(fmt_bytes(256 * MIB), "256 MiB");
        assert_eq!(fmt_bytes(3 * GIB / 2), "1.5 GiB");
        assert_eq!(fmt_bytes(4 * GIB), "4 GiB");
    }
}
