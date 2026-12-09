//! The application: connection tabs, dual panes, transfer queue, log and dialogs.

use crate::ui::edit_menu::EditMenu;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};

use egui::{Color32, RichText};
use egui_phosphor::regular as ic;
use uuid::Uuid;

use crate::backend::{Backend, LogLevel, OverwriteReply, Prompt};
use crate::config::{Bookmark, OverwriteAction, RecentConnection, Settings, Site, SiteStore, ThemeChoice, TrustDecision};
use crate::exclude::Exclusions;
use crate::local;
use crate::os_drop;
use crate::model::{Entry, FtpEncryption, LogonType, Protocol, human_size, mode_to_string, rjoin, rname, rparent, string_to_mode};
use crate::remote::{Capabilities, ConnectParams};
use crate::session::{self, ChmodApply, SessionCmd, SessionEvent, SessionHandle};
use crate::sync::{Op, OpKind, Record};
use crate::transfer::{self, After, Direction, Kind, NewTransfer, TransferQueue};
use crate::ui::pane::{Mark, Pane, PaneAction, Side};
use crate::ui::site_manager::{SiteManager, SiteManagerAction};
use crate::ui::sync_view::{self, CancelOnDrop, Preview, Scan, SyncAction, SyncRequest, SyncState};
use crate::ui::{queue_view, settings_view, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Disconnected,
    Connecting,
    Connected,
}

struct TreeReq {
    local_dir: PathBuf,
    site: Arc<ConnectParams>,
    /// Remote paths already queued: a walk retried after a lost connection resends them.
    seen: HashSet<String>,
    files: usize,
    /// The queue's cancel epoch when the request was made; "Cancel all" changes it.
    epoch: u64,
    /// Stops the walk on the server. Set by "Cancel all" and whenever the request is dropped
    /// (disconnect, closed tab), so the session's connection is free again.
    cancel: Arc<AtomicBool>,
}

impl TreeReq {
    /// Still adding to the queue: not stopped by "Cancel all" (which changes `epoch`).
    fn live(&self, epoch: u64) -> bool {
        self.epoch == epoch
    }
}

