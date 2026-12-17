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
    /// A listing for a sync scan, which must see every entry (hidden ones too). The flag is
    /// false when the listing may be missing entries (a line that couldn't be parsed): the
    /// scan then treats the folder as unreadable, never as holding fewer files.
    async fn list_for_sync(&mut self, path: &str) -> Result<(Vec<Entry>, bool)> {
        Ok((self.list(path).await?, true))
    }
    /// One file's entry exactly as a sync listing of its folder shows it, when the server can
    /// list a single file. `Ok(None)` means it can't (or not this name): list the folder.
    async fn list_one(&mut self, _path: &str) -> Result<Option<Entry>> {
        Ok(None)
    }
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
    /// False once the connection must not be used again (an FTP command got no answer in
    /// time): it is then never kept for reuse, even after a job that otherwise succeeded.
    fn usable(&self) -> bool {
        true
    }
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

/// A name a server may list as one entry of a folder: not empty, not "." or "..", and without
/// '/' or NUL. Anything else would be read as a path.
pub fn is_entry_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// Everything under `root` as a sync tree, keys relative to `root`. Entries matching `ex` are
/// skipped (`root` itself is never checked). A folder that can't be listed is `Unreadable`,
/// except `root`, whose failure is an error. `progress` gets the number of files found so far
/// after each folder; returning false stops the scan with a "cancelled" error.
pub async fn scan_tree(conn: &mut Conn, root: &str, ex: &Exclusions, follow_links: bool, progress: impl FnMut(usize) -> bool) -> Result<crate::sync::Tree> {
    scan_dyn(&mut **conn, root, ex, follow_links, progress).await
}

