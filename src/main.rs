// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use swftp::{app, icon};

fn app_icon() -> egui::IconData {
    let size = 64;
    egui::IconData { rgba: icon::render_icon_rgba(size), width: size as u32, height: size as u32 }
}

/// eframe only sets the small (title bar) icon. Without a big icon the taskbar shows Windows'
/// cached icon for the exe path, which can be stale after an update, so set it from the logo.
#[cfg(windows)]
fn set_taskbar_icon(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, ICON_BIG, LR_DEFAULTCOLOR, SendMessageW, WM_SETICON};
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(w) = handle.as_raw() else { return };
    let size = 64;
    let bits = icon::ico_bmp_entry(size, &icon::render_icon_rgba(size));
    // SAFETY: `bits` is a complete icon image of `bits.len()` bytes; the HWND belongs to this
    // process's live window. The HICON is intentionally kept for the life of the process.
    unsafe {
        let hicon = CreateIconFromResourceEx(bits.as_ptr(), bits.len() as u32, 1, 0x0003_0000, size as i32, size as i32, LR_DEFAULTCOLOR);
        if !hicon.is_null() {
            SendMessageW(w.hwnd.get() as _, WM_SETICON, ICON_BIG as usize, hicon as isize);
        }
    }
}

/// Windows caches each exe's icon by path, and the taskbar prefers that cached copy over the
/// window's own icon. After a rebuild or an upgrade in place it keeps showing the old icon, so
/// tell the shell our exe has changed before the window appears.
#[cfg(windows)]
fn refresh_shell_icon() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHCNE_UPDATEITEM, SHCNF_FLUSHNOWAIT, SHCNF_PATHW, SHChangeNotify};
    let Ok(exe) = std::env::current_exe() else { return };
    let wide: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call.
    unsafe { SHChangeNotify(SHCNE_UPDATEITEM as i32, SHCNF_PATHW | SHCNF_FLUSHNOWAIT, wide.as_ptr().cast(), std::ptr::null()) };
}

/// Once `crash.log` grows past this, it is moved to `crash.old.log` (replacing an older one), so
/// the two files together stay under about twice this size.
const CRASH_LOG_LIMIT: u64 = 1024 * 1024;

/// Append a crash report to `log` (`crash.log` in the config folder). Release builds have no
/// console, and a debug build's console closes with the process, so this is the only lasting
/// trace. Panics the app survives (in a background task) are recorded too.
fn write_crash_log(log: &std::path::Path, what: &str) {
    use std::io::Write;
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(log).is_ok_and(|m| m.len() > CRASH_LOG_LIMIT) {
        let _ = std::fs::rename(log, log.with_file_name("crash.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "==== {} SWftp {}\n{what}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), env!("CARGO_PKG_VERSION"));
    }
}

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    refresh_shell_icon();
    // Work out the path now: the panic hook must not run config code (a panic there would
    // re-enter it), and should do as little as possible. The path-only lookup leaves the
    // first-run migration of old settings for later, so a panic there is logged too.
    let log = swftp::config::config_dir_path().join("crash.log");
    let hook_log = log.clone();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("<unnamed>").to_string();
        let bt = std::backtrace::Backtrace::force_capture();
        write_crash_log(&hook_log, &format!("panic in thread '{thread}': {info}\n{bt}"));
        default_hook(info);
    }));
    let r = run();
    if let Err(e) = &r {
        write_crash_log(&log, &format!("app exited with error: {e}\n{e:?}"));
    }
    r
}

fn run() -> eframe::Result<()> {
    use swftp::config::Renderer;
    let renderer = swftp::graphics::resolve(swftp::config::Settings::load_renderer());
    let started = std::rc::Rc::new(std::cell::Cell::new(false));
    if renderer != Renderer::Glow {
        return run_with(renderer, started);
    }
    // glow fails outright when the OpenGL driver can't give it a context: eframe returns an
    // error or panics (for example when no pixel format matches). Before the app was created
    // that is a startup failure, which would repeat at every start, so fall back to wgpu.
    // eframe keeps the event loop, so a second run in this process works. The panic is still
    // recorded in crash.log by the hook.
    let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_with(renderer, started.clone())));
    let why = match first {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) if !started.get() => e.to_string(),
        Ok(Err(e)) => return Err(e),
        Err(p) if !started.get() => {
            p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
        }
        Err(p) => std::panic::resume_unwind(p),
    };
    swftp::graphics::append_log(&format!(
        "OpenGL (glow) failed to start: {why}
falling back to wgpu
"
    ));
    run_with(Renderer::Auto, started)
}

/// Open the window with `renderer`; `started` is set once the app itself has been created.
fn run_with(renderer: swftp::config::Renderer, started: std::rc::Rc<std::cell::Cell<bool>>) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SWftp")
            // Linux desktops match the window to swftp.desktop (and its icon) by this id.
            .with_app_id("swftp")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(app_icon()),
        renderer: if renderer == swftp::config::Renderer::Glow { eframe::Renderer::Glow } else { eframe::Renderer::Wgpu },
        wgpu_options: swftp::graphics::wgpu_options(renderer),
        ..Default::default()
    };
    eframe::run_native(
        "SWftp",
        options,
        Box::new(move |cc| {
            started.set(true);
            #[cfg(windows)]
            set_taskbar_icon(cc);
            Ok(Box::new(app::SwApp::new(cc)))
        }),
    )
}
