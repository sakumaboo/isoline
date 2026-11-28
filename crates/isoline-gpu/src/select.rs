//! Which adapter a device opens and which shader compiler DX12 uses
//! (docs/design/backends.md#choosing-an-adapter).
//!
//! wgpu's own choices are left implicit and, for DX12, unsafe: by default
//! (`Dx12Compiler::Auto`) wgpu loads `dxcompiler.dll` from the DLL search
//! path, so a copy another program put on `PATH` is used, and a bad one
//! crashes the process on the first shader compile (#144). isoline makes
//! both choices itself.

use std::path::{Path, PathBuf};

/// The environment variables that steer the choice, read once per open.
#[derive(Clone, Debug, Default)]
pub(crate) struct Env {
    /// `WGPU_BACKEND`: a comma-separated list of backends to consider.
    pub backend: Option<String>,
    /// `WGPU_ADAPTER_NAME`: a case-insensitive substring of the adapter's name.
    pub adapter_name: Option<String>,
    /// `WGPU_DX12_COMPILER`: `fxc`, `dxc` (alias `dynamicdxc`), `staticdxc` or `auto`.
    pub dx12_compiler: Option<String>,
}

impl Env {
    pub fn read() -> Env {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Env {
            backend: var("WGPU_BACKEND"),
            adapter_name: var("WGPU_ADAPTER_NAME"),
            dx12_compiler: var("WGPU_DX12_COMPILER"),
        }
    }

    /// The backends to consider: `WGPU_BACKEND`'s, or all of them.
    pub fn backends(&self) -> wgpu::Backends {
        match &self.backend {
            Some(v) => wgpu::Backends::from_comma_list(v),
            None => wgpu::Backends::all(),
        }
    }

    /// How the adapter was chosen, for [`crate::GpuInfo::chosen_by`]:
    /// `default`, or the variables that narrowed it.
    pub fn chosen_by(&self) -> String {
        let mut v = Vec::new();
        if let Some(b) = &self.backend {
            v.push(format!("WGPU_BACKEND={b}"));
        }
        if let Some(n) = &self.adapter_name {
            v.push(format!("WGPU_ADAPTER_NAME={n}"));
        }
        if v.is_empty() {
            "default".into()
        } else {
            v.join(", ")
        }
    }
}

