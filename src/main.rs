// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use swftp::app;

mod icon;

fn app_icon() -> egui::IconData {
    let size = 64;
    egui::IconData { rgba: icon::render_icon_rgba(size), width: size as u32, height: size as u32 }
}

/// Append a crash report to `crash.log` in the config folder. Release builds have no console,
/// and a debug build's console closes with the process, so this is the only lasting trace.
fn write_crash_log(what: &str) {
    use std::io::Write;
    let dir = swftp::config::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
        let _ = writeln!(f, "==== {} SWftp {}\n{what}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), env!("CARGO_PKG_VERSION"));
    }
}

fn main() -> eframe::Result<()> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("<unnamed>").to_string();
        let bt = std::backtrace::Backtrace::force_capture();
        write_crash_log(&format!("panic in thread '{thread}': {info}\n{bt}"));
        default_hook(info);
    }));
    let r = run();
    if let Err(e) = &r {
        write_crash_log(&format!("app exited with error: {e}\n{e:?}"));
    }
    r
}

fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SWftp")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(app_icon()),
        ..Default::default()
    };
    eframe::run_native("SWftp", options, Box::new(|cc| Ok(Box::new(app::SwApp::new(cc)))))
}
