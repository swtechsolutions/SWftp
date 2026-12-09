//! Folder sync windows: the options dialog, scan progress and the preview. Drawing only:
//! everything the user asks for comes back as a [`SyncAction`] for the app to apply.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use egui::RichText;
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as ic;

use super::theme;
use crate::model::human_size;
use crate::remote::ConnectParams;
use crate::sync::{Action, CantSync, Choice, FileState, Plan, PlanItem, Record, SyncMode, SyncOptions, TimePrecision, Tree};

/// A folder pair to sync and how.
#[derive(Debug, Clone)]
pub struct SyncRequest {
    pub tab: u64,
    pub local_root: PathBuf,
    pub remote_root: String,
    pub options: SyncOptions,
    pub job_name: Option<String>,
}

impl SyncRequest {
    /// The options that apply: two-way never deletes on its own say-so.
    pub fn effective_options(&self) -> SyncOptions {
        let delete = self.options.delete && self.options.mode != SyncMode::TwoWay;
        SyncOptions { delete, ..self.options }
    }
}

/// Sets the flag when dropped, so a remote scan nobody waits for any more stops.
pub struct CancelOnDrop(pub Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub struct Scan {
    pub req: SyncRequest,
    pub site: Arc<ConnectParams>,
    /// The id of the remote `SyncScan`.
    pub id: u64,
    pub cancel: CancelOnDrop,
    /// Remote files found so far.
    pub files: usize,
    pub local: Option<Tree>,
    pub remote: Option<Tree>,
    pub local_rx: Receiver<Result<Tree, String>>,
    pub error: Option<String>,
}

pub struct Preview {
    pub req: SyncRequest,
    pub site: Arc<ConnectParams>,
    pub plan: Plan,
    pub local: Tree,
    pub remote: Tree,
    /// Two-way only: where the record lives and what it held before this run.
    pub record_path: Option<PathBuf>,
    pub record: Option<Record>,
    /// Nothing to do at all: no ops, conflicts or can't-sync items.
    pub in_sync: bool,
    /// Two-way only: why the record exists but couldn't be read. The run is then a first sync.
    pub record_problem: Option<String>,
    /// "I understand this deletes N files" is ticked.
    pub guard_ok: bool,
    /// The job name being typed after "Save as job".
    pub job_name: Option<String>,
    collapsed: [bool; GROUPS],
    groups: [Vec<usize>; GROUPS],
    sizes: [u64; GROUPS],
    /// Folder deletes: the files under each (by item index) and their size.
    folder_deletes: std::collections::HashMap<usize, (usize, u64)>,
}

pub enum SyncState {
    Options(SyncRequest),
    Scanning(Scan),
    Preview(Box<Preview>),
}

pub enum SyncAction {
    /// Options chosen: scan both sides.
    Scan,
    /// Close the window and do nothing (stops a scan).
    Cancel,
    /// "Already in sync": close, recording the state for two-way.
    Close,
    Rescan,
    Start,
    SaveJob(String),
    Check(usize, bool),
    SetChoice(usize, Choice),
    SetAllConflicts(Choice),
    MakeConflict(usize),
}

const GROUPS: usize = 7;
const GROUP_LABELS: [&str; GROUPS] = [
    "Upload",
    "Download",
    "Delete on server",
    "Delete locally",
    "Conflicts",
    "Assumed identical (same size)",
    "Can't sync",
];
const CONFLICTS: usize = 4;
const ASSUMED: usize = 5;

fn group_of(a: Action) -> usize {
    match a {
        Action::Upload | Action::MkdirRemote => 0,
        Action::Download | Action::MkdirLocal => 1,
        Action::DeleteRemote => 2,
        Action::DeleteLocal => 3,
        Action::Conflict => CONFLICTS,
        Action::AssumedIdentical => ASSUMED,
        Action::CantSync(_) => 6,
    }
}

/// The files under `key` in `tree` and their total size.
fn folder_totals(tree: &Tree, key: &str) -> (usize, u64) {
    let prefix = format!("{key}/");
    tree.range(prefix.clone()..)
        .take_while(|(k, _)| k.starts_with(&prefix))
        .filter_map(|(_, n)| match n {
            crate::sync::Node::File(f) => Some(f.size),
            _ => None,
        })
        .fold((0, 0), |(n, total), size| (n + 1, total + size))
}

/// For a folder delete, the files the scan saw under the folder on the side it deletes from.
fn delete_totals(it: &PlanItem, local: &Tree, remote: &Tree) -> Option<(usize, u64)> {
    match it.action {
        Action::DeleteRemote if it.is_dir => Some(folder_totals(remote, &it.remote_rel)),
        Action::DeleteLocal if it.is_dir => Some(folder_totals(local, &it.rel)),
        _ => None,
    }
}

/// "folder, 3 files, 1.2 MB".
fn folder_detail(files: usize, size: u64) -> String {
    let noun = if files == 1 { "file" } else { "files" };
    format!("folder, {files} {noun}, {}", human_size(size))
}

/// The size an item stands for: the side that is copied or deleted.
fn item_size(it: &PlanItem) -> u64 {
    let side = match it.action {
        Action::Download | Action::DeleteRemote => it.remote,
        _ => it.local.or(it.remote),
    };
    side.map_or(0, |s| s.size)
}

impl Preview {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        req: SyncRequest,
        site: Arc<ConnectParams>,
        plan: Plan,
        local: Tree,
        remote: Tree,
        record_path: Option<PathBuf>,
        record: Option<Record>,
        in_sync: bool,
    ) -> Self {
        let mut collapsed = [false; GROUPS];
        collapsed[ASSUMED] = true;
        let mut p = Self {
            req,
            site,
            plan,
            local,
            remote,
            record_path,
            record,
            in_sync,
            record_problem: None,
            guard_ok: false,
            job_name: None,
            collapsed,
            groups: Default::default(),
            sizes: [0; GROUPS],
            folder_deletes: Default::default(),
        };
        p.regroup();
        p
    }

    /// Sorts the items into their groups again; call after an item's action changes.
    pub fn regroup(&mut self) {
        self.groups = Default::default();
        self.sizes = [0; GROUPS];
        self.folder_deletes.clear();
        for (i, it) in self.plan.items.iter().enumerate() {
            let g = group_of(it.action);
            self.groups[g].push(i);
            match delete_totals(it, &self.local, &self.remote) {
                Some(t) => {
                    self.sizes[g] += t.1;
                    self.folder_deletes.insert(i, t);
                }
                None => self.sizes[g] += item_size(it),
            }
        }
    }

    /// Sets one conflict's choice (`Some(index)`) or every conflict's (`None`).
    /// Recounts the deletion guard; a changed count needs confirming again.
    pub fn set_choice(&mut self, which: Option<usize>, c: Choice) {
        for (i, it) in self.plan.items.iter_mut().enumerate() {
            if it.action == Action::Conflict && which.is_none_or(|w| w == i) {
                it.choice = c;
                it.checked = c != Choice::Skip;
            }
        }
        let before = self.plan.guard.clone();
        self.plan.refresh_guard();
        if self.plan.guard != before {
            self.guard_ok = false;
        }
    }

    pub fn conflicts(&self) -> usize {
        self.groups[CONFLICTS].len()
    }

    pub fn start_allowed(&self) -> bool {
        self.plan.guard.is_none() || self.guard_ok
    }
}

