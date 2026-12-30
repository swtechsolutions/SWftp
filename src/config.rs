//! Persistent configuration: saved sites (Site Manager), application settings and
//! trusted host keys / certificates. Passwords are kept in the OS credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{FtpEncryption, FtpMode, LogonType, Protocol};

const KEYRING_SERVICE: &str = "SWftp";
/// Keyring service used before the app was renamed from SkyFTP; read once and migrated.
const LEGACY_KEYRING_SERVICE: &str = "SkyFTP";

pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("SWFTP_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    let dir = config_dir_path();
    migrate_legacy_config(&dir);
    make_private_once(&dir);
    dir
}

/// The first time the config folder is asked for, it's made private along with its contents
/// (see [`make_private`]): files written before 0.5.6 were readable by other users on Unix.
fn make_private_once(dir: &Path) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        if let Err(e) = make_private(dir) {
            log::warn!("Could not make {} private: {e}", dir.display());
        }
    });
}

/// Where [`config_dir`] is, without migrating the old configuration into it (for the crash
/// log, which must be set up before any other config code runs).
pub fn config_dir_path() -> PathBuf {
    if let Some(d) = std::env::var_os("SWFTP_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    directories::ProjectDirs::from("ca", "Southwest Tech Solutions", "SWftp").map(|d| d.config_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from(".swftp"))
}

/// Copy the configuration of the old "SkyFTP" name into the new folder (once, if the new one
/// doesn't exist yet). The old folder is left in place.
fn migrate_legacy_config(new_dir: &Path) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        if new_dir.exists() {
            return;
        }
        let Some(old) = directories::ProjectDirs::from("io", "SkyFTP", "SkyFTP").map(|d| d.config_dir().to_path_buf()) else {
            return;
        };
        let Ok(rd) = std::fs::read_dir(&old) else { return };
        if std::fs::create_dir_all(new_dir).is_err() {
            return;
        }
        for item in rd.flatten() {
            if item.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::copy(item.path(), new_dir.join(item.file_name()));
            }
        }
        log::info!("Migrated configuration from {}", old.display());
    });
}

static LOAD_WARNINGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Problems found while loading configuration files (shown to the user at startup).
pub fn take_load_warnings() -> Vec<String> {
    LOAD_WARNINGS.lock().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default()
}

/// Files that exist but couldn't be read this session: saving them is refused, so a file
/// held by another program (antivirus, backup, OneDrive) is never replaced with defaults.
static UNSAVABLE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
/// Set by the command line: a damaged file is left in place for the app to report and move.
static LEAVE_DAMAGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For the command line: leave damaged configuration files where they are.
pub fn leave_damaged_files() {
    LEAVE_DAMAGED.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn warn_load(text: String) {
    if let Ok(mut w) = LOAD_WARNINGS.lock() {
        w.push(text);
    }
}

fn mark_unsavable(path: &Path) {
    if let Ok(mut u) = UNSAVABLE.lock() {
        u.push(path.to_path_buf());
    }
}

pub(crate) fn load_json<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    load_json_at(&config_dir().join(name), !LEAVE_DAMAGED.load(std::sync::atomic::Ordering::Relaxed))
}

/// Reads `path`. Missing: defaults. Damaged: defaults, and the file is moved aside if
/// `move_damaged` (else left for the app). Unreadable for another reason (after a few quick
/// retries, as another program's hold is usually brief): defaults, and saving it is refused.
pub(crate) fn load_json_at<T: for<'de> Deserialize<'de> + Default>(path: &Path, move_damaged: bool) -> T {
    let mut tries = 0;
    // Read as bytes: text that isn't UTF-8 (UTF-16 from PowerShell 5) is damaged, not locked.
    let bytes = loop {
        match std::fs::read(path) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
            Err(e) if tries < 3 => {
                tries += 1;
                log::warn!("Could not read {}: {e}; trying again", path.display());
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Err(e) => {
                log::warn!("Could not read {}: {e}", path.display());
                mark_unsavable(path);
                warn_load(format!(
                    "{} could not be read ({e}).\nIt was left as it is, and changes to it won't be saved until SWftp is restarted.",
                    path.display()
                ));
                return T::default();
            }
        }
    };
    // Editors such as Notepad / PowerShell may prepend a UTF-8 byte-order mark.
    serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).unwrap_or_else(|e| {
        log::warn!("Could not parse {}: {e}", path.display());
        if !move_damaged {
            mark_unsavable(path);
            warn_load(format!("{} could not be read ({e}); defaults are used.", path.display()));
            return T::default();
        }
        // Move the unreadable file aside under a unique name so it is never overwritten
        // by the next save, and tell the user where it went.
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let backup = path.with_extension(format!("json.broken-{stamp}"));
        if std::fs::rename(path, &backup).is_ok() {
            warn_load(format!("{} could not be read ({e}).\nIt was moved to {} and defaults are used.", path.display(), backup.display()));
        } else {
            mark_unsavable(path);
            warn_load(format!("{} could not be read ({e}); defaults are used.", path.display()));
        }
        T::default()
    })
}

pub(crate) fn save_json<T: Serialize + ?Sized>(name: &str, value: &T) -> Result<()> {
    let dir = config_dir();
    private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    save_json_at(&dir.join(name), value)
}

/// Keeps saves that finish out of order from going back in time: each save takes a ticket
/// when its snapshot is made, and one older than the last written is dropped.
#[derive(Default)]
pub(crate) struct OrderedWriter {
    next: std::sync::atomic::AtomicU64,
    last: crate::util::Mutex<u64>,
}

impl OrderedWriter {
    pub(crate) fn ticket(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Runs `f` unless a newer save has already been written.
    pub(crate) fn write(&self, ticket: u64, f: impl FnOnce() -> Result<()>) -> Result<()> {
        let mut last = self.last.lock();
        if ticket < *last {
            return Ok(());
        }
        f()?;
        *last = ticket;
        Ok(())
    }

    /// A save has been started that is not known to be written (still running, failed, or
    /// dropped as late).
    pub(crate) fn pending(&self) -> bool {
        *self.last.lock() < self.next.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Saves bytes already made (compact JSON) to a file in the config folder.
pub(crate) fn save_bytes(name: &str, bytes: &[u8]) -> Result<()> {
    let dir = config_dir();
    private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(name);
    if UNSAVABLE.lock().is_ok_and(|u| u.iter().any(|p| p == &path)) {
        anyhow::bail!("{} could not be read when SWftp started, so it is not saved over", path.display());
    }
    write_atomic(&path, bytes).with_context(|| format!("saving {}", path.display()))
}

pub(crate) fn save_json_at<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    if UNSAVABLE.lock().is_ok_and(|u| u.iter().any(|p| p == path)) {
        anyhow::bail!("{} could not be read when SWftp started, so it is not saved over", path.display());
    }
    write_atomic(path, serde_json::to_string_pretty(value)?.as_bytes()).with_context(|| format!("saving {}", path.display()))
}

/// Creates `dir` if needed and, on Unix, makes it readable only by this user (0700). It holds
/// saved sites, passwords that couldn't go in the system's password store, logs and edited
/// files, none of which other users of the computer should see. Elsewhere it only creates it.
///
/// Only creating it can fail: a drive without Unix permissions (or a folder owned by someone
/// else) can't be made private, and saving must still work there.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            log::warn!("Could not make {} private: {e}", dir.display());
        }
    }
    Ok(())
}

