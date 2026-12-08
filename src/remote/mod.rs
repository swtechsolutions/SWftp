//! Protocol abstraction. Every backend (FTP/FTPS, SFTP, S3) implements [`RemoteFs`].

pub mod ftp;
pub mod proxy;
pub mod s3;
pub mod sftp;
pub mod tls;

use std::path::Path;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;

use crate::backend::{Backend, LogLevel, TransferCtl};
use crate::config::Site;
use crate::exclude::Exclusions;
use crate::model::{Entry, Protocol, rjoin};

/// Everything needed to open a connection: the site plus its resolved secret.
#[derive(Clone)]
pub struct ConnectParams {
    pub site: Site,
    pub password: String,
}

impl ConnectParams {
    pub fn label(&self) -> String {
        if self.site.name.is_empty() { self.site.host.clone() } else { self.site.name.clone() }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub chmod: bool,
    pub raw_commands: bool,
    pub resume_upload: bool,
    /// Directories must exist before files can be uploaded into them.
    pub needs_mkdir: bool,
}

#[async_trait]
pub trait RemoteFs: Send {
    fn capabilities(&self) -> Capabilities;
    /// Initial / home directory after login.
    async fn home(&mut self) -> Result<String>;
    async fn list(&mut self, path: &str) -> Result<Vec<Entry>>;
    /// Returns `None` if the path does not exist.
    async fn stat(&mut self, path: &str) -> Result<Option<Entry>>;
    async fn mkdir(&mut self, path: &str) -> Result<()>;
    async fn delete_file(&mut self, path: &str) -> Result<()>;
    /// Remove an (already emptied) directory.
    async fn delete_dir(&mut self, path: &str) -> Result<()>;
    async fn rename(&mut self, from: &str, to: &str, is_dir: bool) -> Result<()>;
    async fn chmod(&mut self, _path: &str, _mode: u32) -> Result<()> {
        bail!("Changing permissions is not supported by this protocol")
    }
    async fn raw_command(&mut self, _cmd: &str) -> Result<String> {
        bail!("Custom commands are not supported by this protocol")
    }
    async fn download(&mut self, remote: &str, local: &Path, offset: u64, ctl: &TransferCtl) -> Result<()>;
    async fn upload(&mut self, local: &Path, remote: &str, offset: u64, ctl: &TransferCtl) -> Result<()>;
    /// Optionally set the modification time of a remote file after upload.
    async fn set_mtime(&mut self, _path: &str, _mtime: std::time::SystemTime) -> Result<()> {
        Ok(())
    }
    /// How precisely this connection reports modification times.
    fn mtime_precision(&self) -> crate::sync::TimePrecision {
        crate::sync::TimePrecision::Seconds
    }
    async fn keepalive(&mut self) -> Result<()>;
    async fn close(&mut self);
}

pub type Conn = Box<dyn RemoteFs>;

/// Open a connection for the given site.
pub async fn connect(p: &ConnectParams, be: &Backend) -> Result<Conn> {
    let label = p.label();
    be.log(LogLevel::Status, &label, format!("Connecting to {} ...", p.site.display_host()));
    let timeout = be.timeout() * 2;
    let fut = async {
        let c: Conn = match p.site.protocol {
            Protocol::Ftp => Box::new(ftp::FtpFs::connect(p, be).await?),
            Protocol::Sftp => Box::new(sftp::SftpFs::connect(p, be).await?),
            Protocol::S3 => Box::new(s3::S3Fs::connect(p, be).await?),
        };
        Ok::<Conn, anyhow::Error>(c)
    };
    // Host-key / certificate prompts can take a while, so the overall timeout is generous.
    match tokio::time::timeout(timeout + std::time::Duration::from_secs(300), fut).await {
        Ok(Ok(c)) => {
            be.log(LogLevel::Success, &label, "Connected");
            Ok(c)
        }
        Ok(Err(e)) => {
            be.log(LogLevel::Error, &label, format!("Connection failed: {e:#}"));
            Err(e)
        }
        Err(_) => {
            be.log(LogLevel::Error, &label, "Connection timed out");
            bail!("Connection timed out")
        }
    }
}

/// Whether renaming `from` to `to` would replace a different, existing file or directory.
pub async fn rename_target_taken(conn: &mut Conn, from: &str, to: &str) -> Result<bool> {
    if to.eq_ignore_ascii_case(from) {
        // A case-only change. On a case-insensitive server the target "exists" as the source
        // itself, so look for an entry with exactly the new name instead.
        let name = crate::model::rname(to);
        return Ok(conn.list(&crate::model::rparent(to)).await?.iter().any(|e| e.name == name));
    }
    if conn.stat(to).await?.is_some() {
        return Ok(true);
    }
    // `stat` doesn't see directories on S3 (a prefix has no object) or on most FTP servers
    // (SIZE fails), so confirm with the parent's listing. If that fails the answer is unknown,
    // and guessing "free" could merge one folder into another on S3, so refuse instead.
    let name = crate::model::rname(to);
    let parent = crate::model::rparent(to);
    let entries = conn.list(&parent).await.with_context(|| format!("Couldn't check whether {to} already exists"))?;
    Ok(entries.iter().any(|e| e.name == name))
}

/// A file found by a recursive walk of a remote directory.
#[derive(Debug, Clone)]
pub struct TreeItem {
    pub remote: String,
    /// Path relative to the walk root, '/'-separated, including the root's own name.
    pub rel: String,
    pub size: u64,
    pub is_dir: bool,
    pub modified: Option<chrono::DateTime<chrono::Local>>,
}

/// Recursively list `root` (a directory) on the remote side.
pub async fn walk(conn: &mut Conn, root: &str, root_rel: &str, out: &mut Vec<TreeItem>, follow_links: bool) -> Result<()> {
    walk_each(conn, root, root_rel, out, follow_links, &Exclusions::default(), |_| true).await
}

/// Like [`walk`], but calls `after_dir` with `out` after each directory is listed, so a
/// caller can hand finished items on (and drain `out`) while a big tree is still walking.
/// A directory's own item always comes before its contents. The walk stops early (still
/// `Ok`) when `after_dir` returns false. Entries matching `ex` are skipped (a matching folder
/// is never listed); `root` itself is never checked.
pub async fn walk_each(
    conn: &mut Conn,
    root: &str,
    root_rel: &str,
    out: &mut Vec<TreeItem>,
    follow_links: bool,
    ex: &Exclusions,
    mut after_dir: impl FnMut(&mut Vec<TreeItem>) -> bool,
) -> Result<()> {
    let mut stack = vec![(root.to_string(), root_rel.to_string(), 0usize)];
    while let Some((dir, rel, depth)) = stack.pop() {
        out.push(TreeItem { remote: dir.clone(), rel: rel.clone(), size: 0, is_dir: true, modified: None });
        if depth > 64 {
            continue; // guard against symlink loops
        }
        for e in conn.list(&dir).await? {
            if ex.is_excluded(&e.name) {
                continue;
            }
            let path = rjoin(&dir, &e.name);
            let r = format!("{}/{}", rel, e.name);
            if e.is_dir() {
                if e.is_link() && !follow_links {
                    continue;
                }
                stack.push((path, r, depth + 1));
            } else {
                out.push(TreeItem { remote: path, rel: r, size: e.size, is_dir: false, modified: e.modified });
            }
        }
        if !after_dir(out) {
            break;
        }
    }
    Ok(())
}

/// Everything under `root` as a sync tree, keys relative to `root`. Entries matching `ex` are
/// skipped (`root` itself is never checked). A folder that can't be listed is `Unreadable`,
/// except `root`, whose failure is an error. `progress` gets the number of files found so far
/// after each folder; returning false stops the scan with a "cancelled" error.
pub async fn scan_tree(
    conn: &mut Conn,
    root: &str,
    ex: &Exclusions,
    follow_links: bool,
    mut progress: impl FnMut(usize) -> bool,
) -> Result<crate::sync::Tree> {
    use crate::sync::{FileState, Node, TimePrecision};
    let precision = conn.mtime_precision();
    let mut tree = crate::sync::Tree::new();
    let mut files = 0usize;
    let mut stack = vec![(root.to_string(), String::new(), 0usize)];
    while let Some((dir, rel, depth)) = stack.pop() {
        if depth > 64 {
            tree.insert(rel, Node::Unreadable); // symlink loop guard
            continue;
        }
        let entries = match conn.list(&dir).await {
            Ok(e) => e,
            Err(e) if rel.is_empty() => return Err(e),
            Err(_) => {
                tree.insert(rel, Node::Unreadable);
                continue;
            }
        };
        if !rel.is_empty() {
            tree.insert(rel.clone(), Node::Dir);
        }
        for e in entries {
            if ex.is_excluded(&e.name) {
                continue;
            }
            let key = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir() {
                if e.is_link() && !follow_links {
                    continue;
                }
                stack.push((rjoin(&dir, &e.name), key, depth + 1));
            } else {
                use chrono::Timelike;
                let precision = match &e.modified {
                    Some(t) if precision == TimePrecision::Minutes && t.num_seconds_from_midnight() == 0 => TimePrecision::Day,
                    _ => precision,
                };
                let mtime = e.modified.map(|t| t.timestamp());
                tree.insert(key, Node::File(FileState { size: e.size, mtime, precision }));
                files += 1;
            }
        }
        if !progress(files) {
            bail!("cancelled");
        }
    }
    Ok(tree)
}

/// Recursively delete a remote path.
pub async fn delete_recursive(conn: &mut Conn, path: &str, is_dir: bool, be: &Backend, label: &str) -> Result<()> {
    if !is_dir {
        be.log(LogLevel::Command, label, format!("Deleting {path}"));
        return conn.delete_file(path).await;
    }
    // Files (and symlinks, including links to directories: the link is removed, never the
    // target's contents) are deleted while walking; directories afterwards, deepest first.
    let mut dirs = Vec::new();
    let mut stack = vec![path.to_string()];
    while let Some(dir) = stack.pop() {
        for e in conn.list(&dir).await? {
            let p = rjoin(&dir, &e.name);
            if e.is_dir() && !e.is_link() {
                stack.push(p);
            } else {
                be.log(LogLevel::Command, label, format!("Deleting {p}"));
                conn.delete_file(&p).await?;
            }
        }
        dirs.push(dir);
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
    for d in dirs {
        be.log(LogLevel::Command, label, format!("Removing directory {d}"));
        conn.delete_dir(&d).await?;
    }
    Ok(())
}
