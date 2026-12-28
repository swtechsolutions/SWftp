//! Local filesystem helpers for the left-hand pane.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};

use crate::exclude::Exclusions;
use crate::model::{Entry, EntryKind};

/// The pseudo-path used for "This PC" (list of drives) on Windows.
pub const DRIVES: &str = "";

pub fn home_dir() -> String {
    directories::UserDirs::new().map(|u| u.home_dir().to_string_lossy().to_string()).unwrap_or_else(|| if cfg!(windows) { "C:\\".into() } else { "/".into() })
}

pub fn is_hidden(path: &Path, name: &str) -> bool {
    name.starts_with('.') || std::fs::symlink_metadata(path).is_ok_and(|m| hidden_attr(&m))
}

/// The Windows "hidden" attribute (never set elsewhere). `m` is the entry's own details,
/// not its link target's.
fn hidden_attr(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x2 != 0 // FILE_ATTRIBUTE_HIDDEN
    }
    #[cfg(not(windows))]
    {
        let _ = m;
        false
    }
}

/// Runs `job` on its own thread and waits up to `wait` for it. A quick result comes back as
/// `Ok`; a slow one as `Err(receiver)`, to collect later, and `wake` is called when it arrives
/// (to redraw the window). Keeps a slow disk or network drive from freezing the window.
pub fn run_bounded<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    wait: std::time::Duration,
    wake: impl FnOnce() + Send + 'static,
) -> std::result::Result<T, std::sync::mpsc::Receiver<T>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Nobody may be listening any more (a newer listing replaced this one); that's fine.
        let _ = tx.send(job());
        wake();
    });
    rx.recv_timeout(wait).map_err(|_| rx)
}

/// The roots (`C:\\`) of the drive letters set in `mask`, as `GetLogicalDrives` returns it.
#[cfg_attr(not(windows), allow(dead_code))]
fn drive_roots(mask: u32) -> Vec<String> {
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i) as char)).collect()
}

/// The drives Windows has letters for. Asked in one call: checking each letter in turn can hang
/// for seconds on a disconnected network drive.
#[cfg(windows)]
fn list_drives() -> Vec<Entry> {
    // SAFETY: takes no arguments and only returns a bitmask.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    drive_roots(mask).into_iter().map(|name| Entry { name, kind: EntryKind::Dir, size: 0, modified: None, perms: None, owner: None }).collect()
}

#[cfg(unix)]
fn perms_of(m: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    Some(crate::model::mode_to_string(m.permissions().mode(), m.is_dir(), m.file_type().is_symlink()))
}

#[cfg(not(unix))]
fn perms_of(m: &std::fs::Metadata) -> Option<String> {
    // Windows sets the read-only attribute on many folders without meaning it; only show it for files.
    (m.is_file() && m.permissions().readonly()).then(|| "read-only".into())
}

/// Whether a file's details from the folder listing may be out of date. Windows updates a
/// folder's copy of a file's size late while the file is open for writing (a copy or download
/// shows 0 B), so a file that's empty or changed in the last few minutes is looked at directly.
/// Checking every file would make big folders slow, which is why the listing's copy is used.
fn maybe_growing(m: &std::fs::Metadata) -> bool {
    m.is_file() && (m.len() == 0 || m.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age < std::time::Duration::from_secs(600)))
}

pub fn list(path: &str, show_hidden: bool) -> Result<Vec<Entry>> {
    #[cfg(windows)]
    if path == DRIVES {
        return Ok(list_drives());
    }
    let dir = Path::new(path);
    let mut out = Vec::new();
    for item in std::fs::read_dir(dir).with_context(|| format!("Cannot read {}", dir.display()))? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().to_string();
        // The entry's own details: on Windows they come with the folder listing, so no file
        // is opened for them (it was, two or three times per entry).
        let Ok(lmeta) = item.metadata() else { continue };
        if !show_hidden && (name.starts_with('.') || hidden_attr(&lmeta)) {
            continue;
        }
        let is_link = lmeta.file_type().is_symlink();
        let meta = if is_link || maybe_growing(&lmeta) { std::fs::metadata(item.path()).unwrap_or(lmeta) } else { lmeta };
        let kind = if is_link {
            EntryKind::Link { to_dir: meta.is_dir() }
        } else if meta.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        out.push(Entry {
            name,
            kind,
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified().ok().map(DateTime::<Local>::from),
            perms: perms_of(&meta),
            owner: None,
        });
    }
    Ok(out)
}

/// Parent of a local path; on Windows the parent of a drive root is the drive list.
pub fn parent(path: &str) -> Option<String> {
    if path == DRIVES {
        return None;
    }
    match Path::new(path).parent() {
        Some(p) => Some(p.to_string_lossy().to_string()),
        None => {
            if cfg!(windows) {
                Some(DRIVES.to_string())
            } else {
                None
            }
        }
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir == DRIVES {
        return name.to_string();
    }
    Path::new(dir).join(name).to_string_lossy().to_string()
}

/// Whether a name from a server can be used as one local file or folder name. A server can
/// send any name: `\` and `:` are ordinary on Unix and S3. Refused:
/// - names that could put a download outside its folder: empty, only dots and spaces
///   (Windows reads `...` like `..`), or with a path separator or a drive or stream colon;
/// - names Windows changes or can't create: a trailing dot or space (trimmed, so `a.` would
///   write `a`), control characters, `<>"|?*`, and device names such as `CON` or `nul.txt`.
pub fn safe_name(name: &str) -> bool {
    const DEVICES: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6",
        "lpt7", "lpt8", "lpt9",
    ];
    let stem = name.split('.').next().unwrap_or("").trim_end().to_lowercase();
    !name.trim_matches(['.', ' ']).is_empty()
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        && !DEVICES.contains(&stem.as_str())
}