/// [`private_dir`] for `dir` and, on Unix, every folder (0700) and file (0600) inside it, for
/// files written by versions that didn't make them private. Links aren't followed.
pub fn make_private(dir: &Path) -> std::io::Result<()> {
    private_dir(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d)?.flatten() {
                let Ok(t) = e.file_type() else { continue };
                let mode = if t.is_dir() {
                    stack.push(e.path());
                    0o700
                } else if t.is_file() {
                    0o600
                } else {
                    continue;
                };
                let _ = std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(mode));
            }
        }
    }
    Ok(())
}

/// Where View/Edit puts downloaded files: the user's own temp folder on Windows, and on other
/// systems the user's cache folder (made private with [`private_dir`] before use), never the
/// shared /tmp where other users could read or swap them.
pub fn edit_temp_root() -> PathBuf {
    if cfg!(windows) {
        return std::env::temp_dir().join("swftp-edit");
    }
    directories::ProjectDirs::from("ca", "Southwest Tech Solutions", "SWftp")
        .map(|d| d.cache_dir().join("edit"))
        .unwrap_or_else(|| config_dir_path().join("edit"))
}

/// Writes `bytes` to a temporary file beside `path`, flushes it to disk, then renames it over
/// `path`: a crash or power cut leaves either the old file or the new one, never a torn one.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::File::create(&tmp)?;
    // Readable only by this user on Unix (the file may hold passwords); a leftover temporary
    // file keeps its old mode when reopened, so it's set either way.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Best effort, like private_dir: a drive without Unix permissions still saves.
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

// ---------------------------------------------------------------- sites

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Bookmark {
    pub name: String,
    pub local: String,
    pub remote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Site {
    pub id: Uuid,
    pub name: String,
    /// Folder in the site manager tree ("" = top level). Nested with '/'.
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub logon: LogonType,
    pub user: String,
    /// Only used when the OS keyring is unavailable (or for imported sites until saved).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_password: Option<String>,
    // FTP
    pub encryption: FtpEncryption,
    pub ftp_mode: FtpMode,
    pub accept_invalid_certs: bool,
    // SFTP
    pub key_file: String,
    // S3
    pub s3_region: String,
    pub s3_endpoint: String,
    pub s3_bucket: String,
    pub s3_path_style: bool,
    // General
    pub local_dir: String,
    pub remote_dir: String,
    pub sync_browsing: bool,
    pub max_connections: u32,
    pub comments: String,
    pub bookmarks: Vec<Bookmark>,
    pub color: Option<[u8; 3]>,
    /// Connect directly even when a proxy is configured in Settings.
    pub bypass_proxy: bool,
    /// FTP file name encoding (an `encoding_rs` label such as "windows-1252"); "" = UTF-8.
    pub charset: String,
    /// This site's own exclusion list. `None` = never set (uses the global list until it is
    /// adopted as the site's copy); `Some(vec![])` = deliberately empty.
    pub exclusions: Option<Vec<String>>,
    /// Saved folder-sync jobs for this site.
    pub sync_jobs: Vec<SyncJob>,
}

/// A saved folder sync: a local folder, a remote folder and how to sync them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SyncJob {
    pub name: String,
    pub local: String,
    pub remote: String,
    pub options: crate::sync::SyncOptions,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: "New site".into(),
            folder: String::new(),
            protocol: Protocol::Ftp,
            host: String::new(),
            port: 0,
            logon: LogonType::Normal,
            user: String::new(),
            fallback_password: None,
            encryption: FtpEncryption::ExplicitIfAvailable,
            ftp_mode: FtpMode::Passive,
            accept_invalid_certs: false,
            key_file: String::new(),
            s3_region: "us-east-1".into(),
            s3_endpoint: String::new(),
            s3_bucket: String::new(),
            s3_path_style: false,
            local_dir: String::new(),
            remote_dir: String::new(),
            sync_browsing: false,
            max_connections: 0,
            comments: String::new(),
            bookmarks: Vec::new(),
            color: None,
            bypass_proxy: false,
            charset: String::new(),
            exclusions: None,
            sync_jobs: Vec::new(),
        }
    }
}

impl Site {
    /// The exclusions that apply to this site: its own list, or `global` if it has none yet.
    pub fn exclusions_or(&self, global: &[String]) -> crate::exclude::Exclusions {
        crate::exclude::Exclusions::new(self.exclusions.as_deref().unwrap_or(global))
    }

    /// Where a two-way sync record's files live: the host (FTP and SFTP), or the endpoint with
    /// its port and the bucket (S3), ignoring case, scheme and a trailing `/`. A record made
    /// with another server isn't trusted, so pointing a site elsewhere never turns "missing on
    /// the new server" into "deleted on the server". User, protocol, keys and region are left
    /// out, and so is the port for FTP and SFTP: changing those still reaches the same files.
    /// An S3 port given in the Port box counts (two S3 servers on one machine differ only by
    /// port); the default 443 adds nothing, so records made before this still match.
    pub fn endpoint(&self) -> String {
        let norm = |s: &str| {
            let s = s.trim().to_lowercase();
            let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(&s);
            s.trim_end_matches('/').to_string()
        };
        match self.protocol {
            Protocol::Ftp | Protocol::Sftp => norm(&self.host),
            Protocol::S3 => format!("s3://{}/{}", norm(&self.s3_url()), self.s3_bucket.trim()),
        }
    }

    /// The S3 endpoint URL connections use: the endpoint (or host), with `https://` when no
    /// scheme is given and the Port box's port when the address has none (443 adds nothing).
    /// Empty for Amazon's own endpoint.
    pub fn s3_url(&self) -> String {
        let endpoint = if self.s3_endpoint.trim().is_empty() { self.host.trim() } else { self.s3_endpoint.trim() };
        if endpoint.is_empty() {
            return String::new();
        }
        let url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") { endpoint.to_string() } else { format!("https://{endpoint}") };
        let authority = url.trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or("");
        // "host:port" or "[v6]:port" (a bare "[v6]" has colons but no port)
        let has_port = authority.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
        if self.port != 0 && self.port != 443 && !has_port { format!("{url}:{}", self.port) } else { url }
    }

    pub fn effective_port(&self) -> u16 {
        if self.port == 0 { self.protocol.default_port(self.encryption) } else { self.port }
    }

    pub fn display_host(&self) -> String {
        match self.protocol {
            Protocol::S3 if self.host.is_empty() && self.s3_endpoint.is_empty() => {
                format!("s3://{}", self.s3_bucket)
            }
            Protocol::S3 if self.host.is_empty() => self.s3_endpoint.clone(),
            _ => format!("{}://{}", self.protocol.short(), crate::remote::proxy::host_port(&self.host, self.effective_port())),
        }
    }