fn mode_label(m: SyncMode) -> &'static str {
    match m {
        SyncMode::Upload => "Upload (mirror local → server)",
        SyncMode::Download => "Download (mirror server → local)",
        SyncMode::TwoWay => "Two-way",
    }
}

/// `s` as drawn: the default fonts have no "→", so it is shown as the icon font's arrow.
pub fn arrows(s: &str) -> String {
    s.replace('→', ic::ARROW_RIGHT)
}

fn fmt_time(s: &FileState) -> String {
    use chrono::TimeZone;
    let Some(t) = s.mtime else {
        return "no time".into();
    };
    // A day-only time is UTC midnight of the listed date: shown in local time, it would read
    // as the day before west of UTC.
    let shown = match s.precision {
        TimePrecision::Day => chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%d").to_string()),
        _ => chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%Y-%m-%d %H:%M").to_string()),
    };
    shown.unwrap_or_else(|| "no time".into())
}

fn fmt_state(s: Option<FileState>) -> String {
    match s {
        Some(s) => format!("{}, {}", human_size(s.size), fmt_time(&s)),
        None => "missing".into(),
    }
}

/// The folder pair, and the mode once it is chosen.
fn paths_header(ui: &mut egui::Ui, req: &SyncRequest, mode: bool) {
    egui::Grid::new("sync-paths").num_columns(2).spacing([8.0, 2.0]).show(ui, |ui| {
        ui.label("Local:");
        ui.label(RichText::new(req.local_root.to_string_lossy()).strong());
        ui.end_row();
        ui.label("Server:");
        ui.label(RichText::new(&req.remote_root).strong());
        ui.end_row();
        if mode {
            ui.label("Mode:");
            ui.label(arrows(mode_label(req.options.mode)));
            ui.end_row();
        }
    });
}

