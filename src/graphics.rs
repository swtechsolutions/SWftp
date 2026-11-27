//! Choosing the graphics adapter that draws the window.
//!
//! Automatic prefers a hardware GPU on Direct3D 12 or Vulkan, then Windows' software
//! rasterizer (WARP). OpenGL comes last: virtual machine drivers such as VirtualBox's offer
//! it but can draw a black window, and WARP is slow but always draws correctly. Users can
//! still choose OpenGL (or any other API) in the settings.
//!
//! "OpenGL (glow)" uses egui's own OpenGL renderer instead of wgpu. It is simpler and may
//! work on drivers where wgpu's OpenGL path draws nothing (VirtualBox's Mesa SVGA3D driver).
//!
//! The adapters found and the one chosen are written to `graphics.log` in the config
//! folder, since a window that draws nothing can't show its own log.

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

/// Replace `graphics.log` in the config folder with `report`.
pub fn write_log(report: &str) {
    let dir = crate::config::config_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("graphics.log"), report);
}

/// Describe the OpenGL driver behind the glow renderer, and log it.
pub fn describe_gl(gl: &eframe::glow::Context) -> String {
    use eframe::glow::{self, HasContext};
    // SAFETY: called on the UI thread with the window's GL context current (eframe's setup).
    let (renderer, version) = unsafe { (gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION)) };
    let text = format!("{renderer} (OpenGL {version}, glow)");
    write_log(&format!("SWftp {} graphics, renderer setting: {}
chosen: {text}
", env!("CARGO_PKG_VERSION"), Renderer::Glow.label()));
    text
}

/// The wgpu setup for `choice`. `WGPU_BACKEND` still limits which APIs are tried.
pub fn wgpu_options(choice: Renderer) -> WgpuConfiguration {
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::PRIMARY | Backends::GL);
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
        let mut report = format!("SWftp {} graphics, renderer setting: {}
", env!("CARGO_PKG_VERSION"), choice.label());
        for a in adapters {
            let info = a.get_info();
            let usable = if usable(a) { "" } else { ", can't draw to the window" };
            report += &format!("  found: {} [driver {} {}{usable}]
", describe(&info), info.driver, info.driver_info);
        }
        report += &match &chosen {
            Some(a) => format!("chosen: {}
", describe(&a.get_info())),
            None => "chosen: none
".into(),
        };
        write_log(&report);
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
    fn requested_api_wins_but_falls_back() {
        assert!(score(Renderer::OpenGL, Backend::Gl, DeviceType::Cpu) > score(Renderer::OpenGL, Backend::Dx12, DeviceType::DiscreteGpu));
        assert!(score(Renderer::Software, Backend::Dx12, DeviceType::Cpu) > score(Renderer::Software, Backend::Dx12, DeviceType::DiscreteGpu));
        // Vulkan missing: the best remaining adapter is still chosen.
        assert!(score(Renderer::Vulkan, Backend::Dx12, DeviceType::DiscreteGpu) > score(Renderer::Vulkan, Backend::Gl, DeviceType::DiscreteGpu));
    }
}
