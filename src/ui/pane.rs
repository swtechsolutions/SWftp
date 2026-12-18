//! A file list pane (used for both the local and the remote side).

use crate::ui::edit_menu::EditMenu;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use egui::{RichText, Sense};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as ic;

use super::dir_tree::DirTree;
use super::theme;
use crate::exclude::Exclusions;
use crate::model::{Entry, EntryKind, filter_match, human_size};
use crate::os_drop;
use crate::remote::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortCol {
    Name,
    Size,
    Type,
    Modified,
    Perms,
    Owner,
}

/// Directory comparison result for one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Only exists on this side.
    Unique,
    /// Exists on both sides with different size.
    Different,
    /// This side is newer.
    Newer,
}

/// Payload carried while dragging files between panes.
#[derive(Debug, Clone)]
pub struct DragPayload {
    pub tab: u64,
    pub from: Side,
    pub names: Vec<String>,
}

pub enum PaneAction {
    Navigate(String),
    Up,
    Back,
    Forward,
    Refresh,
    Home,
    /// Double-click / Enter on an entry.
    Activate(String),
    Transfer(Vec<String>),
    Edit(String),
    OpenDefault(String),
    Reveal(String),
    Rename(String),
    Delete(Vec<String>),
    Mkdir,
    NewFile,
    Chmod(Vec<String>),
    CopyPath(Vec<String>),
    Dropped(DragPayload),
    /// Files dropped from Explorer (or another program), into this folder (`None` = the current one).
    OsDropped(Vec<PathBuf>, Option<String>),
    AddBookmark,
    Search,
    Focus,
    /// The folder tree wants the listing of this (remote) folder.
    TreeLoad(String),
    /// Items dragged onto a folder in the tree.
    DroppedInto(String, DragPayload),
}

pub struct Pane {
    pub side: Side,
    pub path: String,
    pub path_edit: String,
    pub entries: Vec<Entry>,
    pub selected: HashSet<String>,
    anchor: Option<usize>,
    pub sort: SortCol,
    pub ascending: bool,
    pub filter: String,
    pub back: Vec<String>,
    pub fwd: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub show_hidden: bool,
    view: Vec<usize>,
    view_dirty: bool,
    /// Scroll to this row index on next frame.
    scroll_to: Option<usize>,
    /// type-ahead search buffer
    typeahead: (String, f64),
    pub tree: DirTree,
    /// Names to leave out of folder transfers; hidden here unless `show_excluded`.
    exclusions: Exclusions,
    show_excluded: bool,
    /// Excluded items in the listing that would otherwise be shown (counted with the view).
    excluded: usize,
    /// Files, folders and the files' total size, counted when the listing changes rather than
    /// on every redraw.
    totals: (usize, usize, u64),
}

impl Pane {
    pub fn new(side: Side, path: String, show_hidden: bool) -> Self {
        Self {
            side,
            path_edit: path.clone(),
            path,
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            sort: SortCol::Name,
            ascending: true,
            filter: String::new(),
            back: Vec::new(),
            fwd: Vec::new(),
            loading: false,
            error: None,
            show_hidden,
            view: Vec::new(),
            view_dirty: true,
            scroll_to: None,
            typeahead: (String::new(), 0.0),
            tree: DirTree::new(side),
            exclusions: Exclusions::default(),
            show_excluded: false,
            excluded: 0,
            totals: (0, 0, 0),
        }
    }

    /// Set the exclusions in effect and whether excluded items are shown (dimmed) or hidden.
    /// Cheap to call every frame: the view is only rebuilt when something changed.
    pub fn set_exclusions(&mut self, ex: Exclusions, show: bool) {
        if self.exclusions != ex || self.show_excluded != show {
            self.exclusions = ex;
            self.show_excluded = show;
            self.view_dirty = true;
        }
    }

    /// How many items in the current listing match the exclusions and would be shown
    /// otherwise (a remote dot file hidden by the hidden-files setting doesn't count).
    /// Worked out when the view is rebuilt, not on every frame.
    pub fn excluded_count(&self) -> usize {
        self.excluded
    }