impl Drop for TreeReq {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct Tab {
    id: u64,
    site: Option<Arc<ConnectParams>>,
    session: Option<SessionHandle>,
    state: ConnState,
    caps: Capabilities,
    local: Pane,
    remote: Pane,
    focus: Side,
    sync_browse: bool,
    sync_base: Option<(String, String)>,
    compare: bool,
    busy: bool,
    pending_remote: Option<String>,
    trees: HashMap<u64, TreeReq>,
    refresh_remote_at: Option<Instant>,
    refresh_local_at: Option<Instant>,
    home: String,
}

impl Tab {
    fn title(&self) -> String {
        match (&self.site, self.state) {
            (Some(s), _) => s.label(),
            (None, _) => "Local".into(),
        }
    }
}

enum InputKind {
    MkdirLocal,
    MkdirRemote,
    RenameLocal(String),
    RenameRemote { old: String, is_dir: bool },
    NewFileLocal,
    NewFileRemote,
    RawCommand,
    Bookmark,
    AskPassword(Box<Site>, bool),
    /// Password for transfers restored from the last session.
    QueuePassword(Box<Site>),
}

enum Dialog {
    Input { title: String, label: String, value: String, kind: InputKind, tab: u64 },
    ConfirmDelete { tab: u64, side: Side, items: Vec<(String, bool)> },
    Chmod { tab: u64, items: Vec<(String, bool)>, bits: [bool; 9], numeric: String, recursive: bool, apply: ChmodApply },
    Message { title: String, text: String },
    EditChanged { idx: usize },
    /// Closing the window while a folder download is still being scanned.
    ConfirmQuit,
    /// The global exclusion list was changed in Settings: which sites get the change?
    /// `old` is the list before the edit, restored on Cancel.
    ExclusionChange { added: Vec<String>, removed: Vec<String>, old: Vec<String>, choice: ExclusionScope, selected: HashSet<Uuid> },
    About,
    /// Full license text opened from About (`third_party`: the dependency notices).
    License { third_party: bool, lines: Vec<&'static str> },
}

/// Where a change to the global exclusion list is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExclusionScope {
    AllSites,
    Selected,
    NewOnly,
}

/// The sites a global exclusion change goes to: `Some(None)` = every site, `Some(Some(ids))` =
/// those sites, `None` = no existing site (new sites pick up the global list anyway).
fn global_change_outcome(scope: ExclusionScope, selected: &HashSet<Uuid>) -> Option<Option<HashSet<Uuid>>> {
    match scope {
        ExclusionScope::AllSites => Some(None),
        ExclusionScope::Selected => Some(Some(selected.clone())),
        ExclusionScope::NewOnly => None,
    }
}

/// Callback that answers a backend prompt: (prompt, apply to all, overwrite action, text input).
type PromptReply = Box<dyn FnOnce(Prompt, bool, OverwriteAction, String)>;

struct PromptUi {
    prompt: Prompt,
    apply_all: bool,
    action: OverwriteAction,
    text: String,
}

struct SearchState {
    tab: u64,
    root: String,
    pattern: String,
    results: Vec<crate::remote::TreeItem>,
    running: bool,
    selected: Option<usize>,
}

struct EditedFile {
    local: PathBuf,
    remote: String,
    site: Arc<ConnectParams>,
    mtime: Option<SystemTime>,
    prompting: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum BottomTab {
    Queue,
    Failed,
    Done,
    Log,
}

struct Quick {
    protocol: Protocol,
    host: String,
    user: String,
    pass: String,
    port: String,
}

pub struct SwApp {
    _rt: tokio::runtime::Runtime,
    be: Backend,
    settings: Settings,
    sites: SiteStore,
    tabs: Vec<Tab>,
    active: usize,
    next_tab: u64,
    next_tree: u64,
    /// The user chose to quit even though a folder download was still being scanned.
    quit_confirmed: bool,
    queue: TransferQueue,
    /// Sites of restored transfers whose password must be asked before they can run.
    queue_needs_password: HashSet<Uuid>,
    queue_saved_fp: u64,
    queue_saved_at: Instant,
    quick: Quick,
    site_manager: Option<SiteManager>,
    settings_draft: Option<Settings>,
    dialog: Option<Dialog>,
    prompt: Option<PromptUi>,
    search: Option<SearchState>,
    edits: Vec<EditedFile>,
    last_edit_check: Instant,
    bottom: BottomTab,
    notice: Option<(String, bool, Instant)>,
    applied_theme: Option<(theme::Palette, f32)>,
    /// The app icon, shown on the welcome screen and in the About box.
    logo: egui::TextureHandle,
    /// The graphics adapter drawing the window, for the About box.
    graphics: String,
    temp_root: PathBuf,
    autoshot: Option<crate::ui::screenshot::AutoShot>,
    auto_download: Option<String>,
    /// Files dropped from Explorer onto the local pane are copied on a background thread;
    /// each copy reports back here when done.
    local_copies: (std::sync::mpsc::Sender<LocalCopyDone>, std::sync::mpsc::Receiver<LocalCopyDone>),
    /// Folders to upload are listed on a background thread (a big folder took seconds); the
    /// finished upload list comes back here.
    upload_scans: (std::sync::mpsc::Sender<Vec<NewTransfer>>, std::sync::mpsc::Receiver<Vec<NewTransfer>>),
    /// Background copies / folder scans still running, for the status bar.
    copies_running: usize,
    scans_running: usize,
    /// The folder sync window: options, scan or preview.
    sync: Option<SyncState>,
    /// Two-way syncs still running, by run id: their record is updated as items finish.
    sync_runs: HashMap<u64, SyncRun>,
    next_sync_run: u64,
    /// When the automatic update check should start (cleared once it has).
    update_due_at: Option<Instant>,
    /// The update check running: its result, and whether the user asked for it.
    update_rx: Option<(std::sync::mpsc::Receiver<UpdateResult>, bool)>,
    /// The newer version the update bar shows (`None` hides the bar).
    update_available: Option<String>,
}

/// A finished update check: the newest released version, or why the check failed.
type UpdateResult = Result<Option<String>, String>;

/// A started two-way sync whose record follows its items as they finish.
struct SyncRun {
    record_path: PathBuf,
    record: Record,
    /// The op behind each queued transfer still pending.
    ops_by_transfer: HashMap<u64, Op>,
    /// The user was already told the record couldn't be saved: tell them once per run.
    save_failed: bool,
    /// The record changed since it was last written.
    dirty: bool,
    last_save: Instant,
}

/// A finished copy of files dropped onto the local pane.
struct LocalCopyDone {
    dir: String,
    files: usize,
    errors: Vec<String>,
}

impl SwApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("swftp-io")
            .build()
            .expect("tokio runtime");
        theme::install_fonts(&cc.egui_ctx);
        os_drop::init(cc);
        let settings = Settings::load();
        let be = Backend::new(rt.handle().clone(), cc.egui_ctx.clone(), settings.timeout_secs);
        let mut sites = SiteStore::load();
        // Sites saved before exclusions existed get their own copy of the global list.
        if sites.adopt_global_exclusions(&settings.exclusions) {
            let _ = sites.save();
        }
        let local_start = if !settings.last_local_dir.is_empty() && Path::new(&settings.last_local_dir).is_dir() {
            settings.last_local_dir.clone()
        } else {
            local::home_dir()
        };
        let temp_root = std::env::temp_dir().join("swftp-edit");
        let adapter = cc.wgpu_render_state.as_ref().map(|r| r.adapter.get_info());
        let mut app = Self {
            _rt: rt,
            be,
            settings,
            sites,
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            next_tree: 1,
            quit_confirmed: false,
            queue: TransferQueue::default(),
            queue_needs_password: HashSet::new(),
            queue_saved_fp: 0,
            queue_saved_at: Instant::now(),
            quick: Quick { protocol: Protocol::Ftp, host: String::new(), user: String::new(), pass: String::new(), port: String::new() },
            site_manager: None,
            settings_draft: None,
            dialog: None,
            prompt: None,
            search: None,
            edits: Vec::new(),
            last_edit_check: Instant::now(),
            bottom: BottomTab::Queue,
            notice: None,
            applied_theme: None,
            logo: cc.egui_ctx.load_texture(
                "swftp-logo",
                egui::ColorImage::from_rgba_unmultiplied([128, 128], &crate::icon::render_icon_rgba(128)),
                egui::TextureOptions::LINEAR,
            ),
            graphics: match (&adapter, &cc.gl) {
                (Some(a), _) => crate::graphics::describe(a),
                (None, Some(gl)) => {
                    let text = crate::graphics::describe_gl(gl);
                    crate::graphics::append_log(&format!("chosen: {text}
"));
                    text
                }
                _ => "unknown".into(),
            },
            temp_root,
            autoshot: crate::ui::screenshot::AutoShot::from_env(),
            auto_download: std::env::var("SWFTP_AUTODOWNLOAD").ok(),
            local_copies: std::sync::mpsc::channel(),
            upload_scans: std::sync::mpsc::channel(),
            copies_running: 0,
            scans_running: 0,
            sync: None,
            sync_runs: HashMap::new(),
            next_sync_run: 1,
            update_due_at: None,
            update_rx: None,
            update_available: None,
        };
        if app.settings.check_updates {
            // An update found earlier shows again until it is installed or skipped.
            app.update_available = crate::update::startup_bar(&app.settings.update_seen, crate::update::current_version(), &app.settings.skipped_version);
            if crate::update::check_due(app.settings.last_update_check, chrono::Utc::now().timestamp()) {
                app.update_due_at = Some(Instant::now() + std::time::Duration::from_secs(5));
            }
        }
        app.apply_limits();
        app.new_tab(local_start);
        app.be.log(LogLevel::Status, "SWftp", format!("SWftp {} ready", env!("CARGO_PKG_VERSION")));
        app.be.log(LogLevel::Status, "SWftp", format!("Graphics: {}", app.graphics));
        let software = match &adapter {
            Some(a) => a.device_type == eframe::wgpu::DeviceType::Cpu,
            None => crate::graphics::is_software_gl(&app.graphics),
        };
        if software {
            app.be.log(
                LogLevel::Error,
                "SWftp",
                "No hardware graphics found, so the window is drawn by the CPU and may feel slow. In a virtual machine, enable 3D acceleration in its display settings, or try another renderer under Settings > Interface.",
            );
        }
        app.restore_queue();
        let warnings = crate::config::take_load_warnings();
        if !warnings.is_empty() {
            app.dialog = Some(Dialog::Message { title: "Configuration problem".into(), text: warnings.join("

") });
        }
        // Developer / automation aid: SWFTP_OPEN=sites|sites-transfer|settings|settings-connection|about|license|third-party
        // opens a window at startup
        match std::env::var("SWFTP_OPEN").as_deref() {
            Ok("sites") => app.open_site_manager(),
            Ok("sites-transfer") => {
                app.open_site_manager();
                if let Some(sm) = &mut app.site_manager {
                    sm.set_tab(2);
                }
            }
            Ok("settings") => app.settings_draft = Some(app.settings.clone()),
            Ok("settings-connection") => {
                settings_view::set_page(&cc.egui_ctx, settings_view::Page::Connection);
                app.settings_draft = Some(app.settings.clone());
            }
            Ok("about") => app.dialog = Some(Dialog::About),
            Ok("license") => app.dialog = Some(Dialog::License { third_party: false, lines: crate::about::LICENSE_TEXT.lines().collect() }),
            Ok("third-party") => app.dialog = Some(Dialog::License { third_party: true, lines: crate::about::THIRD_PARTY_TEXT.lines().collect() }),
            _ => {}
        }
        // Developer / automation aid: SWFTP_AUTOCONNECT=sftp://user:pass@host:port/path
        if let Ok(url) = std::env::var("SWFTP_AUTOCONNECT") {
            app.quick.host = url;
            app.quick_connect();
        }
        app
    }

    // ------------------------------------------------------------ queue persistence

    /// Load transfers left over from the last session. They come back paused (like
    /// FileZilla) so nothing connects until the user chooses "Process queue".
    fn restore_queue(&mut self) {
        let saved = transfer::load_saved();
        if saved.is_empty() {
            return;
        }
        let mut cache: HashMap<Uuid, Arc<ConnectParams>> = HashMap::new();
        let mut needs = HashSet::new();
        let sites = &self.sites;
        self.queue.restore(saved, |s| {
            cache
                .entry(s.id)
                .or_insert_with(|| {
                    // Prefer the Site Manager's current copy so edits made since are honoured.
                    let stored = sites.get(s.id);
                    let site = stored.cloned().unwrap_or_else(|| s.clone());
                    let password = match site.logon {
                        LogonType::Anonymous | LogonType::Agent => Some(String::new()),
                        LogonType::AskPassword => None,
                        _ => site.load_password().or_else(|| stored.map(|_| String::new())),
                    };
                    if password.is_none() {
                        needs.insert(site.id);
                    }
                    Arc::new(ConnectParams { site, password: password.unwrap_or_default() })
                })
                .clone()
        });
        self.queue_needs_password = needs;
        self.queue_saved_fp = self.queue.persist_fingerprint();
        let queued = self.queue.queued();
        let failed = self.queue.failed.len();
        if queued > 0 {
            self.queue.paused = true;
            self.bottom = BottomTab::Queue;
            let msg = format!("Restored {queued} queued transfer(s) from the last session — press Resume to start them");
            self.be.log(LogLevel::Status, "SWftp", msg.clone());
            self.notify(msg, false);
        } else if failed > 0 {
            self.be.log(LogLevel::Status, "SWftp", format!("Restored {failed} failed transfer(s) from the last session"));
        }
    }

    /// Write the queue to disk when it has changed (at most every two seconds).
    fn autosave_queue(&mut self, ctx: &egui::Context) {
        let fp = self.queue.persist_fingerprint();
        if fp == self.queue_saved_fp {
            return;
        }
        let wait = std::time::Duration::from_secs(2);
        if self.queue_saved_at.elapsed() < wait {
            ctx.request_repaint_after(wait - self.queue_saved_at.elapsed());
            return;
        }
        self.save_queue();
    }

    fn save_queue(&mut self) {
        self.queue_saved_fp = self.queue.persist_fingerprint();
        self.queue_saved_at = Instant::now();
        if let Err(e) = transfer::save_saved(&self.queue.snapshot()) {
            self.be.log(LogLevel::Error, "SWftp", format!("Saving the transfer queue failed: {e:#}"));
        }
    }

    /// Restored transfers can't run until their password is known: if the queue is about
    /// to process one, pause and ask for it.
    fn check_queue_passwords(&mut self) {
        if self.queue.paused || self.queue_needs_password.is_empty() {
            return;
        }
        let waiting = self
            .queue
            .active
            .iter()
            .find(|t| t.status == transfer::Status::Queued && self.queue_needs_password.contains(&t.site.site.id))
            .map(|t| t.site.site.clone());
        let Some(site) = waiting else { return };
        self.queue.paused = true;
        if self.dialog.is_some() {
            return; // another dialog is open; the user can resume the queue afterwards
        }
        self.dialog = Some(Dialog::Input {
            title: format!("Password for {}", if site.name.is_empty() { &site.host } else { &site.name }),
            label: format!("Queued transfers from the last session need the password for {}@{}", site.user, site.display_host()),
            value: String::new(),
            kind: InputKind::QueuePassword(Box::new(site)),
            tab: 0,
        });
    }

    fn apply_limits(&self) {
        self.be.timeout.store(self.settings.timeout_secs, std::sync::atomic::Ordering::Relaxed);
        self.be.limit_down.set_rate(self.settings.speed_limit_down * 1024);
        self.be.limit_up.set_rate(self.settings.speed_limit_up * 1024);
        self.be.set_proxy(crate::remote::proxy::ProxyConfig::from_settings(&self.settings));
    }

    /// Starts an update check in the background; its result arrives in `poll_update`.
    fn start_update_check(&mut self, manual: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        let proxy = crate::remote::proxy::ProxyConfig::from_settings(&self.settings);
        let ctx = self.be.ctx.clone();
        self.be.rt.spawn(async move {
            let result = crate::update::fetch_newest(proxy).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        // A manual check replaces one still running.
        self.update_rx = Some((rx, manual));
    }

    /// Starts the automatic check when due, and acts on a finished check.
    fn poll_update(&mut self, ctx: &egui::Context) {
        if let Some(at) = self.update_due_at {
            if Instant::now() >= at {
                self.update_due_at = None;
                if self.update_rx.is_none() {
                    self.start_update_check(false);
                }
            } else {
                ctx.request_repaint_after(at - Instant::now());
            }
        }
        let Some((rx, manual)) = &self.update_rx else { return };
        let manual = *manual;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("the check stopped unexpectedly".into()),
        };
        self.update_rx = None;
        let current = crate::update::current_version();
        if let Err(e) = &result {
            self.be.log(LogLevel::Error, "SWftp", format!("Update check failed: {e}"));
        }
        // A failed check isn't recorded, so the next start tries again.
        let s = &mut self.settings;
        crate::update::after_check(&mut s.last_update_check, &mut s.update_seen, &result, current, chrono::Utc::now().timestamp());
        if result.is_ok() {
            self.save_settings();
        }
        match crate::update::outcome(result, current, &self.settings.skipped_version, manual) {
            crate::update::Outcome::Show(v) => self.update_available = Some(v),
            crate::update::Outcome::UpToDate => self.notify(format!("You're up to date ({current})"), false),
            crate::update::Outcome::Failed(e) => self.notify(format!("Couldn't check for updates: {e}"), true),
            crate::update::Outcome::Nothing => {}
        }
    }

    /// The bar under the toolbar announcing a newer version.
    fn update_bar(&mut self, ui: &mut egui::Ui) {
        let Some(v) = self.update_available.clone() else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}  {}", ic::ARROW_CIRCLE_UP, update_bar_text(&v, crate::update::current_version()))).color(crate::ui::theme::OK));
            if ui.button("Download page").clicked() {
                let _ = open::that_detached(crate::update::RELEASES_PAGE);
            }
            if ui.button("Skip this version").clicked() {
                self.settings.skipped_version = v.clone();
                self.save_settings();
                self.update_available = None;
            }
            if ui.button(ic::X).on_hover_text("Hide until next start").clicked() {
                self.update_available = None;
            }
        });
    }

    fn save_settings(&mut self) {
        if let Some(t) = self.tabs.get(self.active) {
            self.settings.last_local_dir = t.local.path.clone();
        }
        if let Err(e) = self.settings.save() {
            self.be.log(LogLevel::Error, "SWftp", format!("Saving settings failed: {e}"));
        }
    }

    fn new_tab(&mut self, local_dir: String) -> usize {
        let id = self.next_tab;
        self.next_tab += 1;
        let mut tab = Tab {
            id,
            site: None,
            session: None,
            state: ConnState::Disconnected,
            caps: Capabilities::default(),
            local: Pane::new(Side::Local, local_dir.clone(), self.settings.show_hidden_local),
            remote: Pane::new(Side::Remote, String::new(), self.settings.show_hidden_remote),
            focus: Side::Local,
            sync_browse: false,
            sync_base: None,
            compare: false,
            busy: false,
            pending_remote: None,
            trees: HashMap::new(),
            refresh_remote_at: None,
            refresh_local_at: None,
            home: String::new(),
        };
        Self::load_local(&mut tab.local, &local_dir);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.active
    }

    /// Whether an error notice is still fresh enough that progress or summaries shouldn't replace it.
    fn recent_error(&self) -> bool {
        self.notice.as_ref().is_some_and(|(_, err, at)| *err && at.elapsed() < std::time::Duration::from_secs(4))
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some((text.into(), error, Instant::now()));
    }

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    // ------------------------------------------------------------ connecting

    fn connect_site(&mut self, site: Site, password: Option<String>, new_tab: bool) {
        let password = match password {
            Some(p) => p,
            None => match site.logon {
                LogonType::AskPassword => {
                    self.dialog = Some(Dialog::Input {
                        title: format!("Password for {}", site.name),
                        label: format!("Enter the password for {}@{}", site.user, site.host),
                        value: String::new(),
                        kind: InputKind::AskPassword(Box::new(site), new_tab),
                        tab: 0,
                    });
                    return;
                }
                LogonType::Anonymous | LogonType::Agent => String::new(),
                _ => site.load_password().unwrap_or_default(),
            },
        };
        let idx = {
            let cur = &self.tabs[self.active];
            if new_tab || cur.state != ConnState::Disconnected || cur.site.is_some() && cur.session.is_some() {
                let dir = cur.local.path.clone();
                self.new_tab(dir)
            } else {
                self.active
            }
        };
        let params = Arc::new(ConnectParams { site: site.clone(), password });
        let handle = session::spawn((*params).clone(), self.be.clone(), self.settings.keepalive, self.settings.follow_symlinks);
        let tab = &mut self.tabs[idx];
        tab.site = Some(params);
        tab.session = Some(handle);
        tab.state = ConnState::Connecting;
        tab.remote.clear();
        tab.remote.path.clear();
        tab.remote.path_edit.clear();
        tab.remote.back.clear();
        tab.remote.fwd.clear();
        tab.remote.error = None;
        tab.sync_browse = false;
        tab.sync_base = None;
        if !site.local_dir.trim().is_empty() && Path::new(site.local_dir.trim()).is_dir() {
            let d = site.local_dir.trim().to_string();
            Self::navigate_local_pane(tab, d, true);
        }
        self.active = idx;
    }

    fn quick_connect(&mut self) {
        // accept URLs like sftp://user:pass@host:2222/path or ftp://[2001:db8::1]:21
        let t = crate::model::parse_quick(&self.quick.host);
        let protocol = t.protocol.unwrap_or(self.quick.protocol);
        let host = t.host;
        let remote_dir = t.path;
        let port = t.port.unwrap_or_else(|| self.quick.port.trim().parse().unwrap_or(0));
        let mut user = self.quick.user.trim().to_string();
        if user.is_empty()
            && let Some(u) = t.user
        {
            user = u;
            if self.quick.pass.is_empty()
                && let Some(p) = t.password
            {
                self.quick.pass = p;
            }
        }
        if host.is_empty() && protocol != Protocol::S3 {
            self.notify("Enter a host name to connect", true);
            return;
        }
        self.quick.protocol = protocol;
        let implicit = t.implicit_tls;
        self.quick.host = host.clone();
        self.quick.user = user.clone();
        self.quick.port = if port == 0 { String::new() } else { port.to_string() };
        let mut site = Site {
            id: Uuid::new_v4(),
            name: host.clone(),
            protocol,
            host: host.clone(),
            port,
            user: user.clone(),
            logon: if user.is_empty() && protocol == Protocol::Ftp { LogonType::Anonymous } else { LogonType::Normal },
            remote_dir,
            ..Site::default()
        };
        if implicit {
            site.encryption = FtpEncryption::Implicit;
        }
        if protocol == Protocol::S3 {
            // In quick connect the host field is the endpoint (empty = AWS) and user/pass are the keys.
            site.s3_endpoint = if host.contains(':') { format!("[{host}]") } else { host.clone() };
            site.host.clear();
            site.name = if host.is_empty() { "Amazon S3".into() } else { host.clone() };
        }
        self.settings.push_recent(RecentConnection { protocol, host, port, user });
        self.save_settings();
        let pass = self.quick.pass.clone();
        self.connect_site(site, Some(pass), false);
    }

    fn disconnect(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.session = None; // Drop sends Disconnect
            tab.trees.clear(); // folder scans in progress end with the session
            tab.state = ConnState::Disconnected;
            tab.remote.clear();
            tab.busy = false;
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() == 1 {
            self.disconnect(0);
            self.tabs[0].site = None;
            return;
        }
        self.tabs.remove(idx);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }

    // ------------------------------------------------------------ navigation

    fn load_local(pane: &mut Pane, path: &str) -> bool {
        match local::list(path, pane.show_hidden) {
            Ok(entries) => {
                pane.set_entries(path.to_string(), entries, true);
                true
            }
            Err(e) => {
                pane.error = Some(format!("{e:#}"));
                pane.path_edit = pane.path.clone();
                false
            }
        }
    }

    fn navigate_local_pane(tab: &mut Tab, path: String, push: bool) -> bool {
        let path = if path.is_empty() && !cfg!(windows) { "/".to_string() } else { path };
        let old = tab.local.path.clone();
        let ok = Self::load_local(&mut tab.local, &path);
        if ok && push && old != path {
            tab.local.back.push(old);
            tab.local.fwd.clear();
        }
        ok
    }

    fn navigate_local(&mut self, idx: usize, path: String, push: bool, sync: bool) {
        let tab = &mut self.tabs[idx];
        if Self::navigate_local_pane(tab, path.clone(), push) && sync && tab.sync_browse
            && let Some((lb, rb)) = tab.sync_base.clone()
                && let Ok(rel) = Path::new(&tab.local.path).strip_prefix(&lb)
            {
                let mut r = rb.clone();
                for c in rel.components() {
                    r = rjoin(&r, &c.as_os_str().to_string_lossy());
                }
                self.navigate_remote(idx, r, push, false);
            }
    }

    fn navigate_remote(&mut self, idx: usize, path: String, push: bool, sync: bool) {
        let tab = &mut self.tabs[idx];
        let Some(sess) = &tab.session else { return };
        if tab.state != ConnState::Connected {
            return;
        }
        let path = if path.is_empty() { "/".to_string() } else { path };
        if push && !tab.remote.path.is_empty() && tab.remote.path != path {
            tab.remote.back.push(tab.remote.path.clone());
            tab.remote.fwd.clear();
        }
        tab.remote.loading = true;
        tab.remote.error = None;
        tab.pending_remote = Some(path.clone());
        sess.send(SessionCmd::List { path: path.clone() });
        if sync && tab.sync_browse
            && let Some((lb, rb)) = tab.sync_base.clone()
        {
            let rel = path.strip_prefix(rb.trim_end_matches('/')).map(|r| r.trim_start_matches('/').to_string());
            if let Some(rel) = rel {
                let mut l = PathBuf::from(&lb);
                for part in rel.split('/').filter(|p| !p.is_empty()) {
                    l.push(part);
                }
                Self::navigate_local_pane(tab, l.to_string_lossy().to_string(), push);
            }
        }
    }

    fn refresh_remote(&mut self, idx: usize) {
        let tab = &mut self.tabs[idx];
        if let Some(s) = &tab.session
            && tab.state == ConnState::Connected
            && !tab.remote.path.is_empty()
        {
            tab.remote.loading = true;
            tab.pending_remote = Some(tab.remote.path.clone());
            s.send(SessionCmd::List { path: tab.remote.path.clone() });
        }
    }

    fn refresh_local(&mut self, idx: usize) {
        let tab = &mut self.tabs[idx];
        let p = tab.local.path.clone();
        Self::load_local(&mut tab.local, &p);
    }

    // ------------------------------------------------------------ transfers

    /// The exclusions for tab `idx`: its site's list (read from the Site Manager's copy, so
    /// edits apply without reconnecting), or the global list when no site is connected.
    fn tab_exclusions(&self, idx: usize) -> Exclusions {
        let global = &self.settings.exclusions;
        match self.tabs.get(idx).and_then(|t| t.site.as_ref()) {
            Some(p) => self.sites.get(p.site.id).unwrap_or(&p.site).exclusions_or(global),
            None => Exclusions::new(global),
        }
    }

    fn queue_download(&mut self, idx: usize, names: &[String], after: After, target_dir: Option<PathBuf>) {
        let exclusions = self.tab_exclusions(idx);
        let tab = &mut self.tabs[idx];
        let Some(site) = tab.site.clone() else { return };
        if tab.state != ConnState::Connected {
            return;
        }
        let local_dir = match target_dir {
            Some(d) => d,
            None => {
                if tab.local.path.is_empty() {
                    self.notify("Choose a local folder first", true);
                    return;
                }
                PathBuf::from(&tab.local.path)
            }
        };
        let mut roots = Vec::new();
        let mut n = 0;
        for name in names {
            let Some(e) = tab.remote.entry(name).cloned() else { continue };
            let remote = rjoin(&tab.remote.path, &e.name);
            if e.is_dir() {
                roots.push((remote, true));
            } else {
                n += 1;
                self.queue.add(NewTransfer {
                    dir: Direction::Download,
                    kind: Kind::File,
                    local: local_dir.join(&e.name),
                    remote,
                    size: e.size,
                    site: site.clone(),
                    after,
                    forced: None,
                    remote_mtime: e.modified,
                    sync: None,
                });
            }
        }
        if !roots.is_empty() {
            let id = self.next_tree;
            self.next_tree += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            tab.trees.insert(id, TreeReq { local_dir, site: site.clone(), seen: HashSet::new(), files: 0, epoch: self.queue.cancel_epoch, cancel: cancel.clone() });
            if let Some(s) = &tab.session {
                s.send(SessionCmd::Tree { id, roots, exclusions, cancel });
            }
            self.notify("Collecting directory contents...", false);
        } else if n > 0 {
            self.notify(format!("Queued {n} download(s)"), false);
        }
    }

    fn queue_upload_paths(&mut self, idx: usize, paths: &[PathBuf], remote_dir: Option<String>) {
        let tab = &self.tabs[idx];
        let Some(site) = tab.site.clone() else {
            self.notify("Connect to a server first", true);
            return;
        };
        if tab.state != ConnState::Connected {
            self.notify("Not connected", true);
            return;
        }
        let remote_dir = remote_dir.unwrap_or_else(|| tab.remote.path.clone());
        if remote_dir.is_empty() {
            return;
        }
        let show_hidden = self.settings.show_hidden_local;
        let ex = self.tab_exclusions(idx);
        if !paths.iter().any(|p| p.is_dir()) {
            let transfers = upload_transfers(paths, &remote_dir, &site, show_hidden, &ex);
            self.add_uploads(transfers);
            return;
        }
        // Listing a big folder takes a while; don't freeze the window doing it.
        self.scans_running += 1;
        self.notify(format!("Scanning {} item(s) to upload ...", paths.len()), false);
        let (tx, ctx, paths) = (self.upload_scans.0.clone(), self.be.ctx.clone(), paths.to_vec());
        std::thread::spawn(move || {
            let _ = tx.send(upload_transfers(&paths, &remote_dir, &site, show_hidden, &ex));
            ctx.request_repaint();
        });
    }

    fn add_uploads(&mut self, transfers: Vec<NewTransfer>) {
        let count = transfers.iter().filter(|t| t.kind == Kind::File).count();
        for t in transfers {
            self.queue.add(t);
        }
        self.notify(format!("Queued {count} upload(s)"), false);
    }

    /// Queue the uploads whose folders finished scanning.
    fn finish_upload_scans(&mut self) {
        while let Ok(transfers) = self.upload_scans.1.try_recv() {
            self.scans_running = self.scans_running.saturating_sub(1);
            self.add_uploads(transfers);
        }
    }

    fn queue_upload(&mut self, idx: usize, names: &[String]) {
        let tab = &self.tabs[idx];
        if tab.local.path.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = names.iter().map(|n| Path::new(&tab.local.path).join(n)).collect();
        self.queue_upload_paths(idx, &paths, None);
    }

    fn edit_remote(&mut self, idx: usize, name: &str) {
        let dir = self.temp_root.join(Uuid::new_v4().to_string());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.notify(format!("Cannot create temp folder: {e}"), true);
            return;
        }
        self.queue_download(idx, &[name.to_string()], After::Edit, Some(dir));
    }

    fn open_local_file(&self, path: &Path) {
        let editor = self.settings.external_editor.trim();
        let r = if editor.is_empty() {
            open::that_detached(path).map_err(|e| e.to_string())
        } else {
            std::process::Command::new(editor).arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
        };
        if let Err(e) = r {
            self.be.log(LogLevel::Error, "SWftp", format!("Could not open {}: {e}", path.display()));
        }
    }

    fn process_completed(&mut self) {
        let done = self.queue.poll(self.settings.retries);
        let now = Instant::now();
        for c in done {
            // A two-way sync item finished: its record follows (failures change nothing). It is
            // written below, at most about once a second while the run goes on.
            if let Some(run) = c.sync_run.and_then(|r| self.sync_runs.get_mut(&r))
                && let Some(op) = run.ops_by_transfer.remove(&c.id)
                && record_completed(&mut run.record, &op, c.ok, c.target)
            {
                run.dirty = true;
            }
            if !c.ok {
                continue;
            }
            match c.dir {
                Direction::Upload => {
                    let parent = rparent(&c.remote);
                    for t in self.tabs.iter_mut() {
                        if t.site.as_ref().is_some_and(|s| s.site.id == c.site.site.id) && t.remote.path == parent {
                            t.refresh_remote_at.get_or_insert(now + std::time::Duration::from_millis(600));
                        }
                    }
                    // an edited file was re-uploaded: remember new mtime
                }
                Direction::Download => {
                    if c.after == After::Edit {
                        self.open_local_file(&c.local);
                        let mtime = std::fs::metadata(&c.local).and_then(|m| m.modified()).ok();
                        self.edits.push(EditedFile { local: c.local.clone(), remote: c.remote.clone(), site: c.site.clone(), mtime, prompting: false });
                        continue;
                    }
                    let parent = c.local.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
                    for t in self.tabs.iter_mut() {
                        if Path::new(&t.local.path) == Path::new(&parent) {
                            t.refresh_local_at.get_or_insert(now + std::time::Duration::from_millis(400));
                        }
                    }
                }
            }
        }
        // Items cancelled (or failed) leave the queue without updating the record, and a later
        // manual retry mustn't either: forget them, and drop runs with nothing left pending.
        if !self.sync_runs.is_empty() {
            let pending: HashSet<u64> = self.queue.active.iter().map(|t| t.id).collect();
            let mut failures = Vec::new();
            self.sync_runs.retain(|_, run| {
                run.ops_by_transfer.retain(|id, _| pending.contains(id));
                let finished = run.ops_by_transfer.is_empty();
                if record_save_due(run.dirty, finished, run.last_save, now) {
                    run.dirty = false;
                    run.last_save = now;
                    if let Err(e) = crate::sync::save_record(&run.record_path, &run.record) {
                        let msg = format!("Could not save the sync record: {e:#}");
                        let first = !std::mem::replace(&mut run.save_failed, true);
                        failures.push((msg, first));
                    }
                }
                !finished
            });
            for (msg, first) in failures {
                self.be.log(LogLevel::Error, "SWftp", msg.clone());
                if first {
                    self.notify(msg, true);
                }
            }
        }
        // debounced refreshes
        for i in 0..self.tabs.len() {
            if self.tabs[i].refresh_remote_at.is_some_and(|t| t <= now) {
                self.tabs[i].refresh_remote_at = None;
                self.refresh_remote(i);
            }
            if self.tabs[i].refresh_local_at.is_some_and(|t| t <= now) {
                self.tabs[i].refresh_local_at = None;
                self.refresh_local(i);
            }
        }
        // watch edited files
        if self.last_edit_check.elapsed().as_millis() > 1500 {
            self.last_edit_check = Instant::now();
            if self.dialog.is_none() {
                for (i, e) in self.edits.iter_mut().enumerate() {
                    if e.prompting {
                        continue;
                    }
                    let m = std::fs::metadata(&e.local).and_then(|m| m.modified()).ok();
                    if m.is_some() && m != e.mtime {
                        e.prompting = true;
                        e.mtime = m;
                        self.dialog = Some(Dialog::EditChanged { idx: i });
                        break;
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ folder sync

    /// Syncing the folders tab `idx` shows: only while connected with both folders open.
    fn sync_request(&self, idx: usize) -> Option<SyncRequest> {
        let tab = self.tabs.get(idx)?;
        if tab.state != ConnState::Connected || tab.site.is_none() || tab.local.path.is_empty() || tab.remote.path.is_empty() {
            return None;
        }
        Some(SyncRequest {
            tab: tab.id,
            local_root: PathBuf::from(&tab.local.path),
            remote_root: tab.remote.path.clone(),
            options: Default::default(),
            job_name: None,
        })
    }

    /// Scans both sides of `req`. The local folder is walked on a thread, the server through
    /// the tab's session; the preview opens once both are in.
    fn begin_sync_scan(&mut self, req: SyncRequest) {
        let Some(idx) = self.tab_index(req.tab) else { return };
        let ex = self.tab_exclusions(idx);
        let tab = &self.tabs[idx];
        let (Some(site), Some(session)) = (tab.site.clone(), tab.session.as_ref()) else {
            self.sync = None;
            self.notify("Not connected", true);
            return;
        };
        // Two runs on one pair would each save their own record, the last one winning.
        if req.effective_options().mode == crate::sync::SyncMode::TwoWay
            && pair_running(&self.sync_runs, &crate::sync::record_path(site.site.id, &req.local_root.to_string_lossy(), &req.remote_root))
        {
            self.sync = None;
            self.notify("A two-way sync of these folders is still running. Try again when it has finished.", true);
            return;
        }
        let id = self.next_tree;
        self.next_tree += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        session.send(SessionCmd::SyncScan { id, root: req.remote_root.clone(), exclusions: ex.clone(), cancel: cancel.clone() });
        let (tx, local_rx) = std::sync::mpsc::channel();
        let (root, ctx, stop) = (req.local_root.clone(), self.be.ctx.clone(), cancel.clone());
        std::thread::spawn(move || {
            let _ = tx.send(local::scan_tree(&root, &ex, &stop).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.sync = Some(SyncState::Scanning(Scan {
            req,
            site,
            id,
            cancel: CancelOnDrop(cancel),
            files: 0,
            local: None,
            remote: None,
            local_rx,
            error: None,
        }));
    }

    /// Picks up the local scan's result, and notices a connection that went away mid-scan.
    fn poll_sync_scan(&mut self) {
        let Some(SyncState::Scanning(s)) = &mut self.sync else { return };
        if s.error.is_some() {
            return;
        }
        match s.local_rx.try_recv() {
            Ok(Ok(tree)) => s.local = Some(tree),
            Ok(Err(e)) => s.error = Some(format!("local folder: {e}")),
            Err(std::sync::mpsc::TryRecvError::Disconnected) if s.local.is_none() => s.error = Some("the local scan stopped".into()),
            Err(_) => {}
        }
        let tab = s.req.tab;
        let gone = self.tab_index(tab).is_none_or(|i| self.tabs[i].session.is_none());
        if let Some(SyncState::Scanning(s)) = &mut self.sync
            && s.remote.is_none()
            && s.error.is_none()
            && gone
        {
            s.error = Some("the connection to the server was closed".into());
        }
        self.finish_sync_scan();
    }

    /// Both sides scanned: plan the sync and show the preview. A failed side stops the other.
    fn finish_sync_scan(&mut self) {
        let Some(SyncState::Scanning(s)) = &mut self.sync else { return };
        if s.error.is_some() {
            s.cancel.0.store(true, Ordering::Relaxed);
            return;
        }
        if s.local.is_none() || s.remote.is_none() {
            return;
        }
        let Some(SyncState::Scanning(s)) = self.sync.take() else { return };
        let Scan { req, site, local, remote, .. } = s;
        let (local, remote) = (local.unwrap_or_default(), remote.unwrap_or_default());
        let opts = req.effective_options();
        let (record_path, record, record_problem) = if opts.mode == crate::sync::SyncMode::TwoWay {
            let path = crate::sync::record_path(site.site.id, &req.local_root.to_string_lossy(), &req.remote_root);
            match crate::sync::load_record(&path) {
                Ok(record) => (Some(path), record, None),
                Err(e) => {
                    let why = format!("{e:#}");
                    self.be.log(LogLevel::Error, "SWftp", format!("Sync record {}: {why}", path.display()));
                    (Some(path), None, Some(why))
                }
            }
        } else {
            (None, None, None)
        };
        let plan = crate::sync::build_plan(&local, &remote, record.as_ref(), opts, cfg!(windows));
        let in_sync = already_in_sync(&plan, &local, &remote);
        let mut preview = Preview::new(req, site, plan, local, remote, record_path, record, in_sync);
        preview.record_problem = record_problem;
        self.sync = Some(SyncState::Preview(Box::new(preview)));
    }

    /// Two-way: saves what matched at preview time (and the old entries of what is pending).
    /// The last value says whether saving failed (the user has been told).
    fn save_record_at_start(&mut self, p: &Preview) -> Option<(PathBuf, Record, bool)> {
        let path = p.record_path.clone()?;
        // An unreadable record is kept beside the new one, not overwritten.
        if p.record_problem.is_some()
            && let Err(e) = crate::sync::set_aside_record(&path)
        {
            self.be.log(LogLevel::Error, "SWftp", format!("Could not set the old sync record aside: {e}"));
        }
        let record = crate::sync::record_at_start(p.record.as_ref(), &p.plan, &p.local, &p.remote);
        let failed = match crate::sync::save_record(&path, &record) {
            Ok(()) => false,
            Err(e) => {
                let msg = format!("Could not save the sync record: {e:#}");
                self.be.log(LogLevel::Error, "SWftp", msg.clone());
                self.notify(msg, true);
                true
            }
        };
        Some((path, record, failed))
    }

    /// Queues the preview's work.
    fn start_sync(&mut self, p: &Preview) {
        let run = self.next_sync_run;
        self.next_sync_run += 1;
        let record = self.save_record_at_start(p);
        let mut ops_by_transfer = HashMap::new();
        let ops = crate::sync::ops(&p.plan, &p.local, &p.remote);
        let count = ops.len();
        for op in ops {
            let (dir, kind) = op_side(&op.kind);
            let (local, remote) = op_paths(&p.req.local_root, &p.req.remote_root, &op);
            let remote_mtime = match (dir, kind) {
                (Direction::Download, Kind::File) => {
                    use chrono::TimeZone;
                    op.source.as_ref().and_then(crate::sync::downloaded_mtime).and_then(|t| chrono::Local.timestamp_opt(t, 0).single())
                }
                _ => None,
            };
            let id = self.queue.add(NewTransfer {
                dir,
                kind,
                local,
                remote,
                size: op.size,
                site: p.site.clone(),
                after: After::Nothing,
                forced: Some(OverwriteAction::Overwrite),
                remote_mtime,
                sync: Some(transfer::SyncInfo { run: Some(run), expect: op.expect }),
            });
            if record.is_some() {
                ops_by_transfer.insert(id, op);
            }
        }
        let save_failed = record.as_ref().is_some_and(|r| r.2);
        if let Some((record_path, record, save_failed)) = record
            && !ops_by_transfer.is_empty()
        {
            self.sync_runs.insert(run, SyncRun { record_path, record, ops_by_transfer, save_failed, dirty: false, last_save: Instant::now() });
        }
        // Don't cover up a record that couldn't be saved.
        if !save_failed {
            let text = match (count, p.record_path.is_some()) {
                (0, true) => "Nothing to transfer; the sync state was recorded".to_string(),
                (0, false) => "Nothing to transfer".to_string(),
                (n, _) => format!("Queued {n} sync item(s)"),
            };
            self.notify(text, false);
        }
    }

    /// Appends the preview's folder pair and options to its site's saved jobs.
    fn save_sync_job(&mut self, p: &Preview, name: String) {
        let job = crate::config::SyncJob {
            name,
            local: p.req.local_root.to_string_lossy().to_string(),
            remote: p.req.remote_root.clone(),
            options: p.req.effective_options(),
        };
        match self.sites.sites.iter_mut().find(|s| s.id == p.site.site.id) {
            Some(s) => {
                s.sync_jobs.push(job.clone());
                // An open Site Manager would otherwise save its old job list over this one.
                if let Some(sm) = &mut self.site_manager {
                    sm.job_added(&self.sites, p.site.site.id, &job);
                }
                match self.sites.save() {
                    Ok(()) => self.notify("Sync job saved", false),
                    Err(e) => self.notify(format!("Could not save the sync job: {e:#}"), true),
                }
            }
            None => self.notify("Save this connection in the Site Manager to keep sync jobs", true),
        }
    }

    fn sync_window(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.sync.take() else { return };
        let actions = sync_view::show(ctx, &mut state);
        let mut keep = true;
        for a in actions {
            match a {
                SyncAction::Scan | SyncAction::Rescan => {
                    let req = match &state {
                        SyncState::Options(r) => r.clone(),
                        SyncState::Scanning(s) => s.req.clone(),
                        SyncState::Preview(p) => p.req.clone(),
                    };
                    // Dropping the old state stops a scan still running.
                    drop(state);
                    self.begin_sync_scan(req);
                    return;
                }
                SyncAction::Cancel => keep = false,
                SyncAction::Close => {
                    if let SyncState::Preview(p) = &state {
                        self.save_record_at_start(p);
                    }
                    keep = false;
                }
                SyncAction::Start => {
                    if let SyncState::Preview(p) = &state
                        && p.start_allowed()
                    {
                        self.start_sync(p);
                        keep = false;
                    }
                }
                SyncAction::SaveJob(name) => {
                    if let SyncState::Preview(p) = &state {
                        self.save_sync_job(p, name);
                    }
                }
                SyncAction::Check(i, v) => {
                    if let SyncState::Preview(p) = &mut state
                        && let Some(it) = p.plan.items.get_mut(i)
                    {
                        it.checked = v;
                    }
                }
                SyncAction::SetChoice(i, c) => {
                    if let SyncState::Preview(p) = &mut state {
                        p.set_choice(Some(i), c);
                    }
                }
                SyncAction::SetAllConflicts(c) => {
                    if let SyncState::Preview(p) = &mut state {
                        p.set_choice(None, c);
                    }
                }
                SyncAction::MakeConflict(i) => {
                    if let SyncState::Preview(p) = &mut state {
                        p.plan.make_conflict(i);
                        p.regroup();
                    }
                }
            }
        }
        if keep && self.sync.is_none() {
            self.sync = Some(state);
        }
    }

    // ------------------------------------------------------------ session events

    fn process_sessions(&mut self) {
        for idx in 0..self.tabs.len() {
            let mut events = Vec::new();
            if let Some(s) = &self.tabs[idx].session {
                while let Ok(ev) = s.rx.try_recv() {
                    events.push(ev);
                }
            }
            for ev in events {
                self.handle_event(idx, ev);
            }
        }
    }

    fn handle_event(&mut self, idx: usize, ev: SessionEvent) {
        match ev {
            SessionEvent::Connected { home, caps } => {
                let tab = &mut self.tabs[idx];
                tab.state = ConnState::Connected;
                tab.caps = caps;
                tab.home = home.clone();
                let sync = tab.site.as_ref().is_some_and(|s| s.site.sync_browsing);
                self.navigate_remote(idx, home.clone(), false, false);
                let tab = &mut self.tabs[idx];
                if sync {
                    tab.sync_browse = true;
                    tab.sync_base = Some((tab.local.path.clone(), home));
                }
                let label = tab.title();
                self.notify(format!("Connected to {label}"), false);
            }
            SessionEvent::Listing { path, entries } => {
                let tab = &mut self.tabs[idx];
                if tab.pending_remote.as_deref() == Some(path.as_str()) || tab.remote.path == path {
                    tab.pending_remote = None;
                    tab.remote.set_entries(path, entries, true);
                } else {
                    let hidden = tab.remote.show_hidden;
                    tab.remote.tree.loaded(&path, &entries, hidden);
                }
                // Automation aid: SWFTP_AUTODOWNLOAD=name1,name2 downloads entries of the first
                // listing exactly as a double-click / "Download" would.
                if let Some(names) = self.auto_download.take() {
                    let names: Vec<String> = names.split(',').map(|s| s.trim().to_string()).collect();
                    for n in &names {
                        self.tabs[idx].remote.select_only(n);
                    }
                    self.remote_action(idx, PaneAction::Transfer(names));
                }
            }
            SessionEvent::ListFailed { path, error } => {
                let tab = &mut self.tabs[idx];
                if tab.pending_remote.as_deref() != Some(path.as_str()) && tab.remote.tree.has_request(&path) {
                    // a folder-tree request: just show that folder as empty
                    tab.remote.tree.failed(&path);
                    return;
                }
                tab.remote.loading = false;
                tab.remote.tree.failed(&path);
                if tab.pending_remote.as_deref() == Some(path.as_str()) {
                    tab.pending_remote = None;
                    if tab.remote.back.last() == Some(&tab.remote.path) {
                        tab.remote.back.pop();
                    }
                    tab.remote.path_edit = tab.remote.path.clone();
                }
                tab.remote.error = Some(error);
            }
            SessionEvent::Error(e) => self.notify(e, true),
            SessionEvent::Changed { dir } => {
                self.tabs[idx].remote.tree.invalidate(&dir);
                if self.tabs[idx].remote.path == dir {
                    self.refresh_remote(idx);
                }
            }
            SessionEvent::Busy(b) => self.tabs[idx].busy = b,
            SessionEvent::Tree { id, items, done } => {
                let Some(req) = self.tabs[idx].trees.get_mut(&id) else { return };
                if !req.live(self.queue.cancel_epoch) {
                    // "Cancel all" was pressed while scanning: drop the rest of the folder.
                    if done {
                        self.tabs[idx].trees.remove(&id);
                    }
                    return;
                }
                for it in items {
                    if !req.seen.insert(it.remote.clone()) {
                        continue;
                    }
                    let mut local = req.local_dir.clone();
                    for part in it.rel.split('/').filter(|p| !p.is_empty()) {
                        local.push(part);
                    }
                    self.queue.add(NewTransfer {
                        dir: Direction::Download,
                        kind: if it.is_dir { Kind::Mkdir } else { Kind::File },
                        local,
                        remote: it.remote,
                        size: it.size,
                        site: req.site.clone(),
                        after: After::Nothing,
                        forced: None,
                        remote_mtime: it.modified,
                        sync: None,
                    });
                    req.files += usize::from(!it.is_dir);
                }
                let files = req.files;
                if done {
                    self.tabs[idx].trees.remove(&id);
                }
                // Several folder downloads can scan at once (one per tab): show their total.
                let epoch = self.queue.cancel_epoch;
                let scanning: usize = self.tabs.iter().flat_map(|t| t.trees.values()).filter(|r| r.live(epoch)).map(|r| r.files).sum();
                // Keep a recent error (such as a failed reconnect) readable.
                if !self.recent_error() {
                    let text = if done {
                        format!("Queued {files} download(s)")
                    } else {
                        format!("Collecting directory contents... {scanning} file(s) queued so far")
                    };
                    self.notify(text, false);
                }
            }
            SessionEvent::Found { items, done } => {
                if let Some(s) = &mut self.search
                    && s.tab == self.tabs[idx].id
                {
                    s.results.extend(items);
                    if done {
                        s.running = false;
                    }
                }
            }
            SessionEvent::SyncProgress { id, files } => {
                if let Some(SyncState::Scanning(s)) = &mut self.sync
                    && s.id == id
                {
                    s.files = files;
                }
            }
            SessionEvent::SyncScanned { id, result } => {
                if let Some(SyncState::Scanning(s)) = &mut self.sync
                    && s.id == id
                    && s.error.is_none()
                {
                    match result {
                        Ok(tree) => s.remote = Some(tree),
                        Err(e) => s.error = Some(format!("server folder: {e}")),
                    }
                    self.finish_sync_scan();
                }
            }
            SessionEvent::RawReply(r) => self.notify(r, false),
            SessionEvent::Disconnected(err) => {
                let tab = &mut self.tabs[idx];
                let was_connecting = tab.state == ConnState::Connecting;
                tab.state = ConnState::Disconnected;
                tab.session = None;
                tab.trees.clear();
                tab.busy = false;
                tab.remote.loading = false;
                if let Some(e) = err {
                    tab.remote.error = Some(e.clone());
                    if was_connecting {
                        self.dialog = Some(Dialog::Message { title: "Connection failed".into(), text: e });
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ pane actions

    fn handle_pane_actions(&mut self, idx: usize, side: Side, actions: Vec<PaneAction>) {
        for a in actions {
            match side {
                Side::Local => self.local_action(idx, a),
                Side::Remote => self.remote_action(idx, a),
            }
        }
    }

    fn local_action(&mut self, idx: usize, a: PaneAction) {
        let tab_id = self.tabs[idx].id;
        let cur = self.tabs[idx].local.path.clone();
        match a {
            PaneAction::Focus => self.tabs[idx].focus = Side::Local,
            PaneAction::Navigate(p) => self.navigate_local(idx, p, true, true),
            PaneAction::Up => {
                if let Some(p) = local::parent(&cur) {
                    let child = Path::new(&cur).file_name().map(|n| n.to_string_lossy().to_string());
                    self.navigate_local(idx, p, true, true);
                    if let Some(c) = child {
                        self.tabs[idx].local.select_only(&c);
                    }
                }
            }
            PaneAction::Back => {
                if let Some(p) = self.tabs[idx].local.back.pop() {
                    self.tabs[idx].local.fwd.push(cur);
                    self.navigate_local(idx, p, false, true);
                }
            }
            PaneAction::Forward => {
                if let Some(p) = self.tabs[idx].local.fwd.pop() {
                    self.tabs[idx].local.back.push(cur);
                    self.navigate_local(idx, p, false, true);
                }
            }
            PaneAction::Refresh => self.refresh_local(idx),
            PaneAction::Home => self.navigate_local(idx, local::home_dir(), true, true),
            PaneAction::Activate(name) => {
                let Some(e) = self.tabs[idx].local.entry(&name).cloned() else { return };
                if e.is_dir() {
                    self.navigate_local(idx, local::join(&cur, &name), true, true);
                } else if self.tabs[idx].state == ConnState::Connected {
                    self.queue_upload(idx, &[name]);
                } else {
                    self.open_local_file(&Path::new(&cur).join(&name));
                }
            }
            PaneAction::Transfer(names) => self.queue_upload(idx, &names),
            PaneAction::Edit(name) | PaneAction::OpenDefault(name) => self.open_local_file(&Path::new(&cur).join(name)),
            PaneAction::Reveal(name) => local::reveal(&Path::new(&cur).join(name)),
            PaneAction::Rename(name) => {
                self.dialog = Some(Dialog::Input {
                    title: "Rename".into(),
                    label: format!("New name for \"{name}\":"),
                    value: name.clone(),
                    kind: InputKind::RenameLocal(name),
                    tab: tab_id,
                })
            }
            PaneAction::Delete(names) => {
                let items: Vec<(String, bool)> = names
                    .iter()
                    .filter_map(|n| self.tabs[idx].local.entry(n).map(|e| (local::join(&cur, n), e.is_dir())))
                    .collect();
                if items.is_empty() {
                    return;
                }
                if self.settings.confirm_delete {
                    self.dialog = Some(Dialog::ConfirmDelete { tab: tab_id, side: Side::Local, items });
                } else {
                    self.delete_local(idx, items);
                }
            }
            PaneAction::Mkdir => {
                self.dialog = Some(Dialog::Input {
                    title: "Create directory".into(),
                    label: format!("Name of the new directory in {cur}:"),
                    value: "New folder".into(),
                    kind: InputKind::MkdirLocal,
                    tab: tab_id,
                })
            }
            PaneAction::NewFile => {
                self.dialog = Some(Dialog::Input {
                    title: "Create new file".into(),
                    label: "File name:".into(),
                    value: "new file.txt".into(),
                    kind: InputKind::NewFileLocal,
                    tab: tab_id,
                })
            }
            PaneAction::Chmod(_) | PaneAction::Search => {}
            PaneAction::CopyPath(names) => {
                let text = names.iter().map(|n| local::join(&cur, n)).collect::<Vec<_>>().join("\n");
                self.be.ctx.copy_text(text);
            }
            PaneAction::Dropped(p) => {
                // remote -> local: download into current local dir
                if p.tab == tab_id && p.from == Side::Remote {
                    self.queue_download(idx, &p.names, After::Nothing, None);
                }
            }
            PaneAction::OsDropped(paths, dir) => self.copy_dropped(idx, paths, dir.unwrap_or(cur)),
            PaneAction::AddBookmark => self.add_bookmark(idx),
            PaneAction::TreeLoad(_) => {}
            PaneAction::DroppedInto(dir, p) => {
                if p.tab != tab_id {
                    return;
                }
                match p.from {
                    Side::Remote => self.queue_download(idx, &p.names, After::Nothing, Some(PathBuf::from(dir))),
                    Side::Local => self.move_local(idx, &p.names, &dir),
                }
            }
        }
    }

    /// Copy files dropped from Explorer into the local folder `dir`, off the UI thread.
    fn copy_dropped(&mut self, idx: usize, paths: Vec<PathBuf>, dir: String) {
        if dir == local::DRIVES {
            self.notify("Open a folder first, then drop the files on it", true);
            return;
        }
        let n = paths.len();
        self.copies_running += 1;
        self.notify(format!("Copying {n} item(s) to {dir} ..."), false);
        let tx = self.local_copies.0.clone();
        let ctx = self.be.ctx.clone();
        let ex = self.tab_exclusions(idx);
        std::thread::spawn(move || {
            let (files, errors) = local::copy_into(&paths, Path::new(&dir), &ex);
            let _ = tx.send(LocalCopyDone { dir, files, errors });
            ctx.request_repaint();
        });
    }

    /// Refresh the local panes showing a folder that a background copy has finished filling.
    fn finish_local_copies(&mut self) {
        while let Ok(done) = self.local_copies.1.try_recv() {
            self.copies_running = self.copies_running.saturating_sub(1);
            for idx in 0..self.tabs.len() {
                // The drop may have targeted a folder in the tree, not the open one.
                self.tabs[idx].local.tree.invalidate(&done.dir);
                if self.tabs[idx].local.path == done.dir {
                    self.refresh_local(idx);
                }
            }
            let copied = format!("Copied {} file(s) to {}", done.files, done.dir);
            match done.errors.as_slice() {
                [] => self.notify(copied, false),
                [e] => self.notify(format!("{copied}; 1 failed: {e}"), true),
                [e, rest @ ..] => self.notify(format!("{copied}; {} failed: {e} ...", rest.len() + 1), true),
            }
            for e in &done.errors {
                log::warn!("Drop copy: {e}");
            }
        }
    }

    /// Move items of the current local folder into `dir` (drag and drop onto the folder tree).
    fn move_local(&mut self, idx: usize, names: &[String], dir: &str) {
        let cur = self.tabs[idx].local.path.clone();
        if dir.is_empty() || dir == cur {
            return;
        }
        let mut moved = 0;
        for name in names {
            let src = Path::new(&cur).join(name);
            let dst = Path::new(dir).join(name);
            if Path::new(dir).starts_with(&src) {
                self.notify(format!("Cannot move \"{name}\" into itself"), true);
                continue;
            }
            if dst.exists() {
                self.notify(format!("\"{name}\" already exists in {dir}"), true);
                continue;
            }
            match std::fs::rename(&src, &dst) {
                Ok(()) => moved += 1,
                Err(e) => self.notify(format!("Moving \"{name}\" failed: {e}"), true),
            }
        }
        if moved > 0 {
            self.notify(format!("Moved {moved} item(s) to {dir}"), false);
        }
        self.tabs[idx].local.tree.invalidate(dir);
        self.refresh_local(idx);
    }

    fn remote_action(&mut self, idx: usize, a: PaneAction) {
        let tab_id = self.tabs[idx].id;
        let cur = self.tabs[idx].remote.path.clone();
        let connected = self.tabs[idx].state == ConnState::Connected;
        match a {
            PaneAction::Focus => self.tabs[idx].focus = Side::Remote,
            PaneAction::Navigate(p) => self.navigate_remote(idx, p, true, true),
            PaneAction::Up => {
                if cur != "/" && !cur.is_empty() {
                    self.navigate_remote(idx, rparent(&cur), true, true);
                }
            }
            PaneAction::Back => {
                if let Some(p) = self.tabs[idx].remote.back.pop() {
                    self.tabs[idx].remote.fwd.push(cur);
                    self.navigate_remote(idx, p, false, true);
                }
            }
            PaneAction::Forward => {
                if let Some(p) = self.tabs[idx].remote.fwd.pop() {
                    self.tabs[idx].remote.back.push(cur);
                    self.navigate_remote(idx, p, false, true);
                }
            }
            PaneAction::Refresh => self.refresh_remote(idx),
            PaneAction::Home => {
                let h = self.tabs[idx].home.clone();
                self.navigate_remote(idx, h, true, true);
            }
            PaneAction::Activate(name) => {
                let Some(e) = self.tabs[idx].remote.entry(&name).cloned() else { return };
                if e.is_dir() {
                    self.navigate_remote(idx, rjoin(&cur, &name), true, true);
                } else {
                    self.queue_download(idx, &[name], After::Nothing, None);
                }
            }
            PaneAction::Transfer(names) => self.queue_download(idx, &names, After::Nothing, None),
            PaneAction::Edit(name) | PaneAction::OpenDefault(name) => self.edit_remote(idx, &name),
            PaneAction::Reveal(_) => {}
            PaneAction::Rename(name) => {
                let is_dir = self.tabs[idx].remote.entry(&name).is_some_and(|e| e.is_dir());
                self.dialog = Some(Dialog::Input {
                    title: "Rename".into(),
                    label: format!("New name for \"{name}\" (may include a path to move it):"),
                    value: name.clone(),
                    kind: InputKind::RenameRemote { old: name, is_dir },
                    tab: tab_id,
                })
            }
            PaneAction::Delete(names) => {
                let items: Vec<(String, bool)> = names
                    .iter()
                    .filter_map(|n| self.tabs[idx].remote.entry(n).map(|e| (rjoin(&cur, n), e.is_dir() && !e.is_link())))
                    .collect();
                if items.is_empty() || !connected {
                    return;
                }
                if self.settings.confirm_delete {
                    self.dialog = Some(Dialog::ConfirmDelete { tab: tab_id, side: Side::Remote, items });
                } else if let Some(s) = &self.tabs[idx].session {
                    s.send(SessionCmd::Delete { items });
                }
            }
            PaneAction::Mkdir if connected => {
                self.dialog = Some(Dialog::Input {
                    title: "Create directory".into(),
                    label: format!("Name of the new directory in {cur}:"),
                    value: "New directory".into(),
                    kind: InputKind::MkdirRemote,
                    tab: tab_id,
                })
            }
            PaneAction::NewFile if connected => {
                self.dialog = Some(Dialog::Input {
                    title: "Create new file".into(),
                    label: "File name:".into(),
                    value: "new file.txt".into(),
                    kind: InputKind::NewFileRemote,
                    tab: tab_id,
                })
            }
            PaneAction::Mkdir | PaneAction::NewFile => {}
            PaneAction::Chmod(names) => {
                let items: Vec<(String, bool)> = names
                    .iter()
                    .filter_map(|n| self.tabs[idx].remote.entry(n).map(|e| (rjoin(&cur, n), e.is_dir())))
                    .collect();
                let first_mode = names
                    .first()
                    .and_then(|n| self.tabs[idx].remote.entry(n))
                    .and_then(|e| e.perms.as_deref().and_then(string_to_mode))
                    .unwrap_or(0o644);
                let mut bits = [false; 9];
                for (i, b) in bits.iter_mut().enumerate() {
                    *b = first_mode & (1 << (8 - i)) != 0;
                }
                self.dialog = Some(Dialog::Chmod {
                    tab: tab_id,
                    items,
                    bits,
                    numeric: format!("{first_mode:03o}"),
                    recursive: false,
                    apply: ChmodApply::All,
                });
            }
            PaneAction::CopyPath(names) => {
                let site = self.tabs[idx].site.clone();
                let text = names
                    .iter()
                    .map(|n| {
                        let p = rjoin(&cur, n);
                        match &site {
                            Some(s) if s.site.protocol != Protocol::S3 => {
                                format!("{}://{}{}{}", s.site.protocol.short(), if s.site.user.is_empty() { String::new() } else { format!("{}@", s.site.user) }, if s.site.host.contains(':') { format!("[{}]", s.site.host) } else { s.site.host.clone() }, p)
                            }
                            Some(_) => format!("s3:/{p}"),
                            None => p,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.be.ctx.copy_text(text);
            }
            PaneAction::Dropped(p) => {
                if p.tab == tab_id && p.from == Side::Local {
                    self.queue_upload(idx, &p.names);
                }
            }
            PaneAction::OsDropped(paths, dir) => self.queue_upload_paths(idx, &paths, dir),
            PaneAction::AddBookmark => self.add_bookmark(idx),
            PaneAction::Search => {
                self.search = Some(SearchState { tab: tab_id, root: cur, pattern: "*".into(), results: Vec::new(), running: false, selected: None })
            }
            PaneAction::TreeLoad(path) => {
                if connected && let Some(s) = &self.tabs[idx].session {
                    s.send(SessionCmd::List { path });
                } else {
                    self.tabs[idx].remote.tree.failed(&path);
                }
            }
            PaneAction::DroppedInto(dir, p) => {
                if p.tab != tab_id || !connected {
                    return;
                }
                match p.from {
                    Side::Local => {
                        let lcur = self.tabs[idx].local.path.clone();
                        if lcur.is_empty() {
                            return;
                        }
                        let paths: Vec<PathBuf> = p.names.iter().map(|n| Path::new(&lcur).join(n)).collect();
                        self.queue_upload_paths(idx, &paths, Some(dir));
                    }
                    Side::Remote => {
                        // move within the server
                        let Some(s) = &self.tabs[idx].session else { return };
                        for name in &p.names {
                            let from = rjoin(&cur, name);
                            let to = rjoin(&dir, name);
                            if dir == from || dir.starts_with(&format!("{from}/")) {
                                continue;
                            }
                            let is_dir = self.tabs[idx].remote.entry(name).is_some_and(|e| e.is_dir());
                            s.send(SessionCmd::Rename { from, to, is_dir });
                        }
                    }
                }
            }
        }
    }

    fn add_bookmark(&mut self, idx: usize) {
        let tab_id = self.tabs[idx].id;
        let name = rname(&self.tabs[idx].remote.path).to_string();
        self.dialog = Some(Dialog::Input {
            title: "Add bookmark".into(),
            label: "Bookmark name:".into(),
            value: if name.is_empty() { "Bookmark".into() } else { name },
            kind: InputKind::Bookmark,
            tab: tab_id,
        });
    }

    fn delete_local(&mut self, idx: usize, items: Vec<(String, bool)>) {
        for (p, _) in items {
            if let Err(e) = local::delete(Path::new(&p), self.settings.delete_to_trash) {
                self.notify(format!("Delete failed: {e:#}"), true);
            }
        }
        self.refresh_local(idx);
    }

    // ------------------------------------------------------------ UI: top area

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button(format!("{}  Site Manager...    Ctrl+S", ic::HARD_DRIVES)).clicked() {
                    self.open_site_manager();
                    ui.close();
                }
                if ui.button(format!("{}  New tab    Ctrl+T", ic::PLUS)).clicked() {
                    let dir = self.tabs[self.active].local.path.clone();
                    self.new_tab(dir);
                    ui.close();
                }
                if ui.button(format!("{}  Close tab    Ctrl+W", ic::X)).clicked() {
                    self.close_tab(self.active);
                    ui.close();
                }
                ui.separator();
                if ui.button(format!("{}  Import FileZilla sites...", ic::DOWNLOAD_SIMPLE)).clicked() {
                    ui.close();
                    self.import_filezilla();
                }
                if ui.button(format!("{}  Export sites...", ic::UPLOAD_SIMPLE)).clicked() {
                    ui.close();
                    self.export_sites();
                }
                ui.separator();
                let has_session = self.tabs[self.active].session.is_some();
                if ui.add_enabled(has_session, egui::Button::new(format!("{}  Disconnect", ic::PLUGS))).clicked() {
                    self.disconnect(self.active);
                    ui.close();
                }
                if ui.button(format!("{}  Exit", ic::POWER)).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui.button(format!("{}  Settings...", ic::GEAR)).clicked() {
                    self.settings_draft = Some(self.settings.clone());
                    ui.close();
                }
                if ui.button(format!("{}  Clear private data (trusted keys)", ic::BROOM)).clicked() {
                    *self.be.trust.lock() = Default::default();
                    let _ = self.be.trust.lock().save();
                    self.notify("Trusted host keys and certificates cleared", false);
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                if ui.checkbox(&mut self.settings.show_excluded, "Show excluded files").clicked() {
                    self.save_settings();
                    ui.close();
                }
                let tab = &mut self.tabs[self.active];
                if ui.checkbox(&mut tab.compare, "Directory comparison").clicked() {
                    ui.close();
                }
                let mut sb = tab.sync_browse;
                if ui.checkbox(&mut sb, "Synchronized browsing").clicked() {
                    tab.sync_browse = sb;
                    tab.sync_base = if sb { Some((tab.local.path.clone(), tab.remote.path.clone())) } else { None };
                    ui.close();
                }
                ui.separator();
                if ui.checkbox(&mut self.settings.show_tree, "Directory trees").changed() {
                    self.save_settings();
                }
                ui.checkbox(&mut self.settings.show_queue, "Transfer queue / log panel");
                ui.separator();
                ui.label("Theme");
                let mut changed = false;
                changed |= ui.radio_value(&mut self.settings.theme, ThemeChoice::Dark, "Dark").changed();
                changed |= ui.radio_value(&mut self.settings.theme, ThemeChoice::Light, "Light").changed();
                changed |= ui.radio_value(&mut self.settings.theme, ThemeChoice::System, "Follow system").changed();
                changed |= ui.radio_value(&mut self.settings.theme, ThemeChoice::Southwest, "Southwest").changed();
                if changed {
                    self.save_settings();
                }
            });
            ui.menu_button("Transfer", |ui| {
                let label = if self.queue.paused { format!("{}  Process queue", ic::PLAY) } else { format!("{}  Pause queue", ic::PAUSE) };
                if ui.button(label).clicked() {
                    self.queue.paused = !self.queue.paused;
                    ui.close();
                }
                if ui.button(format!("{}  Cancel all transfers", ic::X)).clicked() {
                    self.queue.cancel_all();
                    ui.close();
                }
                if ui.button(format!("{}  Retry failed transfers", ic::ARROW_COUNTER_CLOCKWISE)).clicked() {
                    self.queue.retry_failed();
                    ui.close();
                }
                ui.separator();
                if ui.checkbox(&mut self.settings.speed_limit_enabled, "Speed limits enabled").changed() {
                    self.apply_limits();
                    self.save_settings();
                }
                ui.menu_button("Default overwrite action (downloads)", |ui| {
                    for a in OverwriteAction::ALL {
                        if ui.radio_value(&mut self.settings.default_overwrite_download, a, a.label()).clicked() {
                            self.save_settings();
                            ui.close();
                        }
                    }
                });
                ui.menu_button("Default overwrite action (uploads)", |ui| {
                    for a in OverwriteAction::ALL {
                        if ui.radio_value(&mut self.settings.default_overwrite_upload, a, a.label()).clicked() {
                            self.save_settings();
                            ui.close();
                        }
                    }
                });
            });
            ui.menu_button("Server", |ui| {
                let idx = self.active;
                let connected = self.tabs[idx].state == ConnState::Connected;
                if ui.add_enabled(self.tabs[idx].site.is_some(), egui::Button::new(format!("{}  Reconnect", ic::PLUGS_CONNECTED))).clicked() {
                    if let Some(p) = self.tabs[idx].site.clone() {
                        self.disconnect(idx);
                        self.tabs[idx].site = None;
                        self.connect_site(p.site.clone(), Some(p.password.clone()), false);
                    }
                    ui.close();
                }
                if ui.add_enabled(self.tabs[idx].session.is_some(), egui::Button::new(format!("{}  Disconnect", ic::PLUGS))).clicked() {
                    self.disconnect(idx);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(connected && self.tabs[idx].caps.raw_commands, egui::Button::new(format!("{}  Enter custom command...", ic::TERMINAL))).clicked() {
                    self.dialog = Some(Dialog::Input {
                        title: "Enter custom command".into(),
                        label: "Raw FTP command (e.g. SITE HELP):".into(),
                        value: String::new(),
                        kind: InputKind::RawCommand,
                        tab: self.tabs[idx].id,
                    });
                    ui.close();
                }
                if ui.add_enabled(connected, egui::Button::new(format!("{}  Search remote files...", ic::MAGNIFYING_GLASS))).clicked() {
                    let cur = self.tabs[idx].remote.path.clone();
                    self.search = Some(SearchState { tab: self.tabs[idx].id, root: cur, pattern: "*".into(), results: Vec::new(), running: false, selected: None });
                    ui.close();
                }
            });
            ui.menu_button("Bookmarks", |ui| {
                let idx = self.active;
                if ui.button(format!("{}  Add bookmark...", ic::BOOKMARK_SIMPLE)).clicked() {
                    self.add_bookmark(idx);
                    ui.close();
                }
                let site_id = self.tabs[idx].site.as_ref().map(|s| s.site.id);
                let marks: Vec<Bookmark> = site_id.and_then(|id| self.sites.get(id)).map(|s| s.bookmarks.clone()).unwrap_or_default();
                if !marks.is_empty() {
                    ui.separator();
                }
                for b in marks {
                    if ui.button(format!("{}  {}", ic::BOOKMARK_SIMPLE, b.name)).clicked() {
                        if !b.local.is_empty() {
                            self.navigate_local(idx, b.local.clone(), true, false);
                        }
                        if !b.remote.is_empty() {
                            self.navigate_remote(idx, b.remote.clone(), true, false);
                        }
                        ui.close();
                    }
                }
            });
            ui.menu_button("Sync", |ui| {
                let idx = self.active;
                let here = self.sync_request(idx);
                if ui.add_enabled(here.is_some(), egui::Button::new(format!("{}  Synchronize these folders…", ic::ARROWS_CLOCKWISE))).clicked() {
                    self.sync = here.map(SyncState::Options);
                    ui.close();
                }
                let tab = &self.tabs[idx];
                let connected = tab.state == ConnState::Connected;
                let site_id = tab.site.as_ref().map(|s| s.site.id);
                let jobs = site_id.and_then(|id| self.sites.get(id)).map(|s| s.sync_jobs.clone()).unwrap_or_default();
                if !jobs.is_empty() {
                    ui.separator();
                }
                let tab_id = tab.id;
                for job in jobs {
                    let label = if job.name.is_empty() { sync_view::arrows(&format!("{} → {}", job.local, job.remote)) } else { job.name.clone() };
                    let ok = connected && !job.local.is_empty() && !job.remote.is_empty();
                    if ui.add_enabled(ok, egui::Button::new(format!("{}  {label}", ic::ARROWS_CLOCKWISE))).clicked() {
                        let req = SyncRequest {
                            tab: tab_id,
                            local_root: PathBuf::from(&job.local),
                            remote_root: job.remote.clone(),
                            options: job.options,
                            job_name: Some(job.name.clone()).filter(|n| !n.is_empty()),
                        };
                        self.begin_sync_scan(req);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button(format!("{}  About SWftp", ic::INFO)).clicked() {
                    self.dialog = Some(Dialog::About);
                    ui.close();
                }
                if ui.button(format!("{}  Open configuration folder", ic::FOLDER_OPEN)).clicked() {
                    let _ = std::fs::create_dir_all(crate::config::config_dir());
                    let _ = open::that_detached(crate::config::config_dir());
                    ui.close();
                }
                if ui.button(format!("{}  Check for updates", ic::ARROW_CIRCLE_UP)).clicked() {
                    self.start_update_check(true);
                    ui.close();
                }
            });
        });
    }

    fn open_site_manager(&mut self) {
        let current = self.tabs[self.active].site.as_ref().map(|s| s.site.id);
        self.site_manager = Some(SiteManager::new(&self.sites, current, &self.settings.exclusions));
    }

    fn import_filezilla(&mut self) {
        let default = crate::config::filezilla_sitemanager_path().filter(|p| p.exists());
        let path = match default {
            Some(p) => Some(p),
            None => rfd::FileDialog::new().add_filter("FileZilla site manager", &["xml"]).set_title("Select FileZilla sitemanager.xml").pick_file(),
        };
        let Some(path) = path else { return };
        match crate::config::import_filezilla(&path) {
            Ok(sites) => {
                let n = sites.len();
                for mut s in sites {
                    if let Some(p) = s.fallback_password.take() {
                        s.store_password(&p);
                    }
                    s.folder = if s.folder.is_empty() { "FileZilla".into() } else { format!("FileZilla/{}", s.folder) };
                    self.sites.sites.push(s);
                }
                self.sites.adopt_global_exclusions(&self.settings.exclusions);
                let _ = self.sites.save();
                self.dialog = Some(Dialog::Message { title: "Import complete".into(), text: format!("Imported {n} site(s) from\n{}", path.display()) });
            }
            Err(e) => self.dialog = Some(Dialog::Message { title: "Import failed".into(), text: format!("{e:#}") }),
        }
    }

    fn export_sites(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).set_file_name("swftp-sites.json").save_file() else { return };
        // passwords stay in the OS keyring and are not exported
        let mut store = self.sites.clone();
        for s in &mut store.sites {
            s.fallback_password = None;
        }
        match serde_json::to_string_pretty(&store).map_err(anyhow::Error::from).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
            Ok(()) => self.notify(format!("Exported {} sites (without passwords)", store.sites.len()), false),
            Err(e) => self.notify(format!("Export failed: {e}"), true),
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // site manager button + dropdown
            if ui
                .add(egui::Button::new(RichText::new(format!("{}  Sites", ic::HARD_DRIVES)).strong()).fill(theme::accent().gamma_multiply(0.85)))
                .on_hover_text("Open the Site Manager (Ctrl+S)")
                .clicked()
            {
                self.open_site_manager();
            }
            let mut to_connect = None;
            ui.menu_button(ic::CARET_DOWN, |ui| {
                ui.set_min_width(240.0);
                if self.sites.sites.is_empty() {
                    ui.weak("No saved sites yet");
                }
                let mut sites = self.sites.sites.clone();
                sites.sort_by_key(|s| (s.folder.to_lowercase(), s.name.to_lowercase()));
                let mut last_folder = None;
                for s in sites {
                    if last_folder.as_ref() != Some(&s.folder) && !s.folder.is_empty() {
                        ui.label(RichText::new(format!("{}  {}", ic::FOLDER, s.folder)).weak());
                    }
                    last_folder = Some(s.folder.clone());
                    if ui.button(format!("{}  {}", protocol_icon(s.protocol), s.name)).clicked() {
                        to_connect = Some(s);
                        ui.close();
                    }
                }
            });
            if let Some(s) = to_connect {
                self.connect_site(s, None, false);
            }
            ui.separator();

            egui::ComboBox::from_id_salt("qc-proto")
                .width(70.0)
                .selected_text(self.quick.protocol.short().to_uppercase())
                .show_ui(ui, |ui| {
                    for p in Protocol::ALL {
                        ui.selectable_value(&mut self.quick.protocol, p, p.label());
                    }
                });
            let host_hint = if self.quick.protocol == Protocol::S3 { "Endpoint (empty = AWS)" } else { "Host" };
            let user_hint = if self.quick.protocol == Protocol::S3 { "Access key" } else { "Username" };
            let pass_hint = if self.quick.protocol == Protocol::S3 { "Secret key" } else { "Password" };
            let mut enter = false;
            let r = ui
                .add(egui::TextEdit::singleline(&mut self.quick.host).hint_text(host_hint).desired_width(170.0))
                .edit_menu()
                .on_hover_text("A host name or a URL such as sftp://user:password@host:22/path.
In a URL, write '@' in a password as %40 and '/' as %2F.");
            enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let r = ui.add(egui::TextEdit::singleline(&mut self.quick.user).hint_text(user_hint).desired_width(110.0)).edit_menu();
            enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let r = ui.add(egui::TextEdit::singleline(&mut self.quick.pass).hint_text(pass_hint).password(true).desired_width(110.0)).password_menu();
            enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let r = ui.add(egui::TextEdit::singleline(&mut self.quick.port).hint_text("Port").desired_width(46.0)).edit_menu();
            enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add(egui::Button::new(format!("{}  Quickconnect", ic::LIGHTNING))).clicked() || enter {
                self.quick_connect();
            }
            let mut pick = None;
            ui.menu_button(ic::CLOCK_COUNTER_CLOCKWISE, |ui| {
                if self.settings.recent.is_empty() {
                    ui.weak("No recent connections");
                }
                for r in &self.settings.recent {
                    let label = format!(
                        "{}://{}{}{}",
                        r.protocol.short(),
                        if r.user.is_empty() { String::new() } else { format!("{}@", r.user) },
                        r.host,
                        if r.port == 0 { String::new() } else { format!(":{}", r.port) }
                    );
                    if ui.button(label).clicked() {
                        pick = Some(r.clone());
                        ui.close();
                    }
                }
                if !self.settings.recent.is_empty() {
                    ui.separator();
                    if ui.button("Clear history").clicked() {
                        self.settings.recent.clear();
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Recent connections");
            if let Some(r) = pick {
                self.quick.protocol = r.protocol;
                self.quick.host = r.host;
                self.quick.user = r.user;
                self.quick.port = if r.port == 0 { String::new() } else { r.port.to_string() };
            }
            let has_session = self.tabs[self.active].session.is_some();
            if ui
                .add_enabled(has_session, egui::Button::new(format!("{}  Disconnect", ic::PLUGS)))
                .on_hover_text("Disconnect this tab from the server")
                .clicked()
            {
                self.disconnect(self.active);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dark = ui.visuals().dark_mode;
                if theme::icon_button(ui, if dark { ic::SUN } else { ic::MOON }, "Toggle light/dark theme").clicked() {
                    self.settings.theme = if dark { ThemeChoice::Light } else { ThemeChoice::Dark };
                    self.save_settings();
                }
                if theme::icon_button(ui, ic::GEAR, "Settings").clicked() {
                    self.settings_draft = Some(self.settings.clone());
                }
                let normal = ui.visuals().text_color();
                let sel = |b: bool| if b { theme::accent() } else { normal };
                if ui
                    .add(egui::Button::new(RichText::new(ic::TREE_STRUCTURE).size(16.0).color(sel(self.settings.show_tree))).frame(false))
                    .on_hover_text("Show directory trees")
                    .clicked()
                {
                    self.settings.show_tree = !self.settings.show_tree;
                    self.save_settings();
                }
                let here = self.sync_request(self.active);
                if ui
                    .add_enabled(here.is_some(), egui::Button::new(RichText::new(ic::ARROWS_CLOCKWISE).size(16.0)).frame(false))
                    .on_hover_text("Synchronize these folders")
                    .clicked()
                {
                    self.sync = here.map(SyncState::Options);
                }
                let tab = &mut self.tabs[self.active];
                if ui
                    .add(egui::Button::new(RichText::new(ic::GIT_DIFF).size(16.0).color(sel(tab.compare))).frame(false))
                    .on_hover_text("Directory comparison (highlights differences)")
                    .clicked()
                {
                    tab.compare = !tab.compare;
                }
                if ui
                    .add(egui::Button::new(RichText::new(ic::ARROWS_LEFT_RIGHT).size(16.0).color(sel(tab.sync_browse))).frame(false))
                    .on_hover_text("Synchronized browsing")
                    .clicked()
                {
                    tab.sync_browse = !tab.sync_browse;
                    tab.sync_base = if tab.sync_browse { Some((tab.local.path.clone(), tab.remote.path.clone())) } else { None };
                }
                let show_ex = self.settings.show_excluded;
                if ui
                    .add(egui::Button::new(RichText::new(ic::PROHIBIT).size(16.0).color(sel(show_ex))).frame(false))
                    .on_hover_text(if show_ex { "Hide excluded files" } else { "Show excluded files" })
                    .clicked()
                {
                    self.settings.show_excluded = !show_ex;
                    self.save_settings();
                }
                let paused = self.queue.paused;
                if ui
                    .add(egui::Button::new(RichText::new(if paused { ic::PLAY } else { ic::PAUSE }).size(16.0).color(sel(paused))).frame(false))
                    .on_hover_text(if paused { "Resume queue processing" } else { "Pause queue processing" })
                    .clicked()
                {
                    self.queue.paused = !paused;
                }
            });
        });
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        let mut new = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, t) in self.tabs.iter().enumerate() {
                let active = i == self.active;
                let color = match t.state {
                    ConnState::Connected => theme::OK,
                    ConnState::Connecting => theme::WARN,
                    ConnState::Disconnected => ui.visuals().weak_text_color(),
                };
                let fill = if active { ui.visuals().widgets.active.bg_fill } else { ui.visuals().widgets.inactive.weak_bg_fill };
                egui::Frame::new().fill(fill).corner_radius(egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        if t.state == ConnState::Disconnected {
                            ui.painter().circle_stroke(r.center(), 4.0, egui::Stroke::new(1.5, color));
                        } else {
                            ui.painter().circle_filled(r.center(), 4.5, color);
                        }
                        let title = if t.site.is_some() { t.title() } else { "Not connected".into() };
                        if ui.add(egui::Label::new(RichText::new(title).strong()).sense(egui::Sense::click()).selectable(false)).clicked() {
                            self.active = i;
                        }
                        if ui.add(egui::Button::new(RichText::new(ic::X).size(11.0)).frame(false)).on_hover_text("Close tab").clicked() {
                            close = Some(i);
                        }
                    });
                });
            }
            if theme::icon_button(ui, ic::PLUS, "New tab (Ctrl+T)").clicked() {
                new = true;
            }
        });
        if let Some(i) = close {
            self.close_tab(i);
        }
        if new {
            let dir = self.tabs[self.active].local.path.clone();
            self.new_tab(dir);
        }
    }

    fn compare_marks(tab: &Tab) -> (HashMap<String, Mark>, HashMap<String, Mark>) {
        let mut lm = HashMap::new();
        let mut rm = HashMap::new();
        if !tab.compare || tab.state != ConnState::Connected {
            return (lm, rm);
        }
        let remote: HashMap<&str, &Entry> = tab.remote.entries.iter().map(|e| (e.name.as_str(), e)).collect();
        let local: HashMap<&str, &Entry> = tab.local.entries.iter().map(|e| (e.name.as_str(), e)).collect();
        for (n, l) in &local {
            match remote.get(n) {
                None => {
                    lm.insert(n.to_string(), Mark::Unique);
                }
                Some(r) if !l.is_dir() && !r.is_dir() => {
                    if l.size != r.size {
                        lm.insert(n.to_string(), Mark::Different);
                        rm.insert(n.to_string(), Mark::Different);
                    } else if let (Some(a), Some(b)) = (l.modified, r.modified) {
                        let d = a.timestamp() - b.timestamp();
                        if d > 60 {
                            lm.insert(n.to_string(), Mark::Newer);
                        } else if d < -60 {
                            rm.insert(n.to_string(), Mark::Newer);
                        }
                    }
                }
                _ => {}
            }
        }
        for n in remote.keys() {
            if !local.contains_key(n) {
                rm.insert(n.to_string(), Mark::Unique);
            }
        }
        (lm, rm)
    }

    fn panes(&mut self, ui: &mut egui::Ui) {
        let idx = self.active;
        // Follow the site's (or global) exclusions every frame: Site Manager and Settings edits
        // apply at once. `set_exclusions` only rebuilds the view when something changed.
        let (ex, show_ex) = (self.tab_exclusions(idx), self.settings.show_excluded);
        self.tabs[idx].local.set_exclusions(ex.clone(), show_ex);
        self.tabs[idx].remote.set_exclusions(ex, show_ex);
        let (lm, rm) = Self::compare_marks(&self.tabs[idx]);
        let dirs_first = self.settings.dirs_first;
        let show_tree = self.settings.show_tree;
        let mut la = Vec::new();
        let mut ra = Vec::new();
        let mut right_rect = egui::Rect::NOTHING;
        let height = ui.available_height();
        let tab = &mut self.tabs[idx];
        let connected = tab.state == ConnState::Connected;
        let caps = tab.caps;
        let tab_id = tab.id;
        let focus = tab.focus;
        let busy = tab.busy;
        let logo = self.logo.id();
        ui.columns(2, |cols| {
            let (left, right) = cols.split_at_mut(1);
            let (lui, rui) = (&mut left[0], &mut right[0]);
            theme::card(lui).show(lui, |ui| {
                ui.set_min_size(egui::vec2(ui.available_width(), height - 14.0));
                ui.set_max_height(height - 14.0);
                la = tab.local.show(ui, tab_id, connected, caps, &lm, dirs_first, focus == Side::Local, false, show_tree);
            });
            right_rect = theme::card(rui).show(rui, |ui| {
                ui.set_min_size(egui::vec2(ui.available_width(), height - 14.0));
                ui.set_max_height(height - 14.0);
                match tab.state {
                    ConnState::Disconnected if tab.site.is_none() || tab.remote.entries.is_empty() => {
                        Self::welcome(ui, logo, tab.remote.error.as_deref());
                    }
                    ConnState::Connecting => {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() / 3.0);
                            ui.add(egui::Spinner::new().size(28.0));
                            ui.label(format!("Connecting to {} ...", tab.title()));
                            if ui.button("Cancel").clicked() {
                                tab.session = None;
                                tab.state = ConnState::Disconnected;
                            }
                        });
                    }
                    _ => {
                        ra = tab.remote.show(ui, tab_id, connected, caps, &rm, dirs_first, focus == Side::Remote, busy, show_tree);
                    }
                }
            })
            .response
            .rect;
        });
        // Files dropped somewhere that isn't a file list: say where they should go.
        let handled = la.iter().chain(&ra).any(|a| matches!(a, PaneAction::OsDropped(..)));
        if !handled && !os_drop::dropped(ui.ctx()).is_empty() {
            if os_drop::pointer(ui.ctx()).is_some_and(|p| os_drop::covered(ui.ctx(), p, ui.layer_id())) {
                self.notify("Close the open window first, then drop the files on a file list", true);
            } else if os_drop::over(ui, right_rect) && tab.state != ConnState::Connected {
                self.notify("Connect to a server first, then drop the files on the remote list to upload them", true);
            } else {
                self.notify("Drop files on the Local file list to copy them, or on the Remote list to upload them", true);
            }
        }
        self.handle_pane_actions(idx, Side::Local, la);
        self.handle_pane_actions(idx, Side::Remote, ra);
    }

    fn welcome(ui: &mut egui::Ui, logo: egui::TextureId, error: Option<&str>) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 4.0);
            ui.add(egui::Image::new((logo, egui::vec2(72.0, 72.0))));
            ui.heading("Not connected");
            ui.add_space(4.0);
            ui.weak("Use Quickconnect above or open the Site Manager to connect to");
            ui.weak("an FTP, FTPS, SFTP or Amazon S3 compatible server.");
            if let Some(e) = error {
                ui.add_space(10.0);
                ui.colored_label(theme::ERR, format!("{}  {e}", ic::WARNING));
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            match &self.notice {
                Some((text, err, at)) if at.elapsed().as_secs() < 8 => {
                    let c = if *err { theme::ERR } else { ui.visuals().text_color() };
                    ui.colored_label(c, if *err { format!("{}  {text}", ic::WARNING) } else { format!("{}  {text}", ic::INFO) });
                }
                _ => {
                    let t = &self.tabs[self.active];
                    let s = match t.state {
                        ConnState::Connected => format!("{}  Connected to {}", ic::PLUGS_CONNECTED, t.site.as_ref().map(|s| s.site.display_host()).unwrap_or_default()),
                        ConnState::Connecting => format!("{}  Connecting...", ic::PLUGS),
                        ConnState::Disconnected => format!("{}  Not connected", ic::PLUGS),
                    };
                    ui.weak(s);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.copies_running + self.scans_running > 0 {
                    let what = if self.copies_running > 0 { "Copying dropped files" } else { "Scanning folders to upload" };
                    ui.label(what);
                    ui.spinner();
                    ui.separator();
                }
                let down = self.queue.speed(Direction::Download);
                let up = self.queue.speed(Direction::Upload);
                ui.label(format!("{} {}/s", ic::ARROW_UP, human_size(up as u64)));
                ui.label(format!("{} {}/s", ic::ARROW_DOWN, human_size(down as u64)));
                ui.separator();
                let q = self.queue.active.len();
                if q > 0 {
                    ui.label(format!("Queue: {q} item(s), {}", human_size(self.queue.queued_bytes())));
                } else {
                    ui.weak("Queue: empty");
                }
                if self.queue.paused {
                    ui.colored_label(theme::WARN, format!("{} paused", ic::PAUSE));
                }
                if self.settings.speed_limit_enabled {
                    ui.colored_label(theme::WARN, format!("{} limited", ic::GAUGE));
                }
            });
        });
    }

    fn bottom_panel(&mut self, ui: &mut egui::Ui) {
        // An egui panel takes the height of its contents, so with a short view (e.g. the empty
        // queue message) a drag-resize would snap back. Claim the full dragged height.
        ui.set_min_height(ui.max_rect().height());
        ui.horizontal(|ui| {
            let failed = self.queue.failed.len();
            let tabs = [
                (BottomTab::Queue, format!("{}  Queued files ({})", ic::QUEUE, self.queue.active.len())),
                (BottomTab::Failed, format!("{}  Failed transfers ({failed})", ic::WARNING)),
                (BottomTab::Done, format!("{}  Successful transfers ({})", ic::CHECK, self.queue.finished.len())),
                (BottomTab::Log, format!("{}  Message log", ic::LIST)),
            ];
            for (t, label) in tabs {
                let txt = if t == BottomTab::Failed && failed > 0 { RichText::new(label).color(theme::ERR) } else { RichText::new(label) };
                ui.selectable_value(&mut self.bottom, t, txt);
            }
        });
        ui.separator();
        match self.bottom {
            BottomTab::Queue => queue_view::active(ui, &mut self.queue),
            BottomTab::Failed => queue_view::failed(ui, &mut self.queue),
            BottomTab::Done => queue_view::finished(ui, &mut self.queue),
            BottomTab::Log => queue_view::log(ui, &self.be),
        }
    }

    // ------------------------------------------------------------ dialogs

    fn dialogs(&mut self, ctx: &egui::Context) {
        let logo = self.logo.id();
        let graphics = self.graphics.clone();
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut next: Option<Dialog> = None;
        let modal = egui::Modal::new(egui::Id::new("dialog")).show(ctx, |ui| {
            ui.set_min_width(360.0);
            match &mut dialog {
                Dialog::Input { title, label, value, kind, .. } => {
                    ui.heading(title.as_str());
                    ui.add_space(4.0);
                    ui.label(label.as_str());
                    let pw = matches!(kind, InputKind::AskPassword(..) | InputKind::QueuePassword(..));
                    let r = ui.add(egui::TextEdit::singleline(value).password(pw).desired_width(f32::INFINITY));
                    let r = if pw { r.password_menu() } else { r.edit_menu() };
                    if !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() || enter {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        None
                    })
                    .inner
                }
                Dialog::ConfirmDelete { items, side, .. } => {
                    ui.heading(format!("{}  Confirm deletion", ic::TRASH));
                    ui.add_space(4.0);
                    let files = items.iter().filter(|i| !i.1).count();
                    let dirs = items.len() - files;
                    ui.label(format!(
                        "Really delete {files} file(s) and {dirs} director{} {}?",
                        if dirs == 1 { "y" } else { "ies" },
                        if *side == Side::Remote { "from the server" } else if self.settings.delete_to_trash { "(to the recycle bin)" } else { "permanently" }
                    ));
                    if dirs > 0 {
                        ui.colored_label(theme::WARN, "Directories will be deleted including all of their contents.");
                    }
                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                        for (p, d) in items.iter().take(50) {
                            ui.weak(format!("{} {}", if *d { ic::FOLDER } else { ic::FILE }, p));
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Delete").color(Color32::WHITE)).fill(theme::ERR)).clicked() || enter {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        None
                    })
                    .inner
                }
                Dialog::Chmod { items, bits, numeric, recursive, apply, .. } => {
                    ui.heading(format!("{}  Change file attributes", ic::LOCK_KEY));
                    ui.label(format!("{} item(s) selected", items.len()));
                    ui.add_space(6.0);
                    let mut changed = false;
                    egui::Grid::new("chmod").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                        ui.label("");
                        ui.strong("Read");
                        ui.strong("Write");
                        ui.strong("Execute");
                        ui.end_row();
                        for (row, name) in ["Owner", "Group", "Public"].iter().enumerate() {
                            ui.label(*name);
                            for col in 0..3 {
                                changed |= ui.checkbox(&mut bits[row * 3 + col], "").changed();
                            }
                            ui.end_row();
                        }
                    });
                    let mut mode: u32 = bits.iter().enumerate().fold(0, |m, (i, b)| if *b { m | (1 << (8 - i)) } else { m });
                    if changed {
                        *numeric = format!("{mode:03o}");
                    }
                    ui.horizontal(|ui| {
                        ui.label("Numeric value:");
                        if ui.add(egui::TextEdit::singleline(numeric).desired_width(60.0)).edit_menu().changed()
                            && let Ok(m) = u32::from_str_radix(numeric.trim(), 8)
                        {
                            mode = m & 0o777;
                            for (i, b) in bits.iter_mut().enumerate() {
                                *b = mode & (1 << (8 - i)) != 0;
                            }
                        }
                        ui.monospace(mode_to_string(mode, false, false));
                    });
                    if items.iter().any(|i| i.1) {
                        ui.checkbox(recursive, "Recurse into subdirectories");
                        if *recursive {
                            ui.horizontal(|ui| {
                                ui.radio_value(apply, ChmodApply::All, "All files and directories");
                                ui.radio_value(apply, ChmodApply::FilesOnly, "Files only");
                                ui.radio_value(apply, ChmodApply::DirsOnly, "Directories only");
                            });
                        }
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() || enter {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        None
                    })
                    .inner
                }
                Dialog::ExclusionChange { added, removed, choice, selected, .. } => {
                    ui.heading(format!("{}  Global exclusions changed", ic::PROHIBIT));
                    ui.add_space(4.0);
                    if !added.is_empty() {
                        ui.label(format!("Added:   {}", added.join(", ")));
                    }
                    if !removed.is_empty() {
                        ui.label(format!("Removed: {}", removed.join(", ")));
                    }
                    ui.add_space(6.0);
                    ui.label("Apply these changes to:");
                    ui.radio_value(choice, ExclusionScope::AllSites, "All existing sites");
                    ui.radio_value(choice, ExclusionScope::Selected, "Selected sites");
                    if *choice == ExclusionScope::Selected {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            for s in &self.sites.sites {
                                let mut on = selected.contains(&s.id);
                                let label = if s.folder.is_empty() { s.name.clone() } else { format!("{}/{}", s.folder, s.name) };
                                if ui.checkbox(&mut on, label).changed() {
                                    if on {
                                        selected.insert(s.id);
                                    } else {
                                        selected.remove(&s.id);
                                    }
                                }
                            }
                        });
                    }
                    ui.radio_value(choice, ExclusionScope::NewOnly, "New sites only");
                    ui.weak("Each site keeps its own extra patterns.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Apply").clicked() {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        None
                    })
                    .inner
                }
                Dialog::ConfirmQuit => {
                    ui.heading(format!("{}  Quit SWftp?", ic::WARNING));
                    ui.add_space(4.0);
                    let found: usize = self.tabs.iter().flat_map(|t| t.trees.values()).map(|r| r.files).sum();
                    ui.label(format!(
                        "A folder download is still being scanned on the server. If you quit now, only the {found} file(s) found so far will be downloaded the next time SWftp starts. The rest of the folder will be missing."
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Quit anyway").color(Color32::WHITE)).fill(theme::ERR)).clicked() {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Keep running").clicked() || esc {
                            keep = false;
                        }
                        None
                    })
                    .inner
                }
                Dialog::Message { title, text } => {
                    ui.heading(title.as_str());
                    ui.add_space(4.0);
                    ui.label(text.as_str());
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() || enter || esc {
                        keep = false;
                    }
                    None
                }
                Dialog::EditChanged { idx } => {
                    let name = self.edits.get(*idx).map(|e| rname(&e.remote).to_string()).unwrap_or_default();
                    ui.heading(format!("{}  File has changed", ic::PENCIL_SIMPLE));
                    ui.label(format!("\"{name}\" was modified locally.\nUpload the changes to the server?"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(format!("{}  Upload", ic::UPLOAD_SIMPLE)).clicked() || enter {
                            keep = false;
                            return Some(true);
                        }
                        if ui.button("Not now").clicked() || esc {
                            keep = false;
                            return Some(false);
                        }
                        if ui.button("Stop watching").clicked() {
                            keep = false;
                            return None;
                        }
                        None
                    })
                    .inner
                }
                Dialog::About => {
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Image::new((logo, egui::vec2(64.0, 64.0))));
                        ui.heading(format!("SWftp {}", env!("CARGO_PKG_VERSION")));
                        ui.label("A modern FTP, FTPS, SFTP and Amazon S3 client.");
                        ui.weak(format!("Graphics: {graphics}"));
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.label(RichText::new(crate::about::COMPANY).strong().size(16.0));
                        ui.weak(crate::about::TAGLINE);
                        ui.add_space(6.0);
                        ui.label(format!("{}  {}", ic::MAP_PIN, crate::about::LOCATION));
                        ui.hyperlink_to(format!("{}  {}", ic::PHONE, crate::about::PHONE), crate::about::PHONE_URI);
                        ui.hyperlink_to(format!("{}  {}", ic::GLOBE, crate::about::WEBSITE_LABEL), crate::about::WEBSITE);
                        ui.add_space(6.0);
                        ui.weak(crate::about::SERVICES);
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.weak(format!("© {} {}", crate::about::COPYRIGHT_YEAR, crate::about::COMPANY));
                        ui.add_space(4.0);
                        ui.label(format!("{}  Licensed under the {}.", ic::SCALES, crate::about::LICENSE_NAME));
                        ui.weak("SWftp is free software: you can redistribute it and/or modify it under the terms");
                        ui.weak("of that license. It comes with ABSOLUTELY NO WARRANTY.");
                        ui.hyperlink_to(format!("{}  Source code: {}", ic::CODE, crate::about::SOURCE_LABEL), crate::about::SOURCE_URL);
                        ui.add_space(4.0);
                        ui.weak("Built with Rust, egui, suppaftp, russh and rust-s3.");
                        ui.weak(format!("Configuration: {}", crate::config::config_dir().display()));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            // centre the button row
                            let w = 330.0;
                            ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                            if ui.button(format!("{}  View license", ic::SCALES)).clicked() {
                                next = Some(Dialog::License { third_party: false, lines: crate::about::LICENSE_TEXT.lines().collect() });
                            }
                            if ui.button(format!("{}  Third-party licenses", ic::LIST)).clicked() {
                                next = Some(Dialog::License { third_party: true, lines: crate::about::THIRD_PARTY_TEXT.lines().collect() });
                            }
                            if ui.button("Close").clicked() || enter || esc {
                                keep = false;
                            }
                        });
                    });
                    None
                }
                Dialog::License { third_party, lines } => {
                    let screen = ui.ctx().content_rect();
                    let w = (screen.width() - 120.0).clamp(360.0, 760.0);
                    let h = (screen.height() - 220.0).max(200.0);
                    ui.set_width(w);
                    ui.heading(if *third_party { "Third-party licenses" } else { crate::about::LICENSE_NAME });
                    if *third_party {
                        ui.weak("Open-source components included in SWftp and their license texts.");
                    } else {
                        ui.hyperlink_to(crate::about::LICENSE_URL, crate::about::LICENSE_URL);
                    }
                    ui.add_space(4.0);
                    let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
                    egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                        egui::ScrollArea::both().auto_shrink([false, false]).max_height(h).min_scrolled_height(h).show_rows(ui, row_h, lines.len(), |ui, range| {
                            for line in &lines[range] {
                                ui.add(egui::Label::new(RichText::new(*line).monospace()).extend());
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(format!("{}  Back", ic::ARROW_LEFT)).clicked() {
                            next = Some(Dialog::About);
                        }
                        if ui.button("Close").clicked() || esc {
                            keep = false;
                        }
                    });
                    None
                }
            }
        });
        let result = modal.inner;
        if let Some(d) = next {
            self.dialog = Some(d);
            return;
        }
        if keep {
            self.dialog = Some(dialog);
            return;
        }
        // dialog closed: apply
        match dialog {
            Dialog::Input { value, kind, tab, .. } if result == Some(true) => self.apply_input(tab, kind, value),
            Dialog::ExclusionChange { added, removed, choice, selected, .. } if result == Some(true) => {
                if let Some(only) = global_change_outcome(choice, &selected) {
                    self.sites.apply_exclusion_change(only.as_ref(), &added, &removed);
                    let _ = self.sites.save();
                    // An open Site Manager would otherwise save its stale copy back over this.
                    if let Some(sm) = &mut self.site_manager {
                        sm.sync_exclusions(&self.sites, &added, &removed);
                    }
                }
            }
            Dialog::ExclusionChange { old, .. } => {
                // Cancelled: the global list goes back to what it was before the edit.
                self.settings.exclusions = old;
                self.save_settings();
            }
            Dialog::ConfirmQuit if result == Some(true) => {
                self.quit_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Dialog::ConfirmDelete { tab, side, items } if result == Some(true) => {
                let Some(idx) = self.tab_index(tab) else { return };
                match side {
                    Side::Local => self.delete_local(idx, items),
                    Side::Remote => {
                        if let Some(s) = &self.tabs[idx].session {
                            s.send(SessionCmd::Delete { items });
                        }
                    }
                }
            }
            Dialog::Chmod { tab, items, numeric, recursive, apply, .. } if result == Some(true) => {
                let Some(idx) = self.tab_index(tab) else { return };
                if let Ok(mode) = u32::from_str_radix(numeric.trim(), 8)
                    && let Some(s) = &self.tabs[idx].session
                {
                    s.send(SessionCmd::Chmod { items, mode: mode & 0o7777, recursive, apply_to: apply });
                }
            }
            Dialog::EditChanged { idx } => match result {
                Some(true) => {
                    if let Some(e) = self.edits.get_mut(idx) {
                        e.prompting = false;
                        let (local, remote, site) = (e.local.clone(), e.remote.clone(), e.site.clone());
                        let size = std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
                        self.queue.add(NewTransfer {
                            dir: Direction::Upload,
                            kind: Kind::File,
                            local,
                            remote,
                            size,
                            site,
                            after: After::Nothing,
                            forced: Some(OverwriteAction::Overwrite),
                            remote_mtime: None,
                            sync: None,
                        });
                    }
                }
                Some(false) => {
                    if let Some(e) = self.edits.get_mut(idx) {
                        e.prompting = false;
                    }
                }
                None => {
                    if idx < self.edits.len() {
                        self.edits.remove(idx);
                    }
                }
            },
            _ => {}
        }
    }

    fn apply_input(&mut self, tab: u64, kind: InputKind, value: String) {
        if let InputKind::QueuePassword(site) = kind {
            // Passwords are used exactly as typed (no trimming).
            self.queue_needs_password.remove(&site.id);
            self.queue.set_site_params(site.id, Arc::new(ConnectParams { site: *site, password: value }));
            // Resume; any other site still missing a password is asked for next.
            self.queue.paused = false;
            return;
        }
        let value = value.trim().to_string();
        if value.is_empty() && !matches!(kind, InputKind::AskPassword(..)) {
            return;
        }
        if let InputKind::AskPassword(site, new_tab) = kind {
            self.connect_site(*site, Some(value), new_tab);
            return;
        }
        let Some(idx) = self.tab_index(tab) else { return };
        let lcur = self.tabs[idx].local.path.clone();
        let rcur = self.tabs[idx].remote.path.clone();
        let send = |app: &Self, cmd: SessionCmd| {
            if let Some(s) = &app.tabs[idx].session {
                s.send(cmd);
            }
        };
        match kind {
            InputKind::MkdirLocal => {
                if let Err(e) = std::fs::create_dir_all(Path::new(&lcur).join(&value)) {
                    self.notify(format!("Could not create directory: {e}"), true);
                }
                self.refresh_local(idx);
                self.tabs[idx].local.select_only(&value);
            }
            InputKind::NewFileLocal => {
                let p = Path::new(&lcur).join(&value);
                if p.exists() {
                    self.notify("A file with that name already exists", true);
                } else if let Err(e) = std::fs::write(&p, b"") {
                    self.notify(format!("Could not create file: {e}"), true);
                }
                self.refresh_local(idx);
                self.tabs[idx].local.select_only(&value);
            }
            InputKind::RenameLocal(old) => {
                if old != value {
                    let (src, dst) = (Path::new(&lcur).join(&old), Path::new(&lcur).join(&value));
                    // fs::rename replaces an existing file, so refuse if the new name is taken.
                    // symlink_metadata also sees a broken link. For a case-only change the new
                    // name "exists" as the source itself on Windows, so look in the folder for
                    // an entry spelled exactly like the new name instead (this also works for
                    // a broken link, which can't be resolved to compare paths).
                    let case_only = old.to_lowercase() == value.to_lowercase();
                    let taken = if case_only {
                        std::fs::read_dir(&lcur).is_ok_and(|rd| rd.flatten().any(|e| e.file_name() == value.as_str()))
                    } else {
                        std::fs::symlink_metadata(&dst).is_ok()
                    };
                    if taken {
                        self.notify(format!("\"{value}\" already exists"), true);
                    } else if let Err(e) = std::fs::rename(src, dst) {
                        self.notify(format!("Rename failed: {e}"), true);
                    }
                    self.refresh_local(idx);
                    self.tabs[idx].local.select_only(&value);
                }
            }
            InputKind::MkdirRemote => {
                let path = if value.starts_with('/') { value.clone() } else { rjoin(&rcur, &value) };
                send(self, SessionCmd::Mkdir { path });
            }
            InputKind::NewFileRemote => send(self, SessionCmd::CreateFile { path: rjoin(&rcur, &value) }),
            InputKind::RenameRemote { old, is_dir } => {
                if old != value {
                    let to = if value.starts_with('/') { value.clone() } else { rjoin(&rcur, &value) };
                    send(self, SessionCmd::Rename { from: rjoin(&rcur, &old), to, is_dir });
                }
            }
            InputKind::RawCommand => send(self, SessionCmd::Raw(value)),
            InputKind::Bookmark => {
                let Some(site_id) = self.tabs[idx].site.as_ref().map(|s| s.site.id) else {
                    self.notify("Bookmarks are stored per saved site; connect to a saved site first", true);
                    return;
                };
                if let Some(s) = self.sites.sites.iter_mut().find(|s| s.id == site_id) {
                    s.bookmarks.push(Bookmark { name: value, local: lcur, remote: rcur });
                    let _ = self.sites.save();
                    self.notify("Bookmark added", false);
                } else {
                    self.notify("Save this connection in the Site Manager to use bookmarks", true);
                }
            }
            InputKind::AskPassword(..) | InputKind::QueuePassword(..) => {}
        }
    }

    fn prompts(&mut self, ctx: &egui::Context) {
        if self.prompt.is_none()
            && let Some(p) = self.be.take_prompt()
        {
            let action = match &p {
                Prompt::Overwrite { .. } => OverwriteAction::Overwrite,
                _ => OverwriteAction::Ask,
            };
            self.prompt = Some(PromptUi { prompt: p, apply_all: false, action, text: String::new() });
        }
        let Some(mut pu) = self.prompt.take() else { return };
        let mut done: Option<PromptReply> = None;
        egui::Modal::new(egui::Id::new("backend-prompt")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            match &pu.prompt {
                Prompt::HostKey { host, algorithm, fingerprint, changed_from, .. } => {
                    if let Some(old) = changed_from {
                        ui.heading(RichText::new(format!("{}  Host key mismatch!", ic::WARNING)).color(theme::ERR));
                        ui.label(format!("The server's host key for {host} has CHANGED."));
                        ui.colored_label(theme::ERR, "This could mean someone is intercepting the connection (man-in-the-middle attack), or the server was reinstalled.");
                        ui.label(format!("Previously trusted: {old}"));
                    } else {
                        ui.heading(format!("{}  Unknown host key", ic::KEY));
                        ui.label(format!("The server's host key for {host} is unknown. You have no guarantee that the server is the computer you think it is."));
                    }
                    ui.add_space(4.0);
                    egui::Grid::new("hk").num_columns(2).show(ui, |ui| {
                        ui.strong("Algorithm:");
                        ui.monospace(algorithm.as_str());
                        ui.end_row();
                        ui.strong("Fingerprint:");
                        ui.monospace(fingerprint.as_str());
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    ui.checkbox(&mut pu.apply_all, "Always trust this host, add this key to the cache");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            let always = pu.apply_all;
                            done = Some(Box::new(move |p, _, _, _| {
                                if let Prompt::HostKey { reply, .. } = p {
                                    let _ = reply.send(if always { TrustDecision::AcceptAlways } else { TrustDecision::AcceptOnce });
                                }
                            }));
                        }
                        if ui.button("Cancel").clicked() {
                            done = Some(Box::new(|p, _, _, _| {
                                if let Prompt::HostKey { reply, .. } = p {
                                    let _ = reply.send(TrustDecision::Reject);
                                }
                            }));
                        }
                    });
                }
                Prompt::Certificate { host, fingerprint, subject, error, .. } => {
                    ui.heading(format!("{}  Unknown certificate", ic::SHIELD_WARNING));
                    ui.label(format!("The server's certificate for {host} could not be verified:"));
                    ui.colored_label(theme::WARN, error.as_str());
                    ui.add_space(4.0);
                    egui::Grid::new("cert").num_columns(2).show(ui, |ui| {
                        ui.strong("Subject:");
                        ui.label(subject.as_str());
                        ui.end_row();
                        ui.strong("SHA-256:");
                        ui.add(egui::Label::new(RichText::new(fingerprint.as_str()).monospace().size(11.0)).wrap());
                        ui.end_row();
                    });
                    ui.checkbox(&mut pu.apply_all, "Always trust this certificate in future sessions");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Trust").clicked() {
                            let always = pu.apply_all;
                            done = Some(Box::new(move |p, _, _, _| {
                                if let Prompt::Certificate { reply, .. } = p {
                                    let _ = reply.send(if always { TrustDecision::AcceptAlways } else { TrustDecision::AcceptOnce });
                                }
                            }));
                        }
                        if ui.button("Cancel").clicked() {
                            done = Some(Box::new(|p, _, _, _| {
                                if let Prompt::Certificate { reply, .. } = p {
                                    let _ = reply.send(TrustDecision::Reject);
                                }
                            }));
                        }
                    });
                }
                Prompt::Overwrite { download, source, target, .. } => {
                    ui.heading(format!("{}  Target file already exists", ic::COPY));
                    ui.add_space(4.0);
                    let info = |ui: &mut egui::Ui, title: &str, f: &crate::backend::FileInfo| {
                        ui.strong(title);
                        ui.add(egui::Label::new(RichText::new(&f.path).monospace().size(11.5)).truncate());
                        ui.weak(format!(
                            "{}   {}",
                            f.size.map(human_size).unwrap_or_default(),
                            f.modified.map(|m| m.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
                        ));
                    };
                    info(ui, if *download { "Source file (server):" } else { "Source file (local):" }, source);
                    ui.add_space(4.0);
                    info(ui, "Target file:", target);
                    ui.add_space(6.0);
                    for a in OverwriteAction::ALL.iter().skip(1) {
                        ui.radio_value(&mut pu.action, *a, a.label());
                    }
                    if pu.action == OverwriteAction::Rename {
                        ui.horizontal(|ui| {
                            ui.label("New name (empty = automatic):");
                            ui.text_edit_singleline(&mut pu.text).edit_menu();
                        });
                    }
                    ui.checkbox(&mut pu.apply_all, "Always use this action (for the rest of this queue)");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            done = Some(Box::new(|p, apply_all, action, text: String| {
                                if let Prompt::Overwrite { reply, .. } = p {
                                    let _ = reply.send(OverwriteReply {
                                        action,
                                        apply_to_all: apply_all,
                                        new_name: if text.trim().is_empty() { None } else { Some(text) },
                                    });
                                }
                            }));
                        }
                        if ui.button("Skip").clicked() {
                            done = Some(Box::new(|p, _, _, _| {
                                if let Prompt::Overwrite { reply, .. } = p {
                                    let _ = reply.send(OverwriteReply { action: OverwriteAction::Skip, apply_to_all: false, new_name: None });
                                }
                            }));
                        }
                    });
                }
                Prompt::Password { site_name, message, .. } => {
                    ui.heading(format!("{}  Authentication required", ic::KEY));
                    ui.label(format!("{site_name}: {message}"));
                    let r = ui.add(egui::TextEdit::singleline(&mut pu.text).password(true).desired_width(f32::INFINITY)).password_menu();
                    if !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            done = Some(Box::new(|p, _, _, text| {
                                if let Prompt::Password { reply, .. } = p {
                                    let _ = reply.send(Some(text));
                                }
                            }));
                        }
                        if ui.button("Cancel").clicked() {
                            done = Some(Box::new(|p, _, _, _| {
                                if let Prompt::Password { reply, .. } = p {
                                    let _ = reply.send(None);
                                }
                            }));
                        }
                    });
                }
            }
        });
        match done {
            Some(f) => {
                let PromptUi { prompt, apply_all, action, text } = pu;
                f(prompt, apply_all, action, text);
            }
            None => self.prompt = Some(pu),
        }
    }

    fn search_window(&mut self, ctx: &egui::Context) {
        let Some(mut s) = self.search.take() else { return };
        let mut open = true;
        let mut start = false;
        let mut download: Option<Vec<crate::remote::TreeItem>> = None;
        let mut goto: Option<String> = None;
        egui::Window::new(format!("{}  Search remote files", ic::MAGNIFYING_GLASS))
            .open(&mut open)
            .default_size([640.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Search in:");
                    ui.add(egui::TextEdit::singleline(&mut s.root).desired_width(200.0)).edit_menu();
                    ui.label("Name:");
                    let r = ui.add(egui::TextEdit::singleline(&mut s.pattern).hint_text("*.txt").desired_width(140.0)).edit_menu();
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.add_enabled(!s.running, egui::Button::new("Search")).clicked() || enter && !s.running {
                        start = true;
                    }
                    if s.running {
                        ui.spinner();
                    }
                });
                ui.weak(format!("{} result(s)", s.results.len()));
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 36.0).show(ui, |ui| {
                    for (i, r) in s.results.iter().enumerate() {
                        let icon = if r.is_dir { ic::FOLDER } else { ic::FILE };
                        let resp = ui.selectable_label(s.selected == Some(i), format!("{icon}  {}   {}", r.remote, if r.is_dir { String::new() } else { human_size(r.size) }));
                        if resp.clicked() {
                            s.selected = Some(i);
                        }
                        if resp.double_clicked() {
                            goto = Some(if r.is_dir { r.remote.clone() } else { rparent(&r.remote) });
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.add_enabled(s.selected.is_some(), egui::Button::new(format!("{}  Download selected", ic::DOWNLOAD_SIMPLE))).clicked() {
                        download = s.selected.map(|i| vec![s.results[i].clone()]);
                    }
                    if ui.add_enabled(!s.results.is_empty(), egui::Button::new(format!("{}  Download all files", ic::DOWNLOAD_SIMPLE))).clicked() {
                        download = Some(s.results.iter().filter(|r| !r.is_dir).cloned().collect());
                    }
                    if ui.add_enabled(s.selected.is_some(), egui::Button::new(format!("{}  Go to folder", ic::FOLDER_OPEN))).clicked() {
                        goto = s.selected.map(|i| rparent(&s.results[i].remote));
                    }
                });
            });
        let Some(idx) = self.tab_index(s.tab) else { return };
        if start {
            s.results.clear();
            s.selected = None;
            s.running = true;
            if let Some(sess) = &self.tabs[idx].session {
                sess.send(SessionCmd::Find { root: s.root.clone(), pattern: s.pattern.clone() });
            }
        }
        if let Some(items) = download {
            let local_dir = PathBuf::from(&self.tabs[idx].local.path);
            if let Some(site) = self.tabs[idx].site.clone() {
                for it in items.into_iter().filter(|i| !i.is_dir) {
                    self.queue.add(NewTransfer {
                        dir: Direction::Download,
                        kind: Kind::File,
                        local: local_dir.join(rname(&it.remote)),
                        remote: it.remote,
                        size: it.size,
                        site: site.clone(),
                        after: After::Nothing,
                        forced: None,
                        remote_mtime: it.modified,
                        sync: None,
                    });
                }
            }
        }
        if let Some(p) = goto {
            self.navigate_remote(idx, p, true, false);
        }
        if open {
            self.search = Some(s);
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() || self.prompt.is_some() {
            return;
        }
        let (ctrl_s, ctrl_t, ctrl_w, f5) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::S),
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::T),
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::W),
                i.consume_key(egui::Modifiers::NONE, egui::Key::F5),
            )
        });
        if ctrl_s {
            self.open_site_manager();
        }
        if ctrl_t {
            let dir = self.tabs[self.active].local.path.clone();
            self.new_tab(dir);
        }
        if ctrl_w {
            self.close_tab(self.active);
        }
        let idx = self.active;
        let side = self.tabs[idx].focus;
        if f5 {
            match side {
                Side::Local => self.refresh_local(idx),
                Side::Remote => self.refresh_remote(idx),
            }
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (del, f2, back, sel_all) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::Delete),
                i.consume_key(egui::Modifiers::NONE, egui::Key::F2),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace),
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::A),
            )
        });
        let pane = match side {
            Side::Local => &mut self.tabs[idx].local,
            Side::Remote => &mut self.tabs[idx].remote,
        };
        if sel_all {
            pane.select_all();
        }
        let names = pane.selected_names();
        let mut actions = Vec::new();
        if del && !names.is_empty() {
            actions.push(PaneAction::Delete(names.clone()));
        }
        if f2 && names.len() == 1 {
            actions.push(PaneAction::Rename(names[0].clone()));
        }
        if back {
            actions.push(PaneAction::Up);
        }
        self.handle_pane_actions(idx, side, actions);
    }

    fn site_manager_window(&mut self, ctx: &egui::Context) {
        let Some(mut sm) = self.site_manager.take() else { return };
        let action = sm.show(ctx, &mut self.sites, &self.settings.exclusions);
        match action {
            SiteManagerAction::None => self.site_manager = Some(sm),
            SiteManagerAction::Close => {}
            SiteManagerAction::Connect(site, password, new_tab) => self.connect_site(*site, password, new_tab),
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.settings_draft.take() else { return };
        match settings_view::show(ctx, &mut draft) {
            settings_view::Outcome::Open => self.settings_draft = Some(draft),
            settings_view::Outcome::Cancel => {}
            settings_view::Outcome::Save => {
                keep_runtime_fields(&mut draft, &self.settings);
                let old_exclusions = self.settings.exclusions.clone();
                if draft.proxy_password != self.settings.proxy_password {
                    draft.store_proxy_password();
                }
                self.settings = draft;
                for t in &mut self.tabs {
                    t.local.show_hidden = self.settings.show_hidden_local;
                    t.remote.show_hidden = self.settings.show_hidden_remote;
                    t.remote.mark_dirty();
                }
                for i in 0..self.tabs.len() {
                    self.refresh_local(i);
                }
                self.apply_limits();
                self.save_settings();
                let (added, removed) = crate::exclude::diff(&old_exclusions, &self.settings.exclusions);
                if (!added.is_empty() || !removed.is_empty()) && !self.sites.sites.is_empty() {
                    self.dialog = Some(Dialog::ExclusionChange { added, removed, old: old_exclusions, choice: ExclusionScope::AllSites, selected: HashSet::new() });
                }
            }
        }
    }
}

