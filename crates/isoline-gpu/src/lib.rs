//! The GPU backend: WGSL codegen and baking with headless wgpu.
//!
//! No window or surface is ever created: the adapter is requested with
//! `compatible_surface: None`, so this works on servers and CI machines
//! (including software adapters such as lavapipe or WARP). Large images are
//! baked in row bands so a single storage binding stays within the device
//! limits. Compiled pipelines are cached by a hash of the WGSL source, which
//! depends only on a program's structure: its uniform slots (params, docs/
//! docs/design/compiler.md) are written to the uniform buffer on every bake, so a
//! program that differs only in them reuses the pipeline.
//!
//! **Stages** (docs/design/passes.md). [`Gpu::bake_staged`] runs a [`Staged`]
//! program's passes in order, one compute dispatch each, recorded into
//! submissions of at most [`budget::PASSES_PER_SUBMISSION`] passes, into
//! intermediate `r32float` / `rgba32float` textures on their own grids; the
//! main stage then samples those textures while it writes the output in row
//! bands as above. Pass reads are hand-written bilinear from `textureLoad`,
//! mirroring [`isoline_core::sample`]. Each pass texture is dropped once the
//! submission of the last stage that reads it is submitted. Before anything
//! is allocated, the bake is checked against the device's limits and a
//! memory budget ([`budget`]). A program without passes bakes exactly as
//! [`Gpu::bake`] does. An image input (`image()`, docs/design/compiler.md) is a
//! pass whose texture is uploaded from its decoded `f32` texels instead of
//! computed.
//! An operator pass (`blur`, `distance_transform`, docs/design/passes.md) is a fixed WGSL
//! kernel over the texture of the pass it reads; the blur's weights are
//! computed on the host and uploaded, so both backends use the same ones
//! (docs/design/passes.md).

pub mod budget;
mod health;
mod select;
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

/// The pipeline cache's key for a stage: its WGSL, layout and entry point.
fn pipeline_key(source: &str, layout: LayoutKey, entry: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut h);
    layout.hash(&mut h);
    entry.hash(&mut h);
    h.finish()
}

/// Every compute pipeline a bake of `staged` looks up, as the bake does:
/// each computed pass (its WGSL, or its operator's kernel), then the main
/// stage. An image input has none.
fn stage_pipelines(staged: &Staged) -> Vec<(String, LayoutKey, &'static str)> {
    let mut v = Vec::new();
    for pass in &staged.passes {
        let target = Target::Texture {
            channels: pass.channels,
        };
        match &pass.kind {
            PassKind::Eval(program) => {
                let layout = LayoutKey {
                    target,
                    textures: program.passes_read().len() as u32,
                    weights: false,
                };
                let source = wgsl::generate_stage(program, target, &staged.passes);
                v.push((source, layout, "main"));
            }
            PassKind::Image(_) => {}
            _ => {
                let (source, entry) = wgsl::kernel_source(pass).expect("an operator pass");
                let layout = LayoutKey {
                    target,
                    textures: wgsl::kernel_textures(pass),
                    weights: matches!(pass.kind, PassKind::Blur { .. }),
                };
                v.push((source, layout, entry));
            }
        }
    }
    let layout = LayoutKey {
        target: Target::Buffer,
        textures: staged.main.passes_read().len() as u32,
        weights: false,
    };
    let passes: &[Pass] = if staged.is_single() {
        &[]
    } else {
        &staged.passes
    };
    v.push((
        wgsl::generate_stage(&staged.main, Target::Buffer, passes),
        layout,
        "main",
    ));
    v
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
    /// On DX12, the shader compiler: `FXC`, or `DXC <path>` for a
    /// `dxcompiler.dll` next to the executable, with
    /// ` (WGPU_DX12_COMPILER=…)` when that variable chose it. `None` on
    /// other backends (docs/design/backends.md#choosing-an-adapter).
    pub shader_compiler: Option<String>,
    /// How the adapter was chosen: `default` (isoline's ranking), or the
    /// `WGPU_BACKEND` / `WGPU_ADAPTER_NAME` settings that narrowed it.
    pub chosen_by: String,
}

/// Settings made with the `with_*` builders. They belong to a handle, not to
/// its device, so [`Gpu::reset`] keeps them and two handles on the shared
/// device can differ in them.
#[derive(Clone, Copy, Debug, Default)]
struct Overrides {
    budget: Option<u64>,
    per_submission: Option<usize>,
    max_binding: Option<u64>,
}

