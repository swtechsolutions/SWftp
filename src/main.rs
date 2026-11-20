// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use swftp::app;

mod icon;

fn app_icon() -> egui::IconData {
    let size = 64;
    egui::IconData { rgba: icon::render_icon_rgba(size), width: size as u32, height: size as u32 }
}

fn main() -> eframe::Result<()> {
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
