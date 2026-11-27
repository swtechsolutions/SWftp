//! Choosing the graphics adapter that draws the window.
//!
//! wgpu's own choice can land on Windows' software rasterizer (WARP) even when a hardware
//! adapter is available through another API. That happens in virtual machines such as
//! VirtualBox, whose display driver offers OpenGL but not Direct3D 12. Software rendering
//! makes every frame cost CPU time, which is what makes the UI feel sluggish there. So
//! SWftp ranks the adapters itself.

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
    let wanted = match choice {
        Renderer::Auto => false,
        Renderer::Direct3D12 => backend == Backend::Dx12,
        Renderer::Vulkan => backend == Backend::Vulkan,
        Renderer::OpenGL => backend == Backend::Gl,
        Renderer::Software => device == DeviceType::Cpu,
    };
    // The requested API first, then real hardware over software, then the API order.
    u32::from(wanted) * 100 + hardware * 10 + api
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

/// The wgpu setup for `choice`. `WGPU_BACKEND` still limits which APIs are tried.
pub fn wgpu_options(choice: Renderer) -> WgpuConfiguration {
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::PRIMARY | Backends::GL);
    setup.native_adapter_selector = Some(Arc::new(move |adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>| {
        adapters
            .iter()
            .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
            .max_by_key(|a| {
                let info = a.get_info();
                score(choice, info.backend, info.device_type)
            })
            .cloned()
            .ok_or_else(|| "No graphics adapter can draw to this window".to_string())
    }));
    WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_beats_software_on_any_api() {
        // VirtualBox: D3D12 only offers WARP, OpenGL reaches the host GPU.
        let warp = score(Renderer::Auto, Backend::Dx12, DeviceType::Cpu);
        let vbox_gl = score(Renderer::Auto, Backend::Gl, DeviceType::Other);
        assert!(vbox_gl > warp);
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
