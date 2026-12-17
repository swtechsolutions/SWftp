//! Transfer queue tables and the message log.

use egui::RichText;
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as ic;

use super::theme;
use crate::backend::{Backend, LogLevel};
use crate::model::{human_duration, human_size};
use crate::transfer::{Direction, Kind, Status, Transfer, TransferQueue};

enum RowAction {
    Cancel(u64),
    Top(u64),
    Bottom(u64),
    Retry(u64),
    Remove(u64),
}

fn table(ui: &mut egui::Ui, id: &str, items: &[Transfer], show_progress: bool) -> Vec<RowAction> {
    let mut actions = Vec::new();
    let weak = ui.visuals().weak_text_color();
    TableBuilder::new(ui)
        .id_salt(id)
        .striped(true)
        .resizable(true)
        .auto_shrink([false, false])
        // the default (200px) keeps the bottom panel from being dragged smaller
        .min_scrolled_height(0.0)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .sense(egui::Sense::click())
        .column(Column::exact(24.0))
        .column(Column::initial(260.0).at_least(80.0).clip(true))
        .column(Column::initial(260.0).at_least(80.0).clip(true))
        .column(Column::initial(80.0))
        .column(Column::initial(170.0))
        .column(Column::remainder().at_least(80.0).clip(true))
        .header(20.0, |mut h| {
            for t in ["", "Local file", "Remote file", "Size", if show_progress { "Progress" } else { "Server" }, "Status"] {
                h.col(|ui| {
                    ui.strong(t);
                });
            }
        })
        .body(|body| {
            body.rows(22.0, items.len(), |mut row| {
                let t = &items[row.index()];
                row.col(|ui| {
                    let (icon, c) = match (t.dir, t.kind) {
                        (Direction::Download, Kind::File) => (ic::ARROW_DOWN, theme::accent()),
                        (Direction::Upload, Kind::File) => (ic::ARROW_UP, theme::OK),
                        (_, Kind::Mkdir) => (ic::FOLDER_PLUS, theme::WARN),
                        (_, Kind::Delete { dir: true }) => (ic::FOLDER_MINUS, theme::WARN),
                        (_, Kind::Delete { dir: false }) => (ic::TRASH, theme::WARN),
                    };
                    ui.label(RichText::new(icon).color(c));
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(t.local.to_string_lossy()).truncate());
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(&t.remote).truncate());
                });
                row.col(|ui| {
                    if t.kind == Kind::File {
                        ui.label(RichText::new(human_size(t.size)).color(weak));
                    }
                });
                row.col(|ui| {
                    if show_progress {
                        if t.status == Status::Running && t.kind == Kind::File {
                            let f = t.fraction();
                            ui.add(egui::ProgressBar::new(f).desired_width(160.0).desired_height(14.0).corner_radius(4.0).text(format!("{:.0}%", f * 100.0)));
                        }
                    } else {
                        ui.add(egui::Label::new(RichText::new(t.site.label()).color(weak)).truncate());
                    }
                });
                row.col(|ui| {
                    let (txt, color) = match &t.status {
                        Status::Queued => ("Queued".to_string(), weak),
                        Status::Running if t.kind == Kind::Mkdir => ("Creating directory".to_string(), weak),
                        Status::Running if matches!(t.kind, Kind::Delete { .. }) => ("Deleting".to_string(), weak),
                        Status::Done if matches!(t.kind, Kind::Delete { .. }) => ("Deleted".to_string(), theme::OK),
                        Status::Running => (
                            format!(
                                "{}/s   {} left{}",
                                human_size(t.speed as u64),
                                human_duration(t.eta_secs()),
                                if t.attempts > 1 { format!("   (attempt {})", t.attempts) } else { String::new() }
                            ),
                            ui.visuals().text_color(),
                        ),
                        Status::Done => ("Transferred".to_string(), theme::OK),
                        Status::Skipped(why) => (format!("Skipped: {why}"), weak),
                        Status::Failed(e) => (e.clone(), theme::ERR),
                        Status::Cancelled => ("Cancelled".to_string(), theme::WARN),
                    };
                    ui.add(egui::Label::new(RichText::new(txt).color(color)).truncate());
                });
                let id = t.id;
                let status = t.status.clone();
                row.response().context_menu(|ui| match status {
                    Status::Queued | Status::Running => {
                        if ui.button(format!("{}  Cancel", ic::X)).clicked() {
                            actions.push(RowAction::Cancel(id));
                            ui.close();
                        }
                        if ui.button(format!("{}  Move to top", ic::ARROW_LINE_UP)).clicked() {
                            actions.push(RowAction::Top(id));
                            ui.close();
                        }
                        if ui.button(format!("{}  Move to bottom", ic::ARROW_LINE_DOWN)).clicked() {
                            actions.push(RowAction::Bottom(id));
                            ui.close();
                        }
                    }
                    Status::Failed(_) | Status::Cancelled => {
                        if ui.button(format!("{}  Retry", ic::ARROW_COUNTER_CLOCKWISE)).clicked() {
                            actions.push(RowAction::Retry(id));
                            ui.close();
                        }
                        if ui.button(format!("{}  Remove", ic::TRASH)).clicked() {
                            actions.push(RowAction::Remove(id));
                            ui.close();
                        }
                    }
                    _ => {
                        if ui.button(format!("{}  Remove", ic::TRASH)).clicked() {
                            actions.push(RowAction::Remove(id));
                            ui.close();
                        }
                    }
                });
            });
        });
    actions
}

