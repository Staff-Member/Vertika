//! GPU setup, tuned for a small footprint and a fast start.
//!
//! Vertika creates the wgpu device itself instead of letting egui enumerate
//! every backend: initialising both Vulkan and Direct3D 12 loads two driver
//! stacks, which costs startup time and memory. One backend is tried at a
//! time, Vulkan first, and the first one with a usable GPU wins.
//!
//! Adapter choice: on a test laptop, Vulkan on the discrete GPU had by far
//! the smallest working set (textures live in VRAM, not in shared system
//! memory), then D3D12 on the discrete GPU; either backend on the integrated
//! GPU cost 2-4x more RAM. `WGPU_BACKEND=vulkan|dx12` forces a backend and
//! `WGPU_POWER_PREF=low` prefers the integrated GPU.
//!
//! Vulkan in a window can pace frames unevenly on some laptops (frames now
//! and then shown a refresh late); Direct3D 12 presents through DXGI's flip
//! model. Settings › Advanced picks one (`Graphics`), kept in a file of its
//! own since the GPU is set up before the library opens.

use std::time::{Duration, Instant};

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupExisting};
use eframe::wgpu;

pub static INIT_TIME: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();

/// `Graphics::saved`, once read.
static SAVED: std::sync::Mutex<Option<Graphics>> = std::sync::Mutex::new(None);

/// Which graphics API to use (Windows).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Graphics {
    /// Vulkan, else Direct3D 12.
    Vulkan,
    /// Direct3D 12, else Vulkan.
    Dx12,
}

impl Graphics {
    pub const ALL: [Graphics; 2] = [Graphics::Vulkan, Graphics::Dx12];

    pub fn name(self) -> &'static str {
        match self {
            Graphics::Vulkan => "Vulkan (default)",
            Graphics::Dx12 => "Direct3D 12",
        }
    }

    fn file() -> std::path::PathBuf {
        crate::library::data_dir().join("graphics.txt")
    }

    /// The saved choice (takes effect when Vertika starts). Read from disk
    /// once; Settings asks every frame it's open.
    pub fn saved() -> Self {
        *SAVED.lock().unwrap().get_or_insert_with(|| match std::fs::read_to_string(Self::file()).unwrap_or_default().trim() {
            "dx12" => Graphics::Dx12,
            _ => Graphics::Vulkan,
        })
    }

    pub fn save(self) -> std::io::Result<()> {
        let _ = std::fs::create_dir_all(crate::library::data_dir());
        std::fs::write(Self::file(), if self == Graphics::Dx12 { "dx12" } else { "vulkan" })?;
        *SAVED.lock().unwrap() = Some(self);
        Ok(())
    }
}

pub fn options() -> WgpuConfiguration {
    let started = Instant::now();
    let setup = create().map(WgpuSetup::Existing);
    let _ = INIT_TIME.set(started.elapsed());
    // If nothing could be created here, let egui try its own defaults.
    let mut config = WgpuConfiguration::default();
    if let Some(setup) = setup {
        config.wgpu_setup = setup;
    }
    config
}

fn create() -> Option<WgpuSetupExisting> {
    let order = match wgpu::Backends::from_env() {
        Some(forced) => vec![forced],
        None if !cfg!(windows) => vec![wgpu::Backends::PRIMARY],
        None if Graphics::saved() == Graphics::Dx12 => vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN],
        None => vec![wgpu::Backends::VULKAN, wgpu::Backends::DX12],
    };
    let prefer_integrated =
        std::env::var("WGPU_POWER_PREF").is_ok_and(|v| v.eq_ignore_ascii_case("low"));
    for backends in order {
        let mut backend_options = wgpu::BackendOptions::from_env_or_default();
        // Avoid opportunistically loading dxcompiler.dll (~25-40 MB) for egui's
        // single 2D shader unless WGPU_DX12_COMPILER explicitly asks for it.
        backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc.with_env();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            backend_options,
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let multiple_hw_adapters = adapters
            .iter()
            .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
            .count()
            > 1;
        let Some(adapter) = adapters
            .into_iter()
            .max_by_key(|a| rank(a, prefer_integrated))
        else {
            continue;
        };
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu
            && backends != wgpu::Backends::PRIMARY
        {
            continue;
        }
        #[cfg(windows)]
        if multiple_hw_adapters
            && adapter.get_info().backend == wgpu::Backend::Dx12
            && adapter.get_info().device_type != wgpu::DeviceType::Cpu
        {
            flush_dx12_zombie_devices();
        }
        #[cfg(not(windows))]
        let _ = multiple_hw_adapters;
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("vertika"),
            required_limits: wgpu::Limits {
                // Page tiles are at most 2050 rows; this matches egui's own
                // requirement for large window surfaces.
                max_texture_dimension_2d: 8192,
                // wgpu's default (1,000,000) makes DX12 allocate a ~32 MB
                // shader-visible descriptor heap upfront; Vertika binds at
                // most a few hundred textures/buffers at once.
                max_non_sampler_bindings: 8_192,
                ..wgpu::Limits::default()
            },
            // Page textures are few and large; don't reserve big heaps.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        };
        if let Ok((device, queue)) = pollster::block_on(adapter.request_device(&descriptor)) {
            return Some(WgpuSetupExisting {
                instance,
                adapter,
                device,
                queue,
            });
        }
    }
    None
}