/// `dir` joined with the `/`-separated `rel` (empty segments skipped), or `None` if any
/// segment isn't a [`safe_name`].
pub fn join_rel(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        if !safe_name(part) {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

/// How to open a file downloaded from a server for viewing or editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    /// The editor set in Settings.
    Editor,
    /// The file type's default program.
    Default,
    /// Notepad: the default program would run the file (Windows).
    Notepad,
    /// Not opened: the default program would run the file and there's no safe viewer.
    Refuse,
}

/// File types whose default action runs them (Windows' executable and script types, and Linux
/// desktop launchers). A file from a server is never opened that way: anyone who can put a file
/// on the server could otherwise run code on this computer.
const RUNS_WHEN_OPENED: &[&str] = &[
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "psd1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "scr",
    "msi",
    "msp",
    "msc",
    "pif",
    "cpl",
    "reg",
    "lnk",
    "url",
    "inf",
    "scf",
    "jar",
    "py",
    "pyw",
    "application",
    "appref-ms",
    "gadget",
    "settingcontent-ms",
    "desktop",
    "sh",
    "chm",
    "wsc",
    "sct",
    "ws",
    "pyz",
    "pyzw",
    "theme",
    "themepack",
    "diagcab",
    "library-ms",
    "search-ms",
    "iso",
    "img",
    "vhd",
    "vhdx",
    "msix",
    "msixbundle",
    "appx",
    "appxbundle",
    "appinstaller",
    "xll",
    "rdp",
    "jnlp",
];

/// Marks a file as downloaded from the internet (the Mark of the Web that browsers add), so
/// Windows warns before running it, as a second guard behind [`downloaded_opener`]. Does
/// nothing on other systems.
pub fn mark_from_internet(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::write(PathBuf::from(stream), "[ZoneTransfer]\r\nZoneId=3\r\n")?;
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

/// How to open `path`, downloaded from a server, given the editor set in Settings.
pub fn downloaded_opener(editor: &str, path: &Path, windows: bool) -> Opener {
    if !editor.trim().is_empty() {
        return Opener::Editor;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !RUNS_WHEN_OPENED.contains(&ext.as_str()) {
        Opener::Default
    } else if windows {
        Opener::Notepad
    } else {
        Opener::Refuse
    }
}

/// A local file found while walking a directory for upload.
pub struct LocalItem {
    pub path: PathBuf,
    /// '/'-separated relative path, starting with the root directory's name.
    pub rel: String,
    pub size: u64,
    pub is_dir: bool,
}

/// Everything under `root` (included), folders before their contents. Items matching `ex` are
/// skipped (a matching folder with all of its contents); `root` itself is never checked.
pub fn walk(root: &Path, show_hidden: bool, ex: &Exclusions) -> Vec<LocalItem> {
    walk_reporting(root, show_hidden, ex).0
}

/// SWftp's own temporary files (an unfinished download or copy, see `copy_file`, or a
/// [`folds_case`] probe left behind): never uploaded or synced.
fn is_partial(name: &str) -> bool {
    name.ends_with(PART) || name.starts_with(".swftp-case-probe-")
}

/// The ending of a partial file (an unfinished download or copy).
const PART: &str = ".swftp-part";

/// Where an unfinished download or copy of `target` is written: beside it, so it is renamed
/// into place on the same drive. A name too long to take the ending (most drives allow 255
/// bytes on Linux, 255 characters on Windows) gets a short name made from it instead.
pub fn part_path(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default();
    #[cfg(windows)]
    let len = std::os::windows::ffi::OsStrExt::encode_wide(name).count();
    #[cfg(not(windows))]
    let len = std::os::unix::ffi::OsStrExt::as_bytes(name).len();
    if len + PART.len() <= 255 {
        let mut s = target.as_os_str().to_owned();
        s.push(PART);
        return PathBuf::from(s);
    }
    // FNV-1a: stable across runs and versions, so a later attempt finds the same file.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    target.with_file_name(format!(".{h:016x}{PART}"))
}

/// Move a finished partial file into its target's place, as writing into the target would
/// have: through a link to the file it points at, keeping an existing file's permissions
/// (Linux) or hidden and system attributes (Windows). A target that another program holds
/// open (Windows) is retried for a moment before giving up.
pub fn finish_part(part: &Path, target: &Path) -> std::io::Result<()> {
    let is_link = std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink());
    // A link whose file is gone is replaced like a missing file.
    let dest = if is_link { std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf()) } else { target.to_path_buf() };
    if let Ok(old) = std::fs::metadata(&dest) {
        #[cfg(unix)]
        let _ = std::fs::set_permissions(part, old.permissions());
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW};
            let keep = old.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
            if keep != 0
                && let Ok(m) = std::fs::metadata(part)
            {
                let w: Vec<u16> = part.as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: `w` is a NUL-terminated path that outlives the call.
                unsafe { SetFileAttributesW(w.as_ptr(), m.file_attributes() | keep) };
            }
        }
    }
    let mut tries = 0;
    loop {
        match std::fs::rename(part, &dest) {
            Ok(()) => return Ok(()),
            // A link to another drive: copy across instead.
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                std::fs::copy(part, &dest)?;
                return std::fs::remove_file(part);
            }
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
}

/// A name that can't be shown or sent as text (Linux allows any bytes), as an error message.
fn not_text(path: &Path) -> String {
    format!("{} was left out: its name isn't valid text (UTF-8)", path.display())
}