    /// Replace the listing. `keep_selection` keeps selected names that still exist.
    pub fn set_entries(&mut self, path: String, entries: Vec<Entry>, keep_selection: bool) {
        let same_dir = path == self.path;
        self.tree.loaded(&path, &entries, self.show_hidden);
        self.path = path.clone();
        self.path_edit = path;
        self.entries = entries;
        let files = self.entries.iter().filter(|e| !e.is_dir()).count();
        let bytes = self.entries.iter().filter(|e| !e.is_dir()).map(|e| e.size).sum();
        self.totals = (files, self.entries.len() - files, bytes);
        // `view` holds indices into the old entries; drop it so nothing reads it before rebuild.
        self.view.clear();
        self.loading = false;
        self.error = None;
        if !(keep_selection && same_dir) {
            self.selected.clear();
            self.anchor = None;
        } else {
            let names: HashSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
            self.selected.retain(|n| names.contains(n.as_str()));
        }
        self.view_dirty = true;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.totals = (0, 0, 0);
        self.view.clear();
        self.selected.clear();
        self.anchor = None;
        self.view_dirty = true;
        self.tree.reset();
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    pub fn selected_names(&self) -> Vec<String> {
        self.view_entries().filter(|e| self.selected.contains(&e.name)).map(|e| e.name.clone()).collect()
    }

    pub fn select_all(&mut self) {
        self.ensure_view(true);
        self.selected = self.view.iter().map(|&i| self.entries[i].name.clone()).collect();
    }

    pub fn select_only(&mut self, name: &str) {
        self.ensure_view(true);
        self.selected.clear();
        self.selected.insert(name.to_string());
        self.anchor = self.view.iter().position(|&i| self.entries[i].name == name);
        self.scroll_to = self.anchor;
    }

    pub fn mark_dirty(&mut self) {
        self.view_dirty = true;
    }

    fn view_entries(&self) -> impl Iterator<Item = &Entry> {
        self.view.iter().map(|&i| &self.entries[i])
    }

    fn ensure_view(&mut self, dirs_first: bool) {
        if !self.view_dirty {
            return;
        }
        let hide_dot = self.side == Side::Remote && !self.show_hidden;
        let mut excluded = 0;
        let mut idx: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                let listed = (!hide_dot || !e.name.starts_with('.')) && (e.is_dir() || filter_match(&self.filter, &e.name));
                let ex = listed && self.exclusions.is_excluded(&e.name);
                excluded += usize::from(ex);
                listed && (self.show_excluded || !ex)
            })
            .collect();
        self.excluded = excluded;
        // Nothing hidden stays selected: actions must never reach items the user can't see.
        if !self.selected.is_empty() {
            let visible: HashSet<&str> = idx.iter().map(|&i| self.entries[i].name.as_str()).collect();
            self.selected.retain(|n| visible.contains(n.as_str()));
        }
        let entries = &self.entries;
        let sort = self.sort;
        idx.sort_by(|&a, &b| {
            let (ea, eb) = (&entries[a], &entries[b]);
            if dirs_first && ea.is_dir() != eb.is_dir() {
                return eb.is_dir().cmp(&ea.is_dir());
            }
            let ord = match sort {
                SortCol::Name => natord(&ea.name, &eb.name),
                SortCol::Size => ea.size.cmp(&eb.size),
                SortCol::Type => ea.type_label().cmp(&eb.type_label()),
                SortCol::Modified => ea.modified.cmp(&eb.modified),
                SortCol::Perms => ea.perms.cmp(&eb.perms),
                SortCol::Owner => ea.owner.cmp(&eb.owner),
            }
            .then_with(|| natord(&ea.name, &eb.name));
            if self.ascending { ord } else { ord.reverse() }
        });
        self.view = idx;
        self.view_dirty = false;
    }

    pub fn total_summary(&self) -> String {
        if !self.selected.is_empty() {
            let (mut n, mut sb) = (0, 0u64);
            for e in self.entries.iter().filter(|e| self.selected.contains(&e.name)) {
                n += 1;
                if !e.is_dir() {
                    sb += e.size;
                }
            }
            if n > 0 {
                return format!("Selected {n} items. Total size: {}", human_size(sb));
            }
        }
        let (files, dirs, bytes) = self.totals;
        let hidden = if self.show_excluded { 0 } else { self.excluded_count() };
        let excluded = if hidden > 0 { format!(" ({hidden} excluded)") } else { String::new() };
        format!("{files} files and {dirs} directories. Total size: {}{excluded}", human_size(bytes))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        tab_id: u64,
        connected: bool,
        caps: Capabilities,
        marks: &HashMap<String, Mark>,
        dirs_first: bool,
        has_focus: bool,
        busy: bool,
        show_tree: bool,
    ) -> Vec<PaneAction> {
        let mut actions = Vec::new();
        self.ensure_view(dirs_first);
        let is_local = self.side == Side::Local;

        // ------------------------------------------------ header / toolbar
        ui.horizontal(|ui| {
            let title = if is_local { format!("{}  Local", ic::DESKTOP) } else { format!("{}  Remote", ic::CLOUD) };
            ui.label(RichText::new(title).strong());
            ui.add_space(4.0);
            ui.add_enabled_ui(!self.back.is_empty(), |ui| {
                if theme::icon_button(ui, ic::ARROW_LEFT, "Back").clicked() {
                    actions.push(PaneAction::Back);
                }
            });
            ui.add_enabled_ui(!self.fwd.is_empty(), |ui| {
                if theme::icon_button(ui, ic::ARROW_RIGHT, "Forward").clicked() {
                    actions.push(PaneAction::Forward);
                }
            });
            if theme::icon_button(ui, ic::ARROW_UP, "Parent directory (Backspace)").clicked() {
                actions.push(PaneAction::Up);
            }
            if theme::icon_button(ui, ic::ARROW_CLOCKWISE, "Refresh (F5)").clicked() {
                actions.push(PaneAction::Refresh);
            }
            if theme::icon_button(ui, ic::HOUSE, "Home directory").clicked() {
                actions.push(PaneAction::Home);
            }
            if theme::icon_button(ui, ic::FOLDER_PLUS, "Create directory").clicked() {
                actions.push(PaneAction::Mkdir);
            }
            if !is_local && connected && theme::icon_button(ui, ic::MAGNIFYING_GLASS, "Search remote files").clicked() {
                actions.push(PaneAction::Search);
            }
            if busy || self.loading {
                ui.add(egui::Spinner::new().size(14.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let eye = if self.show_hidden { ic::EYE } else { ic::EYE_SLASH };
                if theme::icon_button(ui, eye, "Show hidden files").clicked() {
                    self.show_hidden = !self.show_hidden;
                    self.view_dirty = true;
                    self.tree.reload();
                    actions.push(PaneAction::Refresh);
                }
                let r = ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(format!("{} Filter", ic::FUNNEL)).desired_width(120.0)).edit_menu();
                if r.changed() {
                    self.view_dirty = true;
                }
            });
        });

        ui.horizontal(|ui| {
            let r = ui
                .add(
                    egui::TextEdit::singleline(&mut self.path_edit)
                        .desired_width(ui.available_width())
                        .hint_text(if is_local && cfg!(windows) { "This PC" } else { "/" })
                        .font(egui::TextStyle::Monospace),
                )
                .edit_menu();
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                actions.push(PaneAction::Navigate(self.path_edit.trim().to_string()));
            }
        });

        if let Some(err) = &self.error {
            ui.colored_label(theme::ERR, format!("{}  {err}", ic::WARNING));
        }

        // ------------------------------------------------ folder tree + splitter
        if show_tree {
            let path = self.path.clone();
            let room = ui.available_height();
            self.tree.height = self.tree.height.clamp(50.0, (room - 150.0).max(50.0));
            actions.extend(self.tree.show(ui, (tab_id, is_local), &path, tab_id));
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 8.0), Sense::drag());
            let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if resp.dragged() {
                self.tree.height += resp.drag_delta().y;
            }
            let color = if resp.hovered() || resp.dragged() { theme::accent() } else { ui.visuals().widgets.noninteractive.bg_stroke.color };
            ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, color));
        }

        // ------------------------------------------------ table
        let avail = ui.available_height() - 30.0;
        let mut clicked_row: Option<(usize, egui::Modifiers)> = None;
        let mut sort_clicked: Option<SortCol> = None;
        let mut ctx_actions: Vec<PaneAction> = Vec::new();
        let rows = self.view.len() + usize::from(self.has_parent());
        let text_color = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();

        // The background catches clicks, drops and the context menu on the empty area. It must be
        // registered *before* the rows: egui gives clicks to the widget registered last, so a
        // background added after the table would swallow every row click and right-click.
        let bg_rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), avail.max(60.0)));
        let bg = ui.interact(bg_rect, ui.scope_id().with(("pane-bg", tab_id, is_local)), Sense::click());
        let table_resp = ui
            .scope(|ui| {
                ui.set_min_height(avail.max(60.0));
                let mut tb = TableBuilder::new(ui)
                    .id_salt(("pane", tab_id, is_local))
                    .striped(true)
                    .resizable(true)
                    .sense(Sense::click_and_drag())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .min_scrolled_height(0.0)
                    // the header row (22px + spacing) sits above the scrolled body
                    .max_scroll_height((avail - 28.0).max(40.0))
                    .auto_shrink([false, false])
                    .column(Column::remainder().at_least(120.0).clip(true))
                    .column(Column::initial(72.0).at_least(40.0).clip(true))
                    .column(Column::initial(78.0).at_least(40.0).clip(true))
                    .column(Column::initial(118.0).at_least(60.0).clip(true))
                    .column(Column::initial(84.0).at_least(40.0).clip(true));
                if !is_local {
                    tb = tb.column(Column::initial(80.0).at_least(40.0).clip(true));
                }
                if let Some(r) = self.scroll_to.take() {
                    tb = tb.scroll_to_row(r + usize::from(self.has_parent()), Some(egui::Align::Center));
                }
                let mut cols = vec![
                    ("Name", SortCol::Name),
                    ("Size", SortCol::Size),
                    ("Type", SortCol::Type),
                    ("Last modified", SortCol::Modified),
                    ("Permissions", SortCol::Perms),
                ];
                if !is_local {
                    cols.push(("Owner/Group", SortCol::Owner));
                }
                let sort = self.sort;
                let asc = self.ascending;
                tb.header(22.0, |mut header| {
                    for (label, col) in &cols {
                        header.col(|ui| {
                            let arrow = if sort == *col { if asc { ic::CARET_UP } else { ic::CARET_DOWN } } else { "" };
                            let r =
                                ui.add(egui::Label::new(RichText::new(format!("{label} {arrow}")).strong().size(12.5)).sense(Sense::click()).selectable(false));
                            if r.clicked() {
                                sort_clicked = Some(*col);
                            }
                        });
                    }
                })
                .body(|body| {
                    let has_parent = self.has_parent();
                    body.rows(22.0, rows, |mut row| {
                        let ri = row.index();
                        if has_parent && ri == 0 {
                            row.col(|ui| {
                                ui.label(RichText::new(format!("{}  ..", ic::FOLDER)).color(theme::WARN));
                            });
                            for _ in 1..cols.len() {
                                row.col(|_| {});
                            }
                            let resp = row.response();
                            if resp.double_clicked() {
                                ctx_actions.push(PaneAction::Up);
                            }
                            return;
                        }
                        let vi = ri - usize::from(has_parent);
                        let e = &self.entries[self.view[vi]];
                        let selected = self.selected.contains(&e.name);
                        row.set_selected(selected);
                        let mark = marks.get(&e.name).copied();
                        let excluded = self.exclusions.is_excluded(&e.name);
                        let name_color = match mark {
                            _ if excluded => weak,
                            Some(Mark::Unique) => theme::OK,
                            Some(Mark::Different) => theme::ERR,
                            Some(Mark::Newer) => theme::WARN,
                            None => text_color,
                        };
                        let (icon, icolor) = match e.kind {
                            EntryKind::Dir => (ic::FOLDER, theme::WARN),
                            EntryKind::Link { to_dir: true } => (ic::FOLDER_SIMPLE_DASHED, theme::WARN),
                            EntryKind::Link { .. } => (ic::LINK, weak),
                            EntryKind::File => (file_icon(&e.name), weak),
                        };
                        row.col(|ui| {
                            ui.label(RichText::new(icon).color(icolor));
                            if excluded {
                                let text = format!("{}    {} excluded", e.name, ic::PROHIBIT);
                                ui.add(egui::Label::new(RichText::new(text).color(name_color)).truncate().selectable(false))
                                    .on_hover_text("Excluded: left out when a folder containing it is transferred");
                            } else {
                                ui.add(egui::Label::new(RichText::new(&e.name).color(name_color)).truncate().selectable(false));
                            }
                        });
                        row.col(|ui| {
                            if !e.is_dir() {
                                ui.label(RichText::new(human_size(e.size)).color(weak));
                            }
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(e.type_label()).color(weak)).truncate().selectable(false));
                        });
                        row.col(|ui| {
                            if let Some(m) = e.modified {
                                ui.label(RichText::new(m.format("%Y-%m-%d %H:%M").to_string()).color(weak));
                            }
                        });
                        row.col(|ui| {
                            if let Some(p) = &e.perms {
                                ui.add(egui::Label::new(RichText::new(p).monospace().color(weak)).truncate().selectable(false));
                            }
                        });
                        if !is_local {
                            row.col(|ui| {
                                if let Some(o) = &e.owner {
                                    ui.add(egui::Label::new(RichText::new(o).color(weak)).truncate().selectable(false));
                                }
                            });
                        }
                        let resp = row.response();
                        if resp.clicked() || resp.secondary_clicked() && !selected {
                            clicked_row = Some((vi, ui_modifiers(&resp)));
                        }
                        if resp.double_clicked() {
                            ctx_actions.push(PaneAction::Activate(e.name.clone()));
                        }
                        if resp.drag_started() {
                            let names = if selected { self.selected.iter().cloned().collect() } else { vec![e.name.clone()] };
                            resp.dnd_set_drag_payload(DragPayload { tab: tab_id, from: self.side, names });
                        }
                        let name = e.name.clone();
                        let is_dir = e.is_dir();
                        let sel_names: Vec<String> = if selected { self.selected.iter().cloned().collect() } else { vec![name.clone()] };
                        resp.context_menu(|ui| {
                            row_menu(ui, is_local, connected, caps, &name, is_dir, &sel_names, &mut ctx_actions);
                        });
                    });
                });
            })
            .response;

        // background interactions: drop target + empty-area context menu (registered above)
        if let Some(p) = bg.dnd_hover_payload::<DragPayload>()
            && p.from != self.side
        {
            ui.painter().rect_stroke(table_resp.rect, 8.0, egui::Stroke::new(2.0, theme::accent()), egui::StrokeKind::Inside);
        }
        // Files dragged in from Explorer: show where they will go.
        if os_drop::hovering(ui.ctx()) && os_drop::over(ui, table_resp.rect) {
            ui.painter().rect_stroke(table_resp.rect, 8.0, egui::Stroke::new(2.0, theme::accent()), egui::StrokeKind::Inside);
            let hint = if is_local && self.path.is_empty() {
                "Open a folder to copy files here".to_string()
            } else if !is_local && !connected {
                "Connect to a server to upload".to_string()
            } else if is_local {
                format!("{}  Copy to {}", ic::COPY, self.path)
            } else {
                format!("{}  Upload to {}", ic::UPLOAD_SIMPLE, self.path)
            };
            let font = egui::FontId::proportional(13.0);
            let galley = ui.painter().layout_no_wrap(hint, font, ui.visuals().strong_text_color());
            let pos = egui::pos2(table_resp.rect.center().x - galley.size().x / 2.0, table_resp.rect.bottom() - galley.size().y - 16.0);
            let bg_rect = egui::Rect::from_min_size(pos, galley.size()).expand2(egui::vec2(10.0, 5.0));
            ui.painter().rect_filled(bg_rect, 6.0, ui.visuals().window_fill);
            ui.painter().rect_stroke(bg_rect, 6.0, egui::Stroke::new(1.0, theme::accent()), egui::StrokeKind::Outside);
            ui.painter().galley(pos, galley, ui.visuals().strong_text_color());
        }
        if let Some(p) = bg.dnd_release_payload::<DragPayload>()
            && p.from != self.side
        {
            actions.push(PaneAction::Dropped((*p).clone()));
        }
        if bg.clicked() {
            actions.push(PaneAction::Focus);
        }
        bg.context_menu(|ui| {
            if ui.button(format!("{}  Create directory", ic::FOLDER_PLUS)).clicked() {
                ctx_actions.push(PaneAction::Mkdir);
                ui.close();
            }
            if (is_local || connected) && ui.button(format!("{}  Create new file", ic::FILE_PLUS)).clicked() {
                ctx_actions.push(PaneAction::NewFile);
                ui.close();
            }
            if ui.button(format!("{}  Refresh", ic::ARROW_CLOCKWISE)).clicked() {
                ctx_actions.push(PaneAction::Refresh);
                ui.close();
            }
            if ui.button(format!("{}  Add bookmark", ic::BOOKMARK_SIMPLE)).clicked() {
                ctx_actions.push(PaneAction::AddBookmark);
                ui.close();
            }
        });
        // Files dropped from the OS onto this pane
        let dropped = os_drop::dropped(ui.ctx());
        if !dropped.is_empty() && os_drop::over(ui, table_resp.rect) {
            actions.push(PaneAction::OsDropped(dropped, None));
        }

        // status line
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.total_summary()).small().color(weak));
        });

        // ------------------------------------------------ apply interactions
        if let Some(col) = sort_clicked {
            if self.sort == col {
                self.ascending = !self.ascending;
            } else {
                self.sort = col;
                self.ascending = true;
            }
            self.view_dirty = true;
        }
        if let Some((vi, mods)) = clicked_row {
            actions.push(PaneAction::Focus);
            let name = self.entries[self.view[vi]].name.clone();
            if mods.shift
                && let Some(a) = self.anchor
            {
                let (lo, hi) = if a <= vi { (a, vi) } else { (vi, a) };
                if !mods.command {
                    self.selected.clear();
                }
                for i in lo..=hi {
                    self.selected.insert(self.entries[self.view[i]].name.clone());
                }
            } else if mods.command {
                if !self.selected.remove(&name) {
                    self.selected.insert(name);
                }
                self.anchor = Some(vi);
            } else {
                self.selected.clear();
                self.selected.insert(name);
                self.anchor = Some(vi);
            }
        }
        if has_focus {
            self.keyboard_nav(ui, &mut actions);
        }
        actions.extend(ctx_actions);
        actions
    }

    fn has_parent(&self) -> bool {
        match self.side {
            Side::Local => !self.path.is_empty() && crate::local::parent(&self.path).is_some(),
            Side::Remote => !self.path.is_empty() && self.path != "/",
        }
    }

    fn keyboard_nav(&mut self, ui: &egui::Ui, actions: &mut Vec<PaneAction>) {
        // A dialog (confirm delete, password, host key) has the keyboard: Enter there must not
        // also open or transfer the selected row.
        let behind_dialog = !ui.ctx().memory(|m| m.allows_interaction(ui.layer_id()));
        if behind_dialog || ui.ctx().egui_wants_keyboard_input() || self.view.is_empty() {
            return;
        }
        let (down, up, home, end, pgdn, pgup, shift, text) = ui.input(|i| {
            let text: String = i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }).collect();
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.key_pressed(egui::Key::PageDown),
                i.key_pressed(egui::Key::PageUp),
                i.modifiers.shift,
                text,
            )
        });
        let cur = self.anchor.unwrap_or(0).min(self.view.len() - 1);
        let target = if down {
            Some((cur + 1).min(self.view.len() - 1))
        } else if up {
            Some(cur.saturating_sub(1))
        } else if home {
            Some(0)
        } else if end {
            Some(self.view.len() - 1)
        } else if pgdn {
            Some((cur + 15).min(self.view.len() - 1))
        } else if pgup {
            Some(cur.saturating_sub(15))
        } else {
            None
        };
        if let Some(t) = target {
            if !shift {
                self.selected.clear();
                self.anchor = Some(t);
            }
            self.selected.insert(self.entries[self.view[t]].name.clone());
            if !shift {
                self.anchor = Some(t);
            }
            self.scroll_to = Some(t);
        }
        // type-ahead: jump to first entry starting with typed text
        if !text.is_empty() && !ui.input(|i| i.modifiers.command) {
            let now = ui.input(|i| i.time);
            if now - self.typeahead.1 > 1.0 {
                self.typeahead.0.clear();
            }
            self.typeahead.0.push_str(&text.to_lowercase());
            self.typeahead.1 = now;
            if let Some(pos) = self.view.iter().position(|&i| self.entries[i].name.to_lowercase().starts_with(&self.typeahead.0)) {
                self.selected.clear();
                self.selected.insert(self.entries[self.view[pos]].name.clone());
                self.anchor = Some(pos);
                self.scroll_to = Some(pos);
            }
        }
        if ui.input(|i| i.key_pressed(egui::Key::Enter))
            && let Some(a) = self.anchor
            && a < self.view.len()
        {
            actions.push(PaneAction::Activate(self.entries[self.view[a]].name.clone()));
        }
    }
}