    /// Read the stored password from the OS keyring (or fallback field).
    pub fn load_password(&self) -> Option<String> {
        let account = self.id.to_string();
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, &account)
            && let Ok(p) = entry.get_password()
        {
            return Some(p);
        }
        // Password saved under the old app name: move it to the new keyring entry.
        if let Ok(old) = keyring::Entry::new(LEGACY_KEYRING_SERVICE, &account)
            && let Ok(p) = old.get_password()
        {
            if keyring::Entry::new(KEYRING_SERVICE, &account).and_then(|e| e.set_password(&p)).is_ok() {
                let _ = old.delete_credential();
            }
            return Some(p);
        }
        self.fallback_password.clone()
    }

    /// Store the password. Returns true if it went into the secure store.
    pub fn store_password(&mut self, password: &str) -> bool {
        if password.is_empty() {
            self.forget_password();
            return true;
        }
        match keyring::Entry::new(KEYRING_SERVICE, &self.id.to_string()).and_then(|e| e.set_password(password)) {
            Ok(()) => {
                self.fallback_password = None;
                true
            }
            Err(e) => {
                log::warn!("OS keyring unavailable ({e}); storing password in config file");
                self.fallback_password = Some(password.to_string());
                false
            }
        }
    }

    pub fn forget_password(&mut self) {
        for service in [KEYRING_SERVICE, LEGACY_KEYRING_SERVICE] {
            if let Ok(entry) = keyring::Entry::new(service, &self.id.to_string()) {
                let _ = entry.delete_credential();
            }
        }
        self.fallback_password = None;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SiteStore {
    pub sites: Vec<Site>,
    /// Folders that exist even when empty.
    #[serde(default)]
    pub folders: Vec<String>,
}

impl SiteStore {
    pub fn load() -> Self {
        load_json("sites.json")
    }
    pub fn save(&self) -> Result<()> {
        save_json("sites.json", self)
    }
    pub fn get(&self, id: Uuid) -> Option<&Site> {
        self.sites.iter().find(|s| s.id == id)
    }

    /// Give every site without its own exclusion list a copy of `global` (sites saved by an
    /// older version, or imported). Returns whether anything changed.
    pub fn adopt_global_exclusions(&mut self, global: &[String]) -> bool {
        let mut changed = false;
        for s in self.sites.iter_mut().filter(|s| s.exclusions.is_none()) {
            s.exclusions = Some(global.to_vec());
            changed = true;
        }
        changed
    }

    /// Apply a change to the global list (`added`, `removed`) to the sites in `only`, or to
    /// every site for `None`. Each site keeps its own extra patterns.
    pub fn apply_exclusion_change(&mut self, only: Option<&HashSet<Uuid>>, added: &[String], removed: &[String]) {
        for s in self.sites.iter_mut().filter(|s| only.is_none_or(|o| o.contains(&s.id))) {
            crate::exclude::apply_diff(s.exclusions.get_or_insert_with(Vec::new), added, removed);
        }
    }
    pub fn all_folders(&self) -> Vec<String> {
        let mut set: Vec<String> = self.folders.clone();
        for s in &self.sites {
            if !s.folder.is_empty() && !set.contains(&s.folder) {
                set.push(s.folder.clone());
            }
        }
        set.sort_by_key(|f| f.to_lowercase());
        set
    }
}

// ---------------------------------------------------------------- settings

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
    /// Southwest Tech Solutions brand colours.
    Southwest,
}

/// Which graphics API draws the window. Changing it takes effect on the next start.
///
/// Read leniently (see the `Deserialize` impl): an unknown value means Automatic, so a typo
/// in settings.json, or a value from a newer version, doesn't reset every other setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum Renderer {
    /// Prefer a hardware GPU on any API; software rendering only as a last resort.
    #[default]
    Auto,
    Direct3D12,
    Vulkan,
    OpenGL,
    /// egui's own OpenGL renderer (glow) instead of wgpu's.
    Glow,
    /// Draw on the CPU (Windows' WARP rasterizer). Slow, but works without a GPU driver.
    Software,
}

impl<'de> Deserialize<'de> for Renderer {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let name = v.as_str().unwrap_or_default();
        Ok(Renderer::ALL.into_iter().find(|r| format!("{r:?}").eq_ignore_ascii_case(name)).unwrap_or_default())
    }
}

impl Renderer {
    pub const ALL: [Renderer; 6] = [Renderer::Auto, Renderer::Direct3D12, Renderer::Vulkan, Renderer::OpenGL, Renderer::Glow, Renderer::Software];

    /// The choices that exist on `os` (a `std::env::consts::OS` value). macOS draws through
    /// Metal (Automatic) or egui's own OpenGL renderer; it has no Direct3D, Vulkan, wgpu OpenGL
    /// or software rasterizer.
    pub fn offered_on(os: &str) -> &'static [Renderer] {
        if os == "macos" { &[Renderer::Auto, Renderer::Glow] } else { &Self::ALL }
    }

    /// The choices Settings shows on this system.
    pub fn offered() -> &'static [Renderer] {
        Self::offered_on(std::env::consts::OS)
    }

    /// This choice on `os`, or Automatic when `os` doesn't have it (say, settings copied
    /// from Windows with Direct3D 12 chosen).
    pub fn for_os(self, os: &str) -> Renderer {
        if Self::offered_on(os).contains(&self) { self } else { Renderer::Auto }
    }

    /// [`Renderer::for_os`] for this system.
    pub fn for_this_os(self) -> Renderer {
        self.for_os(std::env::consts::OS)
    }

    pub fn label(self) -> &'static str {
        match self {
            Renderer::Auto => "Automatic",
            Renderer::Direct3D12 => "Direct3D 12",
            Renderer::Vulkan => "Vulkan",
            Renderer::OpenGL => "OpenGL",
            Renderer::Glow => "OpenGL (glow)",
            Renderer::Software => "Software (CPU)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OverwriteAction {
    #[default]
    Ask,
    Overwrite,
    OverwriteIfNewer,
    OverwriteIfDifferentSize,
    Resume,
    Rename,
    Skip,
}

impl OverwriteAction {
    pub const ALL: [OverwriteAction; 7] = [
        OverwriteAction::Ask,
        OverwriteAction::Overwrite,
        OverwriteAction::OverwriteIfNewer,
        OverwriteAction::OverwriteIfDifferentSize,
        OverwriteAction::Resume,
        OverwriteAction::Rename,
        OverwriteAction::Skip,
    ];
    pub fn label(self) -> &'static str {
        match self {
            OverwriteAction::Ask => "Ask",
            OverwriteAction::Overwrite => "Overwrite",
            OverwriteAction::OverwriteIfNewer => "Overwrite if source newer",
            OverwriteAction::OverwriteIfDifferentSize => "Overwrite if size differs",
            OverwriteAction::Resume => "Resume",
            OverwriteAction::Rename => "Rename (keep both)",
            OverwriteAction::Skip => "Skip",
        }
    }
}

/// Generic proxy for all outgoing connections (FileZilla's "Generic proxy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProxyKind {
    #[default]
    None,
    /// HTTP/1.1 CONNECT tunnel.
    Http,
    Socks4,
    Socks5,
}

