//! Choosing the graphics adapter that draws the window.
//!
//! Automatic prefers a hardware GPU on Direct3D 12 or Vulkan, then Windows' software
//! rasterizer (WARP). OpenGL comes last: virtual machine drivers such as VirtualBox's offer
//! it but can draw a black window, and WARP is slow but always draws correctly. Users can
//! still choose OpenGL (or any other API) in the settings.
//!
//! "OpenGL (glow)" uses egui's own OpenGL renderer instead of wgpu. It works on drivers where
//! wgpu's OpenGL path draws nothing, such as VirtualBox's Mesa SVGA3D driver. Automatic picks
//! it when OpenGL is the only hardware path (see [`resolve`]).
//!
//! Each start rewrites `graphics.log` in the config folder: the setting, what was probed, the
//! adapters found and the one chosen, and any fallback. A window that draws nothing can't
//! show its own log.

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{self, Backend, Backends, DeviceType};
use std::sync::Arc;

use crate::config::Renderer;

/// How well an adapter fits `choice` (higher is better). Every adapter gets a score, so a
/// requested API that isn't available falls back to the best adapter there is.
pub fn score(choice: Renderer, backend: Backend, device: DeviceType) -> u32 {
    let hardware = match device {
        DeviceType::DiscreteGpu => 4,
        DeviceType::IntegratedGpu => 3,
        DeviceType::VirtualGpu => 2,
        DeviceType::Other => 1,
        DeviceType::Cpu => 0,
    };
    let api = match backend {
        Backend::Dx12 => 3,
        Backend::Vulkan => 2,
        Backend::Gl => 1,
        _ => 0,
    };
    if matches!(choice, Renderer::Auto | Renderer::Glow) && backend == Backend::Gl {
        // Only when nothing else can draw at all.
        return api;
    }
    let wanted = match choice {
        Renderer::Auto | Renderer::Glow => false,
        Renderer::Direct3D12 => backend == Backend::Dx12,
        Renderer::Vulkan => backend == Backend::Vulkan,
        Renderer::OpenGL => backend == Backend::Gl,
        Renderer::Software => device == DeviceType::Cpu,
    };
    // The requested API first, then real hardware over software, then the API order.
    u32::from(wanted) * 100 + hardware * 10 + api + 10
}

/// One line describing an adapter, for the log and the About box.
pub fn describe(info: &wgpu::AdapterInfo) -> String {
    let kind = match info.device_type {
        DeviceType::DiscreteGpu => "GPU",
        DeviceType::IntegratedGpu => "integrated GPU",
        DeviceType::VirtualGpu => "virtual GPU",
        DeviceType::Other => "GPU",
        DeviceType::Cpu => "software rendering",
    };
    let api = match info.backend {
        Backend::Dx12 => "Direct3D 12",
        Backend::Vulkan => "Vulkan",
        Backend::Gl => "OpenGL",
        _ => "other",
    };
    format!("{} ({api}, {kind})", info.name)
}

/// Whether Automatic should use glow: no Direct3D 12 / Vulkan GPU, but a hardware OpenGL
/// driver (as in VirtualBox). `primary` and `gl` are the device types found on each.
pub fn auto_uses_glow(primary: &[DeviceType], gl: &[DeviceType]) -> bool {
    primary.iter().all(|d| *d == DeviceType::Cpu) && gl.iter().any(|d| *d != DeviceType::Cpu)
}

/// Whether this PC might have no Direct3D 12 GPU: it has no hardware display adapter, or only
/// one from a virtual machine or Microsoft's basic display driver. Asking DXGI takes a few
/// milliseconds, where probing through wgpu takes a couple of hundred, so a PC with a real
/// GPU skips the probe.
#[cfg(windows)]
fn may_lack_gpu() -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    // VirtualBox, VMware, Microsoft (basic display / Hyper-V), Parallels, QEMU, virtio.
    const VIRTUAL: [u32; 6] = [0x80EE, 0x15AD, 0x1414, 0x1AB8, 0x1234, 0x1AF4];
    // SAFETY: plain DXGI queries; the COM objects are released when dropped.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return true };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 && !VIRTUAL.contains(&desc.VendorId) {
                return false;
            }
        }
    }
    true
}

#[cfg(not(windows))]
fn may_lack_gpu() -> bool {
    false
}