fn ui_modifiers(resp: &egui::Response) -> egui::Modifiers {
    resp.ctx.input(|i| i.modifiers)
}

#[allow(clippy::too_many_arguments)]
fn row_menu(ui: &mut egui::Ui, is_local: bool, connected: bool, caps: Capabilities, name: &str, is_dir: bool, sel: &[String], out: &mut Vec<PaneAction>) {
    let mut item = |ui: &mut egui::Ui, enabled: bool, label: String, a: PaneAction| {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            out.push(a);
            ui.close();
        }
    };
    if is_local {
        item(ui, connected, format!("{}  Upload", ic::UPLOAD_SIMPLE), PaneAction::Transfer(sel.to_vec()));
        if is_dir {
            item(ui, true, format!("{}  Open", ic::FOLDER_OPEN), PaneAction::Activate(name.to_string()));
        } else {
            item(ui, true, format!("{}  Open", ic::ARROW_SQUARE_OUT), PaneAction::OpenDefault(name.to_string()));
            item(ui, true, format!("{}  Edit", ic::PENCIL_SIMPLE), PaneAction::OpenDefault(name.to_string()));
        }
        item(ui, true, format!("{}  Show in file manager", ic::FOLDER_OPEN), PaneAction::Reveal(name.to_string()));
    } else {
        item(ui, connected, format!("{}  Download", ic::DOWNLOAD_SIMPLE), PaneAction::Transfer(sel.to_vec()));
        if is_dir {
            item(ui, true, format!("{}  Enter directory", ic::FOLDER_OPEN), PaneAction::Activate(name.to_string()));
        } else {
            item(ui, connected, format!("{}  View/Edit", ic::PENCIL_SIMPLE), PaneAction::Edit(name.to_string()));
        }
    }
    ui.separator();
    item(ui, true, format!("{}  Create directory", ic::FOLDER_PLUS), PaneAction::Mkdir);
    item(ui, is_local || connected, format!("{}  Create new file", ic::FILE_PLUS), PaneAction::NewFile);
    item(ui, true, format!("{}  Refresh", ic::ARROW_CLOCKWISE), PaneAction::Refresh);
    ui.separator();
    item(ui, true, format!("{}  Delete", ic::TRASH), PaneAction::Delete(sel.to_vec()));
    item(ui, sel.len() == 1, format!("{}  Rename", ic::PENCIL_LINE), PaneAction::Rename(name.to_string()));
    if !is_local {
        item(ui, caps.chmod, format!("{}  File permissions...", ic::LOCK_KEY), PaneAction::Chmod(sel.to_vec()));
    }
    item(ui, true, format!("{}  Copy path to clipboard", ic::COPY), PaneAction::CopyPath(sel.to_vec()));
}