/// One opened wgpu device: the adapter's info and limits, the device and
/// queue, the pipeline cache and the device's health. Every handle on the
/// device shares it.
struct Core {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    /// [`GpuInfo::shader_compiler`] and [`GpuInfo::chosen_by`].
    shader_compiler: Option<String>,
    chosen_by: String,
    limits: wgpu::Limits,
    layouts: Mutex<HashMap<LayoutKey, Arc<Layout>>>,
    cache: Mutex<HashMap<u64, Arc<wgpu::ComputePipeline>>>,
    /// Pipelines created so far (cache misses).
    created: AtomicUsize,
    /// The device's largest storage binding, in bytes.
    max_binding: u64,
    /// The default memory budget of a staged bake, in bytes ([`budget`]).
    budget: u64,
    /// Written by wgpu's device-lost callback and uncaptured-error handler.
    health: Arc<Mutex<health::State>>,
}

/// The process's shared device (docs/design/backends.md), opened by the first
/// [`Gpu::shared`] and replaced by [`Gpu::reset`] on a shared handle.
static SHARED: Mutex<Option<Arc<Core>>> = Mutex::new(None);

#[derive(Clone)]
enum Source {
    /// The process's shared device, looked up on every call, so a reset by
    /// any handle reaches this one too.
    Shared,
    /// A device of this handle's own ([`Gpu::new`]).
    Own(Arc<Core>),
}

/// A handle on a headless GPU device and its pipeline cache.
///
/// **One device per process** (docs/design/backends.md). [`Gpu::shared`] is the
/// handle to use: every caller in the process (the editor's preview, its
/// `:bake` and export, `watch`, `mcp`, the tests) gets the same wgpu
/// `Instance`, `Device`, queue and pipeline cache, opened lazily on the
/// first call. A handle is cheap to clone. [`Gpu::new`] opens a device of
/// its own, for the rare caller that must not share one.
///
/// **Threads.** A `Gpu` is `Send + Sync`, and bakes from several threads run
/// concurrently on the shared device: they are not serialised. wgpu's
/// device and queue are thread-safe, and the error scopes a bake checks are
/// per thread, so each bake sees only its own errors; the queue interleaves
/// their submissions.
///
/// **Device loss.** The device can be lost while the process runs (a driver
/// reset such as a Windows TDR, an unplugged eGPU, a crashed driver). wgpu's
/// device-lost callback and uncaptured errors are recorded and reported by
/// [`Gpu::health`]; a bake on a lost device fails at once with an error that
/// says so. A lost device never comes back: [`Gpu::reset`] opens a new one
/// in its place, keeping the handle's `with_*` settings (the pipeline cache
/// starts empty). On a shared handle that replaces the shared device for
/// every handle; bakes already running keep the old device until they end,
/// and finish on it or fail cleanly if it is lost.
#[derive(Clone)]
pub struct Gpu {
    source: Source,
    overrides: Overrides,
}

/// A handle resolved to its device for one call: the device, and the
/// handle's settings over the device's defaults. It holds its own reference
/// to the device, so a reset during a bake leaves the bake on its device.
struct Dev {
    core: Arc<Core>,
    max_binding: u64,
    budget: u64,
    per_submission: usize,
}

impl std::ops::Deref for Dev {
    type Target = Core;
    fn deref(&self) -> &Core {
        &self.core
    }
}

/// The layout entry of a texture read with `textureLoad` (never through a
/// sampler, docs/design/passes.md) at `binding`. Pass textures use it, and so can any other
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
/// for one, else `rgba32float` (docs/design/passes.md). Both allow storage writes and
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
            .field("adapter", &self.dev().info.name)
            .field("shared", &self.is_shared())
            .finish()
    }
}

impl Core {
    /// Open the best available adapter headlessly
    /// (docs/design/backends.md#choosing-an-adapter): among those
    /// `WGPU_BACKEND` and `WGPU_ADAPTER_NAME` allow, hardware before
    /// software, discrete first, Vulkan or Metal before DX12 before GL. When
    /// the best one's device fails to open, the next is tried, with a
    /// one-line note. DX12 compiles with FXC unless a `dxcompiler.dll` sits
    /// next to the executable or `WGPU_DX12_COMPILER` says otherwise.
    fn open() -> Result<Arc<Core>, GpuError> {
        pollster::block_on(Self::open_async()).map(Arc::new)
    }