async fn scan_dyn(
    conn: &mut dyn RemoteFs,
    root: &str,
    ex: &Exclusions,
    follow_links: bool,
    mut progress: impl FnMut(usize) -> bool,
) -> Result<crate::sync::Tree> {
    use crate::sync::{FileState, Node};
    let mut tree = crate::sync::Tree::new();
    let mut files = 0usize;
    let mut stack = vec![(root.to_string(), String::new(), 0usize)];
    while let Some((dir, rel, depth)) = stack.pop() {
        if depth > 64 {
            tree.insert(rel, Node::Unreadable); // symlink loop guard
            continue;
        }
        let entries = match conn.list_for_sync(&dir).await {
            // A name that isn't one entry ('/' or NUL in it, "." or "..") would put files
            // outside the folder: the listing can't be trusted, like one with unreadable lines.
            Ok((e, true)) if e.iter().all(|e| is_entry_name(&e.name)) => e,
            Ok((_, true)) if rel.is_empty() => {
                bail!("The listing of {dir} has a name that isn't a single file or folder, so it can't be synced safely")
            }
            Ok((_, true)) => {
                tree.insert(rel, Node::Unreadable);
                continue;
            }
            Ok((_, false)) if rel.is_empty() => {
                bail!("The listing of {dir} had lines that couldn't be read, so it can't be synced safely")
            }
            Ok((_, false)) => {
                // Entries may be missing: nothing here may look deleted.
                tree.insert(rel, Node::Unreadable);
                continue;
            }
            Err(e) if rel.is_empty() => return Err(e),
            Err(e) => {
                // One folder refusing is Unreadable, but a dead connection fails everything:
                // probe the root so the session can reconnect and retry instead.
                if let Err(probe) = conn.list(root).await {
                    return Err(probe.context(e));
                }
                tree.insert(rel, Node::Unreadable);
                continue;
            }
        };
        // Asked after the listing: an FTP server without MLSD falls back to LIST during it.
        let precision = conn.mtime_precision();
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
                    // Not followed, but not absent either: nothing under it may be deleted on
                    // the other side.
                    tree.insert(key, Node::Unreadable);
                    continue;
                }
                stack.push((rjoin(&dir, &e.name), key, depth + 1));
            } else {
                let precision = listed_precision(e.modified.as_ref(), precision);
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

/// The precision of one listed time on a connection with `precision`. A LIST entry showing
/// only a date (older files) is UTC midnight, as suppaftp parses LIST times as UTC civil time.
pub fn listed_precision(modified: Option<&chrono::DateTime<chrono::Local>>, precision: crate::sync::TimePrecision) -> crate::sync::TimePrecision {
    use crate::sync::TimePrecision;
    match modified {
        Some(t) if precision == TimePrecision::Minutes && t.naive_utc().time() == chrono::NaiveTime::MIN => TimePrecision::Day,
        _ => precision,
    }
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

#[cfg(test)]
mod scan_tests {
    use std::collections::{HashMap, HashSet};

    use chrono::{Local, TimeZone, Utc};

    use super::*;
    use crate::model::EntryKind;
    use crate::sync::{FileState, Node, TimePrecision};

    /// A remote with scripted folders. Listing a folder in `failing` is an error; the root fails
    /// from its `root_fails_from`th listing on; listing `flip_on` makes the precision Minutes.
    #[derive(Default)]
    struct Fake {
        dirs: HashMap<String, Vec<Entry>>,
        failing: HashSet<String>,
        root: String,
        root_lists: usize,
        root_fails_from: Option<usize>,
        flip_on: Option<String>,
        minutes: bool,
        /// Folders whose sync listing had a line that couldn't be parsed.
        incomplete: HashSet<String>,
    }

    /// `h:m` is UTC civil time, as suppaftp parses LIST times.
    fn entry(name: &str, kind: EntryKind, h: u32, m: u32) -> Entry {
        let modified = Some(Utc.with_ymd_and_hms(2024, 5, 6, h, m, 0).unwrap().with_timezone(&Local));
        Entry { name: name.into(), kind, size: 5, modified, perms: None, owner: None }
    }
    fn file(name: &str) -> Entry {
        entry(name, EntryKind::File, 12, 30)
    }
    fn dir(name: &str) -> Entry {
        entry(name, EntryKind::Dir, 12, 30)
    }

    #[async_trait]
    impl RemoteFs for Fake {
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        async fn home(&mut self) -> Result<String> {
            Ok("/".into())
        }
        async fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
            if path == self.root {
                self.root_lists += 1;
                if self.root_fails_from.is_some_and(|n| self.root_lists >= n) {
                    bail!("root gone");
                }
            }
            if self.flip_on.as_deref() == Some(path) {
                self.minutes = true;
            }
            if self.failing.contains(path) {
                bail!("permission denied");
            }
            self.dirs.get(path).cloned().ok_or_else(|| anyhow::anyhow!("no such folder {path}"))
        }
        async fn list_for_sync(&mut self, path: &str) -> Result<(Vec<Entry>, bool)> {
            let entries = self.list(path).await?;
            Ok((entries, !self.incomplete.contains(path)))
        }
        async fn stat(&mut self, _path: &str) -> Result<Option<Entry>> {
            Ok(None)
        }
        async fn mkdir(&mut self, _path: &str) -> Result<()> {
            Ok(())
        }
        async fn delete_file(&mut self, _path: &str) -> Result<()> {
            Ok(())
        }
        async fn delete_dir(&mut self, _path: &str) -> Result<()> {
            Ok(())
        }
        async fn rename(&mut self, _from: &str, _to: &str, _is_dir: bool) -> Result<()> {
            Ok(())
        }
        async fn download(&mut self, _r: &str, _l: &Path, _o: u64, _c: &TransferCtl) -> Result<()> {
            Ok(())
        }
        async fn upload(&mut self, _l: &Path, _r: &str, _o: u64, _c: &TransferCtl) -> Result<()> {
            Ok(())
        }
        fn mtime_precision(&self) -> TimePrecision {
            if self.minutes { TimePrecision::Minutes } else { TimePrecision::Seconds }
        }
        async fn keepalive(&mut self) -> Result<()> {
            Ok(())
        }
        async fn close(&mut self) {}
    }

    fn fake(root_entries: Vec<Entry>) -> Fake {
        let mut f = Fake { root: "/r".into(), ..Default::default() };
        f.dirs.insert("/r".into(), root_entries);
        f
    }

    fn scan(f: &mut Fake, ex: &Exclusions, progress: impl FnMut(usize) -> bool) -> Result<crate::sync::Tree> {
        scan_links(f, ex, true, progress)
    }

    fn scan_links(f: &mut Fake, ex: &Exclusions, follow: bool, mut progress: impl FnMut(usize) -> bool) -> Result<crate::sync::Tree> {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(scan_dyn(f, "/r", ex, follow, &mut progress))
    }

    #[test]
    fn incomplete_listing_marks_folder_unreadable() {
        let mut f = fake(vec![dir("site"), file("a.txt")]);
        f.dirs.insert("/r/site".into(), vec![file("index.html")]);
        f.incomplete.insert("/r/site".into());
        let t = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
        assert_eq!(t["site"], Node::Unreadable);
        assert!(!t.contains_key("site/index.html"), "{t:?}");
        assert!(t.contains_key("a.txt"));
    }

    #[test]
    fn names_that_are_not_one_entry_make_the_folder_unreadable() {
        // A hostile server can list names with '/' or '..' in them: synced as they are, they'd
        // write outside the sync folder.
        for bad in ["../../evil.txt", "a/b", "..", ".", "", "x\0y"] {
            let mut f = fake(vec![dir("site"), file("a.txt")]);
            f.dirs.insert("/r/site".into(), vec![file("ok.txt"), file(bad)]);
            let t = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
            assert_eq!(t["site"], Node::Unreadable, "{bad:?}: {t:?}");
            assert!(!t.keys().any(|k| k.starts_with("site/")), "{bad:?}: {t:?}");
            assert!(t.contains_key("a.txt"));
        }
    }

    #[test]
    fn a_root_listing_with_a_name_that_climbs_out_is_an_error() {
        let mut f = fake(vec![file("a.txt"), file("../evil.txt")]);
        assert!(scan(&mut f, &Exclusions::default(), |_| true).is_err());
    }

    #[test]
    fn incomplete_root_listing_is_an_error() {
        let mut f = fake(vec![file("a.txt")]);
        f.incomplete.insert("/r".into());
        assert!(scan(&mut f, &Exclusions::default(), |_| true).is_err());
    }

    #[test]
    fn two_way_never_deletes_what_an_incomplete_listing_missed() {
        use crate::sync::{Action, Record, SyncMode, SyncOptions, build_plan};
        // The server's listing of "site" lost `.htaccess` (hidden, or a line that didn't parse).
        let mut f = fake(vec![dir("site")]);
        f.dirs.insert("/r/site".into(), vec![file("index.html")]);
        f.incomplete.insert("/r/site".into());
        let remote = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
        let st = FileState { size: 5, mtime: Some(1), precision: TimePrecision::Seconds };
        let mut local = crate::sync::Tree::new();
        local.insert("site".into(), Node::Dir);
        local.insert("site/.htaccess".into(), Node::File(st));
        local.insert("site/index.html".into(), Node::File(st));
        let mut record = Record::default();
        record.dirs.insert("site".into());
        record.files.insert("site/.htaccess".into(), (st, st));
        record.files.insert("site/index.html".into(), (st, st));
        let plan = build_plan(&local, &remote, Some(&record), SyncOptions { mode: SyncMode::TwoWay, delete: false }, false);
        assert!(!plan.items.iter().any(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote)), "{:?}", plan.items);
    }

    #[test]
    fn folder_link_not_followed_is_unreadable() {
        let mut f = fake(vec![entry("ln", EntryKind::Link { to_dir: true }, 1, 0), file("a.txt")]);
        let t = scan_links(&mut f, &Exclusions::default(), false, |_| true).unwrap();
        assert_eq!(t["ln"], Node::Unreadable);
        assert!(t.contains_key("a.txt"));
    }

    fn prec(t: &crate::sync::Tree, key: &str) -> TimePrecision {
        match &t[key] {
            Node::File(FileState { precision, .. }) => *precision,
            n => panic!("{key}: {n:?}"),
        }
    }

    #[test]
    fn unreadable_subfolder_is_marked_and_siblings_scanned() {
        let mut f = fake(vec![dir("bad"), dir("good")]);
        f.dirs.insert("/r/good".into(), vec![file("x.txt")]);
        f.failing.insert("/r/bad".into());
        let t = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
        assert_eq!(t["bad"], Node::Unreadable);
        assert_eq!(t["good"], Node::Dir);
        assert!(t.contains_key("good/x.txt"), "{t:?}");
    }

    #[test]
    fn root_list_failure_is_an_error() {
        let mut f = fake(vec![]);
        f.failing.insert("/r".into());
        assert!(scan(&mut f, &Exclusions::default(), |_| true).is_err());
    }

    #[test]
    fn dead_connection_mid_scan_is_an_error_not_unreadable() {
        let mut f = fake(vec![dir("a")]);
        f.failing.insert("/r/a".into());
        f.root_fails_from = Some(2); // the probe of the root fails too
        assert!(scan(&mut f, &Exclusions::default(), |_| true).is_err());
    }

    #[test]
    fn excluded_folder_is_pruned_with_its_subtree() {
        // "node_modules" isn't scripted, so listing it would make it Unreadable.
        let mut f = fake(vec![dir("node_modules"), file("keep.txt"), file("skip.tmp")]);
        let ex = Exclusions::new(&["node_modules".into(), "*.tmp".into()]);
        let t = scan(&mut f, &ex, |_| true).unwrap();
        assert_eq!(t.keys().map(|k| k.as_str()).collect::<Vec<_>>(), vec!["keep.txt"]);
    }

    #[test]
    fn minutes_precision_marks_midnight_as_day() {
        let mut f = fake(vec![entry("mid.txt", EntryKind::File, 0, 0), entry("late.txt", EntryKind::File, 0, 1)]);
        f.minutes = true;
        let t = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
        assert_eq!(prec(&t, "mid.txt"), TimePrecision::Day);
        assert_eq!(prec(&t, "late.txt"), TimePrecision::Minutes);
    }

    #[test]
    fn precision_change_mid_scan_is_picked_up() {
        let mut f = fake(vec![dir("d"), entry("a.txt", EntryKind::File, 0, 1)]);
        f.dirs.insert("/r/d".into(), vec![entry("b.txt", EntryKind::File, 0, 0)]);
        f.flip_on = Some("/r/d".into()); // listing "d" falls back to plain LIST
        let t = scan(&mut f, &Exclusions::default(), |_| true).unwrap();
        assert_eq!(prec(&t, "a.txt"), TimePrecision::Seconds);
        assert_eq!(prec(&t, "d/b.txt"), TimePrecision::Day);
    }

    #[test]
    fn progress_counts_up_and_false_cancels() {
        let mut f = fake(vec![dir("d1"), dir("d2"), file("r.txt")]);
        f.dirs.insert("/r/d1".into(), vec![file("a")]);
        f.dirs.insert("/r/d2".into(), vec![file("b")]);
        let mut seen = Vec::new();
        let r = scan(&mut f, &Exclusions::default(), |n| {
            seen.push(n);
            seen.len() < 2
        });
        assert_eq!(seen, vec![1, 2]);
        assert!(format!("{:#}", r.unwrap_err()).contains("cancelled"));
    }
}