/// Like [`walk`], but also returns one message per item left out because its name isn't valid
/// text: sending a mangled name would put the file under the wrong name, or merge two files.
pub fn walk_reporting(root: &Path, show_hidden: bool, ex: &Exclusions) -> (Vec<LocalItem>, Vec<String>) {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let Some(root_name) = root.file_name().map(|n| n.to_str().map(str::to_string)).unwrap_or(Some(String::new())) else {
        return (out, vec![not_text(root)]);
    };
    let mut stack = vec![(root.to_path_buf(), root_name)];
    while let Some((dir, rel)) = stack.pop() {
        out.push(LocalItem { path: dir.clone(), rel: rel.clone(), size: 0, is_dir: true });
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let p = item.path();
            let Some(name) = item.file_name().to_str().map(str::to_string) else {
                skipped.push(not_text(&p));
                continue;
            };
            if (!show_hidden && is_hidden(&p, &name)) || ex.is_excluded(&name) || is_partial(&name) {
                continue;
            }
            let Ok(ft) = item.file_type() else { continue };
            let r = format!("{rel}/{name}");
            if ft.is_dir() {
                stack.push((p, r));
            } else if let Ok(m) = std::fs::metadata(&p) {
                if m.is_dir() {
                    continue; // don't follow directory links (loop protection)
                }
                out.push(LocalItem { path: p, rel: r, size: m.len(), is_dir: false });
            }
        }
    }
    (out, skipped)
}

/// What `stat` found for a file-or-link entry.
struct StatInfo {
    is_dir: bool,
    size: u64,
    mtime: Option<i64>,
}

enum EntryCheck {
    /// A real folder: scan it.
    Dir,
    /// A link (or junction) to a folder, or a link whose target is gone: not followed, and
    /// recorded as unreadable so nothing under the same name on the other side can look deleted.
    Link,
    File(crate::sync::FileState),
    /// The entry exists but couldn't be examined, so its folder can't be trusted.
    Unreadable,
}

/// Decide what to do with one directory entry. `kind` is `(is_dir, is_symlink)` from the entry
/// itself (not following links); `stat` follows links.
fn check_entry(kind: std::io::Result<(bool, bool)>, stat: impl FnOnce() -> std::io::Result<StatInfo>) -> EntryCheck {
    let Ok((is_dir, is_symlink)) = kind else { return EntryCheck::Unreadable };
    if is_dir {
        return EntryCheck::Dir;
    }
    match stat() {
        Ok(m) if m.is_dir => EntryCheck::Link,
        Ok(m) => EntryCheck::File(crate::sync::FileState { size: m.size, mtime: m.mtime, precision: crate::sync::TimePrecision::Seconds }),
        // A link whose target is gone is reported, not left out: absent, the other side's copy
        // would be deleted. A real file we can't stat must not look deleted either.
        Err(_) if is_symlink => EntryCheck::Link,
        Err(_) => EntryCheck::Unreadable,
    }
}

/// Everything under `root` as a sync tree, keys relative to `root`. Hidden files are included;
/// entries matching `ex` are skipped (`root` itself is never checked). Folder links (and
/// junctions) are not followed, and links whose target is gone are not skipped: each is `Unreadable`. A subfolder that can't be read is `Unreadable`; `root` failing is an error.
pub fn scan_tree(root: &Path, ex: &Exclusions, cancel: &std::sync::atomic::AtomicBool) -> std::io::Result<crate::sync::Tree> {
    use crate::sync::Node;
    let mut tree = crate::sync::Tree::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
        }
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if rel.is_empty() => return Err(e),
            Err(_) => {
                tree.insert(rel, Node::Unreadable);
                continue;
            }
        };
        if !rel.is_empty() {
            tree.insert(rel.clone(), Node::Dir);
        }
        // Any entry we can't examine makes the whole folder untrustworthy: nothing under it
        // may be deleted on either side.
        let mut bad: Option<std::io::Error> = None;
        for item in rd {
            let item = match item {
                Ok(i) => i,
                Err(e) => {
                    bad = Some(e);
                    continue;
                }
            };
            // A name that isn't text can't be matched with the other side: the folder can't be
            // trusted (absent, the other side's copy would look deleted). At the top of the
            // sync folder, where that would stop the whole sync, only the name itself is
            // blocked, under its Latin-1 reading (the usual source of such names): a server
            // file of that name is never deleted or replaced either.
            let Some(name) = item.file_name().to_str().map(str::to_string) else {
                if rel.is_empty() {
                    let latin1: String = item.file_name().as_encoded_bytes().iter().map(|&c| char::from(c)).collect();
                    tree.insert(latin1, Node::Unreadable);
                } else {
                    bad = Some(std::io::Error::other(not_text(&item.path())));
                }
                continue;
            };
            if ex.is_excluded(&name) || is_partial(&name) {
                continue;
            }
            let key = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let p = item.path();
            let kind = item.file_type().map(|ft| (ft.is_dir(), ft.is_symlink()));
            let check = check_entry(kind, || {
                let m = std::fs::metadata(&p)?;
                let mtime = m.modified().ok().map(|t| DateTime::<chrono::Utc>::from(t).timestamp());
                Ok(StatInfo { is_dir: m.is_dir(), size: m.len(), mtime })
            });
            match check {
                EntryCheck::Dir => stack.push((p, key)),
                EntryCheck::Link => {
                    tree.insert(key, Node::Unreadable);
                }
                EntryCheck::File(f) => {
                    tree.insert(key, Node::File(f));
                }
                EntryCheck::Unreadable => bad = Some(std::io::Error::other(format!("can't read {}", p.display()))),
            }
        }
        if let Some(e) = bad {
            if rel.is_empty() {
                return Err(e);
            }
            tree.insert(rel, Node::Unreadable);
        }
    }
    Ok(tree)
}

/// Moves each item (path, is_dir) to the trash. Returns those the trash refused, with the
/// reason: they are left as they were, never deleted permanently without asking.
pub fn trash_each(items: Vec<(String, bool)>) -> Vec<(String, String)> {
    trash_each_with(items, |p| trash::delete(p).map_err(|e| e.to_string()))
}