/// Draws the sync window for `state`. The window's close button counts as Cancel.
pub fn show(ctx: &egui::Context, state: &mut SyncState) -> Vec<SyncAction> {
    let mut actions = Vec::new();
    let mut open = true;
    let title = format!("{}  Synchronize folders", ic::ARROWS_CLOCKWISE);
    let mut win = egui::Window::new(title).id(egui::Id::new("sync-window")).open(&mut open).collapsible(false);
    win = match state {
        SyncState::Preview(_) => win.default_size([860.0, 520.0]).resizable(true),
        _ => win.resizable(false).default_width(420.0),
    };
    win.show(ctx, |ui| match state {
        SyncState::Options(req) => options_ui(ui, req, &mut actions),
        SyncState::Scanning(s) => scanning_ui(ui, s, &mut actions),
        SyncState::Preview(p) => preview_ui(ui, p, &mut actions),
    });
    if !open {
        // Closing "Already in sync" by its title bar still records the state, like Close.
        let in_sync = matches!(state, SyncState::Preview(p) if p.in_sync);
        actions.push(if in_sync { SyncAction::Close } else { SyncAction::Cancel });
    }
    actions
}

fn options_ui(ui: &mut egui::Ui, req: &mut SyncRequest, actions: &mut Vec<SyncAction>) {
    paths_header(ui, req, false);
    ui.add_space(6.0);
    for m in [SyncMode::Upload, SyncMode::Download, SyncMode::TwoWay] {
        ui.radio_value(&mut req.options.mode, m, arrows(mode_label(m)));
    }
    ui.add_space(4.0);
    let one_way = req.options.mode != SyncMode::TwoWay;
    ui.add_enabled_ui(one_way, |ui| {
        let mut delete = req.options.delete && one_way;
        if ui.checkbox(&mut delete, "Delete files that don't exist on the source side").changed() {
            req.options.delete = delete;
        }
    });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button(format!("{}  Scan", ic::MAGNIFYING_GLASS)).clicked() {
            actions.push(SyncAction::Scan);
        }
        if ui.button("Cancel").clicked() {
            actions.push(SyncAction::Cancel);
        }
    });
}

fn scanning_ui(ui: &mut egui::Ui, s: &Scan, actions: &mut Vec<SyncAction>) {
    paths_header(ui, &s.req, true);
    ui.add_space(6.0);
    match &s.error {
        Some(e) => {
            ui.colored_label(theme::ERR, format!("The scan failed: {e}"));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(format!("{}  Rescan", ic::ARROWS_CLOCKWISE)).clicked() {
                    actions.push(SyncAction::Rescan);
                }
                if ui.button("Close").clicked() {
                    actions.push(SyncAction::Cancel);
                }
            });
        }
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Scanning… {} files", s.files));
            });
            if s.local.is_some() {
                ui.weak("The local folder is done; waiting for the server.");
            }
            ui.add_space(8.0);
            if ui.button("Cancel").clicked() {
                actions.push(SyncAction::Cancel);
            }
        }
    }
}

enum Row {
    Group(usize),
    Item(usize),
}

