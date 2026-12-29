//! Folder tree shown above a file list (local and remote), loaded lazily.
//!
//! The tree only knows the folders it has seen: listings of the file pane feed it, and expanding a
//! node loads its children (synchronously for local folders, through the session for remote ones).

use std::collections::{HashMap, HashSet};

use egui::Sense;
use egui_phosphor::regular as ic;

use super::pane::{DragPayload, PaneAction, Side, natord};
use super::theme;
use crate::local;
use crate::model::{Entry, rjoin, rname, rparent};
use crate::os_drop;

const INDENT: f32 = 14.0;
const ROW_H: f32 = 20.0;

/// Where to scroll a tree `height` tall so row `i` (rows `step` apart) is in view: not at all
/// when it's already in the first screenful, otherwise with the row in the middle.
fn reveal_offset(i: usize, step: f32, height: f32) -> f32 {
    let top = i as f32 * step;
    if top + ROW_H <= height { 0.0 } else { (top - height / 2.0 + ROW_H / 2.0).max(0.0) }
}

pub struct DirTree {
    side: Side,
    /// Loaded folders: path -> sorted child folder paths.
    children: HashMap<String, Vec<String>>,
    expanded: HashSet<String>,
    /// Remote folders whose listing has been requested but not arrived yet.
    requested: HashSet<String>,
    /// The pane path the tree was last expanded to.
    synced: Option<String>,
    scroll_to_current: bool,
    /// Height of the tree area in points (user-resizable).
    pub height: f32,
}

impl DirTree {
    pub fn new(side: Side) -> Self {
        Self { side, children: HashMap::new(), expanded: HashSet::new(), requested: HashSet::new(), synced: None, scroll_to_current: false, height: 170.0 }
    }

    fn root(&self) -> String {
        match self.side {
            Side::Local if cfg!(windows) => local::DRIVES.to_string(),
            _ => "/".to_string(),
        }
    }

    /// Normalise a path so that keys match (no trailing '/' on remote paths except the root).
    fn norm(&self, path: &str) -> String {
        match self.side {
            Side::Remote => {
                let t = path.trim_end_matches('/');
                if t.is_empty() { "/".into() } else { t.to_string() }
            }
            Side::Local => path.to_string(),
        }
    }

    fn parent(&self, path: &str) -> Option<String> {
        match self.side {
            Side::Local => local::parent(path),
            Side::Remote => (path != "/").then(|| rparent(path)),
        }
    }

    fn join(&self, dir: &str, name: &str) -> String {
        match self.side {
            Side::Local => local::join(dir, name),
            Side::Remote => rjoin(dir, name),
        }
    }