    async fn open_async() -> Result<Core, GpuError> {
        let env = select::Env::read();
        let (compiler, compiler_label) =
            select::dx12_compiler(env.dx12_compiler.as_deref(), select::exe_dir().as_deref());
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = env.backends();
        desc.backend_options.dx12.shader_compiler = compiler;
        let instance = wgpu::Instance::new(desc);
        let adapters = instance.enumerate_adapters(env.backends()).await;
        let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(|a| a.get_info()).collect();
        let order = select::rank(&infos, env.adapter_name.as_deref());
        if order.is_empty() {
            return Err(err(match &env.adapter_name {
                Some(n) if !infos.is_empty() => {
                    let found: Vec<String> = infos
                        .iter()
                        .map(|i| format!("{} ({:?})", i.name, i.backend))
                        .collect();
                    format!(
                        "no GPU adapter matches WGPU_ADAPTER_NAME={n} (found: {})",
                        found.join(", ")
                    )
                }
                _ if env.backend.is_some() => {
                    format!("no GPU adapter available for {}", env.chosen_by())
                }
                _ => "no GPU adapter available".to_string(),
            }));
        }
        let mut failed: Vec<String> = Vec::new();
        let mut opened = None;
        for &i in &order {
            let adapter = &adapters[i];
            let limits = adapter.limits();
            match adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some("isoline"),
                    required_limits: limits.clone(),
                    ..Default::default()
                })
                .await
            {
                Ok(dq) => {
                    opened = Some((i, limits, dq));
                    break;
                }
                Err(e) => {
                    let name = format!("{} ({:?})", infos[i].name, infos[i].backend);
                    eprintln!("isoline-gpu: could not open {name}: {e}; trying the next adapter");
                    failed.push(format!("{name}: {e}"));
                }
            }
        }
        let Some((i, limits, (device, queue))) = opened else {
            return Err(err(format!(
                "could not open GPU device: {}",
                failed.join("; ")
            )));
        };
        let info = infos[i].clone();
        let shader_compiler = (info.backend == wgpu::Backend::Dx12).then_some(compiler_label);
        let chosen_by = env.chosen_by();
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
        let max_binding = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let env = std::env::var(budget::BUDGET_ENV).ok();
        let memory = match budget::budget_from_env(env.as_deref()) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("isoline-gpu: {e}; using the default budget");
                None
            }
        };
        let memory = memory.unwrap_or_else(|| budget::default_budget(info.device_type));
        Ok(Core {
            device,
            queue,
            info,
            shader_compiler,
            chosen_by,
            limits,
            layouts: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            created: AtomicUsize::new(0),
            max_binding,
            budget: memory,
            health,
        })
    }
}

