//! Site Manager window: folders of saved sites with per-protocol settings.

use crate::ui::edit_menu::EditMenu;
use egui::RichText;
use egui_phosphor::regular as ic;
use uuid::Uuid;

use super::theme;
use crate::config::{FTP_CHARSETS, Site, SiteStore, SyncJob, charset_label};
use crate::model::{FtpEncryption, FtpMode, LogonType, Protocol};
use crate::sync::SyncMode;

pub enum SiteManagerAction {
    None,
    Close,
    Connect(Box<Site>, Option<String>, bool),
}

pub struct SiteManager {
    selected: Option<Uuid>,
    draft: Option<Site>,
    password: String,
    password_loaded_for: Option<Uuid>,
    dirty: bool,
    filter: String,
    new_folder: String,
    tab: u8,
    status: Option<String>,
    confirm_delete: bool,
    /// The global exclusion list: seeds new sites and shows for a site without its own list.
    global_exclusions: Vec<String>,
    /// The Exclusions page's text, one pattern per line (kept as typed; parsed into the draft).
    exclusions_text: String,
}

/// Explains the exclusion editors (here and in Settings).
pub const EXCLUSIONS_HELP: &str =
    "One name per line. * and ? are wildcards. A matching folder is skipped with everything in it. Files you select yourself always transfer.";

fn sync_mode_label(m: SyncMode) -> &'static str {
    match m {
        SyncMode::Upload => "Upload (mirror local → server)",
        SyncMode::Download => "Download (mirror server → local)",
        SyncMode::TwoWay => "Two-way",
    }
}

const S3_PRESETS: &[(&str, &str, &str, bool)] = &[
    ("Amazon S3", "", "us-east-1", false),
    ("Cloudflare R2", "https://<ACCOUNT_ID>.r2.cloudflarestorage.com", "auto", true),
    ("Backblaze B2", "https://s3.us-west-004.backblazeb2.com", "us-west-004", false),
    ("Wasabi", "https://s3.wasabisys.com", "us-east-1", false),
    ("DigitalOcean Spaces", "https://nyc3.digitaloceanspaces.com", "nyc3", false),
    ("MinIO (local)", "http://localhost:9000", "us-east-1", true),
    ("Google Cloud Storage (HMAC)", "https://storage.googleapis.com", "auto", true),
];

impl SiteManager {
    /// Switch the editor tab (0 = General, 1 = Advanced, 2 = Transfer settings, 3 = Bookmarks,
    /// 4 = Exclusions, 5 = Sync jobs).
    pub fn set_tab(&mut self, tab: u8) {
        self.tab = tab;
    }

    pub fn new(store: &SiteStore, select: Option<Uuid>, global_exclusions: &[String]) -> Self {
        let selected = select.filter(|id| store.get(*id).is_some()).or_else(|| store.sites.first().map(|s| s.id));
        let mut me = Self {
            selected: None,
            draft: None,
            password: String::new(),
            password_loaded_for: None,
            dirty: false,
            filter: String::new(),
            new_folder: String::new(),
            tab: 0,
            status: None,
            confirm_delete: false,
            global_exclusions: global_exclusions.to_vec(),
            exclusions_text: String::new(),
        };
        if let Some(id) = selected {
            me.select(store, id);
        }
        me
    }

    fn select(&mut self, store: &SiteStore, id: Uuid) {
        self.selected = Some(id);
        self.draft = store.get(id).cloned();
        self.password.clear();
        self.password_loaded_for = None;
        if let Some(d) = &self.draft
            && d.logon.uses_password()
        {
            self.password = d.load_password().unwrap_or_default();
            self.password_loaded_for = Some(id);
        }
        self.exclusions_text = match &self.draft {
            Some(d) => d.exclusions.as_deref().unwrap_or(&self.global_exclusions).join("\n"),
            None => String::new(),
        };
        self.dirty = false;
        self.confirm_delete = false;
    }