fn trash_each_with(items: Vec<(String, bool)>, mut trash: impl FnMut(&Path) -> std::result::Result<(), String>) -> Vec<(String, String)> {
    items.into_iter().filter_map(|(p, _)| trash(Path::new(&p)).err().map(|e| (p, e))).collect()
}

pub fn delete(path: &Path, to_trash: bool) -> Result<()> {
    delete_reporting(path, to_trash, |msg| log::warn!("{msg}"))
}

/// Like [`delete`], but `on_fallback` hears about a failed move to the trash (the item is then
/// deleted permanently), so a caller can tell the user.
pub fn delete_reporting(path: &Path, to_trash: bool, on_fallback: impl FnOnce(String)) -> Result<()> {
    delete_with(path, to_trash, |p| trash::delete(p).map_err(|e| e.to_string()), on_fallback)
}

fn delete_with(path: &Path, to_trash: bool, trash: impl FnOnce(&Path) -> std::result::Result<(), String>, on_fallback: impl FnOnce(String)) -> Result<()> {
    if to_trash {
        match trash(path) {
            Ok(()) => return Ok(()),
            Err(e) => on_fallback(format!("Moving {} to the trash failed ({e}); deleting it permanently", path.display())),
        }
    }
    let m = std::fs::symlink_metadata(path)?;
    if m.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Copy files and folders into `dir` (files dropped from Explorer). An item whose name is
/// already taken in `dir` gets a free "name (n)" variant. Returns the number of files copied
/// and one message per failure. Items inside copied folders that match `ex` are skipped.
pub fn copy_into(paths: &[PathBuf], dir: &Path, ex: &Exclusions) -> (usize, Vec<String>) {
    let mut files = 0;
    let mut errors = Vec::new();
    for src in paths {
        let Some(name) = src.file_name() else { continue };
        let meta = match std::fs::metadata(src) {
            Ok(m) => m,
            Err(e) => {
                errors.push(format!("{}: {e}", src.display()));
                continue;
            }
        };
        let dst = unique_path(&dir.join(name));
        if !meta.is_dir() {
            match copy_file(src, &dst) {
                Ok(_) => files += 1,
                Err(e) => errors.push(format!("{}: {e}", src.display())),
            }
            continue;
        }
        let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        if canon(dir).starts_with(canon(src)) {
            errors.push(format!("{}: can't copy a folder into itself", src.display()));
            continue;
        }
        // `walk` lists each folder before its contents, with paths relative to `src`'s parent.
        let (items, left_out) = walk_reporting(src, true, ex);
        errors.extend(left_out);
        for item in items {
            let target = match item.rel.split_once('/') {
                Some((_, rel)) => dst.join(rel),
                None => dst.clone(),
            };
            let res = if item.is_dir { std::fs::create_dir_all(&target) } else { copy_file(&item.path, &target) };
            match res {
                Ok(()) => files += usize::from(!item.is_dir),
                Err(e) => errors.push(format!("{}: {e}", item.path.display())),
            }
        }
    }
    (files, errors)
}

/// Copy a file under a temporary name and rename it when complete, so a copy cut short (the
/// app closed, the disk filled up) never leaves a truncated file under the real name.
fn copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let part = part_path(dst);
    let res = std::fs::copy(src, &part).and_then(|_| finish_part(&part, dst));
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

/// Whether `os`'s usual disks ignore case (a `std::env::consts::OS` value): Windows' NTFS and
/// macOS's APFS (formatted case-insensitive unless chosen otherwise) do; Linux's don't. Used
/// when a folder can't be checked.
pub fn usually_folds_case(os: &str) -> bool {
    matches!(os, "windows" | "macos")
}

/// Whether names in `dir` are matched ignoring case (Windows, macOS, and exFAT, FAT, NTFS or SMB
/// drives on Linux). Answered from `names` (some of what `dir` holds) when one has letters:
/// two that differ only in case mean no; otherwise whether the name in another case is found.
/// Only without such a name, and if `may_write`, is a probe file created to look for (a dry run
/// passes false). Otherwise, or if `dir` can't be written to, the system's usual answer.
pub fn folds_case<'a>(dir: &Path, names: impl IntoIterator<Item = &'a str>, may_write: bool) -> bool {
    let names: HashSet<&str> = names.into_iter().take(10_000).collect();
    let mut lower = HashSet::new();
    if names.iter().any(|n| !lower.insert(n.to_lowercase())) {
        return false;
    }
    if let Some(name) = names.iter().find(|n| n.to_uppercase() != n.to_lowercase()) {
        let other = if name.to_uppercase() != **name { name.to_uppercase() } else { name.to_lowercase() };
        return std::fs::symlink_metadata(dir.join(other)).is_ok();
    }
    if !may_write {
        return usually_folds_case(std::env::consts::OS);
    }
    let name = format!(".swftp-case-probe-{}", uuid::Uuid::new_v4().simple());
    let probe = dir.join(&name);
    if std::fs::File::create_new(&probe).is_err() {
        return usually_folds_case(std::env::consts::OS);
    }
    let folds = dir.join(name.to_uppercase()).exists();
    // A scanner briefly holding the new file can make the first removal fail.
    for _ in 0..5 {
        if std::fs::remove_file(&probe).is_ok() || !probe.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    folds
}

/// Find a free "name (n).ext" variant of `path`.
pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    // A folder named "my.photos" becomes "my.photos (1)", not "my (1).photos".
    let (stem, ext) = if path.is_dir() {
        (path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), String::new())
    } else {
        (
            path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
        )
    };
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for n in 1..10_000 {
        let cand = dir.join(format!("{stem} ({n}){ext}"));
        // A name whose download is still running is taken too: only its partial file exists.
        if !cand.exists() && !part_path(&cand).exists() {
            return cand;
        }
    }
    path.to_path_buf()
}