fn preview_ui(ui: &mut egui::Ui, p: &mut Preview, actions: &mut Vec<SyncAction>) {
    paths_header(ui, &p.req, true);
    ui.separator();
    if let Some(why) = &p.record_problem {
        ui.colored_label(
            theme::WARN,
            format!(
                "{}  The record of the last sync couldn't be read ({why}). This run is treated as a first sync: nothing is deleted, and same-size files are assumed identical. Start keeps the old record as a .bad file.",
                ic::WARNING
            ),
        );
        ui.separator();
    }
    if p.in_sync {
        ui.add_space(12.0);
        ui.label(RichText::new(format!("{}  Already in sync", ic::CHECK_CIRCLE)).size(16.0).color(theme::OK));
        ui.add_space(12.0);
        if ui.button("Close").clicked() {
            actions.push(SyncAction::Close);
        }
        return;
    }
    if p.conflicts() > 0 {
        ui.horizontal(|ui| {
            ui.label(format!("{} conflict(s):", p.conflicts()));
            for (label, c) in [("Keep all local", Choice::KeepLocal), ("Keep all server", Choice::KeepServer), ("Skip all", Choice::Skip)] {
                if ui.button(label).clicked() {
                    actions.push(SyncAction::SetAllConflicts(c));
                }
            }
        });
    }
    let guard_h = if p.plan.guard.is_some() { 52.0 } else { 0.0 };
    let table_h = (ui.available_height() - 40.0 - guard_h).max(120.0);
    table(ui, p, table_h, actions);
    ui.separator();
    if let Some(g) = &p.plan.guard {
        let side = if g.on_server { "on the server" } else { "in the local folder" };
        ui.colored_label(
            theme::ERR,
            format!("{}  This sync deletes {} of the {} files {side}.", ic::WARNING, g.deletes, g.files),
        );
        ui.checkbox(&mut p.guard_ok, format!("I understand this deletes {} files", g.deletes));
    }
    ui.horizontal(|ui| {
        if ui.add_enabled(p.start_allowed(), egui::Button::new(RichText::new(format!("{}  Start", ic::PLAY)).strong())).clicked() {
            actions.push(SyncAction::Start);
        }
        match &mut p.job_name {
            Some(name) => {
                let r = ui.add(egui::TextEdit::singleline(name).hint_text("Job name").desired_width(180.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let ok = !name.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new("Save")).clicked() || enter && ok {
                    actions.push(SyncAction::SaveJob(name.trim().to_string()));
                    p.job_name = None;
                } else if ui.button("Don't save").clicked() {
                    p.job_name = None;
                }
            }
            None => {
                if ui.button(format!("{}  Save as job", ic::FLOPPY_DISK)).clicked() {
                    p.job_name = Some(p.req.job_name.clone().unwrap_or_default());
                }
            }
        }
        if ui.button(format!("{}  Rescan", ic::ARROWS_CLOCKWISE)).clicked() {
            actions.push(SyncAction::Rescan);
        }
        if ui.button("Cancel").clicked() {
            actions.push(SyncAction::Cancel);
        }
    });
}

fn table(ui: &mut egui::Ui, p: &mut Preview, height: f32, actions: &mut Vec<SyncAction>) {
    let mut rows = Vec::new();
    for g in 0..GROUPS {
        if p.groups[g].is_empty() {
            continue;
        }
        rows.push(Row::Group(g));
        if !p.collapsed[g] {
            rows.extend(p.groups[g].iter().map(|&i| Row::Item(i)));
        }
    }
    let weak = ui.visuals().weak_text_color();
    let mut toggle = None;
    TableBuilder::new(ui)
        .id_salt("sync-preview")
        .striped(true)
        .resizable(true)
        .auto_shrink([false, false])
        .max_scroll_height(height)
        .min_scrolled_height(height)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::exact(26.0))
        .column(Column::initial(380.0).at_least(120.0).clip(true))
        .column(Column::initial(300.0).at_least(80.0).clip(true))
        .column(Column::remainder().at_least(120.0))
        .body(|body| {
            body.rows(24.0, rows.len(), |mut row| match rows[row.index()] {
                Row::Group(g) => {
                    let caret = if p.collapsed[g] { ic::CARET_RIGHT } else { ic::CARET_DOWN };
                    row.col(|ui| {
                        if ui.add(egui::Button::new(caret).frame(false)).clicked() {
                            toggle = Some(g);
                        }
                    });
                    row.col(|ui| {
                        let r = ui.add(egui::Label::new(RichText::new(format!("{}  ({})", GROUP_LABELS[g], p.groups[g].len())).strong()).sense(egui::Sense::click()));
                        if r.clicked() {
                            toggle = Some(g);
                        }
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(human_size(p.sizes[g])).color(weak));
                    });
                    row.col(|_| {});
                }
                Row::Item(i) => item_row(&mut row, &p.plan.items[i], i, p.folder_deletes.get(&i).copied(), weak, actions),
            });
        });
    if let Some(g) = toggle {
        p.collapsed[g] = !p.collapsed[g];
    }
}