/// The shared device's slot. A panic while it was held cannot leave it
/// half-written (it is only ever replaced whole), so poisoning is ignored.
fn shared_slot() -> std::sync::MutexGuard<'static, Option<Arc<Core>>> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gpu {
    /// A handle on the process's shared device (docs/design/backends.md): the
    /// first call opens it, then every caller on any thread gets the same
    /// wgpu `Instance`, `Device`, queue and pipeline cache. Use this rather
    /// than [`Self::new`]. When opening fails, the error is returned and the
    /// next call tries again.
    pub fn shared() -> Result<Gpu, GpuError> {
        let mut slot = shared_slot();
        if slot.is_none() {
            *slot = Some(Core::open()?);
        }
        Ok(Gpu {
            source: Source::Shared,
            overrides: Overrides::default(),
        })
    }

    /// Open a device of this handle's own instead of the shared one: another
    /// wgpu `Instance` and `Device` in the process, with its own pipeline
    /// cache. Chooses its adapter as [`Self::shared`] does. Most
    /// callers want [`Self::shared`].
    pub fn new() -> Result<Gpu, GpuError> {
        Ok(Gpu {
            source: Source::Own(Core::open()?),
            overrides: Overrides::default(),
        })
    }

    /// Is this a handle on the process's shared device ([`Self::shared`])?
    pub fn is_shared(&self) -> bool {
        matches!(self.source, Source::Shared)
    }

    /// This handle's device now, with the handle's settings over the
    /// device's defaults.
    fn dev(&self) -> Dev {
        let core = match &self.source {
            Source::Shared => shared_slot()
                .clone()
                .expect("the shared device is opened before any handle on it"),
            Source::Own(core) => core.clone(),
        };
        let o = self.overrides;
        Dev {
            max_binding: o.max_binding.unwrap_or(core.max_binding),
            budget: o.budget.unwrap_or(core.budget),
            per_submission: o.per_submission.unwrap_or(budget::PASSES_PER_SUBMISSION),
            core,
        }
    }

    /// Replace the device with a newly opened one, as a relaunch would: a
    /// new instance, adapter request, device and empty pipeline cache. The
    /// `with_*` settings are kept. Use it once [`Self::health`] reports the
    /// device lost (or to recover from a device that has become slow).
    ///
    /// On a shared handle this replaces the shared device for every handle
    /// in the process. Bakes already running keep the old device until they
    /// end, and finish on it or fail cleanly if it is lost; it is dropped
    /// after them. On failure the device is left as it was.
    pub fn reset(&mut self) -> Result<(), GpuError> {
        match &mut self.source {
            Source::Shared => {
                // Opened under the lock, so resets from several threads run
                // one at a time and no handle sees a half-replaced device.
                let mut slot = shared_slot();
                *slot = Some(Core::open()?);
            }
            Source::Own(core) => *core = Core::open()?,
        }
        Ok(())
    }

    /// [`Self::reset`] of the shared device, when one is open: every handle
    /// in the process moves to a newly opened device. Returns whether one
    /// was open. When none is, nothing is opened; the next [`Self::shared`]
    /// opens one.
    pub fn reset_shared() -> Result<bool, GpuError> {
        let mut slot = shared_slot();
        if slot.is_none() {
            return Ok(false);
        }
        *slot = Some(Core::open()?);
        Ok(true)
    }

    /// The state of the device: ok, degraded by uncaptured errors, or lost.
    /// Checks the device first, so a loss wgpu has noticed but not yet
    /// reported is included. Once lost, every bake on it fails until
    /// [`Self::reset`].
    pub fn health(&self) -> GpuHealth {
        let d = self.dev();
        let _ = d.device.poll(wgpu::PollType::Poll);
        d.health.lock().unwrap().snapshot()
    }

    /// Destroy the device, as a driver reset would lose it (for tests of
    /// [`Self::health`] and [`Self::reset`]). On a shared handle, every
    /// handle in the process loses it.
    #[doc(hidden)]
    pub fn simulate_device_loss(&self) {
        let d = self.dev();
        d.device.destroy();
        let _ = d.device.poll(wgpu::PollType::Poll);
    }

    /// The adapter and backend this device runs on.
    pub fn info(&self) -> GpuInfo {
        let d = self.dev();
        let i = &d.info;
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
            software: i.device_type == wgpu::DeviceType::Cpu,
            shader_compiler: d.shader_compiler.clone(),
            chosen_by: d.chosen_by.clone(),
        }
    }

    /// How many compute pipelines are in the device's cache now: one per
    /// distinct stage baked on it, by any handle.
    pub fn cached_pipelines(&self) -> usize {
        self.dev().cache.lock().unwrap().len()
    }

    /// e.g. `NVIDIA GeForce RTX 4070 (Vulkan)`
    pub fn adapter_name(&self) -> String {
        let d = self.dev();
        format!("{} ({:?})", d.info.name, d.info.backend)
    }

    /// Is this a software (CPU) adapter such as lavapipe or WARP?
    pub fn is_software(&self) -> bool {
        self.dev().info.device_type == wgpu::DeviceType::Cpu
    }

    /// The memory budget of a staged bake, in bytes: set by
    /// [`Self::with_memory_budget`], else by `ISOLINE_GPU_MEMORY_MIB`, else
    /// by the adapter's type ([`budget::default_budget`]).
    pub fn memory_budget(&self) -> u64 {
        self.dev().budget
    }

    /// This handle with a memory budget of `bytes` for staged bakes.
    pub fn with_memory_budget(mut self, bytes: u64) -> Gpu {
        self.overrides.budget = Some(bytes);
        self
    }

    /// This handle recording at most `n` passes (at least 1) into one GPU
    /// submission instead of [`budget::PASSES_PER_SUBMISSION`]. The output
    /// is the same bit for bit; fewer passes per submission keep each one
    /// shorter (the OS GPU watchdog) and free textures sooner.
    pub fn with_passes_per_submission(mut self, n: usize) -> Gpu {
        self.overrides.per_submission = Some(n.max(1));
        self
    }

    /// Bake with a forced maximum band height (for testing the banding path).
    #[doc(hidden)]
    pub fn with_max_binding(mut self, bytes: u64) -> Gpu {
        self.overrides.max_binding = Some(bytes);
        self
    }

    /// The limits a staged bake is checked against ([`budget::check`]).
    pub fn bake_limits(&self) -> budget::Limits {
        self.dev().bake_limits()
    }

    /// How many compute pipelines the device has created, by any handle on
    /// it: one per program structure baked, whatever its uniform values. One
    /// bake's share is its [`BakeTiming::cache_misses`].
    pub fn pipelines_created(&self) -> usize {
        self.dev().created.load(Ordering::Relaxed)
    }

    /// Would baking `staged` compile a pipeline: is one of its stages' not
    /// in the cache? Cheap next to a compile (it generates the stages' WGSL),
    /// so a caller can compile first, off its own thread, and keep showing
    /// what it had ([`Self::compile_staged`], the editor's preview, #138).
    pub fn needs_compile(&self, staged: &Staged) -> bool {
        let dev = self.dev();
        let cache = dev.cache.lock().unwrap();
        stage_pipelines(staged)
            .iter()
            .any(|(source, layout, entry)| {
                !cache.contains_key(&pipeline_key(source, *layout, entry))
            })
    }

    /// Compile every pipeline that baking `staged` uses and the cache does
    /// not have, without baking; a bake of it (or of any program of its
    /// structure) then compiles nothing. The timing has the pipeline lookups
    /// only (`pipeline`, `compile`, `cache_hits`, `cache_misses`). A driver
    /// compile cannot be interrupted once it started.
    ///
    /// Fails at once when the device is lost, or when a stage's WGSL does not
    /// compile.
    pub fn compile_staged(&self, staged: &Staged) -> Result<BakeTiming, GpuError> {
        let dev = self.dev();
        dev.check_alive()?;
        let start = Instant::now();
        let mut t = BakeTiming::default();
        for (source, layout, entry) in stage_pipelines(staged) {
            dev.pipeline_entry(&source, layout, entry, &mut t)?;
        }
        t.total = start.elapsed();
        Ok(t)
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
        self.dev().bake_timed(program, width, height)
    }

    /// Bake a staged program at `width × height` (the size of the main stage
    /// and of every `auto` pass), docs/design/passes.md. Each pass is one dispatch into its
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

    /// [`Self::bake_staged`] with the caller in the loop (docs/design/passes.md):
    /// pass textures that `hooks` kept are reused, and the passes
    /// only they read are not run ([`isoline_core::stages::plan`]); each
    /// computed pass's texture is handed to `hooks` once its submission has
    /// finished; and `hooks` can stop the bake before each submission and
    /// before the output stage, which returns `Ok(None)`. Each submission is
    /// waited for before the next is recorded, so the progress reported is
    /// work done, not work queued. A dispatch is never stopped half-way.
    ///
    /// The textures `hooks` keeps belong to the device they were made on:
    /// drop them after a [`Self::reset`].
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
        self.dev()
            .bake_staged_with_timed(staged, width, height, hooks)
    }
}

impl Dev {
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

    fn bake_limits(&self) -> budget::Limits {
        budget::Limits {
            max_texture_dimension: self.limits.max_texture_dimension_2d,
            max_sampled_textures: self.limits.max_sampled_textures_per_shader_stage,
            max_binding: self.max_binding,
            budget: self.budget,
            per_submission: self.per_submission,
        }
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
        let key = pipeline_key(source, layout, entry);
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

    /// [`Gpu::bake_timed`] on this device.
    fn bake_timed(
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

    /// [`Gpu::bake_staged_with_timed`] on this device.
    fn bake_staged_with_timed(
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

    /// Record an operator pass (docs/design/passes.md) into `enc`: its fixed kernel over the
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

    /// Upload an image input (docs/design/compiler.md) as an `rgba32float`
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