impl ProxyKind {
    pub const ALL: [ProxyKind; 4] = [ProxyKind::None, ProxyKind::Http, ProxyKind::Socks4, ProxyKind::Socks5];
    pub fn label(self) -> &'static str {
        match self {
            ProxyKind::None => "None (direct connection)",
            ProxyKind::Http => "HTTP/1.1 using CONNECT",
            ProxyKind::Socks4 => "SOCKS 4",
            ProxyKind::Socks5 => "SOCKS 5",
        }
    }
    pub fn default_port(self) -> u16 {
        match self {
            ProxyKind::Http => 8080,
            _ => 1080,
        }
    }
}

/// FTP transfer type (FileZilla: Transfer â†’ Transfer type).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TransferType {
    /// ASCII for the file types listed in the settings, binary otherwise.
    #[default]
    Auto,
    Ascii,
    Binary,
}

impl TransferType {
    pub const ALL: [TransferType; 3] = [TransferType::Auto, TransferType::Ascii, TransferType::Binary];
    pub fn label(self) -> &'static str {
        match self {
            TransferType::Auto => "Auto (ASCII for text file types)",
            TransferType::Ascii => "ASCII",
            TransferType::Binary => "Binary",
        }
    }
}

/// FileZilla's default list of file types transferred in ASCII mode.
pub const DEFAULT_ASCII_EXTENSIONS: &str = "am asp bat c cfm cgi conf cpp css dhtml diz h hpp htm html in inc java js jsp lua m4 mak md5 nfo nsh nsi php phtml pl pm py pyw rb rhtml rss sh sfv shtml sql sub svg tcl tpl txt vbs xhtml xml xrc";

/// Common FTP file name encodings: (encoding_rs label, description). "" = UTF-8 / automatic.
pub const FTP_CHARSETS: &[(&str, &str)] = &[
    ("", "Auto (UTF-8)"),
    ("windows-1252", "Western European (Windows-1252 / ISO-8859-1)"),
    ("iso-8859-15", "Western European with euro (ISO-8859-15)"),
    ("windows-1250", "Central European (Windows-1250)"),
    ("iso-8859-2", "Central European (ISO-8859-2)"),
    ("windows-1251", "Cyrillic (Windows-1251)"),
    ("koi8-r", "Cyrillic (KOI8-R)"),
    ("windows-1253", "Greek (Windows-1253)"),
    ("windows-1254", "Turkish (Windows-1254)"),
    ("windows-1255", "Hebrew (Windows-1255)"),
    ("windows-1256", "Arabic (Windows-1256)"),
    ("windows-1257", "Baltic (Windows-1257)"),
    ("windows-874", "Thai (Windows-874)"),
    ("shift_jis", "Japanese (Shift_JIS)"),
    ("euc-jp", "Japanese (EUC-JP)"),
    ("gbk", "Chinese Simplified (GBK)"),
    ("gb18030", "Chinese Simplified (GB18030)"),
    ("big5", "Chinese Traditional (Big5)"),
    ("euc-kr", "Korean (EUC-KR)"),
];

pub fn charset_label(name: &str) -> String {
    FTP_CHARSETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, l)| l.to_string()).unwrap_or_else(|| name.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecentConnection {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub ui_scale: f32,
    pub renderer: Renderer,
    pub concurrent_transfers: usize,
    pub retries: u32,
    pub timeout_secs: u64,
    pub keepalive: bool,
    pub default_overwrite_download: OverwriteAction,
    pub default_overwrite_upload: OverwriteAction,
    pub show_hidden_local: bool,
    pub show_hidden_remote: bool,
    pub confirm_delete: bool,
    pub speed_limit_enabled: bool,
    /// KiB/s, 0 = unlimited
    pub speed_limit_down: u64,
    pub speed_limit_up: u64,
    pub dirs_first: bool,
    pub preserve_timestamps: bool,
    pub delete_to_trash: bool,
    pub recent: Vec<RecentConnection>,
    pub last_local_dir: String,
    pub show_log: bool,
    pub show_queue: bool,
    pub show_tree: bool,
    pub external_editor: String,
    pub follow_symlinks: bool,
    /// Global exclusion list: the template every new site starts from (see `crate::exclude`).
    pub exclusions: Vec<String>,
    /// Show excluded files in the lists (dimmed) instead of hiding them.
    pub show_excluded: bool,
    pub remember_quickconnect_password: bool,
    // FTP transfer type
    pub transfer_type: TransferType,
    pub ascii_extensions: String,
    pub ascii_no_extension: bool,
    pub ascii_dotfiles: bool,
    // Proxy
    pub proxy_kind: ProxyKind,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_user: String,
    /// Kept in the OS keyring; loaded into memory by [`Settings::load`], never written here.
    #[serde(skip)]
    pub proxy_password: String,
    /// Only used when the OS keyring is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_password_fallback: Option<String>,
    /// Look for a newer release at startup (at most once a day).
    pub check_updates: bool,
    /// When the last automatic update check ran, in Unix seconds (0 = never).
    pub last_update_check: i64,
    /// A release the user chose to skip: automatic checks don't show it.
    pub skipped_version: String,
    /// The newer release the last successful check found (empty if none): shown at startup.
    pub update_seen: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            ui_scale: 1.0,
            renderer: Renderer::Auto,
            concurrent_transfers: 3,
            retries: 2,
            timeout_secs: 20,
            keepalive: true,
            default_overwrite_download: OverwriteAction::Ask,
            default_overwrite_upload: OverwriteAction::Ask,
            show_hidden_local: false,
            show_hidden_remote: true,
            confirm_delete: true,
            speed_limit_enabled: false,
            speed_limit_down: 0,
            speed_limit_up: 0,
            dirs_first: true,
            preserve_timestamps: true,
            delete_to_trash: true,
            recent: Vec::new(),
            last_local_dir: String::new(),
            show_log: true,
            show_queue: true,
            show_tree: true,
            external_editor: String::new(),
            follow_symlinks: true,
            exclusions: crate::exclude::DEFAULT_GLOBAL.iter().map(|p| p.to_string()).collect(),
            show_excluded: false,
            remember_quickconnect_password: false,
            transfer_type: TransferType::Auto,
            ascii_extensions: DEFAULT_ASCII_EXTENSIONS.into(),
            ascii_no_extension: false,
            ascii_dotfiles: true,
            proxy_kind: ProxyKind::None,
            proxy_host: String::new(),
            proxy_port: 0,
            proxy_user: String::new(),
            proxy_password: String::new(),
            proxy_password_fallback: None,
            check_updates: true,
            last_update_check: 0,
            skipped_version: String::new(),
            update_seen: String::new(),
        }
    }
}

const PROXY_KEYRING_ACCOUNT: &str = "proxy";

impl Settings {
    /// The renderer choice alone, read before the window opens (no keyring access).
    pub fn load_renderer() -> Renderer {
        load_json::<Settings>("settings.json").renderer
    }

    pub fn load() -> Self {
        let mut s: Settings = load_json("settings.json");
        s.proxy_password = keyring::Entry::new(KEYRING_SERVICE, PROXY_KEYRING_ACCOUNT)
            .and_then(|e| e.get_password())
            .ok()
            .or_else(|| s.proxy_password_fallback.clone())
            .unwrap_or_default();
        s
    }