fn item_row(
    row: &mut egui_extras::TableRow<'_, '_>,
    it: &PlanItem,
    i: usize,
    folder: Option<(usize, u64)>,
    weak: egui::Color32,
    actions: &mut Vec<SyncAction>,
) {
    let can_sync = !matches!(it.action, Action::CantSync(_));
    row.col(|ui| {
        let mut checked = it.checked;
        if ui.add_enabled(can_sync, egui::Checkbox::without_text(&mut checked)).changed() {
            actions.push(SyncAction::Check(i, checked));
        }
    });
    let delete = matches!(it.action, Action::DeleteRemote | Action::DeleteLocal) || it.choice_deletes();
    let icon = match it.action {
        Action::Upload => ic::ARROW_UP,
        Action::Download => ic::ARROW_DOWN,
        Action::MkdirRemote | Action::MkdirLocal => ic::FOLDER_PLUS,
        Action::DeleteRemote | Action::DeleteLocal if it.is_dir => ic::FOLDER_MINUS,
        Action::DeleteRemote | Action::DeleteLocal => ic::TRASH,
        Action::Conflict => ic::WARNING,
        Action::AssumedIdentical => ic::EQUALS,
        Action::CantSync(_) => ic::PROHIBIT,
    };
    let name = if it.rel == it.remote_rel { it.rel.clone() } else { format!("{}  (server: {})", it.rel, it.remote_rel) };
    let text = RichText::new(format!("{icon}  {name}"));
    let text = if delete { text.color(theme::ERR) } else { text };
    row.col(|ui| {
        ui.add(egui::Label::new(text).truncate());
    });
    row.col(|ui| {
        let detail = match it.action {
            Action::Conflict | Action::AssumedIdentical => format!("Local: {}   Server: {}", fmt_state(it.local), fmt_state(it.remote)),
            Action::CantSync(why) => match why {
                CantSync::TypeClash => "A file on one side, a folder on the other".into(),
                CantSync::CaseClash => "Names here or on the server differ only in case".into(),
                CantSync::Unreadable => "Can't be read (folder or link)".into(),
            },
            _ if it.is_dir => folder.map_or_else(|| "folder".into(), |(n, size)| folder_detail(n, size)),
            _ => human_size(item_size(it)),
        };
        let c = if delete { theme::ERR } else { weak };
        ui.add(egui::Label::new(RichText::new(detail).color(c)).truncate());
    });
    row.col(|ui| match it.action {
        Action::Conflict => {
            let label = |c: Choice| choice_label(it, c);
            let mut choice = it.choice;
            egui::ComboBox::from_id_salt(("sync-choice", i)).width(110.0).selected_text(label(choice)).show_ui(ui, |ui| {
                for c in [Choice::KeepLocal, Choice::KeepServer, Choice::Skip] {
                    ui.selectable_value(&mut choice, c, label(c));
                }
            });
            if choice != it.choice {
                actions.push(SyncAction::SetChoice(i, choice));
            }
        }
        Action::AssumedIdentical if ui.small_button("Make conflict").clicked() => {
            actions.push(SyncAction::MakeConflict(i));
        }
        _ => {}
    });
}

