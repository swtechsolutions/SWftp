//! Local filesystem helpers for the left-hand pane.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};

use crate::model::{Entry, EntryKind};

/// The pseudo-path used for "This PC" (list of drives) on Windows.
pub const DRIVES: &str = "";

pub fn home_dir() -> String {
    directories::UserDirs::new()
        .map(|u| u.home_dir().to_string_lossy().to_string())
        .unwrap_or_else(|| if cfg!(windows) { "C:\\".into() } else { "/".into() })
}

pub fn is_hidden(path: &Path, name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(m) = std::fs::symlink_metadata(path) {
            return m.file_attributes() & 0x2 != 0; // FILE_ATTRIBUTE_HIDDEN
        }
    }
    let _ = path;
    false
}

#[cfg(windows)]
fn list_drives() -> Vec<Entry> {
    (b'A'..=b'Z')
        .filter_map(|c| {
            let root = format!("{}:\\", c as char);
            if Path::new(&root).exists() {
                Some(Entry { name: root, kind: EntryKind::Dir, size: 0, modified: None, perms: None, owner: None })
            } else {
                None
            }
        })
        .collect()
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
        let full = item.path();
        if !show_hidden && is_hidden(&full, &name) {
            continue;
        }
        let Ok(lmeta) = std::fs::symlink_metadata(&full) else { continue };
        let is_link = lmeta.file_type().is_symlink();
        let meta = if is_link { std::fs::metadata(&full).unwrap_or(lmeta.clone()) } else { lmeta.clone() };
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

/// A local file found while walking a directory for upload.
pub struct LocalItem {
    pub path: PathBuf,
    /// '/'-separated relative path, starting with the root directory's name.
    pub rel: String,
    pub size: u64,
    pub is_dir: bool,
}

pub fn walk(root: &Path, show_hidden: bool) -> Vec<LocalItem> {
    let mut out = Vec::new();
    let root_name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut stack = vec![(root.to_path_buf(), root_name)];
    while let Some((dir, rel)) = stack.pop() {
        out.push(LocalItem { path: dir.clone(), rel: rel.clone(), size: 0, is_dir: true });
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            let p = item.path();
            if !show_hidden && is_hidden(&p, &name) {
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
    out
}

pub fn delete(path: &Path, to_trash: bool) -> Result<()> {
    if to_trash {
        match trash::delete(path) {
            Ok(()) => return Ok(()),
            Err(e) => log::warn!("Moving to trash failed ({e}); deleting permanently"),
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

/// Find a free "name (n).ext" variant of `path`.
pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for n in 1..10_000 {
        let cand = dir.join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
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