/// The renderer to start with for the `choice` in the settings. Only Automatic needs a look at
/// the adapters, and only where there might be no GPU (see [`may_lack_gpu`]); OpenGL is
/// probed only when Direct3D 12 and Vulkan have no GPU either.
///
/// Starts `graphics.log` with the setting and the reasoning; later steps append to it.
pub fn resolve(choice: Renderer) -> Renderer {
    // A choice this system doesn't have (settings copied from Windows, say) is Automatic.
    let choice = choice.for_this_os();
    let mut log = format!("SWftp {} graphics, renderer setting: {}\n", env!("CARGO_PKG_VERSION"), choice.label());
    if let Ok(v) = std::env::var("WGPU_BACKEND") {
        log += &format!("WGPU_BACKEND={v}\n");
    }
    let started = resolve_auto(choice, &mut log);
    log += &format!("starting with: {}\n", if started == Renderer::Glow { "OpenGL (glow)" } else { "wgpu" });
    write_log(&log);
    started
}

fn resolve_auto(choice: Renderer, log: &mut String) -> Renderer {
    if choice != Renderer::Auto || Backends::from_env().is_some() {
        return choice;
    }
    if !may_lack_gpu() {
        *log += "a hardware display adapter is present, no probe needed\n";
        return choice;
    }
    *log += "no hardware display adapter found by DXGI (or only a virtual machine's), probing:\n";
    // Direct3D 12 alone first: cheapest to ask, and on Windows it is where a GPU shows up.
    let probe = |backends| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            backend_options: wgpu::BackendOptions::from_env_or_default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        })
    };
    let mut kinds = |b| {
        let infos: Vec<_> = crate::util::block_on(probe(b).enumerate_adapters(b)).iter().map(|a| a.get_info()).collect();
        for info in &infos {
            *log += &format!("  probe: {}\n", describe(info));
        }
        infos.iter().map(|i| i.device_type).collect::<Vec<_>>()
    };
    let gpu = |kinds: &[DeviceType]| kinds.iter().any(|d| *d != DeviceType::Cpu);
    let mut primary = kinds(Backends::DX12);
    if gpu(&primary) {
        return Renderer::Auto;
    }
    primary.extend(kinds(Backends::PRIMARY - Backends::DX12));
    if gpu(&primary) {
        return Renderer::Auto;
    }
    if auto_uses_glow(&primary, &kinds(Backends::GL)) { Renderer::Glow } else { Renderer::Auto }
}

fn log_path() -> std::path::PathBuf {
    crate::config::config_dir_path().join("graphics.log")
}

/// Start `graphics.log` afresh with `text`.
fn write_log(text: &str) {
    let _ = std::fs::create_dir_all(crate::config::config_dir_path());
    let _ = std::fs::write(log_path(), text);
}

/// Add `text` to `graphics.log`.
pub fn append_log(text: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Describe the OpenGL driver behind the glow renderer.
pub fn describe_gl(gl: &eframe::glow::Context) -> String {
    use eframe::glow::{self, HasContext};
    // SAFETY: called on the UI thread with the window's GL context current (eframe's setup).
    let (renderer, version) = unsafe { (gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION)) };
    format!("{renderer} (OpenGL {version}, glow)")
}

/// Whether an OpenGL renderer string names a driver that draws on the CPU (Mesa's llvmpipe or
/// softpipe, Windows' GDI Generic, Microsoft's Basic Render Driver).
pub fn is_software_gl(renderer: &str) -> bool {
    let r = renderer.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "gdi generic", "basic render", "swiftshader"].iter().any(|s| r.contains(s))
}

/// The APIs wgpu starts for `choice`. A forced API also gets the software renderer as a
/// fallback (Direct3D 12's WARP on Windows), so it always has something that can draw; other
/// APIs are left out, which saves creating, say, an OpenGL context when Direct3D 12 is forced.
fn backends_for(choice: Renderer) -> Backends {
    let fallback = if cfg!(windows) { Backends::DX12 } else { Backends::PRIMARY | Backends::GL };
    match choice {
        Renderer::Auto | Renderer::Glow => Backends::PRIMARY | Backends::GL,
        Renderer::Direct3D12 => Backends::DX12 | fallback,
        Renderer::Vulkan => Backends::VULKAN | fallback,
        Renderer::OpenGL => Backends::GL | fallback,
        Renderer::Software => fallback,
    }
}