/// Lower is preferred. Hardware before software, discrete first (wgpu's
/// `PowerPreference::HighPerformance`).
fn type_rank(t: wgpu::DeviceType) -> u8 {
    match t {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

/// Lower is preferred: Vulkan or Metal, then DX12, then GL. On Windows an
/// NVIDIA or AMD adapter usually has both Vulkan and DX12; Vulkan compiles
/// our shaders faster and does not depend on a DXC install.
fn backend_rank(b: wgpu::Backend) -> u8 {
    match b {
        wgpu::Backend::Vulkan | wgpu::Backend::Metal => 0,
        wgpu::Backend::Dx12 => 1,
        wgpu::Backend::Gl => 2,
        wgpu::Backend::BrowserWebGpu => 3,
        wgpu::Backend::Noop => 4,
    }
}

/// The adapters to try, best first, as indices into `adapters`: those whose
/// name contains `name` (case-insensitive) when it is given, ranked by
/// device type, then backend, then enumeration order. Empty when none
/// match.
pub(crate) fn rank(adapters: &[wgpu::AdapterInfo], name: Option<&str>) -> Vec<usize> {
    let name = name.map(str::to_lowercase);
    let mut v: Vec<usize> = (0..adapters.len())
        .filter(|&i| match &name {
            Some(n) => adapters[i].name.to_lowercase().contains(n),
            None => true,
        })
        .collect();
    v.sort_by_key(|&i| {
        let a = &adapters[i];
        (type_rank(a.device_type), backend_rank(a.backend), i)
    });
    v
}

/// The DX12 shader compiler to use, and how [`crate::GpuInfo`] names it.
///
/// - `WGPU_DX12_COMPILER`, when set to a value wgpu accepts, wins: `dxc`
///   loads `dxcompiler.dll` from the DLL search path, as the user asked.
/// - Otherwise a `dxcompiler.dll` next to the executable, by its full path
///   (ship `dxil.dll` beside it).
/// - Otherwise FXC (`d3dcompiler_47.dll`, part of Windows).
///
/// Never wgpu's `Auto`, which would take a `dxcompiler.dll` from anywhere
/// on `PATH` (#144).
pub(crate) fn dx12_compiler(
    env: Option<&str>,
    exe_dir: Option<&Path>,
) -> (wgpu::Dx12Compiler, String) {
    if let Some(v) = env {
        match v.parse::<wgpu::Dx12Compiler>() {
            Ok(c) => {
                let label = format!("{} (WGPU_DX12_COMPILER={v})", compiler_name(&c));
                return (c, label);
            }
            Err(expected) => {
                eprintln!("isoline-gpu: ignoring WGPU_DX12_COMPILER={v}: {expected}");
            }
        }
    }
    if let Some(dll) = exe_dir
        .map(|d| d.join("dxcompiler.dll"))
        .filter(|p| p.is_file())
    {
        let c = wgpu::Dx12Compiler::DynamicDxc {
            dxc_path: dll.to_string_lossy().into_owned(),
        };
        let label = compiler_name(&c);
        return (c, label);
    }
    (wgpu::Dx12Compiler::Fxc, "FXC".into())
}

fn compiler_name(c: &wgpu::Dx12Compiler) -> String {
    match c {
        wgpu::Dx12Compiler::Fxc => "FXC".into(),
        wgpu::Dx12Compiler::DynamicDxc { dxc_path } => format!("DXC {dxc_path}"),
        wgpu::Dx12Compiler::StaticDxc => "static DXC".into(),
        wgpu::Dx12Compiler::Auto => "wgpu auto (DXC from the DLL search path, else FXC)".into(),
    }
}

/// The directory of the running executable, where a bundled
/// `dxcompiler.dll` would be.
pub(crate) fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, backend: wgpu::Backend, ty: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            ..wgpu::AdapterInfo::new(ty, backend)
        }
    }

    #[test]
    fn vulkan_is_preferred_over_dx12_on_the_same_gpu() {
        use wgpu::{Backend::*, DeviceType::*};
        let a = [
            info("Microsoft Basic Render Driver", Dx12, Cpu),
            info("NVIDIA GeForce RTX 4060", Dx12, DiscreteGpu),
            info("Intel UHD", Vulkan, IntegratedGpu),
            info("NVIDIA GeForce RTX 4060", Vulkan, DiscreteGpu),
            info("NVIDIA GeForce RTX 4060/PCIe/SSE2", Gl, DiscreteGpu),
        ];
        assert_eq!(rank(&a, None), vec![3, 1, 4, 2, 0]);
        // Hardware DX12 beats a software Vulkan.
        let b = [
            info("llvmpipe", Vulkan, Cpu),
            info("NVIDIA", Dx12, DiscreteGpu),
        ];
        assert_eq!(rank(&b, None), vec![1, 0]);
    }

    #[test]
    fn adapter_name_filters_case_insensitively() {
        use wgpu::{Backend::*, DeviceType::*};
        let a = [
            info("NVIDIA GeForce RTX 4060", Vulkan, DiscreteGpu),
            info("Intel(R) UHD Graphics", Dx12, IntegratedGpu),
            info("Intel(R) UHD Graphics", Vulkan, IntegratedGpu),
        ];
        assert_eq!(rank(&a, Some("intel")), vec![2, 1]);
        assert!(rank(&a, Some("radeon")).is_empty());
    }

    #[test]
    fn chosen_by_names_the_variables() {
        assert_eq!(Env::default().chosen_by(), "default");
        let e = Env {
            backend: Some("dx12".into()),
            adapter_name: Some("nvidia".into()),
            dx12_compiler: None,
        };
        assert_eq!(e.chosen_by(), "WGPU_BACKEND=dx12, WGPU_ADAPTER_NAME=nvidia");
        assert_eq!(e.backends(), wgpu::Backends::DX12);
        assert_eq!(Env::default().backends(), wgpu::Backends::all());
    }

    #[test]
    fn dx12_compiler_never_searches_path_by_default() {
        let dir = std::env::temp_dir().join(format!("isoline-dxc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // No DLL next to the executable: FXC.
        let (c, label) = dx12_compiler(None, Some(&dir));
        assert!(matches!(c, wgpu::Dx12Compiler::Fxc));
        assert_eq!(label, "FXC");
        assert!(matches!(
            dx12_compiler(None, None).0,
            wgpu::Dx12Compiler::Fxc
        ));
        // A bundled one, by its full path.
        let dll = dir.join("dxcompiler.dll");
        std::fs::write(&dll, b"").unwrap();
        let (c, _) = dx12_compiler(None, Some(&dir));
        let want = dll.to_string_lossy().into_owned();
        assert!(
            matches!(&c, wgpu::Dx12Compiler::DynamicDxc { dxc_path } if *dxc_path == want),
            "{c:?}"
        );
        std::fs::remove_file(&dll).unwrap();
        // The variable wins; a bad value is ignored.
        let (c, label) = dx12_compiler(Some("dxc"), Some(&dir));
        assert!(
            matches!(&c, wgpu::Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == "dxcompiler.dll"),
            "{c:?}"
        );
        assert_eq!(label, "DXC dxcompiler.dll (WGPU_DX12_COMPILER=dxc)");
        assert!(matches!(
            dx12_compiler(Some("nope"), Some(&dir)).0,
            wgpu::Dx12Compiler::Fxc
        ));
        let _ = std::fs::remove_dir(&dir);
    }
}