    fn label(&self, path: &str) -> String {
        if path == self.root() {
            return match self.side {
                Side::Local if cfg!(windows) => "This PC".into(),
                _ => "/".into(),
            };
        }
        match self.side {
            Side::Remote => rname(path).to_string(),
            Side::Local => {
                std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.trim_end_matches('\\').to_string())
            }
        }
    }

    /// Forget everything (e.g. after disconnecting).
    pub fn reset(&mut self) {
        self.children.clear();
        self.expanded.clear();
        self.requested.clear();
        self.synced = None;
    }

    /// Drop the cached listings but keep which nodes are open (e.g. hidden-file toggle).
    pub fn reload(&mut self) {
        self.children.clear();
        self.requested.clear();
    }

    /// A folder's contents changed somewhere; reload it when it is next shown.
    pub fn invalidate(&mut self, path: &str) {
        let p = self.norm(path);
        self.children.remove(&p);
        self.requested.remove(&p);
    }

    /// Feed a listing (from the file pane or a tree request) into the tree. Local listings are
    /// already filtered for hidden files; remote dot-folders are dropped unless `show_hidden`.
    pub fn loaded(&mut self, path: &str, entries: &[Entry], show_hidden: bool) {
        let p = self.norm(path);
        let keep_dots = show_hidden || self.side == Side::Local;
        let mut dirs: Vec<&str> = entries.iter().filter(|e| e.is_dir() && (keep_dots || !e.name.starts_with('.'))).map(|e| e.name.as_str()).collect();
        dirs.sort_by(|a, b| natord(a, b));
        let kids = dirs.into_iter().map(|n| self.join(&p, n)).collect();
        self.requested.remove(&p);
        self.children.insert(p, kids);
    }

    /// A tree listing request failed: show the folder as empty instead of retrying forever.
    pub fn failed(&mut self, path: &str) {
        let p = self.norm(path);
        if self.requested.remove(&p) {
            self.children.insert(p, Vec::new());
        }
    }

    pub fn has_request(&self, path: &str) -> bool {
        self.requested.contains(&self.norm(path))
    }

    /// Ensure `path` and all its ancestors are expanded.
    fn reveal(&mut self, path: &str) {
        let mut cur = Some(path.to_string());
        while let Some(p) = cur {
            cur = self.parent(&p);
            self.expanded.insert(p);
        }
        self.expanded.insert(self.root());
        self.scroll_to_current = true;
    }

    /// Whether every folder above `path` has been listed (or refused). Until then the tree only
    /// shows the way down to `path`, and rows still to arrive would move it.
    fn ancestors_listed(&self, path: &str) -> bool {
        let mut cur = self.parent(path);
        while let Some(p) = cur {
            if self.requested.contains(&p) {
                return false;
            }
            cur = self.parent(&p);
        }
        true
    }

    /// Make sure a visible, expanded folder has (or is getting) its children.
    fn ensure_loaded(&mut self, path: &str, current: &str, actions: &mut Vec<PaneAction>) {
        if self.children.contains_key(path) || self.requested.contains(path) {
            return;
        }
        // Listed by the app off the window's thread (a local folder can be on a slow drive too).
        self.requested.insert(path.to_string());
        // the file pane is already listing its own folder; that listing feeds the tree
        if path != current {
            actions.push(PaneAction::TreeLoad(path.to_string()));
        }
    }

    /// Draw the tree. `current` is the folder shown in the file list.
    pub fn show(&mut self, ui: &mut egui::Ui, id_salt: (u64, bool), current: &str, tab_id: u64) -> Vec<PaneAction> {
        let mut actions = Vec::new();
        if current.is_empty() && self.side == Side::Remote {
            return actions;
        }
        let current = self.norm(current);
        if self.synced.as_deref() != Some(current.as_str()) {
            self.reveal(&current);
            self.synced = Some(current.clone());
        }

        // The folders leading to the current one are always shown, even while (or if) their
        // parents' listings are missing: a server may refuse to list "/" or a parent folder, and
        // the folder you landed in must still be visible in the tree.
        let mut chain: HashMap<String, String> = HashMap::new(); // parent -> child on the path
        {
            let mut cur = current.clone();
            while let Some(par) = self.parent(&cur) {
                chain.insert(par.clone(), cur);
                cur = par;
            }
        }

        // Flatten the visible part of the tree (depth-first), loading open folders on the way.
        let mut rows: Vec<(String, usize)> = Vec::new();
        let mut has_kids: HashSet<String> = HashSet::new();
        let mut stack = vec![(self.root(), 0usize)];
        while let Some((p, depth)) = stack.pop() {
            if self.expanded.contains(&p) {
                self.ensure_loaded(&p, &current, &mut actions);
                let mut kids = self.children.get(&p).cloned().unwrap_or_default();
                if let Some(c) = chain.get(&p)
                    && !kids.contains(c)
                {
                    kids.push(c.clone());
                    kids.sort_by(|a, b| natord(a, b));
                }
                if !kids.is_empty() {
                    has_kids.insert(p.clone());
                }
                for k in kids.into_iter().rev() {
                    stack.push((k, depth + 1));
                }
            } else if chain.contains_key(&p) {
                has_kids.insert(p.clone());
            }
            rows.push((p, depth));
        }

        let text = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        let sel_bg = ui.visuals().selection.bg_fill;
        let hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;
        let mut toggle: Option<String> = None;

        let mut area = egui::ScrollArea::both().id_salt(("tree", id_salt)).auto_shrink([false, false]).max_height(self.height);
        // Bring the current folder into view once the folders above it are listed: until then
        // the tree shows only the way down to it, and the rows still to come would push it away.
        if self.scroll_to_current
            && self.ancestors_listed(&current)
            && let Some(i) = rows.iter().position(|(p, _)| *p == current)
        {
            self.scroll_to_current = false;
            let step = ROW_H + ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset(reveal_offset(i, step, self.height));
        }
        area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
            for (p, depth) in &rows[range.clone()] {
                let is_current = *p == current;
                let is_open = self.expanded.contains(p);
                let known_empty = !has_kids.contains(p) && self.children.get(p).is_some_and(|k| k.is_empty());
                let loading = self.requested.contains(p);
                let label = self.label(p);

                let width = ui.available_width().max(INDENT * *depth as f32 + 120.0);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW_H), Sense::click());
                let painter = ui.painter_at(rect);
                let drag = resp.dnd_hover_payload::<DragPayload>();
                if is_current {
                    painter.rect_filled(rect, 4.0, sel_bg);
                } else if resp.hovered() {
                    painter.rect_filled(rect, 4.0, hover_bg);
                }
                // Files dragged in from Explorer go into the folder under the pointer
                // (on "This PC" the app says to open a folder first).
                let os_target = os_drop::over(ui, rect.intersect(ui.clip_rect()));
                if drag.is_some() || (os_target && os_drop::hovering(ui.ctx())) {
                    painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.5, theme::accent()), egui::StrokeKind::Inside);
                }
                if os_target {
                    let dropped = os_drop::dropped(ui.ctx());
                    if !dropped.is_empty() {
                        actions.push(PaneAction::OsDropped(dropped, Some(p.clone())));
                    }
                }

                let x0 = rect.left() + 4.0 + INDENT * *depth as f32;
                // expander
                let exp_rect = egui::Rect::from_min_size(egui::pos2(x0, rect.top()), egui::vec2(INDENT, ROW_H));
                let font = egui::FontId::proportional(13.0);
                if !known_empty {
                    let caret = if is_open { ic::CARET_DOWN } else { ic::CARET_RIGHT };
                    painter.text(exp_rect.center(), egui::Align2::CENTER_CENTER, caret, font.clone(), weak);
                }
                // icon + name
                let is_root = *p == self.root();
                let icon = match (is_root, self.side) {
                    (true, Side::Local) if cfg!(windows) => ic::DESKTOP,
                    (true, Side::Remote) => ic::CLOUD,
                    _ if is_open && !known_empty => ic::FOLDER_OPEN,
                    _ => ic::FOLDER,
                };
                let ix = x0 + INDENT + 2.0;
                painter.text(egui::pos2(ix, rect.center().y), egui::Align2::LEFT_CENTER, icon, font.clone(), theme::WARN);
                let name = if loading { format!("{label}  …") } else { label };
                painter.text(
                    egui::pos2(ix + 20.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    name,
                    font,
                    if is_current { ui.visuals().strong_text_color() } else { text },
                );

                // interactions
                let on_expander = resp.interact_pointer_pos().is_some_and(|pos| pos.x < exp_rect.right() + 2.0);
                if resp.clicked() {
                    if on_expander && !known_empty {
                        toggle = Some(p.clone());
                    } else if !is_current {
                        // already visible: open it without re-centering the tree
                        self.synced = Some(p.clone());
                        self.expanded.insert(p.clone());
                        actions.push(PaneAction::Navigate(p.clone()));
                    }
                }
                if resp.double_clicked() && !on_expander && !known_empty {
                    toggle = Some(p.clone());
                }
                if let Some(payload) = resp.dnd_release_payload::<DragPayload>()
                    && payload.tab == tab_id
                    && !(payload.from == self.side && *p == current)
                {
                    actions.push(PaneAction::DroppedInto(p.clone(), (*payload).clone()));
                }
                let path = p.clone();
                resp.context_menu(|ui| {
                    if ui.button(format!("{}  Open", ic::FOLDER_OPEN)).clicked() {
                        actions.push(PaneAction::Navigate(path.clone()));
                        ui.close();
                    }
                    if ui.button(format!("{}  Refresh", ic::ARROW_CLOCKWISE)).clicked() {
                        toggle = None;
                        self.children.remove(&path);
                        self.requested.remove(&path);
                        self.expanded.insert(path.clone());
                        if path == current {
                            actions.push(PaneAction::Refresh);
                        }
                        ui.close();
                    }
                    if ui.button(format!("{}  Copy path to clipboard", ic::COPY)).clicked() {
                        ui.ctx().copy_text(path.clone());
                        ui.close();
                    }
                });
            }
        });

        if let Some(p) = toggle
            && !self.expanded.remove(&p)
        {
            self.expanded.insert(p);
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_near_the_top_needs_no_scrolling() {
        // The 4th row of a 170-point tree is already in view: scrolling it "to the middle"
        // would only clip the top rows.
        assert_eq!(reveal_offset(3, 24.0, 170.0), 0.0);
        assert_eq!(reveal_offset(6, 24.0, 170.0), 0.0, "the last row that fits whole");
        // Further down, the current folder is brought to the middle.
        let off = reveal_offset(20, 24.0, 170.0);
        assert!(off > 0.0);
        let top = 20.0 * 24.0 - off;
        assert!(top >= 0.0 && top + ROW_H <= 170.0, "the row is in view (top at {top})");
    }

    #[test]
    fn scrolling_waits_for_the_folders_above_to_be_listed() {
        let mut t = DirTree::new(Side::Remote);
        t.requested.insert("/".into());
        t.requested.insert("/home".into());
        assert!(!t.ancestors_listed("/home/me"), "\"/\" and \"/home\" are still being listed");
        t.loaded("/", &[], false);
        assert!(!t.ancestors_listed("/home/me"), "\"/home\" is still being listed");
        t.failed("/home");
        assert!(t.ancestors_listed("/home/me"), "a refused listing counts as done");
        // The current folder's own listing doesn't hold up scrolling to it.
        t.requested.insert("/home/me".into());
        assert!(t.ancestors_listed("/home/me"));
    }
}