fn rank(adapter: &wgpu::Adapter, prefer_integrated: bool) -> u8 {
    match adapter.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu if !prefer_integrated => 3,
        wgpu::DeviceType::IntegratedGpu if prefer_integrated => 3,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu => 2,
        wgpu::DeviceType::VirtualGpu | wgpu::DeviceType::Other => 1,
        wgpu::DeviceType::Cpu => 0,
    }
}

/// Flushes D3D12Core's deferred device-destruction cache after `enumerate_adapters`
/// drops unused hardware adapters (e.g. an integrated GPU on a dual-GPU laptop).
/// On Windows 11, releasing an unused `ID3D12Device` leaves ~30 MB of working
/// set and private memory parked inside `D3D12Core.dll` until a subsequent
/// `D3D12CreateDevice` call on a different adapter triggers cleanup.
#[cfg(windows)]
fn flush_dx12_zombie_devices() {
    use std::ffi::c_void;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    // IDXGIFactory4: {1bc6ea02-ef36-464f-bf0c-21ca39e5168a}
    const IID_FACTORY4: Guid = Guid(0x1bc6ea02, 0xef36, 0x464f, [0xbf, 0x0c, 0x21, 0xca, 0x39, 0xe5, 0x16, 0x8a]);
    // IDXGIAdapter: {2411e7e1-12ac-4ccf-bd14-9798e8534dc0}
    const IID_ADAPTER: Guid = Guid(0x2411e7e1, 0x12ac, 0x4ccf, [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0]);
    // ID3D12Device: {189819f1-1db6-4b57-be54-1821339b85f7}
    const IID_D3D12_DEVICE: Guid = Guid(0x189819f1, 0x1db6, 0x4b57, [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7]);
    const D3D_FEATURE_LEVEL_11_0: u32 = 0xb000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *mut c_void;
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            unsafe {
                let vtbl = *(obj as *const *const *const c_void);
                let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
                f(obj);
            }
        }
    }

    unsafe {
        let dxgi = GetModuleHandleA(c"dxgi.dll".as_ptr().cast());
        let d3d12 = GetModuleHandleA(c"d3d12.dll".as_ptr().cast());
        if dxgi.is_null() || d3d12.is_null() {
            return;
        }
        let create_factory = GetProcAddress(dxgi, c"CreateDXGIFactory1".as_ptr().cast());
        let create_device = GetProcAddress(d3d12, c"D3D12CreateDevice".as_ptr().cast());
        if create_factory.is_null() || create_device.is_null() {
            return;
        }
        let create_factory: unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32 =
            std::mem::transmute(create_factory);
        let create_device: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> i32 =
            std::mem::transmute(create_device);

        let mut factory: *mut c_void = std::ptr::null_mut();
        if create_factory(&IID_FACTORY4, &mut factory) != 0 || factory.is_null() {
            return;
        }
        // IDXGIFactory4::EnumWarpAdapter is vtable index 27 (IUnknown:3 + IDXGIObject:4 + IDXGIFactory:5 + Factory1:2 + Factory2:11 + Factory3:1 + Factory4:EnumAdapterByLuid=26, EnumWarpAdapter=27)
        let vtbl = *(factory as *const *const *const c_void);
        let enum_warp: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
            std::mem::transmute(*vtbl.add(27));
        let mut warp: *mut c_void = std::ptr::null_mut();
        if enum_warp(factory, &IID_ADAPTER, &mut warp) == 0 && !warp.is_null() {
            let mut dev: *mut c_void = std::ptr::null_mut();
            if create_device(warp, D3D_FEATURE_LEVEL_11_0, &IID_D3D12_DEVICE, &mut dev) == 0 {
                release(dev);
            }
            release(warp);
        }
        release(factory);
    }
}
