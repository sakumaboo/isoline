//! The GPU backend: WGSL codegen and baking with headless wgpu.
//!
//! No window or surface is ever created: the adapter is requested with
//! `compatible_surface: None`, so this works on servers and CI machines
//! (including software adapters such as lavapipe or WARP). Large images are
//! baked in row bands so a single storage binding stays within the device
//! limits. Compiled pipelines are cached by a hash of the WGSL source, which
//! depends only on a program's structure: its uniform slots (params, docs/
//! DESIGN.md §5.2) are written to the uniform buffer on every bake, so a
//! program that differs only in them reuses the pipeline.
//!
//! **Stages** (docs/DESIGN.md §19.7). [`Gpu::bake_staged`] runs a [`Staged`]
//! program's passes in order, one compute dispatch each, recorded into
//! submissions of at most [`budget::PASSES_PER_SUBMISSION`] passes, into
//! intermediate `r32float` / `rgba32float` textures on their own grids; the
//! main stage then samples those textures while it writes the output in row
//! bands as above. Pass reads are hand-written bilinear from `textureLoad`,
//! mirroring [`isoline_core::sample`]. Each pass texture is dropped once the
//! submission of the last stage that reads it is submitted. Before anything
//! is allocated, the bake is checked against the device's limits and a
//! memory budget ([`budget`]). A program without passes bakes exactly as
//! [`Gpu::bake`] does. An image input (`image()`, docs/DESIGN.md §11.4) is a
//! pass whose texture is uploaded from its decoded `f32` texels instead of
//! computed.
//! An operator pass (`blur`, `distance_transform`, §19.5) is a fixed WGSL
//! kernel over the texture of the pass it reads; the blur's weights are
//! computed on the host and uploaded, so both backends use the same ones
//! (§19.8).

pub mod budget;
mod health;
mod timing;
pub mod wgsl;

pub use health::GpuHealth;
pub use timing::{BakeTiming, Submission, SubmissionTiming};
/// The wgpu this crate is built on, so callers can name its textures
/// ([`Gpu::bake_staged_with`]) without depending on it themselves.
pub use wgpu;

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use isoline_core::stages::{self, NoHooks, Progress, StageHooks};
use isoline_core::{Baked, ImageData, Pass, PassKind, Program, Staged};

use wgsl::Target;

#[derive(Debug, Clone)]
pub struct GpuError(pub String);

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GpuError {}

fn err(msg: impl Into<String>) -> GpuError {
    GpuError(msg.into())
}

/// The bindings of one stage: where it writes, and how many pass textures
/// it samples. It is a function of the stage's WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LayoutKey {
    target: Target,
    textures: u32,
    /// A read-only storage buffer after the textures (the blur's weights).
    weights: bool,
}

struct Layout {
    bind: wgpu::BindGroupLayout,
    pipeline: wgpu::PipelineLayout,
}

/// What a [`Gpu`] runs on, for diagnostics ([`Gpu::info`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    /// The adapter's name, e.g. `NVIDIA GeForce RTX 4060`.
    pub adapter: String,
    /// The graphics backend: `Vulkan`, `DX12`, `Metal`, `GL`, `WebGPU` or
    /// `Noop`.
    pub backend: &'static str,
    /// The adapter type: `discrete`, `integrated`, `virtual`, `cpu` or
    /// `other`.
    pub device_type: &'static str,
    /// The driver and its version, as the adapter reports them (may be
    /// empty).
    pub driver: String,
    /// A software (CPU) adapter such as lavapipe or WARP: bakes are much
    /// slower than on hardware.
    pub software: bool,
}

/// Settings made with the `with_*` builders, which [`Gpu::reset`] keeps.
#[derive(Clone, Copy, Debug, Default)]
struct Overrides {
    budget: Option<u64>,
    per_submission: Option<usize>,
    max_binding: Option<u64>,
}

/// A headless GPU device plus a pipeline cache.
///
/// **Device loss.** The device can be lost while the process runs (a driver
/// reset such as a Windows TDR, an unplugged eGPU, a crashed driver). wgpu's
/// device-lost callback and uncaptured errors are recorded and reported by
/// [`Gpu::health`]; a bake on a lost device fails at once with an error that
/// says so. A lost device never comes back: drop the `Gpu` and create a new
/// one with [`Gpu::new`], or call [`Gpu::reset`], which does that in place
/// and keeps the `with_*` settings (the pipeline cache starts empty).
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    limits: wgpu::Limits,
    layouts: Mutex<HashMap<LayoutKey, Arc<Layout>>>,
    cache: Mutex<HashMap<u64, Arc<wgpu::ComputePipeline>>>,
    /// Pipelines created so far (cache misses).
    created: AtomicUsize,
    max_binding: u64,
    /// The memory budget of a staged bake, in bytes ([`budget`]).
    budget: u64,
    /// Passes recorded into one submission.
    per_submission: usize,
    /// Written by wgpu's device-lost callback and uncaptured-error handler.
    health: Arc<Mutex<health::State>>,
    overrides: Overrides,
}