    /// Save the in-memory proxy password to the OS keyring (or the settings file as a
    /// fallback when no keyring is available). Call [`Settings::save`] afterwards.
    pub fn store_proxy_password(&mut self) {
        let entry = keyring::Entry::new(KEYRING_SERVICE, PROXY_KEYRING_ACCOUNT);
        if self.proxy_password.is_empty() {
            if let Ok(e) = entry {
                let _ = e.delete_credential();
            }
            self.proxy_password_fallback = None;
            return;
        }
        match entry.and_then(|e| e.set_password(&self.proxy_password)) {
            Ok(()) => self.proxy_password_fallback = None,
            Err(e) => {
                log::warn!("OS keyring unavailable ({e}); storing proxy password in settings file");
                self.proxy_password_fallback = Some(self.proxy_password.clone());
            }
        }
    }

    /// Should this remote file be transferred in ASCII mode (FTP only)?
    pub fn is_ascii(&self, name: &str) -> bool {
        match self.transfer_type {
            TransferType::Ascii => true,
            TransferType::Binary => false,
            TransferType::Auto => {
                if name.starts_with('.') && !name[1..].contains('.') {
                    return self.ascii_dotfiles;
                }
                match name.rsplit_once('.') {
                    Some((stem, ext)) if !stem.is_empty() => {
                        self.ascii_extensions.split_whitespace().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(ext))
                    }
                    _ => self.ascii_no_extension,
                }
            }
        }
    }
    pub fn save(&self) -> Result<()> {
        save_json("settings.json", self)
    }
    pub fn push_recent(&mut self, r: RecentConnection) {
        self.recent.retain(|x| x != &r);
        self.recent.insert(0, r);
        self.recent.truncate(10);
    }
}

// ---------------------------------------------------------------- trust store

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    Reject,
    AcceptOnce,
    AcceptAlways,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TrustStore {
    /// "host:port" -> "SHA256:..." SSH host key fingerprint
    #[serde(default)]
    pub ssh_hosts: HashMap<String, String>,
    /// "host:port" -> list of trusted SHA-256 certificate fingerprints
    #[serde(default)]
    pub certs: HashMap<String, Vec<String>>,
    /// "host:port" of FTP servers allowed without encryption when they say they don't do TLS
    /// ("Use explicit FTP over TLS if available").
    #[serde(default)]
    pub plain_ftp_ok: HashSet<String>,
    /// "host:port" of FTP servers that have used TLS: never downgraded to plain FTP, since a
    /// sudden "no TLS here" may be someone on the network stripping it.
    #[serde(default)]
    pub ftp_tls_seen: HashSet<String>,
    #[serde(skip)]
    session: HashSet<String>,
}

/// Whether an FTP server that says it doesn't support TLS may be used without encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainFtp {
    /// The user allowed it (for this session or always).
    Allowed,
    /// Not decided yet: ask (the command line refuses).
    Ask,
    /// The server has used TLS before: refused.
    Refuse,
}

pub enum HostKeyStatus {
    Trusted,
    Unknown,
    Changed { old: String },
}

impl TrustStore {
    pub fn load() -> Self {
        load_json("trust.json")
    }
    pub fn save(&self) -> Result<()> {
        save_json("trust.json", self)
    }

    pub fn ssh_status(&self, host: &str, fingerprint: &str) -> HostKeyStatus {
        if self.session.contains(&format!("ssh|{host}|{fingerprint}")) {
            return HostKeyStatus::Trusted;
        }
        match self.ssh_hosts.get(host) {
            Some(fp) if fp == fingerprint => HostKeyStatus::Trusted,
            Some(fp) => HostKeyStatus::Changed { old: fp.clone() },
            None => HostKeyStatus::Unknown,
        }
    }

    pub fn trust_ssh(&mut self, host: &str, fingerprint: &str, always: bool) {
        if always {
            self.ssh_hosts.insert(host.to_string(), fingerprint.to_string());
            let _ = self.save();
        } else {
            self.session.insert(format!("ssh|{host}|{fingerprint}"));
        }
    }

    pub fn cert_trusted(&self, host: &str, fingerprint: &str) -> bool {
        self.session.contains(&format!("tls|{host}|{fingerprint}")) || self.certs.get(host).is_some_and(|v| v.iter().any(|f| f == fingerprint))
    }

    pub fn plain_ftp(&self, host: &str) -> PlainFtp {
        if self.ftp_tls_seen.contains(host) {
            PlainFtp::Refuse
        } else if self.plain_ftp_ok.contains(host) || self.session.contains(&format!("plainftp|{host}")) {
            PlainFtp::Allowed
        } else {
            PlainFtp::Ask
        }
    }

    /// Allows plain FTP for `host`. Returns true when the store changed and should be saved.
    pub fn allow_plain_ftp(&mut self, host: &str, always: bool) -> bool {
        if always {
            self.plain_ftp_ok.insert(host.to_string())
        } else {
            self.session.insert(format!("plainftp|{host}"));
            false
        }
    }

    /// Notes that `host` used TLS. Returns true when the store changed and should be saved.
    pub fn saw_tls(&mut self, host: &str) -> bool {
        self.ftp_tls_seen.insert(host.to_string())
    }

    pub fn trust_cert(&mut self, host: &str, fingerprint: &str, always: bool) {
        if always {
            let v = self.certs.entry(host.to_string()).or_default();
            if !v.iter().any(|f| f == fingerprint) {
                v.push(fingerprint.to_string());
            }
            let _ = self.save();
        } else {
            self.session.insert(format!("tls|{host}|{fingerprint}"));
        }
    }
}

// ---------------------------------------------------------------- FileZilla import

/// Location of FileZilla's site manager file on this platform.
pub fn filezilla_sitemanager_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("FileZilla").join("sitemanager.xml"))
    }
    #[cfg(not(windows))]
    {
        directories::BaseDirs::new().map(|b| b.config_dir().join("filezilla").join("sitemanager.xml"))
    }
}

/// Decode FileZilla's server-path encoding, e.g. "1 0 4 home 3 web" -> "/home/web".
fn decode_fz_path(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.starts_with('/') {
        return s.to_string();
    }
    let mut rest = s;
    let next_token = |rest: &mut &str| -> Option<String> {
        let r = rest.trim_start();
        let end = r.find(' ').unwrap_or(r.len());
        let tok = r[..end].to_string();
        *rest = &r[end..];
        if tok.is_empty() { None } else { Some(tok) }
    };
    let _server_type = next_token(&mut rest);
    let prefix_len: usize = next_token(&mut rest).and_then(|t| t.parse().ok()).unwrap_or(0);
    if prefix_len > 0 {
        rest = rest.trim_start();
        rest = &rest[prefix_len.min(rest.len())..];
    }
    let mut segments = Vec::new();
    while let Some(len_tok) = next_token(&mut rest) {
        let Ok(len) = len_tok.parse::<usize>() else { break };
        let r = rest.strip_prefix(' ').unwrap_or(rest);
        if len > r.len() {
            break;
        }
        segments.push(r[..len].to_string());
        rest = &r[len..];
    }
    format!("/{}", segments.join("/"))
}