    /// A global exclusion change (`added`, `removed`) was just applied to `store`. Bring the
    /// open editor up to date so a later save doesn't write the old list back: a clean draft
    /// is reloaded; unsaved edits get the same change applied and stay unsaved.
    pub fn sync_exclusions(&mut self, store: &SiteStore, added: &[String], removed: &[String]) {
        let Some(id) = self.selected else { return };
        if !self.dirty {
            let (password, loaded) = (self.password.clone(), self.password_loaded_for);
            self.select(store, id);
            (self.password, self.password_loaded_for) = (password, loaded);
            return;
        }
        if let Some(d) = &mut self.draft
            && let Some(list) = &mut d.exclusions
        {
            crate::exclude::apply_diff(list, added, removed);
            self.exclusions_text = list.join("\n");
        }
    }

    /// `job` was just appended to site `site` in `store` (from the sync preview). Keep the open
    /// editor from saving the old job list back: a clean draft is reloaded; unsaved edits get
    /// the job too and stay unsaved.
    pub fn job_added(&mut self, store: &SiteStore, site: Uuid, job: &SyncJob) {
        if self.selected != Some(site) {
            return;
        }
        if !self.dirty {
            let (password, loaded) = (self.password.clone(), self.password_loaded_for);
            self.select(store, site);
            (self.password, self.password_loaded_for) = (password, loaded);
            return;
        }
        if let Some(d) = &mut self.draft {
            d.sync_jobs.push(job.clone());
        }
    }