fn file_icon(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "webp" | "ico" | "tif" | "tiff" => ic::FILE_IMAGE,
        "mp4" | "mkv" | "avi" | "mov" | "webm" => ic::FILE_VIDEO,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => ic::FILE_AUDIO,
        "zip" | "gz" | "tgz" | "7z" | "rar" | "tar" | "bz2" | "xz" | "zst" => ic::FILE_ZIP,
        "pdf" => ic::FILE_PDF,
        "rs" | "c" | "cpp" | "h" | "py" | "js" | "ts" | "go" | "java" | "php" | "rb" | "sh" | "ps1" | "cs" => ic::FILE_CODE,
        "html" | "htm" | "css" => ic::FILE_HTML,
        "txt" | "md" | "log" | "ini" | "cfg" | "conf" | "json" | "xml" | "yml" | "yaml" | "toml" | "csv" => ic::FILE_TEXT,
        _ => ic::FILE,
    }
}

/// Natural sort order: "file2" < "file10", case-insensitive.
pub fn natord(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(|c| c.is_ascii_digit()) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(|c| c.is_ascii_digit()) {
                    nb.push(c);
                    bi.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exclude::Exclusions;

    fn excl_pane() -> Pane {
        let mut p = Pane::new(Side::Remote, "/".into(), true);
        let mk = |name: &str, kind| Entry { name: name.into(), kind, size: 1, modified: None, perms: None, owner: None };
        p.set_entries("/".into(), vec![mk("node_modules", EntryKind::Dir), mk("a.txt", EntryKind::File), mk("Thumbs.db", EntryKind::File)], false);
        p
    }

    fn visible(p: &mut Pane) -> Vec<String> {
        p.ensure_view(true);
        p.view_entries().map(|e| e.name.clone()).collect()
    }

    /// Draws the pane (focused, first row selected) for two frames, pressing Enter in the
    /// second, with or without a dialog open; returns the second frame's actions.
    fn enter_with(dialog_open: bool) -> Vec<PaneAction> {
        let ctx = egui::Context::default();
        let mut p = excl_pane();
        p.ensure_view(true);
        p.anchor = Some(0);
        let mut actions = Vec::new();
        for enter in [false, true] {
            let mut input = egui::RawInput::default();
            if enter {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = ctx.run_ui(input, |ui| {
                actions = p.show(ui, 1, true, Capabilities::default(), &HashMap::new(), true, true, false, false);
                if dialog_open {
                    egui::Modal::new(egui::Id::unique("test-dialog")).show(ui.ctx(), |ui| ui.label("Delete?"));
                }
            });
            out.textures_delta.clear();
        }
        actions
    }

    #[test]
    fn enter_opens_the_selected_row_only_without_a_dialog() {
        assert!(enter_with(false).iter().any(|a| matches!(a, PaneAction::Activate(_))));
        assert!(!enter_with(true).iter().any(|a| matches!(a, PaneAction::Activate(_))), "the dialog has the keyboard");
    }

    #[test]
    fn summary_follows_each_new_listing() {
        let mk = |name: &str, kind, size| Entry { name: name.into(), kind, size, modified: None, perms: None, owner: None };
        let mut p = Pane::new(Side::Local, "C:/a".into(), true);
        p.set_entries("C:/a".into(), vec![mk("x.bin", EntryKind::File, 2048), mk("d", EntryKind::Dir, 0)], false);
        assert_eq!(p.total_summary(), "1 files and 1 directories. Total size: 2.0 KB");
        p.set_entries("C:/b".into(), vec![mk("y", EntryKind::File, 10), mk("z", EntryKind::File, 20)], false);
        assert_eq!(p.total_summary(), "2 files and 0 directories. Total size: 30 B");
        p.selected.insert("z".into());
        assert_eq!(p.total_summary(), "Selected 1 items. Total size: 20 B");
        p.clear();
        assert_eq!(p.total_summary(), "0 files and 0 directories. Total size: 0 B");
    }

    #[test]
    fn hidden_excluded_not_in_view() {
        let mut p = excl_pane();
        p.set_exclusions(Exclusions::new(&["node_modules".into(), "thumbs.db".into()]), false);
        assert_eq!(visible(&mut p), vec!["a.txt".to_string()]);
        assert_eq!(p.excluded_count(), 2);
        assert!(p.total_summary().ends_with("(2 excluded)"), "{}", p.total_summary());
    }

    #[test]
    fn shown_excluded_in_view() {
        let mut p = excl_pane();
        p.set_exclusions(Exclusions::new(&["node_modules".into(), "thumbs.db".into()]), true);
        assert_eq!(visible(&mut p).len(), 3);
        assert!(!p.total_summary().contains("excluded"), "{}", p.total_summary());
    }

    #[test]
    fn count_ignores_items_hidden_anyway() {
        // Remote dot files are hidden by the hidden-files setting: they can't be "shown".
        let mut p = Pane::new(Side::Remote, "/".into(), false);
        let mk = |name: &str| Entry { name: name.into(), kind: EntryKind::File, size: 1, modified: None, perms: None, owner: None };
        p.set_entries("/".into(), vec![mk(".DS_Store"), mk("a.txt"), mk("Thumbs.db")], false);
        p.set_exclusions(Exclusions::new(&[".DS_Store".into(), "Thumbs.db".into()]), false);
        p.ensure_view(true);
        assert_eq!(p.excluded_count(), 1);
    }

    #[test]
    fn hiding_excluded_deselects_them() {
        let mut p = excl_pane();
        p.set_exclusions(Exclusions::new(&["thumbs.db".into()]), true);
        p.ensure_view(true);
        p.selected.insert("Thumbs.db".into());
        p.selected.insert("a.txt".into());
        p.set_exclusions(Exclusions::new(&["thumbs.db".into()]), false);
        p.ensure_view(true);
        assert_eq!(p.selected, ["a.txt".to_string()].into_iter().collect());
    }

    #[test]
    fn changing_exclusions_rebuilds_view() {
        let mut p = excl_pane();
        p.set_exclusions(Exclusions::default(), false);
        assert_eq!(visible(&mut p).len(), 3);
        p.set_exclusions(Exclusions::new(&["a.txt".into()]), false);
        assert_eq!(visible(&mut p).len(), 2);
    }

    fn pane() -> Pane {
        let mut p = Pane::new(Side::Remote, "/".into(), false);
        let e = Entry { name: "sub".into(), kind: EntryKind::Dir, size: 0, modified: None, perms: None, owner: None };
        p.set_entries("/".into(), vec![e], false);
        p
    }

    /// Run frames with the given pointer events (one batch per frame) and collect the actions.
    fn run(p: &mut Pane, frames: Vec<Vec<egui::Event>>) -> Vec<PaneAction> {
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        for (i, events) in std::iter::once(Vec::new()).chain(frames).enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0))),
                time: Some(i as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    out.extend(p.show(ui, 1, true, Capabilities::default(), &HashMap::new(), true, true, false, false));
                });
            });
            // No renderer here: discard the font-atlas updates, or epaint panics on drop in debug builds.
            output.textures_delta.clear();
        }
        out
    }

    fn click(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }]
    }

    #[derive(Debug)]
    struct TestFile(PathBuf);
    impl egui::DroppedFile for TestFile {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            Err("unused".into())
        }
    }

    /// Drop a file from the OS at `pos` (the pointer is known there, as on Windows via the
    /// cursor lookup) and return the drop actions.
    fn drop_at(p: &mut Pane, pos: egui::Pos2, show_tree: bool) -> Vec<PaneAction> {
        drop_at_with(p, pos, show_tree, Cover::None)
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Cover {
        None,
        Window,
        Modal,
    }

    fn drop_at_with(p: &mut Pane, pos: egui::Pos2, show_tree: bool, cover: Cover) -> Vec<PaneAction> {
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        for i in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0))),
                time: Some(i as f64 * 0.05),
                events: if i > 0 { vec![egui::Event::PointerMoved(pos)] } else { vec![] },
                dropped_files: if i == 2 { vec![std::sync::Arc::new(TestFile(PathBuf::from("C:/x/a.txt")))] } else { vec![] },
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    out.extend(p.show(ui, 1, true, Capabilities::default(), &HashMap::new(), true, true, false, show_tree));
                });
                match cover {
                    Cover::None => {}
                    Cover::Window => {
                        egui::Window::new("Site Manager").fixed_pos(egui::pos2(150.0, 150.0)).fixed_size(egui::vec2(300.0, 200.0)).show(ui.ctx(), |ui| {
                            ui.label("covering the pane");
                        });
                    }
                    Cover::Modal => {
                        egui::Modal::new(egui::Id::unique("confirm")).show(ui.ctx(), |ui| {
                            ui.label("Delete?");
                        });
                    }
                }
            });
            output.textures_delta.clear();
        }
        out.retain(|a| matches!(a, PaneAction::OsDropped(..)));
        out
    }

    #[test]
    fn os_drop_on_the_list_goes_to_the_current_folder() {
        let acts = drop_at(&mut pane(), egui::pos2(300.0, 300.0), false);
        assert!(matches!(acts.as_slice(), [PaneAction::OsDropped(paths, None)] if paths == &[PathBuf::from("C:/x/a.txt")]), "{} drop action(s)", acts.len());
        // Over the toolbar: not a drop target.
        assert!(drop_at(&mut pane(), egui::pos2(300.0, 12.0), false).is_empty());
    }

    #[test]
    fn os_drop_on_a_window_or_dialog_does_not_reach_the_pane() {
        // The window spans about (150, 150) - (450, 210).
        assert!(drop_at_with(&mut pane(), egui::pos2(300.0, 190.0), false, Cover::Window).is_empty());
        assert!(drop_at_with(&mut pane(), egui::pos2(300.0, 300.0), false, Cover::Modal).is_empty());
        // Beside the window, the list still takes it.
        assert_eq!(drop_at_with(&mut pane(), egui::pos2(60.0, 330.0), false, Cover::Window).len(), 1);
    }

    #[test]
    fn os_drop_on_a_tree_folder_goes_into_it() {
        let hits: Vec<_> = (40..200)
            .step_by(4)
            .flat_map(|y| drop_at(&mut pane(), egui::pos2(60.0, y as f32), true))
            .filter_map(|a| if let PaneAction::OsDropped(_, Some(dir)) = a { Some(dir) } else { None })
            .collect();
        assert!(hits.iter().any(|d| d == "/"), "no tree row took the drop: {hits:?}");
    }

    /// Disconnecting clears the remote pane, which then isn't drawn (the welcome screen shows
    /// instead), so the cached view was never rebuilt and keyboard shortcuts indexed past the
    /// end of the empty entry list.
    #[test]
    fn cleared_pane_has_no_stale_view() {
        let mut p = pane();
        p.select_all();
        assert_eq!(p.selected_names(), vec!["sub".to_string()]);
        p.clear();
        assert!(p.selected_names().is_empty());
        p.select_all();
        p.set_entries("/".into(), Vec::new(), false);
        assert!(p.selected_names().is_empty());
    }

    /// Rows must receive clicks: the pane background (empty-area menu, drop target) used to be
    /// registered on top of the table and swallowed every row click.
    #[test]
    fn double_click_and_right_click_reach_rows() {
        let mut found = false;
        for y in (10..300).step_by(4) {
            let pos = egui::pos2(60.0, y as f32);
            let mut p = pane();
            let b = egui::PointerButton::Primary;
            let acts = run(&mut p, vec![click(pos, b, true), click(pos, b, false), click(pos, b, true), click(pos, b, false)]);
            if acts.iter().any(|a| matches!(a, PaneAction::Activate(n) if n == "sub")) {
                found = true;
                // a right-click on the same row selects it (and opens the row menu)
                let mut p = pane();
                let b = egui::PointerButton::Secondary;
                run(&mut p, vec![click(pos, b, true), click(pos, b, false)]);
                assert!(p.selected.contains("sub"), "right-click did not reach the row");
                break;
            }
        }
        assert!(found, "double-clicking a folder row never produced Activate");
    }
}