fn apply(q: &mut TransferQueue, actions: Vec<RowAction>) {
    for a in actions {
        match a {
            RowAction::Cancel(id) => q.cancel(id),
            RowAction::Top(id) => q.move_item(id, true),
            RowAction::Bottom(id) => q.move_item(id, false),
            RowAction::Retry(id) => q.retry_one(id),
            RowAction::Remove(id) => {
                q.discard_failed(Some(id));
                q.finished.retain(|t| t.id != id);
            }
        }
    }
}

pub fn active(ui: &mut egui::Ui, q: &mut TransferQueue) {
    ui.horizontal(|ui| {
        let label = if q.paused { format!("{}  Resume", ic::PLAY) } else { format!("{}  Pause", ic::PAUSE) };
        if ui.button(label).clicked() {
            q.paused = !q.paused;
        }
        // A folder still being scanned can be cancelled before anything has been queued.
        if ui.add_enabled(!q.active.is_empty() || q.scanning, egui::Button::new(format!("{}  Cancel all", ic::X))).clicked() {
            q.cancel_all();
        }
        ui.weak(format!("{} running, {} queued", q.running(), q.queued()));
    });
    if q.active.is_empty() {
        ui.add_space(10.0);
        ui.vertical_centered(|ui| ui.weak("The queue is empty. Double-click files or drag them between panes to transfer."));
        return;
    }
    let actions = table(ui, "q-active", &q.active, true);
    apply(q, actions);
}

pub fn failed(ui: &mut egui::Ui, q: &mut TransferQueue) {
    ui.horizontal(|ui| {
        if ui.add_enabled(!q.failed.is_empty(), egui::Button::new(format!("{}  Retry all", ic::ARROW_COUNTER_CLOCKWISE))).clicked() {
            q.retry_failed();
        }
        if ui.add_enabled(!q.failed.is_empty(), egui::Button::new(format!("{}  Clear", ic::BROOM))).clicked() {
            q.discard_failed(None);
        }
    });
    let items: Vec<Transfer> = Vec::new();
    let _ = items;
    let actions = table(ui, "q-failed", &q.failed, false);
    apply(q, actions);
}

pub fn finished(ui: &mut egui::Ui, q: &mut TransferQueue) {
    ui.horizontal(|ui| {
        if ui.add_enabled(!q.finished.is_empty(), egui::Button::new(format!("{}  Clear", ic::BROOM))).clicked() {
            q.finished.clear();
        }
        ui.weak(format!("{} transferred this session", human_size(q.total_bytes_done)));
    });
    let actions = table(ui, "q-done", &q.finished, false);
    apply(q, actions);
}

pub fn log(ui: &mut egui::Ui, be: &Backend) {
    ui.horizontal(|ui| {
        if ui.button(format!("{}  Clear", ic::BROOM)).clicked() {
            be.clear_log();
        }
        if ui.button(format!("{}  Copy all", ic::COPY)).clicked() {
            let text = be.with_log(|l| l.iter().map(|x| format!("{} [{}] {}", x.time.format("%H:%M:%S"), x.source, x.text)).collect::<Vec<_>>().join("\n"));
            ui.ctx().copy_text(text);
        }
    });
    let row_h = 18.0;
    let n = be.with_log(|l| l.len());
    egui::ScrollArea::vertical().auto_shrink([false, false]).min_scrolled_height(0.0).stick_to_bottom(true).show_rows(ui, row_h, n, |ui, range| {
        be.with_log(|l| {
            for line in l.range(range) {
                let (tag, color) = match line.level {
                    LogLevel::Status => ("Status:  ", ui.visuals().text_color()),
                    LogLevel::Command => ("Command: ", theme::accent()),
                    LogLevel::Response => ("Response:", theme::OK),
                    LogLevel::Error => ("Error:   ", theme::ERR),
                    LogLevel::Success => ("Status:  ", theme::OK),
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(line.time.format("%H:%M:%S").to_string()).monospace().weak());
                    ui.label(RichText::new(tag).monospace().color(color));
                    ui.label(RichText::new(format!("[{}]", line.source)).monospace().weak());
                    ui.add(egui::Label::new(RichText::new(&line.text).monospace().color(color)).truncate());
                });
            }
        });
    });
}