/// A conflict choice as offered for `it`: keeping the side that no longer has the file says
/// plainly that it deletes the other copy.
fn choice_label(it: &PlanItem, c: Choice) -> &'static str {
    match c {
        Choice::KeepLocal if it.local.is_none() => "Delete on server",
        Choice::KeepServer if it.remote.is_none() => "Delete locally",
        Choice::KeepLocal => "Keep local",
        Choice::KeepServer => "Keep server",
        Choice::Skip => "Skip",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_delete_counts_the_files_under_it() {
        use crate::sync::Node;
        let st = |size| Node::File(FileState { size, mtime: Some(1), precision: TimePrecision::Seconds });
        let mut local = Tree::new();
        local.insert("dx".into(), Node::Dir);
        local.insert("dx/c".into(), st(100));
        let mut remote = local.clone();
        remote.insert("d".into(), Node::Dir);
        remote.insert("d/a".into(), st(5));
        remote.insert("d/s".into(), Node::Dir);
        remote.insert("d/s/b".into(), st(7));
        let opts = SyncOptions { mode: SyncMode::Upload, delete: true };
        let plan = crate::sync::build_plan(&local, &remote, None, opts, false);
        let req = SyncRequest { tab: 1, local_root: PathBuf::from("C:/l"), remote_root: "/r".into(), options: opts, job_name: None };
        let site = Arc::new(ConnectParams { site: crate::config::Site::default(), password: String::new() });
        let p = Preview::new(req, site, plan, local, remote, None, None, false);
        let i = p.plan.items.iter().position(|it| it.rel == "d").expect("d is deleted");
        assert_eq!(p.folder_deletes.get(&i), Some(&(2, 12)));
        assert_eq!(p.sizes[2], 12, "the group total counts the folder's files");
        assert_eq!(folder_detail(2, 12), format!("folder, 2 files, {}", human_size(12)));
        assert_eq!(folder_detail(1, 5), format!("folder, 1 file, {}", human_size(5)));
    }

    #[test]
    fn deleting_conflict_choices_lock_start_until_confirmed() {
        use crate::sync::GuardCounts;
        let st = FileState { size: 1, mtime: Some(1), precision: TimePrecision::Seconds };
        let items = (0..12)
            .map(|i| PlanItem {
                rel: format!("f{i:02}"),
                remote_rel: format!("f{i:02}"),
                action: Action::Conflict,
                is_dir: false,
                local: None,
                remote: Some(st),
                checked: false,
                choice: Choice::Skip,
            })
            .collect();
        let counts = GuardCounts { two_way: true, remote_files: 12, ..Default::default() };
        let plan = Plan { items, counts, ..Default::default() };
        let opts = SyncOptions { mode: SyncMode::TwoWay, delete: false };
        let req = SyncRequest { tab: 1, local_root: PathBuf::from("C:/l"), remote_root: "/r".into(), options: opts, job_name: None };
        let site = Arc::new(ConnectParams { site: crate::config::Site::default(), password: String::new() });
        let mut p = Preview::new(req, site, plan, Tree::new(), Tree::new(), None, None, false);
        assert!(p.start_allowed());
        assert_eq!(choice_label(&p.plan.items[0], Choice::KeepLocal), "Delete on server");
        assert_eq!(choice_label(&p.plan.items[0], Choice::KeepServer), "Keep server");
        p.set_choice(None, Choice::KeepLocal);
        assert!(p.plan.items.iter().all(|i| i.checked));
        assert_eq!(p.plan.guard.as_ref().map(|g| g.deletes), Some(12));
        assert!(!p.start_allowed());
        p.guard_ok = true;
        assert!(p.start_allowed());
        // The count changed, so the tick no longer covers it.
        p.set_choice(Some(0), Choice::Skip);
        assert!(!p.plan.items[0].checked);
        assert_eq!(p.plan.guard.as_ref().map(|g| g.deletes), Some(11));
        assert!(!p.start_allowed());
        p.set_choice(None, Choice::KeepServer);
        assert_eq!(p.plan.guard, None);
        assert!(p.start_allowed());
    }

    #[test]
    fn day_only_time_shows_the_listed_date() {
        use chrono::TimeZone;
        let t = chrono::Utc.with_ymd_and_hms(2024, 5, 1, 0, 0, 0).unwrap().timestamp();
        let s = FileState { size: 1, mtime: Some(t), precision: TimePrecision::Day };
        assert_eq!(fmt_time(&s), "2024-05-01");
    }
    #[test]
    fn two_way_ignores_delete() {
        let mut req = SyncRequest {
            tab: 1,
            local_root: PathBuf::from("C:/l"),
            remote_root: "/r".into(),
            options: SyncOptions { mode: SyncMode::TwoWay, delete: true },
            job_name: None,
        };
        assert!(!req.effective_options().delete);
        req.options.mode = SyncMode::Upload;
        assert!(req.effective_options().delete);
    }
}