/// Open a folder in the OS file manager, selecting the file if possible.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
    }
    #[cfg(not(windows))]
    {
        let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
        let _ = open::that(dir);
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn run_bounded_returns_a_quick_result_directly() {
        let woke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = woke.clone();
        let r = run_bounded(|| 7, std::time::Duration::from_secs(5), move || w.store(true, std::sync::atomic::Ordering::SeqCst));
        assert!(matches!(r, Ok(7)));
    }

    #[test]
    fn run_bounded_hands_back_a_slow_result_later_and_wakes_the_window() {
        let woke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = woke.clone();
        let started = std::time::Instant::now();
        let r = run_bounded(
            || {
                std::thread::sleep(std::time::Duration::from_millis(400));
                7
            },
            std::time::Duration::from_millis(50),
            move || w.store(true, std::sync::atomic::Ordering::SeqCst),
        );
        assert!(started.elapsed() < std::time::Duration::from_millis(300), "waited for the slow job");
        let Err(rx) = r else { panic!("a slow job must come back later") };
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), 7);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(woke.load(std::sync::atomic::Ordering::SeqCst), "the window is woken when the result arrives");
    }

    #[test]
    fn a_file_still_being_written_shows_its_current_size() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("swftp-growing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join("growing.bin")).unwrap();
        f.write_all(&vec![7u8; 300_000]).unwrap();
        f.flush().unwrap();
        // Still open, as during a copy or download.
        let listed = list(dir.to_str().unwrap(), true).unwrap();
        let size = listed.iter().find(|e| e.name == "growing.bin").map(|e| e.size);
        drop(f);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(size, Some(300_000));
    }

    #[test]
    fn drive_roots_come_from_the_bitmask_without_touching_the_drives() {
        // A: and C: and Z:
        assert_eq!(drive_roots(0b1 | 0b100 | (1 << 25)), vec!["A:\\".to_string(), "C:\\".to_string(), "Z:\\".to_string()]);
        assert!(drive_roots(0).is_empty());
        assert!(drive_roots(1 << 26).is_empty(), "bits past Z: are ignored");
    }

    #[test]
    fn safe_names_stay_inside_their_folder() {
        for ok in ["a.txt", ".htaccess", "..a", "a..b", "x y", "10-30.log", "naïve", "console.txt", "com10", "nullable"] {
            assert!(safe_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "...", ". .", "..\\x.exe", "a\\b", "\\Users\\x", "a/b", "c:x", "a:stream", "a\0b"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
        // Windows quirks: device names (with any extension), and names that Windows trims or
        // can't create.
        for bad in ["CON", "nul.txt", "Com1", "lpt9.log", "aux", "prn.", "a.", "a ", "a?b", "a|b", "a*b", "a<b", "a>b", "a\"b", "a\u{1}b"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn join_rel_refuses_any_unsafe_segment() {
        let root = Path::new("C:/dl");
        assert_eq!(join_rel(root, "a/b.txt"), Some(root.join("a").join("b.txt")));
        assert_eq!(join_rel(root, "/a/"), Some(root.join("a")), "empty segments from leading or trailing slashes are skipped");
        assert_eq!(join_rel(root, "a/../../x"), None);
        assert_eq!(join_rel(root, "a/..\\x"), None);
        assert_eq!(join_rel(root, "\\Users\\Public\\x.exe"), None);
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use crate::exclude::Exclusions;
    use std::sync::atomic::AtomicBool;

    fn rels(items: &[LocalItem]) -> Vec<String> {
        let mut r: Vec<String> = items.iter().map(|i| i.rel.clone()).collect();
        r.sort();
        r
    }

    #[test]
    fn a_folder_listing_shows_kinds_sizes_and_hides_hidden_files() {
        let tmp = scratch("list-kinds");
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("five.txt"), b"12345").unwrap();
        std::fs::write(tmp.join(".dot"), b"x").unwrap();
        std::fs::write(tmp.join("attr"), b"x").unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").arg("+h").arg(tmp.join("attr")).status().unwrap().success());
        let path = tmp.to_string_lossy().to_string();
        let names = |show: bool| {
            let mut n: Vec<String> = list(&path, show).unwrap().into_iter().map(|e| e.name).collect();
            n.sort();
            n
        };
        assert_eq!(names(true), [".dot", "attr", "five.txt", "sub"]);
        #[cfg(windows)]
        assert_eq!(names(false), ["five.txt", "sub"]);
        let all = list(&path, true).unwrap();
        let five = all.iter().find(|e| e.name == "five.txt").unwrap();
        assert_eq!((five.kind, five.size), (EntryKind::File, 5));
        assert!(five.modified.is_some());
        let sub = all.iter().find(|e| e.name == "sub").unwrap();
        assert_eq!((sub.kind, sub.size), (EntryKind::Dir, 0));
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").arg("-h").arg(tmp.join("attr")).status().unwrap().success());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_tree_includes_hidden() {
        let tmp = scratch("scan-hidden");
        std::fs::create_dir_all(tmp.join("a")).unwrap();
        for f in [".htaccess", "a/b.txt", "skip.tmp"] {
            std::fs::write(tmp.join(f), b"xy").unwrap();
        }
        let t = scan_tree(&tmp, &Exclusions::new(&["*.tmp".into()]), &AtomicBool::new(false)).unwrap();
        let keys: Vec<&str> = t.keys().map(|s| s.as_str()).collect();
        assert_eq!(keys, vec![".htaccess", "a", "a/b.txt"]);
        assert_eq!(t["a"], crate::sync::Node::Dir);
        match &t["a/b.txt"] {
            crate::sync::Node::File(f) => {
                assert_eq!(f.size, 2);
                assert!(f.mtime.is_some());
                assert_eq!(f.precision, crate::sync::TimePrecision::Seconds);
            }
            n => panic!("{n:?}"),
        }
    }

    fn info(is_dir: bool) -> StatInfo {
        StatInfo { is_dir, size: 3, mtime: Some(7) }
    }
    fn err() -> std::io::Error {
        std::io::Error::other("boom")
    }

    #[test]
    fn check_entry_file_type_failure_is_unreadable() {
        assert!(matches!(check_entry(Err(err()), || Ok(info(false))), EntryCheck::Unreadable));
    }

    #[test]
    fn check_entry_stat_failure_on_real_file_is_unreadable() {
        assert!(matches!(check_entry(Ok((false, false)), || Err(err())), EntryCheck::Unreadable));
    }

    #[test]
    fn check_entry_dangling_link_is_unreadable_not_absent() {
        // Left out, the file the link stood for would look deleted and the other side's copy
        // would be deleted with it.
        assert!(matches!(check_entry(Ok((false, true)), || Err(err())), EntryCheck::Link));
    }

    #[test]
    fn check_entry_dir_link_is_unreadable_and_file_kept() {
        // Not followed, but it must not look absent: the other side's folder would be deleted.
        assert!(matches!(check_entry(Ok((false, true)), || Ok(info(true))), EntryCheck::Link));
        assert!(matches!(check_entry(Ok((true, false)), || Err(err())), EntryCheck::Dir));
        match check_entry(Ok((false, false)), || Ok(info(false))) {
            EntryCheck::File(f) => assert_eq!((f.size, f.mtime), (3, Some(7))),
            _ => panic!("expected a file"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn scan_tree_marks_a_junction_unreadable() {
        let tmp = scratch("scan-junction");
        std::fs::create_dir_all(tmp.join("real")).unwrap();
        std::fs::write(tmp.join("real/f.txt"), b"x").unwrap();
        let ok =
            std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(tmp.join("j")).arg(tmp.join("real")).output().is_ok_and(|o| o.status.success());
        if !ok {
            eprintln!("can't create a junction here; skipped");
            return;
        }
        let t = scan_tree(&tmp, &Exclusions::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!(t["j"], crate::sync::Node::Unreadable, "{t:?}");
        assert!(t.contains_key("real/f.txt") && !t.contains_key("j/f.txt"), "{t:?}");
        let _ = std::fs::remove_dir(tmp.join("j"));
    }

    /// Macs format their disks case-insensitive by default, like Windows; Linux's usual
    /// file systems tell case apart.
    #[test]
    fn usual_case_folding_per_system() {
        assert!(usually_folds_case("windows"));
        assert!(usually_folds_case("macos"));
        assert!(!usually_folds_case("linux"));
    }

    /// The usual drives of the system running the tests: whether a folder tells case apart is
    /// found out, not assumed from the system (an exFAT or SMB drive on Linux doesn't).
    #[test]
    fn case_folding_is_detected_per_folder() {
        let usual = usually_folds_case(std::env::consts::OS);
        let tmp = scratch("fold-probe");
        assert_eq!(folds_case(&tmp, [], true), usual);
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "the probe file is removed");
        // A folder that can't be written to: the system's usual answer.
        assert_eq!(folds_case(&tmp.join("missing"), [], true), usual);
        // Not allowed to write (a dry run): nothing is created.
        assert_eq!(folds_case(&tmp, [], false), usual);
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
        // A name already there answers it without writing anything.
        std::fs::write(tmp.join("Report.txt"), b"x").unwrap();
        let before = std::fs::metadata(&tmp).unwrap().modified().unwrap();
        assert_eq!(folds_case(&tmp, ["Report.txt"], true), usual);
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 1, "nothing written");
        assert_eq!(std::fs::metadata(&tmp).unwrap().modified().unwrap(), before);
        // Two names differing only in case can only be in a folder that tells them apart.
        assert!(!folds_case(&tmp, ["Report.txt", "report.txt"], true));
    }

    /// "Rename (keep both)" never picks a name another download is still writing: until it
    /// finishes, only its `.swftp-part` file exists.
    #[test]
    fn a_new_name_is_not_one_being_downloaded() {
        let tmp = scratch("unique-part");
        std::fs::write(tmp.join("invoice.pdf"), b"x").unwrap();
        std::fs::write(tmp.join("invoice (1).pdf.swftp-part"), b"partial").unwrap();
        assert_eq!(unique_path(&tmp.join("invoice.pdf")), tmp.join("invoice (2).pdf"));
    }

    /// A finished download replaces its target the way writing into it would have: a link
    /// keeps pointing at the updated file, and the file keeps its permissions (Linux) or its
    /// hidden attribute (Windows).
    #[test]
    fn a_finished_partial_file_takes_the_targets_place() {
        let tmp = std::env::temp_dir().join(format!("swftp-finish-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        // No target yet.
        let new = tmp.join("new.txt");
        std::fs::write(part_path(&new), b"fresh").unwrap();
        finish_part(&part_path(&new), &new).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), b"fresh");
        assert!(!part_path(&new).exists());

        let script = tmp.join("deploy.sh");
        std::fs::write(&script, b"old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
        }
        #[cfg(windows)]
        set_hidden(&script);
        std::fs::write(part_path(&script), b"new").unwrap();
        finish_part(&part_path(&script), &script).unwrap();
        assert_eq!(std::fs::read(&script).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o750);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&script).unwrap().file_attributes() & 2, 0, "still hidden");
        }

        #[cfg(unix)]
        {
            let real = tmp.join("real.conf");
            let link = tmp.join("link.conf");
            std::fs::write(&real, b"old").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            std::fs::write(part_path(&link), b"new").unwrap();
            finish_part(&part_path(&link), &link).unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "still a link");
            assert_eq!(std::fs::read(&real).unwrap(), b"new", "the file it points to is updated");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    fn set_hidden(p: &Path) {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        unsafe { windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(w.as_ptr(), 2) };
    }

    /// A name near the drive's length limit gets a short partial name in the same folder,
    /// the same one every time (so a download can resume it), still never uploaded.
    #[test]
    fn a_long_name_gets_a_short_partial_name() {
        let tmp = std::env::temp_dir().join(format!("swftp-longpart-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let long = tmp.join(format!("{}.bin", "a".repeat(250)));
        let part = part_path(&long);
        assert_eq!(part.parent(), long.parent());
        let pname = part.file_name().unwrap().to_string_lossy().to_string();
        assert!(pname.len() < 64 && pname.ends_with(".swftp-part"), "{pname}");
        assert_eq!(part, part_path(&long), "the same name every time");
        assert_ne!(part, part_path(&tmp.join(format!("{}.bim", "a".repeat(250)))), "different files differ");
        std::fs::write(&part, b"partial").expect("the partial file can be created");
        assert!(is_partial(&pname));
        // Short names keep the readable form.
        assert_eq!(part_path(Path::new("C:/x/report.docx")), PathBuf::from("C:/x/report.docx.swftp-part"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// An unfinished download's `.swftp-part` file is never uploaded or synced.
    #[test]
    fn partial_downloads_are_never_sent() {
        let tmp = scratch("part-skip");
        std::fs::create_dir_all(tmp.join("d")).unwrap();
        std::fs::write(tmp.join("d").join("big.iso.swftp-part"), b"x").unwrap();
        std::fs::write(tmp.join("d").join(".swftp-case-probe-0123"), b"").unwrap();
        std::fs::write(tmp.join("d").join("ok.txt"), b"x").unwrap();
        let rels: Vec<String> = walk(&tmp.join("d"), true, &Exclusions::default()).into_iter().map(|i| i.rel).collect();
        assert_eq!(rels, vec!["d".to_string(), "d/ok.txt".to_string()]);
        let t = scan_tree(&tmp, &Exclusions::default(), &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert!(t.contains_key("d/ok.txt") && !t.contains_key("d/big.iso.swftp-part"), "{t:?}");
    }

    #[test]
    fn items_the_trash_refuses_are_kept_and_returned() {
        let tmp = scratch("trash-refused");
        let (a, b) = (tmp.join("a.txt"), tmp.join("b.txt"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let items = vec![(a.display().to_string(), false), (b.display().to_string(), false)];
        let refused =
            trash_each_with(items, |p| if p.ends_with("b.txt") { Err("no trash here".into()) } else { std::fs::remove_file(p).map_err(|e| e.to_string()) });
        assert!(!a.exists(), "the trash took a.txt");
        assert!(b.exists(), "a file the trash refused is never deleted permanently");
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].0, b.display().to_string());
        assert!(refused[0].1.contains("no trash here"), "{refused:?}");
    }

    /// "Illegal byte sequence", the error for a name a file system won't store.
    #[cfg(unix)]
    fn libc_eilseq() -> i32 {
        if cfg!(any(target_os = "macos", target_os = "ios", target_os = "freebsd")) { 92 } else { 84 }
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_text_are_never_mangled() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = scratch("non-utf8");
        std::fs::create_dir_all(tmp.join("d")).unwrap();
        // macOS's APFS only stores names that are valid text, so such a file can't exist there.
        if let Err(e) = std::fs::write(tmp.join("d").join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), b"x") {
            assert_eq!(e.raw_os_error(), Some(libc_eilseq()), "{e}");
            eprintln!("this file system refuses names that aren't text; skipped");
            return;
        }
        std::fs::write(tmp.join("d").join("ok.txt"), b"x").unwrap();
        // A folder upload leaves it out (with the error reported) instead of sending a mangled name.
        let (items, skipped) = walk_reporting(&tmp.join("d"), true, &Exclusions::default());
        assert!(items.iter().all(|i| !i.rel.contains('\u{FFFD}')), "{:?}", items.iter().map(|i| &i.rel).collect::<Vec<_>>());
        assert!(items.iter().any(|i| i.rel == "d/ok.txt"));
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        // A sync scan can't trust the folder: nothing in it may be deleted on either side.
        let t = scan_tree(&tmp, &Exclusions::default(), &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(t["d"], crate::sync::Node::Unreadable, "{t:?}");
        assert!(t.keys().all(|k| !k.contains('\u{FFFD}')), "{t:?}");

        // At the top of a sync folder it can't make the whole scan fail: that one name can't
        // be synced (nor anything on the server it may be), the rest still can.
        let t = scan_tree(&tmp.join("d"), &Exclusions::default(), &std::sync::atomic::AtomicBool::new(false)).expect("the scan works");
        assert!(matches!(t["ok.txt"], crate::sync::Node::File(_)), "{t:?}");
        assert_eq!(t["caf\u{e9}.txt"], crate::sync::Node::Unreadable, "{t:?}");
        // Copying the folder locally reports it instead of leaving it out silently.
        let dest = tmp.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let (copied, errors) = copy_into(&[tmp.join("d")], &dest, &Exclusions::default());
        assert_eq!(copied, 1);
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn trash_failure_is_reported_and_deletes_permanently() {
        let tmp = scratch("trash-fallback");
        let f = tmp.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        let mut told = Vec::new();
        delete_with(&f, true, |_| Err("no trash here".into()), |m| told.push(m)).unwrap();
        assert!(!f.exists());
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("no trash here") && told[0].contains(&f.display().to_string()), "{told:?}");
    }

    #[test]
    fn scan_tree_stops_when_cancelled() {
        let tmp = scratch("scan-cancel");
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("sub/a"), "x").unwrap();
        let e = scan_tree(&tmp, &Exclusions::default(), &AtomicBool::new(true)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
    }
    #[test]
    fn scan_tree_root_missing_is_err() {
        let tmp = scratch("scan-missing");
        assert!(scan_tree(&tmp.join("nope"), &Exclusions::default(), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn walk_prunes_excluded_but_not_root() {
        let tmp = scratch("walk-ex");
        std::fs::create_dir_all(tmp.join("node_modules/a")).unwrap();
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        for f in ["node_modules/a/b.js", "node_modules/x.txt", "src/Thumbs.db", "src/main.rs"] {
            std::fs::write(tmp.join(f), b"x").unwrap();
        }
        // The root itself is what the user picked: it is walked even though it matches.
        let picked = walk(&tmp.join("node_modules"), true, &Exclusions::new(&["node_modules".into(), "a".into()]));
        assert_eq!(rels(&picked), vec!["node_modules".to_string(), "node_modules/x.txt".into()]);
        let all = rels(&walk(&tmp, true, &Exclusions::new(&["node_modules".into(), "thumbs.db".into()])));
        assert!(all.iter().all(|r| !r.contains("node_modules") && !r.contains("Thumbs.db")), "{all:?}");
        assert!(all.iter().any(|r| r.ends_with("src/main.rs")), "{all:?}");
    }

    #[test]
    fn copy_into_skips_excluded() {
        let tmp = scratch("copy-ex");
        let src = tmp.join("proj");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("keep.txt"), b"k").unwrap();
        std::fs::write(src.join("skip.tmp"), b"s").unwrap();
        let dst = tmp.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let (files, errors) = copy_into(std::slice::from_ref(&src), &dst, &Exclusions::new(&["*.tmp".into()]));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(files, 1);
        assert!(dst.join("proj/keep.txt").exists() && !dst.join("proj/skip.tmp").exists());
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("swftp-copy-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copies_files_and_folders_with_free_names() {
        let root = scratch("tree");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("folder/inner")).unwrap();
        std::fs::write(src.join("folder/a.txt"), "a").unwrap();
        std::fs::write(src.join("folder/inner/b.txt"), "b").unwrap();
        std::fs::write(src.join("loose.txt"), "l").unwrap();
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("loose.txt"), "already here").unwrap();

        let (files, errors) = copy_into(&[src.join("folder"), src.join("loose.txt")], &dst, &Exclusions::default());
        assert_eq!((files, errors.len()), (3, 0), "{errors:?}");
        assert_eq!(std::fs::read_to_string(dst.join("folder/a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dst.join("folder/inner/b.txt")).unwrap(), "b");
        assert_eq!(std::fs::read_to_string(dst.join("loose.txt")).unwrap(), "already here");
        assert_eq!(std::fs::read_to_string(dst.join("loose (1).txt")).unwrap(), "l");
        assert!(!std::fs::read_dir(&dst).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".swftp-part")));

        // Dropping a folder whose name has a dot onto itself again keeps the dot in place.
        std::fs::create_dir_all(src.join("my.photos")).unwrap();
        std::fs::create_dir_all(dst.join("my.photos")).unwrap();
        let (_, errors) = copy_into(&[src.join("my.photos")], &dst, &Exclusions::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert!(dst.join("my.photos (1)").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_to_copy_a_folder_into_itself() {
        let root = scratch("self");
        std::fs::create_dir_all(root.join("f/sub")).unwrap();
        let (files, errors) = copy_into(&[root.join("f")], &root.join("f/sub"), &Exclusions::default());
        assert_eq!(files, 0);
        assert_eq!(errors.len(), 1);
        assert!(!root.join("f/sub/f").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod opener_tests {
    use super::*;

    #[test]
    fn a_set_editor_always_opens_the_file() {
        for name in ["notes.txt", "app.js", "setup.exe"] {
            assert_eq!(downloaded_opener("code", Path::new(name), true), Opener::Editor, "{name}");
            assert_eq!(downloaded_opener("code", Path::new(name), false), Opener::Editor, "{name}");
        }
    }

    #[test]
    fn ordinary_files_open_with_their_default_program() {
        for name in ["notes.txt", "index.html", "photo.JPG", "style.css", "README", "archive.tar.gz"] {
            assert_eq!(downloaded_opener("", Path::new(name), true), Opener::Default, "{name}");
            assert_eq!(downloaded_opener(" ", Path::new(name), false), Opener::Default, "{name}");
        }
    }

    #[test]
    fn files_the_system_would_run_are_never_opened_with_their_default_program() {
        for name in [
            "app.js",
            "x.VBS",
            "run.bat",
            "run.cmd",
            "setup.exe",
            "page.hta",
            "s.ps1",
            "i.msi",
            "l.lnk",
            "u.url",
            "a.desktop",
            "x.scr",
            "y.wsf",
            "z.jar",
            "q.py",
            "deploy.sh",
            "help.chm",
            "c.wsc",
            "c.sct",
            "c.ws",
            "z.pyz",
            "z.pyzw",
            "t.theme",
            "t.themepack",
            "d.diagcab",
            "l.library-ms",
            "s.search-ms",
            "disk.iso",
            "disk.img",
            "disk.vhd",
            "disk.vhdx",
            "p.msix",
            "p.appx",
            "p.appinstaller",
            "x.xll",
            "r.rdp",
            "j.jnlp",
            "notes.txt.js",
        ] {
            assert_eq!(downloaded_opener("", Path::new(name), true), Opener::Notepad, "{name} on Windows");
            assert_eq!(downloaded_opener("", Path::new(name), false), Opener::Refuse, "{name} elsewhere");
        }
    }
}

#[cfg(all(test, windows))]
mod zone_tests {
    use super::*;

    #[test]
    fn a_downloaded_file_is_marked_as_coming_from_the_internet() {
        let dir = std::env::temp_dir().join(format!("swftp-zone-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.js");
        std::fs::write(&path, "x").unwrap();
        mark_from_internet(&path).unwrap();
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let zone = std::fs::read_to_string(PathBuf::from(stream)).unwrap();
        assert!(zone.contains("[ZoneTransfer]") && zone.contains("ZoneId=3"), "{zone}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x", "the file itself is unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