/// Parse a FileZilla `sitemanager.xml` into sites.
pub fn import_filezilla(path: &Path) -> Result<Vec<Site>> {
    use base64::Engine;
    use quick_xml::events::Event;
    use quick_xml::reader::Reader;

    let xml = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(true);

    let mut sites = Vec::new();
    let mut folder_stack: Vec<String> = Vec::new();
    let mut in_server = false;
    let mut cur: HashMap<String, String> = HashMap::new();
    let mut cur_tag = String::new();
    let mut pass_base64 = false;
    let mut awaiting_folder_name = false;
    let mut depth_tags: Vec<String> = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                depth_tags.push(name.clone());
                match name.as_str() {
                    "Folder" => {
                        folder_stack.push(String::new());
                        awaiting_folder_name = true;
                    }
                    "Server" => {
                        in_server = true;
                        cur.clear();
                        awaiting_folder_name = false;
                    }
                    _ if in_server => {
                        cur_tag = name.clone();
                        if name == "Pass" {
                            pass_base64 = e.attributes().flatten().any(|a| a.key.as_ref() == "encoding" && a.value.as_ref() == "base64");
                        }
                    }
                    _ => {}
                }
            }
            ev @ (Event::Text(_) | Event::GeneralRef(_)) => {
                let text = match ev {
                    Event::Text(t) => t.xml_content(quick_xml::XmlVersion::Implicit1_0).to_string(),
                    Event::GeneralRef(r) => match &*r {
                        "amp" => "&".into(),
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "quot" => "\"".into(),
                        "apos" => "'".into(),
                        other => other
                            .strip_prefix("#x")
                            .and_then(|h| u32::from_str_radix(h, 16).ok())
                            .or_else(|| other.strip_prefix('#').and_then(|d| d.parse().ok()))
                            .and_then(char::from_u32)
                            .map(String::from)
                            .unwrap_or_default(),
                    },
                    _ => unreachable!(),
                };
                if in_server && !cur_tag.is_empty() {
                    cur.entry(cur_tag.clone()).or_default().push_str(&text);
                } else if awaiting_folder_name
                    && depth_tags.last().map(|s| s.as_str()) == Some("Folder")
                    && let Some(last) = folder_stack.last_mut()
                {
                    last.push_str(text.trim());
                }
            }
            Event::End(e) => {
                let name = e.name().as_ref().to_string();
                depth_tags.pop();
                match name.as_str() {
                    "Folder" => {
                        folder_stack.pop();
                    }
                    "Server" => {
                        in_server = false;
                        let get = |k: &str| cur.get(k).cloned().unwrap_or_default();
                        let fz_proto: u32 = get("Protocol").parse().unwrap_or(0);
                        let (protocol, encryption) = match fz_proto {
                            1 => (Protocol::Sftp, FtpEncryption::ExplicitIfAvailable),
                            3 => (Protocol::Ftp, FtpEncryption::Implicit),
                            4 => (Protocol::Ftp, FtpEncryption::RequireExplicit),
                            6 => (Protocol::Ftp, FtpEncryption::Plain),
                            5 => (Protocol::S3, FtpEncryption::ExplicitIfAvailable),
                            _ => (Protocol::Ftp, FtpEncryption::ExplicitIfAvailable),
                        };
                        let logon = match get("Logontype").parse::<u32>().unwrap_or(1) {
                            0 => LogonType::Anonymous,
                            2 | 3 => LogonType::AskPassword,
                            5 => LogonType::KeyFile,
                            _ => LogonType::Normal,
                        };
                        let pass_raw = get("Pass");
                        let password = if pass_base64 {
                            base64::engine::general_purpose::STANDARD.decode(pass_raw.trim()).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default()
                        } else {
                            pass_raw
                        };
                        let name = get("Name");
                        let site = Site {
                            name: if name.is_empty() { get("Host") } else { name },
                            folder: folder_stack.iter().filter(|f| !f.is_empty()).cloned().collect::<Vec<_>>().join("/"),
                            protocol,
                            encryption,
                            host: get("Host"),
                            port: get("Port").parse().unwrap_or(0),
                            logon,
                            user: get("User"),
                            fallback_password: if password.is_empty() { None } else { Some(password) },
                            ftp_mode: match get("PasvMode").as_str() {
                                "MODE_ACTIVE" => FtpMode::Active,
                                _ => FtpMode::Passive,
                            },
                            key_file: get("Keyfile"),
                            local_dir: get("LocalDir"),
                            remote_dir: decode_fz_path(&get("RemoteDir")),
                            sync_browsing: get("SyncBrowsing") == "1",
                            comments: get("Comments"),
                            ..Site::default()
                        };
                        sites.push(site);
                        cur.clear();
                    }
                    _ => cur_tag.clear(),
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(sites)
}

#[cfg(test)]
mod tests {
    use super::{Settings, Site, SiteStore};
    use std::collections::HashSet;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// Saves, reads back and deletes a password in the system's credential store (the macOS
    /// Keychain, Windows Credential Manager or Secret Service). Needs an unlocked store, so it
    /// only runs when asked: `cargo test --lib -- --ignored keychain_round_trip`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let entry = keyring::Entry::new(super::KEYRING_SERVICE, "swftp-ci-test").expect("open the credential store");
        entry.set_password("round-trip secret").expect("save a password");
        let read = keyring::Entry::new(super::KEYRING_SERVICE, "swftp-ci-test").and_then(|e| e.get_password());
        let _ = entry.delete_credential();
        assert_eq!(read.expect("read the password back"), "round-trip secret");
    }

    #[test]
    fn macos_offers_only_auto_and_glow() {
        use super::Renderer;
        assert_eq!(Renderer::offered_on("macos"), &[Renderer::Auto, Renderer::Glow]);
    }

    #[test]
    fn windows_and_linux_keep_every_choice() {
        use super::Renderer;
        assert_eq!(Renderer::offered_on("windows"), &Renderer::ALL);
        assert_eq!(Renderer::offered_on("linux"), &Renderer::ALL);
    }

    #[test]
    fn unavailable_choice_becomes_auto() {
        use super::Renderer;
        for r in [Renderer::Direct3D12, Renderer::Vulkan, Renderer::OpenGL, Renderer::Software] {
            assert_eq!(r.for_os("macos"), Renderer::Auto, "{r:?}");
            assert_eq!(r.for_os("windows"), r);
        }
        assert_eq!(Renderer::Glow.for_os("macos"), Renderer::Glow);
        assert_eq!(Renderer::Auto.for_os("macos"), Renderer::Auto);
    }

    #[test]
    fn settings_without_exclusions_get_defaults() {
        let st: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(st.exclusions, s(&["Thumbs.db", "desktop.ini", ".DS_Store"]));
        assert!(!st.show_excluded);
    }

    #[test]
    fn old_site_json_has_no_exclusions() {
        let site: Site = serde_json::from_str(r#"{"name":"old","host":"example.com"}"#).unwrap();
        assert_eq!(site.exclusions, None);
    }

    #[test]
    fn site_without_sync_jobs_loads_empty() {
        let site: Site = serde_json::from_str(r#"{"name":"old","host":"example.com"}"#).unwrap();
        assert!(site.sync_jobs.is_empty());
    }

    #[test]
    fn sync_job_roundtrip() {
        let job = SyncJob {
            name: "site".into(),
            local: "C:/www".into(),
            remote: "/public_html".into(),
            options: crate::sync::SyncOptions { mode: crate::sync::SyncMode::Download, delete: true },
        };
        let site = Site { sync_jobs: vec![job], ..Site::default() };
        let back: Site = serde_json::from_str(&serde_json::to_string(&site).unwrap()).unwrap();
        assert_eq!(back, site);
    }

    #[test]
    fn adopt_fills_only_missing() {
        let mut store = SiteStore::default();
        for ex in [None, Some(vec![]), Some(s(&["a"]))] {
            store.sites.push(Site { exclusions: ex, ..Site::default() });
        }
        assert!(store.adopt_global_exclusions(&s(&["g"])));
        let got: Vec<_> = store.sites.iter().map(|x| x.exclusions.clone()).collect();
        assert_eq!(got, vec![Some(s(&["g"])), Some(vec![]), Some(s(&["a"]))]);
        assert!(!store.adopt_global_exclusions(&s(&["g"])));
    }

    #[test]
    fn apply_change_to_selected_only() {
        let mut store = SiteStore::default();
        store.sites.push(Site { exclusions: Some(s(&["g", "a"])), ..Site::default() });
        store.sites.push(Site { exclusions: Some(s(&["g", "b"])), ..Site::default() });
        let only: HashSet<_> = [store.sites[0].id].into_iter().collect();
        store.apply_exclusion_change(Some(&only), &s(&["*.bak"]), &s(&["g"]));
        assert_eq!(store.sites[0].exclusions, Some(s(&["a", "*.bak"])));
        assert_eq!(store.sites[1].exclusions, Some(s(&["g", "b"])));
        store.apply_exclusion_change(None, &s(&["x"]), &[]);
        assert_eq!(store.sites[1].exclusions, Some(s(&["g", "b", "x"])));
    }

    #[test]
    fn new_sites_only_leaves_empty_list_empty() {
        let mut store = SiteStore::default();
        store.sites.push(Site { exclusions: Some(vec![]), ..Site::default() });
        store.apply_exclusion_change(Some(&HashSet::new()), &s(&["*.bak"]), &[]);
        assert_eq!(store.sites[0].exclusions, Some(vec![]));
    }

    #[test]
    fn site_exclusions_fall_back_to_global() {
        let global = s(&["*.tmp"]);
        assert!(Site::default().exclusions_or(&global).is_excluded("a.tmp"));
        let own = Site { exclusions: Some(vec![]), ..Site::default() };
        assert!(!own.exclusions_or(&global).is_excluded("a.tmp"));
    }

    #[test]
    fn renderer_reads_leniently() {
        use super::{Renderer, Settings};
        let r = |json: &str| serde_json::from_str::<Settings>(json).map(|s| s.renderer).ok();
        assert_eq!(r(r#"{"renderer":"Glow"}"#), Some(Renderer::Glow));
        assert_eq!(r(r#"{"renderer":"opengl"}"#), Some(Renderer::OpenGL));
        // Unknown, misspelt or mistyped values fall back to Automatic without losing the rest.
        let s: Settings = serde_json::from_str(r#"{"renderer":"Bogus","ui_scale":1.5}"#).unwrap();
        assert_eq!((s.renderer, s.ui_scale), (Renderer::Auto, 1.5));
        assert_eq!(r(r#"{"renderer":3}"#), Some(Renderer::Auto));
        assert_eq!(r("{}"), Some(Renderer::Auto));
        // What is written reads back.
        for x in Renderer::ALL {
            assert_eq!(serde_json::from_str::<Renderer>(&serde_json::to_string(&x).unwrap()).unwrap(), x);
        }
    }

    use super::*;

    #[test]
    fn ascii_rules() {
        let mut s = Settings::default();
        assert!(s.is_ascii("index.HTML"));
        assert!(s.is_ascii(".htaccess"));
        assert!(!s.is_ascii("photo.jpg"));
        assert!(!s.is_ascii("README"), "no extension is binary by default");
        assert!(!s.is_ascii(".config.tar"));
        s.ascii_no_extension = true;
        assert!(s.is_ascii("README"));
        s.transfer_type = TransferType::Binary;
        assert!(!s.is_ascii("a.txt"));
        s.transfer_type = TransferType::Ascii;
        assert!(s.is_ascii("a.jpg"));
    }

    #[test]
    fn site_defaults_for_new_fields() {
        // sites.json written before these fields existed must still load
        let s: Site = serde_json::from_str(r#"{"name":"x","host":"h"}"#).unwrap();
        assert!(!s.bypass_proxy);
        assert_eq!(s.charset, "");
        let st: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(st.proxy_kind, ProxyKind::None);
        assert_eq!(st.ascii_extensions, DEFAULT_ASCII_EXTENSIONS);
    }
    #[test]
    fn fz_path() {
        assert_eq!(decode_fz_path("1 0 4 home 3 web"), "/home/web");
        assert_eq!(decode_fz_path("1 0 8 my files"), "/my files");
        assert_eq!(decode_fz_path(""), "");
    }

    #[test]
    fn fz_import() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<FileZilla3><Servers>
  <Folder expanded="1">Work
    <Server><Host>ftp.example.com</Host><Port>21</Port><Protocol>4</Protocol><Type>0</Type>
      <User>bob</User><Pass encoding="base64">c2VjcmV0</Pass><Logontype>1</Logontype>
      <Name>Example</Name><RemoteDir>1 0 4 home</RemoteDir></Server>
  </Folder>
  <Server><Host>sftp.example.com</Host><Port>22</Port><Protocol>1</Protocol><User>al</User><Logontype>2</Logontype><Name>S</Name></Server>
</Servers></FileZilla3>"#;
        let dir = std::env::temp_dir().join(format!("swftp-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sm.xml");
        std::fs::write(&p, xml).unwrap();
        let sites = import_filezilla(&p).unwrap();
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].folder, "Work");
        assert_eq!(sites[0].encryption, FtpEncryption::RequireExplicit);
        assert_eq!(sites[0].fallback_password.as_deref(), Some("secret"));
        assert_eq!(sites[0].remote_dir, "/home");
        assert_eq!(sites[1].protocol, Protocol::Sftp);
        assert_eq!(sites[1].logon, LogonType::AskPassword);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swftp-config-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_unreadable_file_is_never_saved_over() {
        let dir = temp_dir();
        // A folder where the file should be: it exists, but reading it fails (as a file held
        // by another program would).
        let path = dir.join("sites.json");
        std::fs::create_dir(&path).unwrap();
        let loaded: Vec<String> = load_json_at(&path, true);
        assert!(loaded.is_empty());
        assert!(take_load_warnings().iter().any(|w| w.contains("sites.json")));
        let e = save_json_at(&path, &vec!["x".to_string()]).unwrap_err();
        assert!(e.to_string().contains("could not be read"), "{e}");
        assert!(path.is_dir(), "left as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_gives_defaults_and_can_be_saved() {
        let dir = temp_dir();
        let path = dir.join("settings.json");
        let loaded: Vec<String> = load_json_at(&path, true);
        assert!(loaded.is_empty());
        save_json_at(&path, &vec!["x".to_string()]).unwrap();
        assert_eq!(load_json_at::<Vec<String>>(&path, true), vec!["x".to_string()]);
        assert!(!dir.join("settings.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_is_moved_aside_only_when_asked() {
        let dir = temp_dir();
        let path = dir.join("trust.json");
        std::fs::write(&path, "{ not json").unwrap();
        let _: Vec<String> = load_json_at(&path, false);
        assert!(path.exists(), "the command line leaves it for the app to report");
        let _: Vec<String> = load_json_at(&path, true);
        assert!(!path.exists());
        let moved = std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("trust.json.broken-"));
        assert!(moved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn endpoint_ignores_harmless_site_edits() {
        let ftp = Site { protocol: Protocol::Ftp, host: "Example.com ".into(), port: 0, user: "a".into(), ..Site::default() };
        let mut edited = ftp.clone();
        (edited.user, edited.port, edited.protocol, edited.host) = ("b".into(), 2121, Protocol::Sftp, "example.com".into());
        assert_eq!(ftp.endpoint(), edited.endpoint());
        let moved = Site { host: "other.example.com".into(), ..ftp.clone() };
        assert_ne!(ftp.endpoint(), moved.endpoint());

        let s3 =
            Site { protocol: Protocol::S3, s3_endpoint: "https://S3.example.com/".into(), s3_bucket: "web".into(), user: "KEY1".into(), ..Site::default() };
        let rotated = Site { s3_endpoint: "s3.example.com".into(), user: "KEY2".into(), s3_region: "us-east-1".into(), ..s3.clone() };
        assert_eq!(s3.endpoint(), rotated.endpoint());
        assert_ne!(s3.endpoint(), Site { s3_bucket: "backup".into(), ..s3.clone() }.endpoint());
        assert_ne!(s3.endpoint(), ftp.endpoint());
    }

    #[test]
    fn s3_endpoint_includes_the_port_the_connection_uses() {
        let s3 = |ep: &str, port: u16| Site { protocol: Protocol::S3, s3_endpoint: ep.into(), port, s3_bucket: "web".into(), ..Site::default() };
        // Two servers on one machine, told apart only by the Port box.
        assert_ne!(s3("minio.local", 9000).endpoint(), s3("minio.local", 9001).endpoint());
        // A port written in the address wins over the Port box, as when connecting.
        assert_eq!(s3("http://minio.local:9000", 9001).s3_url(), "http://minio.local:9000");
        assert_eq!(s3("http://minio.local:9000", 9001).endpoint(), s3("minio.local:9000", 0).endpoint());
        assert_eq!(s3("minio.local", 9000).s3_url(), "https://minio.local:9000");
        assert_eq!(s3("[::1]", 9000).s3_url(), "https://[::1]:9000");
        assert_eq!(s3("", 0).s3_url(), "", "AWS's own endpoint");
        // Unchanged for ordinary sites, so records already saved still match.
        assert_eq!(s3("https://S3.example.com/", 0).endpoint(), "s3://s3.example.com/web");
        assert_eq!(s3("s3.example.com", 443).endpoint(), "s3://s3.example.com/web");
        assert_eq!(s3("http://minio.local:9000", 0).endpoint(), "s3://minio.local:9000/web");
    }

    #[test]
    fn a_file_that_isnt_utf8_counts_as_damaged_not_locked() {
        let dir = temp_dir();
        let path = dir.join("settings.json");
        std::fs::write(&path, [0xFF, 0xFE, b'{', 0, b'}', 0]).unwrap();
        let _: Vec<String> = load_json_at(&path, true);
        assert!(!path.exists(), "moved aside like any damaged file");
        save_json_at(&path, &vec!["x".to_string()]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp() {
        let dir = temp_dir();
        let path = dir.join("r.json");
        std::fs::write(&path, "old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod plain_ftp_tests {
    use super::*;

    #[test]
    fn a_new_server_without_tls_is_asked_about() {
        let t = TrustStore::default();
        assert_eq!(t.plain_ftp("h:21"), PlainFtp::Ask);
    }

    #[test]
    fn allowing_plain_ftp_once_lasts_for_the_session_only() {
        let mut t = TrustStore::default();
        assert!(!t.allow_plain_ftp("h:21", false), "nothing to save");
        assert_eq!(t.plain_ftp("h:21"), PlainFtp::Allowed);
        assert_eq!(t.plain_ftp("other:21"), PlainFtp::Ask);
        let saved: TrustStore = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(saved.plain_ftp("h:21"), PlainFtp::Ask);
    }

    #[test]
    fn allowing_plain_ftp_always_is_remembered() {
        let mut t = TrustStore::default();
        assert!(t.allow_plain_ftp("h:21", true), "needs saving");
        let saved: TrustStore = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(saved.plain_ftp("h:21"), PlainFtp::Allowed);
    }

    #[test]
    fn a_server_that_used_tls_is_never_downgraded() {
        let mut t = TrustStore::default();
        t.allow_plain_ftp("h:21", true);
        assert!(t.saw_tls("h:21"), "first time: needs saving");
        assert!(!t.saw_tls("h:21"), "already known");
        assert_eq!(t.plain_ftp("h:21"), PlainFtp::Refuse);
        let saved: TrustStore = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(saved.plain_ftp("h:21"), PlainFtp::Refuse);
    }

    #[test]
    fn an_old_trust_file_still_loads() {
        let t: TrustStore = serde_json::from_str(r#"{"ssh_hosts":{},"certs":{}}"#).unwrap();
        assert_eq!(t.plain_ftp("h:21"), PlainFtp::Ask);
    }
}

#[cfg(all(test, unix))]
mod permission_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swftp-perm-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saved_files_are_readable_only_by_their_owner() {
        let dir = temp_dir();
        let path = dir.join("sites.json");
        write_atomic(&path, b"{}").unwrap();
        assert_eq!(mode(&path), 0o600);
        // Replacing a file that was readable by others makes it private too.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, b"{}").unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn the_config_folder_and_everything_in_it_become_private() {
        let root = temp_dir();
        let dir = root.join("swftp");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        std::fs::write(dir.join("logs/sync.log"), "x").unwrap();
        for p in [&dir, &dir.join("logs")] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for p in [dir.join("settings.json"), dir.join("logs/sync.log")] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        // A link out of the folder is left alone, and so is what it points to.
        let outside = root.join("outside.txt");
        std::fs::write(&outside, "x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();

        make_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("logs")), 0o700);
        assert_eq!(mode(&dir.join("settings.json")), 0o600);
        assert_eq!(mode(&dir.join("logs/sync.log")), 0o600);
        assert_eq!(mode(&outside), 0o644);
    }

    #[test]
    fn a_missing_config_folder_is_created_private() {
        let dir = temp_dir().join("new").join("swftp");
        make_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn view_edit_files_never_go_in_the_shared_temp_folder() {
        let root = edit_temp_root();
        assert!(!root.starts_with(std::env::temp_dir()), "{}", root.display());
        private_dir(&root).unwrap();
        assert_eq!(mode(&root), 0o700);
    }
}