/// The wgpu setup for `choice`. `WGPU_BACKEND` still limits which APIs are tried. Adapters are
/// ranked by [`score`], which prefers discrete over integrated GPUs (like eframe's default
/// high-performance preference); `WGPU_POWER_PREF` is not consulted.
pub fn wgpu_options(choice: Renderer) -> WgpuConfiguration {
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = Backends::from_env().unwrap_or_else(|| backends_for(choice));
    setup.native_adapter_selector = Some(Arc::new(move |adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>| {
        let usable = |a: &wgpu::Adapter| surface.is_none_or(|s| a.is_surface_supported(s));
        let chosen = adapters
            .iter()
            .filter(|a| usable(a))
            .max_by_key(|a| {
                let info = a.get_info();
                score(choice, info.backend, info.device_type)
            })
            .cloned();
        let mut report = String::new();
        for a in adapters {
            let info = a.get_info();
            let usable = if usable(a) { "" } else { ", can't draw to the window" };
            report += &format!("  found: {} [driver {} {}{usable}]\n", describe(&info), info.driver, info.driver_info);
        }
        report += &match &chosen {
            Some(a) => format!("chosen: {}\n", describe(&a.get_info())),
            None => "chosen: none\n".into(),
        };
        append_log(&report);
        chosen.ok_or_else(|| "No graphics adapter can draw to this window".to_string())
    }));
    WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_prefers_hardware_then_software_then_opengl() {
        let warp = score(Renderer::Auto, Backend::Dx12, DeviceType::Cpu);
        assert!(score(Renderer::Auto, Backend::Vulkan, DeviceType::IntegratedGpu) > warp);
        // VirtualBox: its OpenGL driver can draw a black window; WARP always works.
        assert!(warp > score(Renderer::Auto, Backend::Gl, DeviceType::Other));
        assert!(warp > score(Renderer::Auto, Backend::Gl, DeviceType::DiscreteGpu));
        // On real hardware, D3D12 is preferred over OpenGL on the same GPU.
        assert!(score(Renderer::Auto, Backend::Dx12, DeviceType::DiscreteGpu) > score(Renderer::Auto, Backend::Gl, DeviceType::DiscreteGpu));
    }

    #[test]
    fn auto_uses_glow_only_without_a_d3d12_or_vulkan_gpu() {
        use DeviceType::*;
        // VirtualBox: WARP on D3D12, Mesa SVGA3D on OpenGL.
        assert!(auto_uses_glow(&[Cpu], &[Other]));
        assert!(!auto_uses_glow(&[DiscreteGpu, Cpu], &[DiscreteGpu]));
        // No hardware OpenGL either (e.g. a basic display adapter): stay on WARP.
        assert!(!auto_uses_glow(&[Cpu], &[]));
        assert!(!auto_uses_glow(&[Cpu], &[Cpu]));
    }

    #[test]
    fn software_gl_drivers_are_recognised() {
        assert!(is_software_gl("llvmpipe (LLVM 17.0.6, 256 bits)"));
        assert!(is_software_gl("GDI Generic"));
        assert!(!is_software_gl("SVGA3D; build: RELEASE;  "));
        assert!(!is_software_gl("NVIDIA GeForce RTX 3070/PCIe/SSE2"));
    }

    #[test]
    fn forced_apis_keep_a_software_fallback() {
        if cfg!(windows) {
            assert_eq!(backends_for(Renderer::Direct3D12), Backends::DX12);
            assert_eq!(backends_for(Renderer::OpenGL), Backends::GL | Backends::DX12);
            assert_eq!(backends_for(Renderer::Software), Backends::DX12);
        }
        assert!(backends_for(Renderer::Auto).contains(Backends::GL));
    }

    #[test]
    fn requested_api_wins_but_falls_back() {
        assert!(score(Renderer::OpenGL, Backend::Gl, DeviceType::Cpu) > score(Renderer::OpenGL, Backend::Dx12, DeviceType::DiscreteGpu));
        assert!(score(Renderer::Software, Backend::Dx12, DeviceType::Cpu) > score(Renderer::Software, Backend::Dx12, DeviceType::DiscreteGpu));
        // Vulkan missing: the best remaining adapter is still chosen.
        assert!(score(Renderer::Vulkan, Backend::Dx12, DeviceType::DiscreteGpu) > score(Renderer::Vulkan, Backend::Gl, DeviceType::DiscreteGpu));
    }
}
