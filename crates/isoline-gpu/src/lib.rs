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

pub mod wgsl;

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use isoline_core::{Baked, Program};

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

/// A headless GPU device plus a pipeline cache.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    cache: Mutex<HashMap<u64, Arc<wgpu::ComputePipeline>>>,
    /// Pipelines created so far (cache misses).
    created: AtomicUsize,
    max_binding: u64,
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
        // Errors are captured with error scopes; never panic on stray ones.
        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| {
            eprintln!("isoline-gpu: uncaptured wgpu error: {e}");
        }));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("isoline"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("isoline"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let max_binding =
            (limits.max_storage_buffer_binding_size as u64).min(limits.max_buffer_size);
        Ok(Gpu {
            device,
            queue,
            info,
            layout,
            pipeline_layout,
            cache: Mutex::new(HashMap::new()),
            created: AtomicUsize::new(0),
            max_binding,
        })
    }

    /// e.g. `NVIDIA GeForce RTX 4070 (Vulkan)`
    pub fn adapter_name(&self) -> String {
        format!("{} ({:?})", self.info.name, self.info.backend)
    }

    /// Is this a software (CPU) adapter such as lavapipe or WARP?
    pub fn is_software(&self) -> bool {
        self.info.device_type == wgpu::DeviceType::Cpu
    }

    /// How many compute pipelines this device has created: one per program
    /// structure baked, whatever its uniform values.
    pub fn pipelines_created(&self) -> usize {
        self.created.load(Ordering::Relaxed)
    }

    fn pipeline(&self, source: &str) -> Result<Arc<wgpu::ComputePipeline>, GpuError> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        source.hash(&mut h);
        let key = h.finish();
        if let Some(p) = self.cache.lock().unwrap().get(&key) {
            return Ok(p.clone());
        }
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
                layout: Some(&self.pipeline_layout),
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
        if let Some(e) = pollster::block_on(scope.pop()) {
            return Err(err(format!("generated WGSL failed to compile: {e}")));
        }
        let p = Arc::new(pipeline);
        self.created.fetch_add(1, Ordering::Relaxed);
        self.cache.lock().unwrap().insert(key, p.clone());
        Ok(p)
    }

    /// Bake `program` at `width × height`. The pipeline comes from the cache
    /// when a program of the same structure was baked before (see
    /// [`Self::pipelines_created`]).
    pub fn bake(&self, program: &Program, width: u32, height: u32) -> Result<Baked, GpuError> {
        let mut out = Baked::new(program, width, height);
        let nc = program.channel_count();
        if nc == 0 || width == 0 || height == 0 {
            return Ok(out);
        }
        if program.ops.iter().any(|op| op.pass().is_some()) {
            return Err(err(
                "this graph reads passes, which the GPU backend cannot bake yet; use --backend cpu",
            ));
        }
        let pipeline = self.pipeline(&wgsl::generate(program))?;
        let row_bytes = nc as u64 * width as u64 * 4;
        if row_bytes > self.max_binding {
            return Err(err(format!(
                "a single row ({row_bytes} bytes) exceeds the device's storage binding limit"
            )));
        }
        let band_rows = ((self.max_binding / row_bytes).min(height as u64)).max(1) as u32;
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
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("isoline params"),
            size: wgsl::params_size(program),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("isoline"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: storage.as_entire_binding(),
                },
            ],
        });
        let plane = width as usize * height as usize;
        let mut y0 = 0u32;
        while y0 < height {
            let rows = band_rows.min(height - y0);
            let params = wgsl::params_bytes(program, width, height, y0, rows);
            self.queue.write_buffer(&uniform, 0, &params);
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
            self.queue.submit([enc.finish()]);
            if let Some(e) = pollster::block_on(scope.pop()) {
                return Err(err(format!("GPU bake failed: {e}")));
            }
            let (tx, rx) = mpsc::channel();
            staging.map_async(wgpu::MapMode::Read, 0..used, move |r| {
                let _ = tx.send(r);
            });
            self.device
                .poll(wgpu::PollType::wait_indefinitely())
                .map_err(|e| err(format!("GPU device lost while baking: {e}")))?;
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
            y0 += rows;
        }
        Ok(out)
    }

    /// Bake with a forced maximum band height (for testing the banding path).
    #[doc(hidden)]
    pub fn with_max_binding(mut self, bytes: u64) -> Gpu {
        self.max_binding = bytes;
        self
    }
}