/// The layout entry of a texture read with `textureLoad` (never through a
/// sampler, §19.4) at `binding`. Pass textures use it, and so can any other
/// grid read as a field (image inputs).
pub fn sampled_texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            // `r32float` / `rgba32float` are not filterable in core WebGPU.
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// The texture format of a grid of `channels` (1–4) `f32` planes: `r32float`
/// for one, else `rgba32float` (§19.7). Both allow storage writes and
/// unfiltered loads in core WebGPU.
pub fn texture_format(channels: u8) -> wgpu::TextureFormat {
    if channels == 1 {
        wgpu::TextureFormat::R32Float
    } else {
        wgpu::TextureFormat::Rgba32Float
    }
}

fn uniform_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn target_entry(target: Target) -> wgpu::BindGroupLayoutEntry {
    let ty = match target {
        Target::Buffer => wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        Target::Texture { channels } => wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: texture_format(channels),
            view_dimension: wgpu::TextureViewDimension::D2,
        },
    };
    wgpu::BindGroupLayoutEntry {
        binding: 1,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty,
        count: None,
    }
}

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu")
            .field("adapter", &self.info.name)
            .finish()
    }
}

impl Gpu {
    /// Open the best available adapter headlessly. Respects `WGPU_BACKEND`,
    /// `WGPU_ADAPTER_NAME` and friends.
    pub fn new() -> Result<Gpu, GpuError> {
        pollster::block_on(Self::new_async())
    }

