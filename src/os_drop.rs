//! Files dragged onto the window from Explorer (or any other program).
//!
//! winit 0.30 tells us which files are being dragged and when they are dropped, but not where
//! the pointer is, and on Windows the window gets no mouse moves during the drag, so egui's
//! pointer position is stale or gone. Ask Windows where the cursor is instead.

use egui::{Context, Pos2};
use std::path::PathBuf;

#[cfg(windows)]
static HWND: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Remember the main window, so [`pointer`] can convert the cursor to window coordinates.
pub fn init(cc: &eframe::CreationContext<'_>) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = cc.window_handle()
            && let RawWindowHandle::Win32(w) = h.as_raw()
        {
            let _ = HWND.set(w.hwnd.get() as usize);
        }
    }
    #[cfg(not(windows))]
    let _ = cc;
}

/// Where the pointer is over the window during a file drag, in egui points.
pub fn pointer(ctx: &Context) -> Option<Pos2> {
    #[cfg(windows)]
    if let Some(&hwnd) = HWND.get() {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: `pt` is a valid POINT; the HWND is this process's main window, alive while
        // the UI runs (and a stale handle only makes the calls fail).
        let ok = unsafe { GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd as _, &mut pt) != 0 };
        if !ok {
            return None;
        }
        let ppp = ctx.pixels_per_point();
        return Some(egui::pos2(pt.x as f32 / ppp, pt.y as f32 / ppp));
    }
    // Other platforms (and tests, which have no window) keep egui's own pointer.
    ctx.input(|i| i.pointer.latest_pos())
}

/// Files are being dragged over the window right now.
pub fn hovering(ctx: &Context) -> bool {
    ctx.input(|i| !i.raw.hovered_files.is_empty())
}

/// Files dropped on the window this frame.
pub fn dropped(ctx: &Context) -> Vec<PathBuf> {
    ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect())
}

/// The pointer is over `rect` of `ui`, with no window or dialog on top of it there (for use
/// while files are dragged or dropped).
pub fn over(ui: &egui::Ui, rect: egui::Rect) -> bool {
    pointer(ui.ctx()).is_some_and(|p| rect.contains(p) && !covered(ui.ctx(), p, ui.layer_id()))
}

/// A window, dialog or menu other than `layer` is on top at `p`. A drop there must not reach
/// the file list underneath (dropping on the Site Manager must not upload anything).
pub fn covered(ctx: &Context, p: Pos2, layer: egui::LayerId) -> bool {
    ctx.layer_id_at(p).is_some_and(|l| l != layer)
}
