//! Settings window.

use egui_phosphor::regular as ic;

use crate::config::{OverwriteAction, Settings, ThemeChoice};

pub enum Outcome {
    Open,
    Save,
    Cancel,
}

pub fn show(ctx: &egui::Context, s: &mut Settings) -> Outcome {
    let mut out = Outcome::Open;
    let mut open = true;
    egui::Window::new(format!("{}  Settings", ic::GEAR))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([520.0, 520.0])
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(ui.available_height() - 40.0).show(ui, |ui| {
                ui.heading("Transfers");
                egui::Grid::new("set-tr").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Maximum simultaneous transfers:");
                    ui.add(egui::DragValue::new(&mut s.concurrent_transfers).range(1..=10));
                    ui.end_row();
                    ui.label("Retries on failure:");
                    ui.add(egui::DragValue::new(&mut s.retries).range(0..=10));
                    ui.end_row();
                    ui.label("When a download target exists:");
                    overwrite_combo(ui, "ow-dl", &mut s.default_overwrite_download);
                    ui.end_row();
                    ui.label("When an upload target exists:");
                    overwrite_combo(ui, "ow-ul", &mut s.default_overwrite_upload);
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.preserve_timestamps, "Preserve timestamps of transferred files");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.follow_symlinks, "Follow symbolic links when downloading folders");
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.heading("Speed limits");
                egui::Grid::new("set-speed").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("");
                    ui.checkbox(&mut s.speed_limit_enabled, "Enable speed limits");
                    ui.end_row();
                    ui.label("Download limit (KiB/s, 0 = none):");
                    ui.add_enabled(s.speed_limit_enabled, egui::DragValue::new(&mut s.speed_limit_down).range(0..=1_000_000).speed(10));
                    ui.end_row();
                    ui.label("Upload limit (KiB/s, 0 = none):");
                    ui.add_enabled(s.speed_limit_enabled, egui::DragValue::new(&mut s.speed_limit_up).range(0..=1_000_000).speed(10));
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.heading("Connection");
                egui::Grid::new("set-conn").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Timeout (seconds):");
                    ui.add(egui::DragValue::new(&mut s.timeout_secs).range(5..=600));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.keepalive, "Send keep-alive commands");
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.heading("Interface");
                egui::Grid::new("set-ui").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Theme:");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut s.theme, ThemeChoice::Dark, "Dark");
                        ui.radio_value(&mut s.theme, ThemeChoice::Light, "Light");
                        ui.radio_value(&mut s.theme, ThemeChoice::System, "System");
                    });
                    ui.end_row();
                    ui.label("Interface scale:");
                    ui.add(egui::Slider::new(&mut s.ui_scale, 0.75..=2.0).step_by(0.05));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.dirs_first, "Sort directories before files");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.show_hidden_local, "Show hidden local files");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.show_hidden_remote, "Show hidden remote files (dot files)");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.confirm_delete, "Ask before deleting");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut s.delete_to_trash, "Delete local files to the recycle bin");
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.heading("File editing");
                egui::Grid::new("set-edit").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Editor for View/Edit:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut s.external_editor).hint_text("empty = system default application").desired_width(240.0));
                        if ui.button(ic::FOLDER_OPEN).clicked()
                            && let Some(p) = rfd::FileDialog::new().set_title("Choose editor").pick_file()
                        {
                            s.external_editor = p.to_string_lossy().to_string();
                        }
                    });
                    ui.end_row();
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button(format!("{}  Save", ic::CHECK)).clicked() {
                    out = Outcome::Save;
                }
                if ui.button("Cancel").clicked() {
                    out = Outcome::Cancel;
                }
                if ui.button("Restore defaults").clicked() {
                    let recent = std::mem::take(&mut s.recent);
                    *s = Settings { recent, ..Settings::default() };
                }
            });
        });
    if !open {
        return Outcome::Cancel;
    }
    out
}

fn overwrite_combo(ui: &mut egui::Ui, id: &str, v: &mut OverwriteAction) {
    egui::ComboBox::from_id_salt(id).selected_text(v.label()).show_ui(ui, |ui| {
        for a in OverwriteAction::ALL {
            ui.selectable_value(v, a, a.label());
        }
    });
}