    async fn new_async() -> Result<Gpu, GpuError> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                ..Default::default()
            })
            .await
            .map_err(|e| err(format!("no GPU adapter available ({e})")))?;
        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("isoline"),
                required_limits: limits.clone(),
                ..Default::default()
            })
            .await
            .map_err(|e| err(format!("could not open GPU device: {e}")))?;
        // Errors are captured with error scopes; never panic on stray ones,
        // but remember them for `health`, as well as a device loss.
        let health = Arc::new(Mutex::new(health::State::default()));
        let h = health.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            eprintln!("isoline-gpu: uncaptured wgpu error: {e}");
            h.lock().unwrap().error(e.to_string());
        }));
        let h = health.clone();
        device.set_device_lost_callback(move |reason, message| {
            let reason = health::lost_reason(reason, &message);
            eprintln!("isoline-gpu: GPU device lost: {reason}");
            h.lock().unwrap().lose(reason);
        });
        let max_binding =
            (limits.max_storage_buffer_binding_size as u64).min(limits.max_buffer_size);
        let env = std::env::var(budget::BUDGET_ENV).ok();
        let memory = match budget::budget_from_env(env.as_deref()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("isoline-gpu: {e}; using the default budget");
                None
            }
        };
        let memory = memory.unwrap_or_else(|| budget::default_budget(info.device_type));
        Ok(Gpu {
            device,
            queue,
            info,
            limits,
            layouts: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            created: AtomicUsize::new(0),
            max_binding,
            budget: memory,
            per_submission: budget::PASSES_PER_SUBMISSION,
            health,
            overrides: Overrides::default(),
        })
    }

    /// Replace this device with a newly opened one, as a relaunch would:
    /// a new adapter request, device and empty pipeline cache. The `with_*`
    /// settings are kept. Use it once [`Self::health`] reports the device
    /// lost (or to recover from a device that has become slow); on failure
    /// `self` is left as it was.
    pub fn reset(&mut self) -> Result<(), GpuError> {
        let mut new = Gpu::new()?;
        let o = self.overrides;
        if let Some(b) = o.budget {
            new = new.with_memory_budget(b);
        }
        if let Some(n) = o.per_submission {
            new = new.with_passes_per_submission(n);
        }
        if let Some(m) = o.max_binding {
            new = new.with_max_binding(m);
        }
        *self = new;
        Ok(())
    }

    /// The state of the device: ok, degraded by uncaptured errors, or lost.
    /// Checks the device first, so a loss wgpu has noticed but not yet
    /// reported is included. Once lost, drop this `Gpu` and create a new one
    /// ([`Self::reset`]); every bake on it fails.
    pub fn health(&self) -> GpuHealth {
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.health.lock().unwrap().snapshot()
    }

    /// Destroy the device, as a driver reset would lose it (for tests of
    /// [`Self::health`] and [`Self::reset`]).
    #[doc(hidden)]
    pub fn simulate_device_loss(&self) {
        self.device.destroy();
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Fail when the device is lost (after checking it, so a pending loss
    /// is seen).
    fn check_alive(&self) -> Result<(), GpuError> {
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.lost_error()
    }

    fn lost_error(&self) -> Result<(), GpuError> {
        match &self.health.lock().unwrap().lost {
            Some(reason) => Err(err(format!(
                "the GPU device was lost ({reason}); create a new one (Gpu::reset)"
            ))),
            None => Ok(()),
        }
    }

    /// Block until submission `index` has finished on the GPU.
    fn wait(&self, index: wgpu::SubmissionIndex) -> Result<(), GpuError> {
        let r = self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        });
        self.lost_error()?;
        r.map(|_| ())
            .map_err(|e| err(format!("waiting for the GPU failed: {e}")))
    }

    /// The adapter and backend this device runs on.
    pub fn info(&self) -> GpuInfo {
        let i = &self.info;
        let driver = match (i.driver.is_empty(), i.driver_info.is_empty()) {
            (false, false) => format!("{} {}", i.driver, i.driver_info),
            (false, true) => i.driver.clone(),
            _ => i.driver_info.clone(),
        };
        GpuInfo {
            adapter: i.name.clone(),
            backend: match i.backend {
                wgpu::Backend::Vulkan => "Vulkan",
                wgpu::Backend::Dx12 => "DX12",
                wgpu::Backend::Metal => "Metal",
                wgpu::Backend::Gl => "GL",
                wgpu::Backend::BrowserWebGpu => "WebGPU",
                wgpu::Backend::Noop => "Noop",
            },
            device_type: match i.device_type {
                wgpu::DeviceType::DiscreteGpu => "discrete",
                wgpu::DeviceType::IntegratedGpu => "integrated",
                wgpu::DeviceType::VirtualGpu => "virtual",
                wgpu::DeviceType::Cpu => "cpu",
                wgpu::DeviceType::Other => "other",
            },
            driver,
            software: self.is_software(),
        }
    }

    /// How many compute pipelines are in the cache now (one per distinct
    /// stage baked on this device).
    pub fn cached_pipelines(&self) -> usize {
        self.cache.lock().unwrap().len()
    }

    /// e.g. `NVIDIA GeForce RTX 4070 (Vulkan)`
    pub fn adapter_name(&self) -> String {
        format!("{} ({:?})", self.info.name, self.info.backend)
    }

    /// Is this a software (CPU) adapter such as lavapipe or WARP?
    pub fn is_software(&self) -> bool {
        self.info.device_type == wgpu::DeviceType::Cpu
    }

    /// The memory budget of a staged bake, in bytes: set by
    /// `ISOLINE_GPU_MEMORY_MIB`, else by the adapter's type
    /// ([`budget::default_budget`]).
    pub fn memory_budget(&self) -> u64 {
        self.budget
    }

    /// This device with a memory budget of `bytes` for staged bakes.
    pub fn with_memory_budget(mut self, bytes: u64) -> Gpu {
        self.budget = bytes;
        self.overrides.budget = Some(bytes);
        self
    }

    /// This device recording at most `n` passes (at least 1) into one GPU
    /// submission instead of [`budget::PASSES_PER_SUBMISSION`]. The output
    /// is the same bit for bit; fewer passes per submission keep each one
    /// shorter (the OS GPU watchdog) and free textures sooner.
    pub fn with_passes_per_submission(mut self, n: usize) -> Gpu {
        self.per_submission = n.max(1);
        self.overrides.per_submission = Some(self.per_submission);
        self
    }

    /// The limits a staged bake is checked against ([`budget::check`]).
    pub fn bake_limits(&self) -> budget::Limits {
        budget::Limits {
            max_texture_dimension: self.limits.max_texture_dimension_2d,
            max_sampled_textures: self.limits.max_sampled_textures_per_shader_stage,
            max_binding: self.max_binding,
            budget: self.budget,
            per_submission: self.per_submission,
        }
    }

    /// How many compute pipelines this device has created: one per program
    /// structure baked, whatever its uniform values.
    pub fn pipelines_created(&self) -> usize {
        self.created.load(Ordering::Relaxed)
    }

    fn layout(&self, key: LayoutKey) -> Arc<Layout> {
        let mut layouts = self.layouts.lock().unwrap();
        layouts
            .entry(key)
            .or_insert_with(|| {
                let mut entries = vec![uniform_entry(), target_entry(key.target)];
                entries.extend(
                    (0..key.textures).map(|k| sampled_texture_entry(wgsl::FIRST_TEXTURE + k)),
                );
                if key.weights {
                    entries.push(wgpu::BindGroupLayoutEntry {
                        binding: wgsl::FIRST_TEXTURE + key.textures,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    });
                }
                let bind = self
                    .device
                    .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("isoline"),
                        entries: &entries,
                    });
                let pipeline =
                    self.device
                        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                            label: Some("isoline"),
                            bind_group_layouts: &[Some(&bind)],
                            immediate_size: 0,
                        });
                Arc::new(Layout { bind, pipeline })
            })
            .clone()
    }

    fn pipeline(
        &self,
        source: &str,
        layout: LayoutKey,
        t: &mut BakeTiming,
    ) -> Result<Arc<wgpu::ComputePipeline>, GpuError> {
        self.pipeline_entry(source, layout, "main", t)
    }

    /// The cached pipeline of `source`, compiling it on a miss; the lookup
    /// (and the compile) is added to `t`.
    fn pipeline_entry(
        &self,
        source: &str,
        layout: LayoutKey,
        entry: &str,
        t: &mut BakeTiming,
    ) -> Result<Arc<wgpu::ComputePipeline>, GpuError> {
        let start = Instant::now();
        let r = self.lookup(source, layout, entry, t);
        t.pipeline += start.elapsed();
        r
    }

    fn lookup(
        &self,
        source: &str,
        layout: LayoutKey,
        entry: &str,
        t: &mut BakeTiming,
    ) -> Result<Arc<wgpu::ComputePipeline>, GpuError> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        source.hash(&mut h);
        layout.hash(&mut h);
        entry.hash(&mut h);
        let key = h.finish();
        if let Some(p) = self.cache.lock().unwrap().get(&key) {
            t.cache_hits += 1;
            return Ok(p.clone());
        }
        t.cache_misses += 1;
        let compile = Instant::now();
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("isoline"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = self
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("isoline"),
                layout: Some(&self.layout(layout).pipeline),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            });
        let failed = pollster::block_on(scope.pop());
        t.compile += compile.elapsed();
        if let Some(e) = failed {
            return Err(err(format!("generated WGSL failed to compile: {e}")));
        }
        let p = Arc::new(pipeline);
        self.created.fetch_add(1, Ordering::Relaxed);
        self.cache.lock().unwrap().insert(key, p.clone());
        Ok(p)
    }

    /// Bake `program` at `width × height`. The pipeline comes from the cache
    /// when a program of the same structure was baked before (see
    /// [`Self::pipelines_created`]). A program that reads passes is part of
    /// a [`Staged`] one: bake that with [`Self::bake_staged`].
    ///
    /// Fails at once when the device is lost ([`Self::health`]).
    pub fn bake(&self, program: &Program, width: u32, height: u32) -> Result<Baked, GpuError> {
        self.bake_timed(program, width, height).map(|(b, _)| b)
    }

    /// [`Self::bake`], also returning where its time went.
    pub fn bake_timed(
        &self,
        program: &Program,
        width: u32,
        height: u32,
    ) -> Result<(Baked, BakeTiming), GpuError> {
        let start = Instant::now();
        if program.ops.iter().any(|op| op.pass().is_some()) {
            return Err(err(
                "this program reads passes; bake the staged program (Gpu::bake_staged)",
            ));
        }
        self.check_alive()?;
        let mut t = BakeTiming::default();
        let out = self.bake_main(program, width, height, &[], &[], &mut t)?;
        t.total = start.elapsed();
        Ok((out, t))
    }

    /// Bake a staged program at `width × height` (the size of the main stage
    /// and of every `auto` pass), §19.7. Each pass is one dispatch into its
    /// own texture; passes are recorded into submissions of at most
    /// [`budget::PASSES_PER_SUBMISSION`] (see
    /// [`Self::with_passes_per_submission`]), and a texture is freed once the
    /// submission of its last reader is submitted. Then the main stage
    /// samples them and writes the output in bands. A program without passes
    /// bakes exactly as [`Self::bake`]. Pipelines are cached per stage, so a
    /// param change creates none.
    ///
    /// Fails before allocating anything ([`budget::check`]), naming the
    /// pass, when a pass grid exceeds the device's
    /// `max_texture_dimension_2d` or one stage samples more passes than
    /// `max_sampled_textures_per_shader_stage`; and, naming the largest
    /// passes, when the bake's peak memory is over [`Self::memory_budget`];
    /// and at once when the device is lost ([`Self::health`]).
    pub fn bake_staged(&self, staged: &Staged, width: u32, height: u32) -> Result<Baked, GpuError> {
        self.bake_staged_timed(staged, width, height)
            .map(|(b, _)| b)
    }

    /// [`Self::bake_staged`], also returning where its time went, with one
    /// [`SubmissionTiming`] per pass submission and per band of the main
    /// stage.
    pub fn bake_staged_timed(
        &self,
        staged: &Staged,
        width: u32,
        height: u32,
    ) -> Result<(Baked, BakeTiming), GpuError> {
        let baked = self.bake_staged_with_timed(staged, width, height, &mut NoHooks)?;
        Ok(baked.expect("NoHooks never stops a bake"))
    }

    /// [`Self::bake_staged`] with the caller in the loop (docs/DESIGN.md
    /// §19.9): pass textures that `hooks` kept are reused, and the passes
    /// only they read are not run ([`isoline_core::stages::plan`]); each
    /// computed pass's texture is handed to `hooks` once its submission has
    /// finished; and `hooks` can stop the bake before each submission and
    /// before the output stage, which returns `Ok(None)`. Each submission is
    /// waited for before the next is recorded, so the progress reported is
    /// work done, not work queued. A dispatch is never stopped half-way.
    pub fn bake_staged_with(
        &self,
        staged: &Staged,
        width: u32,
        height: u32,
        hooks: &mut dyn StageHooks<wgpu::Texture>,
    ) -> Result<Option<Baked>, GpuError> {
        self.bake_staged_with_timed(staged, width, height, hooks)
            .map(|b| b.map(|(b, _)| b))
    }

    /// [`Self::bake_staged_with`], also returning where its time went (as
    /// [`Self::bake_staged_timed`]; a [`Submission::Passes`] spans the first
    /// to the last pass run in it, and may include reused ones in between).
    pub fn bake_staged_with_timed(
        &self,
        staged: &Staged,
        width: u32,
        height: u32,
        hooks: &mut dyn StageHooks<wgpu::Texture>,
    ) -> Result<Option<(Baked, BakeTiming)>, GpuError> {
        if staged.is_single() {
            return self.bake_timed(&staged.main, width, height).map(Some);
        }
        let start = Instant::now();
        self.check_alive()?;
        staged
            .validate()
            .map_err(|e| err(format!("invalid staged program: {e}")))?;
        let mut t = BakeTiming::default();
        if width == 0 || height == 0 || staged.main.channel_count() == 0 {
            t.total = start.elapsed();
            return Ok(Some((Baked::new(&staged.main, width, height), t)));
        }
        budget::check(staged, width, height, &self.bake_limits()).map_err(err)?;
        let uniform = self.uniform_buffer(&staged.main);
        // Pass stages see the whole bake as one band.
        let upload = Instant::now();
        self.queue.write_buffer(
            &uniform,
            0,
            &wgsl::params_bytes(&staged.main, width, height, 0, height),
        );
        t.upload += upload.elapsed();
        let n = staged.passes.len();
        let mut textures: Vec<Option<wgpu::Texture>> = (0..n).map(|k| hooks.cached(k)).collect();
        let have: Vec<bool> = textures.iter().map(Option::is_some).collect();
        let plan = stages::plan(staged, &have);
        for (tex, &reuse) in textures.iter_mut().zip(&plan.reuse) {
            if !reuse {
                *tex = None;
            }
        }
        let order: Vec<usize> = (0..n).filter(|&k| plan.run[k]).collect();
        let total = order.len();
        let mut done = 0;
        for group in budget::submissions(total, self.per_submission) {
            let ks = &order[group];
            let progress = Progress {
                done,
                total,
                next: Some(&staged.passes[ks[0]].name),
            };
            if !hooks.proceed(progress) {
                return Ok(None);
            }
            let (first, end) = (ks[0], ks[ks.len() - 1]);
            let names = || {
                let (a, b) = (&staged.passes[first], &staged.passes[end]);
                if ks.len() == 1 {
                    format!("pass `{}`", a.name)
                } else {
                    format!("passes `{}`–`{}`", a.name, b.name)
                }
            };
            let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("isoline passes"),
                });
            for &k in ks {
                let tex = self.record_pass(
                    staged, k, width, height, &uniform, &textures, &mut enc, &mut t,
                )?;
                textures[k] = Some(tex);
            }
            let run = Instant::now();
            let index = self.queue.submit([enc.finish()]);
            let failed = pollster::block_on(scope.pop());
            let oom = pollster::block_on(oom.pop());
            if let Some(e) = failed {
                return Err(err(format!("GPU bake of {} failed: {e}", names())));
            }
            if let Some(e) = oom {
                return Err(err(format!(
                    "the GPU ran out of memory running {} ({e}); lower {} or use --backend cpu",
                    names(),
                    budget::BUDGET_ENV
                )));
            }
            self.wait(index)?;
            t.add_submission(Submission::Passes(first..end + 1), run.elapsed());
            for &k in ks {
                if let Some(tex) = &textures[k] {
                    hooks.computed(k, tex);
                }
            }
            done += ks.len();
            // Freed once their last reader has run.
            for (tex, &l) in textures.iter_mut().zip(&plan.last) {
                if l <= end {
                    *tex = None;
                }
            }
        }
        let progress = Progress {
            done,
            total,
            next: None,
        };
        if !hooks.proceed(progress) {
            return Ok(None);
        }
        let out = self.bake_main(
            &staged.main,
            width,
            height,
            &staged.passes,
            &textures,
            &mut t,
        )?;
        t.total = start.elapsed();
        Ok(Some((out, t)))
    }

    fn uniform_buffer(&self, program: &Program) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("isoline params"),
            size: wgsl::params_size(program),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// The bind group of a stage: the uniforms, its target, then the textures
    /// of the passes it reads, in pass order.
    fn bind_group(
        &self,
        layout: LayoutKey,
        uniform: &wgpu::Buffer,
        target: wgpu::BindingResource<'_>,
        reads: &[&wgpu::Texture],
    ) -> wgpu::BindGroup {
        let views: Vec<wgpu::TextureView> = reads
            .iter()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()))
            .collect();
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: target,
            },
        ];
        for (k, v) in views.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: wgsl::FIRST_TEXTURE + k as u32,
                resource: wgpu::BindingResource::TextureView(v),
            });
        }
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("isoline"),
            layout: &self.layout(layout).bind,
            entries: &entries,
        })
    }

    /// The textures of the passes `program` reads, in pass order.
    fn reads<'a>(
        program: &Program,
        textures: &'a [Option<wgpu::Texture>],
    ) -> Vec<&'a wgpu::Texture> {
        program
            .passes_read()
            .into_iter()
            .map(|p| {
                textures[p as usize]
                    .as_ref()
                    .expect("a pass is read after its texture was freed")
            })
            .collect()
    }

    /// Record pass `k` into `enc`: one dispatch into a new texture on its
    /// grid. An image input is uploaded instead, and an operator pass's
    /// uniforms and weights are written by the queue (both before `enc` is
    /// submitted).
    #[allow(clippy::too_many_arguments)]
    fn record_pass(
        &self,
        staged: &Staged,
        k: usize,
        width: u32,
        height: u32,
        uniform: &wgpu::Buffer,
        textures: &[Option<wgpu::Texture>],
        enc: &mut wgpu::CommandEncoder,
        t: &mut BakeTiming,
    ) -> Result<wgpu::Texture, GpuError> {
        let pass: &Pass = &staged.passes[k];
        let program = match &pass.kind {
            PassKind::Eval(program) => program,
            PassKind::Image(image) => {
                let upload = Instant::now();
                let tex = self.upload_image(&pass.name, image);
                t.upload += upload.elapsed();
                return Ok(tex);
            }
            _ => return self.record_kernel(staged, k, width, height, textures, enc, t),
        };
        let (w, h) = pass.res.size(width, height);
        let target = Target::Texture {
            channels: pass.channels,
        };
        let layout = LayoutKey {
            target,
            textures: program.passes_read().len() as u32,
            weights: false,
        };
        let pipeline = self.pipeline(
            &wgsl::generate_stage(program, target, &staged.passes),
            layout,
            t,
        )?;
        let tex = self.pass_texture(pass, w, h);
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = self.bind_group(
            layout,
            uniform,
            wgpu::BindingResource::TextureView(&view),
            &Self::reads(program, textures),
        );
        let groups = (w.div_ceil(wgsl::WORKGROUP), h.div_ceil(wgsl::WORKGROUP));
        record_dispatch(enc, &pass.name, &pipeline, &bind, groups);
        Ok(tex)
    }

    /// A storage texture for pass `pass` on a `w × h` grid.
    fn pass_texture(&self, pass: &Pass, w: u32, h: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(&pass.name),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: texture_format(pass.channels),
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    /// Record an operator pass (§19.5) into `enc`: its fixed kernel over the
    /// texture of the pass it reads, with its own uniform block and, for the
    /// blur, the host's weights. One dispatch into a new texture.
    #[allow(clippy::too_many_arguments)]
    fn record_kernel(
        &self,
        staged: &Staged,
        k: usize,
        width: u32,
        height: u32,
        textures: &[Option<wgpu::Texture>],
        enc: &mut wgpu::CommandEncoder,
        t: &mut BakeTiming,
    ) -> Result<wgpu::Texture, GpuError> {
        let pass = &staged.passes[k];
        let (w, h) = pass.res.size(width, height);
        let uniforms = &staged.main.uniforms;
        let (source, entry) = wgsl::kernel_source(pass).expect("an operator pass");
        let weights = wgsl::kernel_weights(pass, w, h, uniforms);
        let layout = LayoutKey {
            target: Target::Texture {
                channels: pass.channels,
            },
            textures: wgsl::kernel_textures(pass),
            weights: weights.is_some(),
        };
        let pipeline = self.pipeline_entry(&source, layout, entry, t)?;
        let upload = Instant::now();
        let bytes = wgsl::kernel_params(pass, w, h, uniforms);
        let params = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("isoline kernel params"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&params, 0, &bytes);
        t.upload += upload.elapsed();
        let tex = self.pass_texture(pass, w, h);
        let out = tex.create_view(&wgpu::TextureViewDescriptor::default());
        // The passes it reads, in order; a hydraulic step before the first
        // has no flux and binds its state in that slot too (unread).
        let mut reads = pass.passes_read();
        while (reads.len() as u32) < layout.textures {
            reads.push(reads[0]);
        }
        let srcs: Vec<wgpu::TextureView> = reads
            .iter()
            .map(|&q| {
                textures[q as usize]
                    .as_ref()
                    .expect("a pass is read after its texture was freed")
                    .create_view(&wgpu::TextureViewDescriptor::default())
            })
            .collect();
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&out),
            },
        ];
        for (k, view) in srcs.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: wgsl::FIRST_TEXTURE + k as u32,
                resource: wgpu::BindingResource::TextureView(view),
            });
        }
        let upload = Instant::now();
        let weights_buf = weights.map(|wt| {
            let bytes: Vec<u8> = wt.iter().flat_map(|x| x.to_le_bytes()).collect();
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("isoline blur weights"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&buf, 0, &bytes);
            buf
        });
        t.upload += upload.elapsed();
        if let Some(buf) = &weights_buf {
            entries.push(wgpu::BindGroupEntry {
                binding: wgsl::FIRST_TEXTURE + layout.textures,
                resource: buf.as_entire_binding(),
            });
        }
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("isoline kernel"),
            layout: &self.layout(layout).bind,
            entries: &entries,
        });
        let groups = if matches!(pass.kind, PassKind::EdtColumns { .. }) {
            (w.div_ceil(wgsl::COLUMN_WORKGROUP), 1)
        } else {
            (w.div_ceil(wgsl::WORKGROUP), h.div_ceil(wgsl::WORKGROUP))
        };
        record_dispatch(enc, &pass.name, &pipeline, &bind, groups);
        Ok(tex)
    }

    /// Upload an image input (docs/DESIGN.md §11.4) as an `rgba32float`
    /// texture, its texels exactly the decoded `f32` values, so a stage
    /// reads the same numbers as the CPU (with the same manual bilinear).
    fn upload_image(&self, name: &str, image: &ImageData) -> wgpu::Texture {
        let (w, h) = (image.width, image.height);
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(name),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: texture_format(ImageData::CHANNELS as u8),
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        // Planar RGBA to interleaved texels.
        let n = w as usize * h as usize;
        let mut bytes = Vec::with_capacity(n * 16);
        for i in 0..n {
            for c in 0..ImageData::CHANNELS {
                bytes.extend_from_slice(&image.data[c * n + i].to_le_bytes());
            }
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16 * w),
                rows_per_image: Some(h),
            },
            size,
        );
        tex
    }

    /// Bake the main stage in row bands, sampling the pass `textures`.
    fn bake_main(
        &self,
        program: &Program,
        width: u32,
        height: u32,
        passes: &[Pass],
        textures: &[Option<wgpu::Texture>],
        t: &mut BakeTiming,
    ) -> Result<Baked, GpuError> {
        let mut out = Baked::new(program, width, height);
        let nc = program.channel_count();
        if nc == 0 || width == 0 || height == 0 {
            return Ok(out);
        }
        let reads = Self::reads(program, textures);
        let layout = LayoutKey {
            target: Target::Buffer,
            textures: reads.len() as u32,
            weights: false,
        };
        let pipeline = self.pipeline(
            &wgsl::generate_stage(program, Target::Buffer, passes),
            layout,
            t,
        )?;
        let row_bytes = nc as u64 * width as u64 * 4;
        let Some(band_rows) = budget::band_rows(row_bytes, self.max_binding, height) else {
            return Err(err(format!(
                "a single row ({row_bytes} bytes) exceeds the device's storage binding limit"
            )));
        };
        let band_bytes = row_bytes * band_rows as u64;
        let storage = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("isoline out"),
            size: band_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("isoline readback"),
            size: band_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform = self.uniform_buffer(program);
        let bind = self.bind_group(layout, &uniform, storage.as_entire_binding(), &reads);
        let plane = width as usize * height as usize;
        let mut y0 = 0u32;
        while y0 < height {
            let rows = band_rows.min(height - y0);
            let upload = Instant::now();
            let params = wgsl::params_bytes(program, width, height, y0, rows);
            self.queue.write_buffer(&uniform, 0, &params);
            t.upload += upload.elapsed();
            let used = row_bytes * rows as u64;
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("isoline"),
                });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("isoline"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(
                    width.div_ceil(wgsl::WORKGROUP),
                    rows.div_ceil(wgsl::WORKGROUP),
                    1,
                );
            }
            enc.copy_buffer_to_buffer(&storage, 0, &staging, 0, used);
            let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let run = Instant::now();
            let index = self.queue.submit([enc.finish()]);
            if let Some(e) = pollster::block_on(scope.pop()) {
                return Err(err(format!("GPU bake failed: {e}")));
            }
            self.wait(index)?;
            t.add_submission(Submission::Band { y0, rows }, run.elapsed());
            let readback = Instant::now();
            let (tx, rx) = mpsc::channel();
            staging.map_async(wgpu::MapMode::Read, 0..used, move |r| {
                let _ = tx.send(r);
            });
            let polled = self.device.poll(wgpu::PollType::wait_indefinitely());
            self.lost_error()?;
            polled.map_err(|e| err(format!("GPU readback failed: {e}")))?;
            rx.recv()
                .map_err(|_| err("GPU readback was cancelled"))?
                .map_err(|e| err(format!("GPU readback failed: {e}")))?;
            {
                let view = staging
                    .get_mapped_range(0..used)
                    .map_err(|e| err(format!("GPU readback failed: {e}")))?;
                let band_plane = width as usize * rows as usize;
                for c in 0..nc {
                    let src = &view[c * band_plane * 4..(c + 1) * band_plane * 4];
                    let dst_start = c * plane + y0 as usize * width as usize;
                    let dst = &mut out.data[dst_start..dst_start + band_plane];
                    let (words, _) = src.as_chunks::<4>();
                    for (d, b) in dst.iter_mut().zip(words) {
                        *d = f32::from_le_bytes(*b);
                    }
                }
            }
            staging.unmap();
            t.readback += readback.elapsed();
            y0 += rows;
        }
        Ok(out)
    }

    /// Bake with a forced maximum band height (for testing the banding path).
    #[doc(hidden)]
    pub fn with_max_binding(mut self, bytes: u64) -> Gpu {
        self.max_binding = bytes;
        self.overrides.max_binding = Some(bytes);
        self
    }
}

/// Record one dispatch of `groups` workgroups into `enc`.
fn record_dispatch(
    enc: &mut wgpu::CommandEncoder,
    name: &str,
    pipeline: &wgpu::ComputePipeline,
    bind: &wgpu::BindGroup,
    groups: (u32, u32),
) {
    let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some(name),
        timestamp_writes: None,
    });
    cpass.set_pipeline(pipeline);
    cpass.set_bind_group(0, bind, &[]);
    cpass.dispatch_workgroups(groups.0, groups.1, 1);
}