fn protocol_icon(p: Protocol) -> &'static str {
    match p {
        Protocol::Ftp => ic::GLOBE,
        Protocol::Sftp => ic::LOCK,
        Protocol::S3 => ic::DATABASE,
    }
}

impl eframe::App for SwApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        crate::ui::edit_menu::inject_pending(ctx, raw_input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // theme
        let palette = match self.settings.theme {
            ThemeChoice::Dark => theme::Palette::Dark,
            ThemeChoice::Light => theme::Palette::Light,
            ThemeChoice::Southwest => theme::Palette::Southwest,
            ThemeChoice::System => match ctx.system_theme() {
                Some(egui::Theme::Light) => theme::Palette::Light,
                _ => theme::Palette::Dark,
            },
        };
        if self.applied_theme != Some((palette, self.settings.ui_scale)) {
            theme::apply(ctx, palette, self.settings.ui_scale);
            self.applied_theme = Some((palette, self.settings.ui_scale));
        }
        self.process_sessions();
        self.process_completed();
        self.finish_local_copies();
        self.finish_upload_scans();
        self.poll_sync_scan();
        if os_drop::hovering(ctx) {
            // No mouse moves reach the window during the drag; keep the drop hint following it.
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        self.check_queue_passwords();
        // Only scans still feeding the queue count. One stopped by "Cancel all" (from the menu or
        // the queue panel) adds nothing more, and its walk on the server is told to stop.
        let epoch = self.queue.cancel_epoch;
        let mut scanning = false;
        for r in self.tabs.iter().flat_map(|t| t.trees.values()) {
            if r.live(epoch) {
                scanning = true;
            } else {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.queue.scanning = scanning;
        self.queue.pump(&self.be, &self.settings);
        self.autosave_queue(ctx);
        // keep repainting while things are moving
        let busy = !self.queue.active.is_empty() || self.tabs.iter().any(|t| t.busy || t.state == ConnState::Connecting || t.refresh_remote_at.is_some() || t.refresh_local_at.is_some());
        if busy || !self.edits.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if self.notice.as_ref().is_some_and(|n| n.2.elapsed().as_secs() < 9) {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::top("toolbar").frame(egui::Frame::side_top_panel(&ctx.global_style()).inner_margin(egui::Margin::symmetric(8, 6))).show(ui, |ui| self.toolbar(ui));
        self.poll_update(&ctx);
        if self.update_available.is_some() {
            egui::Panel::top("update").frame(egui::Frame::side_top_panel(&ctx.global_style()).inner_margin(egui::Margin::symmetric(8, 4))).show(ui, |ui| self.update_bar(ui));
        }
        egui::Panel::top("tabs").frame(egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 8, top: 4, bottom: 0 }).fill(ctx.global_style().visuals.panel_fill)).show(ui, |ui| self.tab_strip(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.settings.show_queue {
            egui::Panel::bottom("queue").resizable(true).default_size(230.0).min_size(90.0).show(ui, |ui| self.bottom_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| self.panes(ui));

        if ctx.input(|i| i.viewport().close_requested()) && self.queue.scanning && !self.quit_confirmed {
            // Quitting mid-scan would leave the rest of the folder silently missing: ask first.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::ConfirmQuit);
        }
        self.site_manager_window(&ctx);
        self.settings_window(&ctx);
        self.search_window(&ctx);
        self.sync_window(&ctx);
        self.dialogs(&ctx);
        self.prompts(&ctx);
        self.shortcuts(&ctx);
        if let Some(s) = &mut self.autoshot {
            s.tick(&ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        // Save before cancelling, which would otherwise mark everything as cancelled.
        self.save_queue();
        // Two-way records are written at most once a second while a run goes on.
        for run in self.sync_runs.values().filter(|r| r.dirty) {
            if let Err(e) = crate::sync::save_record(&run.record_path, &run.record) {
                log::warn!("Could not save the sync record: {e:#}");
            }
        }
        self.queue.cancel_all();
        let pool = self.queue.pool.clone();
        let _ = self._rt.block_on(async move {
            tokio::time::timeout(std::time::Duration::from_secs(2), pool.close_all()).await
        });
        let _ = std::fs::remove_dir_all(&self.temp_root);
    }
}

/// The transfers that upload `paths` (files and whole folders) into `remote_dir`.
/// Folders are walked with `ex` (the roots in `paths` always go).
fn upload_transfers(paths: &[PathBuf], remote_dir: &str, site: &Arc<ConnectParams>, show_hidden: bool, ex: &Exclusions) -> Vec<NewTransfer> {
    let upload = |kind, local, remote, size| NewTransfer {
        dir: Direction::Upload,
        kind,
        local,
        remote,
        size,
        site: site.clone(),
        after: After::Nothing,
        forced: None,
        remote_mtime: None,
        sync: None,
    };
    let mut out = Vec::new();
    for p in paths {
        let Ok(meta) = std::fs::metadata(p) else { continue };
        if meta.is_dir() {
            for item in local::walk(p, show_hidden, ex) {
                out.push(upload(if item.is_dir { Kind::Mkdir } else { Kind::File }, item.path, rjoin(remote_dir, &item.rel), item.size));
            }
        } else {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            out.push(upload(Kind::File, p.clone(), rjoin(remote_dir, &name), meta.len()));
        }
    }
    out
}

/// The local and remote paths of a sync op: `rel` joined under the local root one segment at
/// a time, `remote_rel` under the remote root.
fn op_paths(local_root: &Path, remote_root: &str, op: &Op) -> (PathBuf, String) {
    let mut local = local_root.to_path_buf();
    for part in op.rel.split('/').filter(|p| !p.is_empty()) {
        local.push(part);
    }
    (local, rjoin(remote_root, &op.remote_rel))
}

/// Nothing for the preview to show: no work, and no conflicts, assumed-identical or
/// can't-sync items for the user to see first.
fn already_in_sync(plan: &crate::sync::Plan, local: &crate::sync::Tree, remote: &crate::sync::Tree) -> bool {
    use crate::sync::Action;
    crate::sync::ops(plan, local, remote).is_empty()
        && !plan.items.iter().any(|i| matches!(i.action, Action::Conflict | Action::AssumedIdentical | Action::CantSync(_)))
}

/// The queue side and item kind of a sync op: server-side changes are uploads, local ones
/// downloads.
fn op_side(kind: &OpKind) -> (Direction, Kind) {
    match *kind {
        OpKind::Upload => (Direction::Upload, Kind::File),
        OpKind::Download => (Direction::Download, Kind::File),
        OpKind::MkdirRemote => (Direction::Upload, Kind::Mkdir),
        OpKind::MkdirLocal => (Direction::Download, Kind::Mkdir),
        OpKind::DeleteRemote { dir } => (Direction::Upload, Kind::Delete { dir }),
        OpKind::DeleteLocal { dir } => (Direction::Download, Kind::Delete { dir }),
    }
}

/// Updates a two-way record for one finished op. `target` is the state of the side the
/// transfer wrote. Failed or skipped items change nothing. Returns whether it changed.
/// How often at most a running two-way sync rewrites its record.
const RECORD_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a run's record should be written now: it changed, and the run has finished (nothing
/// pending, or it is being dropped) or the last write was long enough ago.
fn record_save_due(dirty: bool, finished: bool, last_save: Instant, now: Instant) -> bool {
    dirty && (finished || now.duration_since(last_save) >= RECORD_SAVE_EVERY)
}

/// Settings the program changes by itself, which a Settings window opened earlier must not undo.
fn keep_runtime_fields(draft: &mut Settings, current: &Settings) {
    draft.recent = current.recent.clone();
    draft.last_update_check = current.last_update_check;
    draft.skipped_version = current.skipped_version.clone();
    draft.update_seen = current.update_seen.clone();
}

fn update_bar_text(latest: &str, current: &str) -> String {
    format!("SWftp {latest} is available (you have {current}).")
}

/// Whether a two-way run on the folder pair whose record is `path` still has work queued.
fn pair_running(runs: &HashMap<u64, SyncRun>, path: &std::path::Path) -> bool {
    runs.values().any(|r| r.record_path == path && !r.ops_by_transfer.is_empty())
}

fn record_completed(record: &mut Record, op: &Op, ok: bool, target: Option<crate::sync::FileState>) -> bool {
    if !ok {
        return false;
    }
    match op.kind {
        OpKind::Upload => record.done(&op.rel, op.source, target),
        OpKind::Download => record.done(&op.rel, target, op.source),
        OpKind::MkdirRemote | OpKind::MkdirLocal => record.done_dir(&op.rel),
        OpKind::DeleteRemote { .. } | OpKind::DeleteLocal { .. } => record.done(&op.rel, None, None),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{Expect, FileState};

    #[test]
    fn global_change_outcome_maps_choices() {
        let id = Uuid::new_v4();
        let sel: HashSet<Uuid> = [id].into_iter().collect();
        assert_eq!(global_change_outcome(ExclusionScope::AllSites, &sel), Some(None));
        assert_eq!(global_change_outcome(ExclusionScope::Selected, &sel), Some(Some(sel.clone())));
        assert_eq!(global_change_outcome(ExclusionScope::NewOnly, &sel), None);
    }

    fn op(kind: OpKind, rel: &str, remote_rel: &str, source: Option<FileState>) -> Op {
        Op { kind, rel: rel.into(), remote_rel: remote_rel.into(), size: source.map_or(0, |s| s.size), source, expect: Expect::Absent }
    }

    fn st(size: u64, mtime: i64) -> FileState {
        FileState { size, mtime: Some(mtime), precision: crate::sync::TimePrecision::Seconds }
    }

    #[test]
    fn saving_settings_keeps_what_changed_while_the_window_was_open() {
        let mut current = Settings::default();
        let mut draft = current.clone();
        draft.check_updates = false;
        // While Settings was open: an automatic check ran and the user skipped a version.
        current.last_update_check = 1_000;
        current.skipped_version = "0.5.0".into();
        current.update_seen = "0.6.0".into();
        current.recent.push(RecentConnection { protocol: Protocol::Ftp, host: "h".into(), port: 21, user: "u".into() });
        keep_runtime_fields(&mut draft, &current);
        assert_eq!(draft.last_update_check, 1_000);
        assert_eq!(draft.skipped_version, "0.5.0");
        assert_eq!(draft.update_seen, "0.6.0");
        assert_eq!(draft.recent.len(), 1);
        assert!(!draft.check_updates, "the user's own change stays");
    }
    #[test]
    fn update_bar_text_names_both_versions() {
        assert_eq!(update_bar_text("0.5.0", "0.4.0"), "SWftp 0.5.0 is available (you have 0.4.0).");
    }
    #[test]
    fn a_pair_with_a_run_still_queued_is_running() {
        let run = |path: &str, pending: bool| SyncRun {
            record_path: PathBuf::from(path),
            record: Record::default(),
            ops_by_transfer: if pending { [(1, op(OpKind::MkdirRemote, "d", "d", None))].into_iter().collect() } else { HashMap::new() },
            save_failed: false,
            dirty: false,
            last_save: Instant::now(),
        };
        let runs: HashMap<u64, SyncRun> = [(1, run("a.json", true)), (2, run("b.json", false))].into_iter().collect();
        assert!(pair_running(&runs, std::path::Path::new("a.json")));
        assert!(!pair_running(&runs, std::path::Path::new("b.json")));
        assert!(!pair_running(&runs, std::path::Path::new("c.json")));
    }
    #[test]
    fn record_saves_are_throttled_but_never_lost_at_the_end() {
        let t0 = Instant::now();
        let soon = t0 + std::time::Duration::from_millis(300);
        let later = t0 + RECORD_SAVE_EVERY;
        assert!(!record_save_due(false, true, t0, later), "nothing changed");
        assert!(!record_save_due(true, false, t0, soon), "saved too recently");
        assert!(record_save_due(true, false, t0, later));
        assert!(record_save_due(true, true, t0, soon), "the run finished");
    }

    #[test]
    fn op_paths_join_rel() {
        let o = op(OpKind::Upload, "a/b.txt", "a/B.txt", None);
        let (l, r) = op_paths(Path::new("C:/l"), "/r", &o);
        assert_eq!(l, Path::new("C:/l").join("a").join("b.txt"));
        assert_eq!(r, "/r/a/B.txt");
        let (_, r) = op_paths(Path::new("C:/l"), "/", &o);
        assert_eq!(r, "/a/B.txt");
    }

    #[test]
    fn op_sides_map_kinds() {
        assert_eq!(op_side(&OpKind::Upload), (Direction::Upload, Kind::File));
        assert_eq!(op_side(&OpKind::Download), (Direction::Download, Kind::File));
        assert_eq!(op_side(&OpKind::MkdirRemote), (Direction::Upload, Kind::Mkdir));
        assert_eq!(op_side(&OpKind::MkdirLocal), (Direction::Download, Kind::Mkdir));
        assert_eq!(op_side(&OpKind::DeleteRemote { dir: true }), (Direction::Upload, Kind::Delete { dir: true }));
        assert_eq!(op_side(&OpKind::DeleteLocal { dir: false }), (Direction::Download, Kind::Delete { dir: false }));
    }

    #[test]
    fn record_done_upload_and_download() {
        let mut r = Record::default();
        assert!(record_completed(&mut r, &op(OpKind::Upload, "a.txt", "A.txt", Some(st(1, 10))), true, Some(st(1, 11))));
        assert_eq!(r.files["a.txt"], (st(1, 10), st(1, 11)));
        assert!(record_completed(&mut r, &op(OpKind::Download, "b.txt", "b.txt", Some(st(2, 20))), true, Some(st(2, 21))));
        assert_eq!(r.files["b.txt"], (st(2, 21), st(2, 20)));
    }

    #[test]
    fn record_done_mkdir_and_delete() {
        let mut r = Record::default();
        r.files.insert("d/x".into(), (st(1, 1), st(1, 1)));
        assert!(record_completed(&mut r, &op(OpKind::MkdirLocal, "e", "e", None), true, None));
        assert!(r.dirs.contains("e"));
        assert!(record_completed(&mut r, &op(OpKind::DeleteRemote { dir: false }, "d/x", "d/x", None), true, None));
        assert!(r.files.is_empty());
        r.dirs.insert("d".into());
        assert!(record_completed(&mut r, &op(OpKind::DeleteLocal { dir: true }, "d", "d", None), true, None));
        assert!(!r.dirs.contains("d"));
    }

    fn item(action: crate::sync::Action) -> crate::sync::PlanItem {
        let s = Some(st(5, 5));
        crate::sync::PlanItem { rel: "a".into(), remote_rel: "a".into(), action, is_dir: false, local: s, remote: s, checked: true, choice: Default::default() }
    }

    #[test]
    fn in_sync_only_when_nothing_to_show() {
        use crate::sync::{Action, CantSync, Plan, Tree};
        let t = Tree::new();
        let only = |a| Plan { items: vec![item(a)], ..Plan::default() };
        let unchanged = Plan { unchanged: vec!["a".into()], ..Plan::default() };
        assert!(already_in_sync(&unchanged, &t, &t));
        assert!(!already_in_sync(&only(Action::AssumedIdentical), &t, &t));
        assert!(!already_in_sync(&only(Action::CantSync(CantSync::TypeClash)), &t, &t));
        assert!(!already_in_sync(&only(Action::Conflict), &t, &t));
        assert!(!already_in_sync(&only(Action::Upload), &t, &t));
    }

    #[test]
    fn record_unchanged_when_not_ok() {
        let mut r = Record::default();
        r.files.insert("a.txt".into(), (st(1, 1), st(1, 1)));
        let before = r.clone();
        assert!(!record_completed(&mut r, &op(OpKind::Upload, "a.txt", "a.txt", Some(st(5, 5))), false, None));
        assert!(!record_completed(&mut r, &op(OpKind::DeleteLocal { dir: false }, "a.txt", "a.txt", None), false, None));
        assert_eq!(r, before);
    }
}