    fn save_draft(&mut self, store: &mut SiteStore) {
        let Some(mut d) = self.draft.clone() else { return };
        if d.logon.uses_password() {
            if !d.store_password(&self.password) {
                self.status = Some("OS keyring unavailable: password stored in the config file".into());
            }
        } else {
            d.forget_password();
        }
        match store.sites.iter_mut().find(|s| s.id == d.id) {
            Some(s) => *s = d.clone(),
            None => store.sites.push(d.clone()),
        }
        self.draft = Some(d);
        self.dirty = false;
        if let Err(e) = store.save() {
            self.status = Some(format!("Saving failed: {e}"));
        } else if self.status.is_none() {
            self.status = Some("Saved".into());
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, store: &mut SiteStore, global_exclusions: &[String]) -> SiteManagerAction {
        if self.global_exclusions != global_exclusions {
            self.global_exclusions = global_exclusions.to_vec();
        }
        let mut action = SiteManagerAction::None;
        let mut open = true;
        let mut dbl_connect = false;
        egui::Window::new(format!("{}  Site Manager", ic::HARD_DRIVES))
            .open(&mut open)
            .default_size([900.0, 560.0])
            .min_size([700.0, 420.0])
            .collapsible(false)
            .show(ctx, |ui| {
                egui::Panel::left("sm-tree").resizable(true).default_size(260.0).show(ui, |ui| dbl_connect = self.tree(ui, store));
                egui::Panel::bottom("sm-buttons").show(ui, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if let Some(s) = &self.status {
                            ui.weak(s);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Close").clicked() {
                                if self.dirty {
                                    self.save_draft(store);
                                }
                                action = SiteManagerAction::Close;
                            }
                            let can = self.draft.is_some();
                            if ui.add_enabled(can && self.dirty, egui::Button::new(format!("{}  Save", ic::FLOPPY_DISK))).clicked() {
                                self.status = None;
                                self.save_draft(store);
                            }
                            if ui.add_enabled(can, egui::Button::new(format!("{}  Connect in new tab", ic::PLUS))).clicked() {
                                self.save_draft(store);
                                if let Some(d) = &self.draft {
                                    action = SiteManagerAction::Connect(Box::new(d.clone()), self.pw_for_connect(d), true);
                                }
                            }
                            if ui
                                .add_enabled(
                                    can,
                                    egui::Button::new(RichText::new(format!("{}  Connect", ic::PLUGS_CONNECTED)).strong())
                                        .fill(theme::accent().gamma_multiply(0.85)),
                                )
                                .clicked()
                            {
                                self.save_draft(store);
                                if let Some(d) = &self.draft {
                                    action = SiteManagerAction::Connect(Box::new(d.clone()), self.pw_for_connect(d), false);
                                }
                            }
                        });
                    });
                });
                egui::CentralPanel::default().show(ui, |ui| self.editor(ui, store));
            });
        // double-clicking a site connects to it, like the Connect button
        if dbl_connect {
            self.save_draft(store);
            if let Some(d) = &self.draft {
                action = SiteManagerAction::Connect(Box::new(d.clone()), self.pw_for_connect(d), false);
            }
        }
        if !open {
            if self.dirty {
                self.save_draft(store);
            }
            return SiteManagerAction::Close;
        }
        action
    }

    fn pw_for_connect(&self, d: &Site) -> Option<String> {
        match d.logon {
            LogonType::AskPassword => None,
            LogonType::Anonymous | LogonType::Agent => Some(String::new()),
            _ => Some(self.password.clone()),
        }
    }

    /// Draws the site list; returns true when a site was double-clicked (connect to it).
    fn tree(&mut self, ui: &mut egui::Ui, store: &mut SiteStore) -> bool {
        ui.horizontal(|ui| {
            if ui.button(format!("{}  New site", ic::PLUS)).clicked() {
                if self.dirty {
                    self.save_draft(store);
                }
                let folder = self.draft.as_ref().map(|d| d.folder.clone()).unwrap_or_default();
                let s = Site { folder, exclusions: Some(self.global_exclusions.clone()), ..Site::default() };
                store.sites.push(s.clone());
                let _ = store.save();
                self.select(store, s.id);
                self.tab = 0;
            }
            if ui.add_enabled(self.draft.is_some(), egui::Button::new(ic::COPY)).on_hover_text("Duplicate").clicked()
                && let Some(d) = self.draft.clone()
            {
                let mut n = d.clone();
                n.id = Uuid::new_v4();
                n.name = format!("{} (copy)", d.name);
                n.store_password(&self.password);
                store.sites.push(n.clone());
                let _ = store.save();
                self.select(store, n.id);
            }
            if self.confirm_delete {
                if ui.add(egui::Button::new(RichText::new("Confirm").color(egui::Color32::WHITE)).fill(theme::ERR)).clicked()
                    && let Some(id) = self.selected
                {
                    if let Some(mut s) = store.get(id).cloned() {
                        s.forget_password();
                    }
                    store.sites.retain(|s| s.id != id);
                    let _ = store.save();
                    self.selected = None;
                    self.draft = None;
                    self.dirty = false;
                    self.confirm_delete = false;
                }
            } else if ui.add_enabled(self.draft.is_some(), egui::Button::new(ic::TRASH)).on_hover_text("Delete site").clicked() {
                self.confirm_delete = true;
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.new_folder).hint_text("New folder name").desired_width(150.0)).edit_menu();
            if ui.add_enabled(!self.new_folder.trim().is_empty(), egui::Button::new(ic::FOLDER_PLUS)).on_hover_text("Create folder").clicked() {
                let f = self.new_folder.trim().to_string();
                if !store.folders.contains(&f) {
                    store.folders.push(f);
                    let _ = store.save();
                }
                self.new_folder.clear();
            }
        });
        ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(format!("{} Search sites", ic::MAGNIFYING_GLASS)).desired_width(f32::INFINITY))
            .edit_menu();
        ui.separator();
        let mut clicked = None;
        let mut dbl = None;
        let mut drop_into: Option<(Uuid, String)> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let folders = std::iter::once(String::new()).chain(store.all_folders());
            let f = self.filter.to_lowercase();
            for folder in folders {
                let mut sites: Vec<&Site> = store
                    .sites
                    .iter()
                    .filter(|s| s.folder == folder && (f.is_empty() || s.name.to_lowercase().contains(&f) || s.host.to_lowercase().contains(&f)))
                    .collect();
                sites.sort_by_key(|s| s.name.to_lowercase());
                let mut body = |ui: &mut egui::Ui| {
                    for s in &sites {
                        let icon = match s.protocol {
                            Protocol::Ftp => ic::GLOBE,
                            Protocol::Sftp => ic::LOCK,
                            Protocol::S3 => ic::DATABASE,
                        };
                        let sel = self.selected == Some(s.id);
                        let r = ui.selectable_label(sel, format!("{icon}  {}", s.name)).on_hover_text(s.display_host());
                        let r = r.interact(egui::Sense::drag());
                        r.dnd_set_drag_payload(s.id);
                        if r.clicked() {
                            clicked = Some(s.id);
                        }
                        if r.double_clicked() {
                            dbl = Some(s.id);
                        }
                    }
                };
                if folder.is_empty() {
                    let (_, payload) = ui.dnd_drop_zone::<Uuid, ()>(egui::Frame::new(), |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.weak(format!("{}  My Sites", ic::HARD_DRIVES));
                        body(ui);
                    });
                    if let Some(p) = payload {
                        drop_into = Some((*p, String::new()));
                    }
                } else {
                    let (_, payload) = ui.dnd_drop_zone::<Uuid, ()>(egui::Frame::new(), |ui| {
                        ui.set_min_width(ui.available_width());
                        egui::CollapsingHeader::new(format!("{}  {folder}", ic::FOLDER)).id_salt(&folder).default_open(true).show(ui, |ui| {
                            if sites.is_empty() {
                                ui.weak("(empty — drag sites here)");
                            }
                            body(ui);
                        });
                    });
                    if let Some(p) = payload {
                        drop_into = Some((*p, folder.clone()));
                    }
                }
            }
        });
        if let Some((id, folder)) = drop_into {
            if let Some(s) = store.sites.iter_mut().find(|s| s.id == id) {
                s.folder = folder.clone();
            }
            if let Some(d) = &mut self.draft
                && d.id == id
            {
                d.folder = folder;
            }
            let _ = store.save();
        }
        if let Some(id) = clicked.or(dbl)
            && self.selected != Some(id)
        {
            if self.dirty {
                self.save_draft(store);
            }
            self.select(store, id);
        }
        dbl.is_some()
    }

    fn editor(&mut self, ui: &mut egui::Ui, store: &SiteStore) {
        let folders = store.all_folders();
        let Some(d) = &mut self.draft else {
            ui.centered_and_justified(|ui| ui.weak("Select a site or create a new one"));
            return;
        };
        let before = d.clone();
        let pw_before = self.password.clone();
        ui.horizontal(|ui| {
            for (i, label) in ["General", "Advanced", "Transfer", "Bookmarks", "Exclusions", "Sync jobs"].iter().enumerate() {
                ui.selectable_value(&mut self.tab, i as u8, *label);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
            0 => {
                egui::Grid::new("sm-general").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Name:");
                    ui.add(egui::TextEdit::singleline(&mut d.name).desired_width(f32::INFINITY)).edit_menu();
                    ui.end_row();
                    ui.label("Folder:");
                    egui::ComboBox::from_id_salt("sm-folder").selected_text(if d.folder.is_empty() { "(none)".to_string() } else { d.folder.clone() }).show_ui(
                        ui,
                        |ui| {
                            ui.selectable_value(&mut d.folder, String::new(), "(none)");
                            for f in &folders {
                                ui.selectable_value(&mut d.folder, f.clone(), f);
                            }
                        },
                    );
                    ui.end_row();
                    ui.label("Protocol:");
                    egui::ComboBox::from_id_salt("sm-proto").selected_text(d.protocol.label()).show_ui(ui, |ui| {
                        for p in Protocol::ALL {
                            ui.selectable_value(&mut d.protocol, p, p.label());
                        }
                    });
                    ui.end_row();
                    if !LogonType::available(d.protocol).contains(&d.logon) {
                        d.logon = LogonType::Normal;
                    }
                    match d.protocol {
                        Protocol::S3 => {
                            ui.label("Provider preset:");
                            egui::ComboBox::from_id_salt("sm-s3preset").selected_text("Choose...").show_ui(ui, |ui| {
                                for (name, ep, region, path) in S3_PRESETS {
                                    if ui.selectable_label(false, *name).clicked() {
                                        d.s3_endpoint = ep.to_string();
                                        d.s3_region = region.to_string();
                                        d.s3_path_style = *path;
                                    }
                                }
                            });
                            ui.end_row();
                            ui.label("Endpoint:");
                            ui.add(egui::TextEdit::singleline(&mut d.s3_endpoint).hint_text("empty = Amazon S3 (AWS)").desired_width(f32::INFINITY))
                                .edit_menu();
                            ui.end_row();
                            ui.label("Region:");
                            ui.add(egui::TextEdit::singleline(&mut d.s3_region).hint_text("us-east-1").desired_width(160.0)).edit_menu();
                            ui.end_row();
                            ui.label("Bucket:");
                            ui.add(egui::TextEdit::singleline(&mut d.s3_bucket).hint_text("optional: open this bucket directly").desired_width(f32::INFINITY))
                                .edit_menu();
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(&mut d.s3_path_style, "Use path-style addressing (MinIO, Ceph, R2...)");
                            ui.end_row();
                        }
                        _ => {
                            ui.label("Host:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut d.host).hint_text("example.com").desired_width(220.0)).edit_menu();
                                ui.label("Port:");
                                let mut port = if d.port == 0 { String::new() } else { d.port.to_string() };
                                if ui
                                    .add(egui::TextEdit::singleline(&mut port).hint_text(d.protocol.default_port(d.encryption).to_string()).desired_width(56.0))
                                    .edit_menu()
                                    .changed()
                                {
                                    d.port = port.trim().parse().unwrap_or(0);
                                }
                            });
                            ui.end_row();
                        }
                    }
                    if d.protocol == Protocol::Ftp {
                        ui.label("Encryption:");
                        egui::ComboBox::from_id_salt("sm-enc").selected_text(d.encryption.label()).show_ui(ui, |ui| {
                            for e in FtpEncryption::ALL {
                                ui.selectable_value(&mut d.encryption, e, e.label());
                            }
                        });
                        ui.end_row();
                    }
                    ui.label("Logon type:");
                    egui::ComboBox::from_id_salt("sm-logon").selected_text(d.logon.label()).show_ui(ui, |ui| {
                        for l in LogonType::available(d.protocol) {
                            ui.selectable_value(&mut d.logon, *l, l.label());
                        }
                    });
                    ui.end_row();
                    if d.logon != LogonType::Anonymous {
                        ui.label(if d.protocol == Protocol::S3 { "Access key ID:" } else { "User:" });
                        ui.add(egui::TextEdit::singleline(&mut d.user).desired_width(f32::INFINITY)).edit_menu();
                        ui.end_row();
                    }
                    if d.logon == LogonType::KeyFile {
                        ui.label("Key file:");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut d.key_file).hint_text("~/.ssh/id_ed25519").desired_width(260.0)).edit_menu();
                            if ui.button(ic::FOLDER_OPEN).clicked()
                                && let Some(p) = rfd::FileDialog::new().set_title("Select private key").pick_file()
                            {
                                d.key_file = p.to_string_lossy().to_string();
                            }
                        });
                        ui.end_row();
                    }
                    if d.logon.uses_password() {
                        ui.label(match (d.protocol, d.logon) {
                            (Protocol::S3, _) => "Secret access key:",
                            (_, LogonType::KeyFile) => "Key passphrase:",
                            _ => "Password:",
                        });
                        ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(f32::INFINITY)).password_menu();
                        ui.end_row();
                    }
                    if d.logon == LogonType::Agent {
                        ui.label("");
                        ui.weak(if cfg!(windows) { "Uses Pageant or the Windows OpenSSH agent" } else { "Uses the agent at $SSH_AUTH_SOCK" });
                        ui.end_row();
                    }
                    ui.label("Comments:");
                    ui.add(egui::TextEdit::multiline(&mut d.comments).desired_rows(3).desired_width(f32::INFINITY)).edit_menu();
                    ui.end_row();
                });
                if d.logon.uses_password() {
                    ui.add_space(6.0);
                    ui.weak(format!("{}  Passwords are stored in the operating system's secure credential store.", ic::SHIELD_CHECK));
                }
            }
            1 => {
                egui::Grid::new("sm-adv").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Default local directory:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut d.local_dir).desired_width(300.0)).edit_menu();
                        if ui.button(ic::FOLDER_OPEN).clicked()
                            && let Some(p) = rfd::FileDialog::new().pick_folder()
                        {
                            d.local_dir = p.to_string_lossy().to_string();
                        }
                    });
                    ui.end_row();
                    ui.label("Default remote directory:");
                    ui.add(
                        egui::TextEdit::singleline(&mut d.remote_dir)
                            .hint_text(if d.protocol == Protocol::S3 { "/bucket/prefix" } else { "/" })
                            .desired_width(300.0),
                    )
                    .edit_menu();
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut d.sync_browsing, "Use synchronized browsing");
                    ui.end_row();
                    ui.label("Colour tag:");
                    ui.horizontal(|ui| {
                        let mut has = d.color.is_some();
                        ui.checkbox(&mut has, "");
                        if has {
                            let mut c = d.color.unwrap_or([79, 140, 255]);
                            ui.color_edit_button_srgb(&mut c);
                            d.color = Some(c);
                        } else {
                            d.color = None;
                        }
                    });
                    ui.end_row();
                });
            }
            2 => {
                egui::Grid::new("sm-transfer").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    if d.protocol == Protocol::Ftp {
                        ui.label("Transfer mode:");
                        egui::ComboBox::from_id_salt("sm-mode").selected_text(d.ftp_mode.label()).show_ui(ui, |ui| {
                            for m in FtpMode::ALL {
                                ui.selectable_value(&mut d.ftp_mode, m, m.label());
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut d.accept_invalid_certs, "Accept any TLS certificate without asking (insecure)");
                        ui.end_row();
                        ui.label("File name encoding:");
                        egui::ComboBox::from_id_salt("sm-charset")
                            .selected_text(charset_label(&d.charset))
                            .show_ui(ui, |ui| {
                                for (name, label) in FTP_CHARSETS {
                                    ui.selectable_value(&mut d.charset, name.to_string(), *label);
                                }
                            })
                            .response
                            .on_hover_text("Use a legacy encoding only for servers whose non-English file names show up garbled");
                        ui.end_row();
                    }
                    ui.label("");
                    ui.checkbox(&mut d.bypass_proxy, "Bypass the proxy (connect directly)")
                        .on_hover_text("Only matters when a proxy is set in Settings (Connection page)");
                    ui.end_row();
                    ui.label("Maximum connections:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut d.max_connections).range(0..=10));
                        ui.weak("(0 = use global setting)");
                    });
                    ui.end_row();
                });
            }
            4 => {
                ui.weak(EXCLUSIONS_HELP);
                ui.weak("New sites start with the global list (Settings > Transfers); this site's list is its own.");
                ui.add_space(6.0);
                let r = ui.add(egui::TextEdit::multiline(&mut self.exclusions_text).desired_rows(12).desired_width(f32::INFINITY).code_editor()).edit_menu();
                if r.changed() {
                    d.exclusions = Some(crate::exclude::parse_lines(&self.exclusions_text));
                }
            }
            5 => {
                ui.weak("Saved folder syncs for this site. Run them from the Sync menu while connected.");
                ui.add_space(6.0);
                let mut remove = None;
                for (i, j) in d.sync_jobs.iter_mut().enumerate() {
                    ui.group(|ui| {
                        egui::Grid::new(("sj", i)).num_columns(2).show(ui, |ui| {
                            ui.label("Name:");
                            ui.text_edit_singleline(&mut j.name).edit_menu();
                            ui.end_row();
                            ui.label("Local:");
                            ui.text_edit_singleline(&mut j.local).edit_menu();
                            ui.end_row();
                            ui.label("Remote:");
                            ui.text_edit_singleline(&mut j.remote).edit_menu();
                            ui.end_row();
                            ui.label("Mode:");
                            egui::ComboBox::from_id_salt(("sj-mode", i)).selected_text(super::sync_view::arrows(sync_mode_label(j.options.mode))).show_ui(
                                ui,
                                |ui| {
                                    for m in [SyncMode::Upload, SyncMode::Download, SyncMode::TwoWay] {
                                        ui.selectable_value(&mut j.options.mode, m, super::sync_view::arrows(sync_mode_label(m)));
                                    }
                                },
                            );
                            ui.end_row();
                        });
                        let two_way = j.options.mode == SyncMode::TwoWay;
                        ui.add_enabled(!two_way, egui::Checkbox::new(&mut j.options.delete, "Delete files that don't exist on the source side"));
                        if ui.button(format!("{}  Remove", ic::TRASH)).clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    d.sync_jobs.remove(i);
                }
                if ui.button(format!("{}  Add sync job", ic::PLUS)).clicked() {
                    d.sync_jobs.push(SyncJob { name: "New sync job".into(), ..SyncJob::default() });
                }
            }
            _ => {
                ui.weak("Bookmarks open a local and/or remote directory pair. Add them with Bookmarks > Add bookmark while connected.");
                ui.add_space(6.0);
                let mut remove = None;
                for (i, b) in d.bookmarks.iter_mut().enumerate() {
                    ui.group(|ui| {
                        egui::Grid::new(("bm", i)).num_columns(2).show(ui, |ui| {
                            ui.label("Name:");
                            ui.text_edit_singleline(&mut b.name).edit_menu();
                            ui.end_row();
                            ui.label("Local:");
                            ui.text_edit_singleline(&mut b.local).edit_menu();
                            ui.end_row();
                            ui.label("Remote:");
                            ui.text_edit_singleline(&mut b.remote).edit_menu();
                            ui.end_row();
                        });
                        if ui.button(format!("{}  Remove", ic::TRASH)).clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    d.bookmarks.remove(i);
                }
                if ui.button(format!("{}  Add bookmark", ic::PLUS)).clicked() {
                    d.bookmarks.push(crate::config::Bookmark { name: "New bookmark".into(), local: String::new(), remote: String::new() });
                }
            }
        });
        if *d != before || self.password != pw_before {
            self.dirty = true;
            self.status = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn store_with(ex: Vec<String>) -> (SiteStore, Uuid) {
        let mut store = SiteStore::default();
        let site = Site { exclusions: Some(ex), ..Site::default() };
        let id = site.id;
        store.sites.push(site);
        (store, id)
    }

    #[test]
    fn editor_text_is_one_pattern_per_line() {
        let (store, id) = store_with(s(&["a", "b"]));
        let sm = SiteManager::new(&store, Some(id), &[]);
        assert_eq!(sm.exclusions_text, "a\nb");
    }

    #[test]
    fn open_editor_picks_up_global_change() {
        let (mut store, id) = store_with(s(&["g", "a"]));
        let mut sm = SiteManager::new(&store, Some(id), &[]);
        store.apply_exclusion_change(None, &s(&["*.bak"]), &s(&["g"]));
        sm.sync_exclusions(&store, &s(&["*.bak"]), &s(&["g"]));
        assert_eq!(sm.draft.as_ref().unwrap().exclusions, Some(s(&["a", "*.bak"])));
        assert_eq!(sm.exclusions_text, "a\n*.bak");
    }

    fn job(name: &str) -> SyncJob {
        SyncJob { name: name.into(), local: "C:/l".into(), remote: "/r".into(), ..SyncJob::default() }
    }

    #[test]
    fn clean_editor_picks_up_added_job() {
        let (mut store, id) = store_with(s(&[]));
        let mut sm = SiteManager::new(&store, Some(id), &[]);
        store.sites[0].sync_jobs.push(job("new"));
        sm.job_added(&store, id, &job("new"));
        assert_eq!(sm.draft.as_ref().unwrap().sync_jobs, vec![job("new")]);
        assert!(!sm.dirty);
    }

    #[test]
    fn dirty_editor_keeps_added_job_and_edits() {
        let (mut store, id) = store_with(s(&[]));
        let mut sm = SiteManager::new(&store, Some(id), &[]);
        sm.draft.as_mut().unwrap().name = "edited".into();
        sm.dirty = true;
        store.sites[0].sync_jobs.push(job("new"));
        sm.job_added(&store, id, &job("new"));
        let d = sm.draft.as_ref().unwrap();
        assert_eq!((d.name.as_str(), d.sync_jobs.clone()), ("edited", vec![job("new")]));
        assert!(sm.dirty);
    }

    #[test]
    fn editor_on_other_site_ignores_added_job() {
        let (store, id) = store_with(s(&[]));
        let mut sm = SiteManager::new(&store, Some(id), &[]);
        sm.job_added(&store, Uuid::new_v4(), &job("new"));
        assert!(sm.draft.as_ref().unwrap().sync_jobs.is_empty());
    }

    #[test]
    fn open_editor_with_unsaved_edits_keeps_them() {
        let (mut store, id) = store_with(s(&["g"]));
        let mut sm = SiteManager::new(&store, Some(id), &[]);
        sm.draft.as_mut().unwrap().exclusions = Some(s(&["g", "mine"]));
        sm.dirty = true;
        store.apply_exclusion_change(None, &s(&["*.bak"]), &s(&["g"]));
        sm.sync_exclusions(&store, &s(&["*.bak"]), &s(&["g"]));
        assert_eq!(sm.draft.as_ref().unwrap().exclusions, Some(s(&["mine", "*.bak"])));
        assert!(sm.dirty, "unsaved edits stay unsaved");
    }
}
