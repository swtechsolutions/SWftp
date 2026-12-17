//! Running a sync plan: planning from both scans, then what happens after Start (saving the
//! two-way record, queueing the work, following the record as items finish, counting the
//! outcomes). Shared by the app and `swftp-cli`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::config::OverwriteAction;
use crate::model::rjoin;
use crate::remote::ConnectParams;
use crate::sync::{Node, Op, OpKind, Plan, Record, SyncMode, SyncOptions, Tree};
use crate::transfer::{self, After, Completed, Direction, Kind, NewTransfer, TransferQueue};

/// A planned sync, ready for its preview or to start.
pub struct Prepared {
    pub plan: Plan,
    pub local: Tree,
    pub remote: Tree,
    /// Where the folder pair's record lives (two-way only).
    pub record_path: Option<PathBuf>,
    pub record: Option<Record>,
    /// Why the record couldn't be read, when it exists but is damaged or locked.
    pub record_problem: Option<String>,
    /// Nothing to do and nothing to show.
    pub in_sync: bool,
    /// The server, noted in the record a run saves ([`crate::config::Site::endpoint`]).
    pub endpoint: String,
    /// The record as read from disk, also when it was made with another server (and so not
    /// used): what Start compares against to tell whether another run saved one since.
    pub read_as: Option<Record>,
}

/// Loads the folder pair's record (two-way) and builds the plan as the app always has, with
/// names matched ignoring case where the local folder does (see [`crate::local::folds_case`],
/// answered from the scanned names where it can; `may_write` false, as in a dry run, never
/// creates a probe file).
pub fn prepare(site: &crate::config::Site, local_root: &Path, remote_root: &str, opts: SyncOptions, local: Tree, remote: Tree, may_write: bool) -> Prepared {
    let record_path = (opts.mode == SyncMode::TwoWay).then(|| crate::sync::record_path(site.id, &local_root.to_string_lossy(), remote_root));
    let top = local.keys().filter(|k| !k.contains('/')).map(String::as_str);
    let fold = crate::local::folds_case(local_root, top, may_write);
    let server_tells_case = site.protocol == crate::model::Protocol::S3;
    prepare_at(record_path, &site.endpoint(), opts, local, remote, fold, server_tells_case)
}

/// [`prepare`] with the record's path already worked out (`None` outside two-way). A record
/// made with another server than `endpoint` is treated like a damaged one: set aside, and
/// the run planned as a first sync, which deletes nothing.
pub(crate) fn prepare_at(
    record_path: Option<PathBuf>,
    endpoint: &str,
    opts: SyncOptions,
    local: Tree,
    mut remote: Tree,
    fold_case: bool,
    server_tells_case: bool,
) -> Prepared {
    let (read_as, record, record_problem) = match record_path.as_deref().map(crate::sync::load_record) {
        Some(Ok(Some(r))) if !r.endpoint.is_empty() && r.endpoint != endpoint => {
            let why = format!("it was made with {}, and the site now connects to {endpoint}", r.endpoint);
            (Some(r), None, Some(why))
        }
        Some(Ok(record)) => (record.clone(), record, None),
        Some(Err(e)) => (None, None, Some(format!("{e:#}"))),
        None => (None, None, None),
    };
    if opts.mode != SyncMode::Upload {
        leave_out_unsafe_names(&mut remote);
    }
    let plan = crate::sync::build_plan_with(&local, &remote, record.as_ref(), opts, fold_case, server_tells_case);
    let in_sync = already_in_sync(&plan, &local, &remote);
    Prepared { plan, local, remote, record_path, record, record_problem, in_sync, endpoint: endpoint.to_string(), read_as }
}

/// Download and two-way write server names locally: an entry whose name can't be a local name
/// (see [`crate::local::safe_name`]) becomes can't-sync, with nothing under it scanned,
/// transferred or deleted. Uploads write nothing locally and keep such names.
fn leave_out_unsafe_names(remote: &mut Tree) {
    // Every part of the key, not just the last: a server name like "../../x" is several parts.
    let bad: Vec<String> = remote.keys().filter(|k| k.split('/').any(|name| !crate::local::safe_name(name))).cloned().collect();
    for key in bad {
        let prefix = format!("{key}/");
        remote.retain(|k, _| !k.starts_with(&prefix));
        if remote.contains_key(&key) {
            remote.insert(key, Node::Unreadable);
        }
    }
}

impl Prepared {
    /// Two-way: the folder pair's record is no longer what this preview read (another run synced
    /// the pair since). Starting would then save a record built on the stale one. Read again
    /// from disk; always false outside two-way.
    pub fn record_changed_since_preview(&self) -> bool {
        let Some(path) = &self.record_path else { return false };
        let unreadable = self.record_problem.is_some() && self.read_as.is_none();
        record_changed(self.read_as.as_ref(), unreadable, &crate::sync::load_record(path))
    }
}

/// Whether the record read `now` differs from what the preview read: its value, or (when it
/// couldn't be read) that it still can't be. Unreadable now but readable then counts as changed.
pub fn record_changed(at_preview: Option<&Record>, unreadable_at_preview: bool, now: &anyhow::Result<Option<Record>>) -> bool {
    match now {
        Ok(record) => unreadable_at_preview || record.as_ref() != at_preview,
        Err(_) => !unreadable_at_preview,
    }
}

/// The notice when another run holds the folder pair's lock.
pub const PAIR_BUSY: &str = "This folder pair is being synced by SWftp or another scheduled run";

/// Outcome counts for the summary.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Tally {
    pub uploaded: usize,
    pub downloaded: usize,
    pub folders_made: usize,
    /// Files deleted; deleted folders are counted in `folders_deleted`.
    pub deleted: usize,
    pub folders_deleted: usize,
    pub changed_since_preview: usize,
    /// Skips for any other reason: `(rel path, reason)`.
    pub other_skipped: Vec<(String, String)>,
    /// `(rel path, error)`
    pub failed: Vec<(String, String)>,
}

/// A started sync run: its queued items, and for two-way the record that follows them.
pub struct Run {
    run_id: u64,
    record_path: Option<PathBuf>,
    record: Option<Record>,
    /// The op behind each queued transfer still pending.
    ops_by_transfer: HashMap<u64, Op>,
    /// The record changed since it was last written.
    dirty: bool,
    last_save: Instant,
    /// A record save has failed during this run.
    save_failed: bool,
    /// Orders this run's record saves, and holds a failure from the background.
    saver: Arc<RecordSaver>,
    pub tally: Tally,
    total: usize,
    done: usize,
    /// Why an unreadable record couldn't be set aside at start (it is then overwritten).
    pub set_aside_error: Option<String>,
}

impl Run {
    /// Saves the record at start (two-way; an unreadable record is first set aside as
    /// `.json.bad`) and queues every op. `Err` is the record-save failure text: the run still
    /// starts.
    pub fn start(
        queue: &mut TransferQueue,
        site: &Arc<ConnectParams>,
        local_root: &Path,
        remote_root: &str,
        prepared: &Prepared,
        run_id: u64,
    ) -> (Run, Result<(), String>) {
        let p = prepared;
        let mut set_aside_error = None;
        let mut saved = Ok(());
        let record = p.record_path.as_ref().map(|path| {
            // An unreadable record is kept beside the new one, not overwritten.
            if p.record_problem.is_some()
                && let Err(e) = crate::sync::set_aside_record(path)
            {
                set_aside_error = Some(format!("Could not set the old sync record aside: {e}"));
            }
            let mut record = crate::sync::record_at_start(p.record.as_ref(), &p.plan, &p.local, &p.remote);
            record.endpoint = p.endpoint.clone();
            if let Err(e) = crate::sync::save_record(path, &record) {
                saved = Err(format!("Could not save the sync record: {e:#}"));
            }
            record
        });
        let mut ops_by_transfer = HashMap::new();
        // The scan already leaves such names out; this is the last guard before anything is
        // written locally.
        let ops: Vec<(Op, PathBuf, String)> = crate::sync::ops(&p.plan, &p.local, &p.remote)
            .into_iter()
            .filter_map(|op| op_paths(local_root, remote_root, &op).map(|(l, r)| (op, l, r)))
            .collect();
        let total = ops.len();
        for (op, local, remote) in ops {
            let (dir, kind) = op_side(&op.kind);
            let remote_mtime = match (dir, kind) {
                (Direction::Download, Kind::File) => {
                    use chrono::TimeZone;
                    op.source.as_ref().and_then(crate::sync::downloaded_mtime).and_then(|t| chrono::Local.timestamp_opt(t, 0).single())
                }
                _ => None,
            };
            let id = queue.add(NewTransfer {
                dir,
                kind,
                local,
                remote,
                size: op.size,
                site: site.clone(),
                after: After::Nothing,
                forced: Some(OverwriteAction::Overwrite),
                remote_mtime,
                sync: Some(transfer::SyncInfo { run: Some(run_id), expect: op.expect }),
            });
            ops_by_transfer.insert(id, op);
        }
        let run = Run {
            run_id,
            record_path: p.record_path.clone(),
            record,
            ops_by_transfer,
            dirty: false,
            last_save: Instant::now(),
            save_failed: saved.is_err(),
            saver: Arc::default(),
            tally: Tally::default(),
            total,
            done: 0,
            set_aside_error,
        };
        (run, saved)
    }

    /// Feeds one completion: counts it, and for two-way updates the record (failures and skips
    /// change nothing). Returns false if it isn't this run's; true for this run's items, including
    /// one no longer pending (forgotten or already seen), which is then ignored.
    pub fn on_completed(&mut self, c: &Completed) -> bool {
        if c.sync_run != Some(self.run_id) {
            return false;
        }
        let Some(op) = self.ops_by_transfer.remove(&c.id) else { return true };
        self.done += 1;
        let t = &mut self.tally;
        if c.ok {
            match op.kind {
                OpKind::Upload => t.uploaded += 1,
                OpKind::Download => t.downloaded += 1,
                OpKind::MkdirRemote | OpKind::MkdirLocal => t.folders_made += 1,
                OpKind::DeleteRemote { dir: true } | OpKind::DeleteLocal { dir: true } => t.folders_deleted += 1,
                OpKind::DeleteRemote { dir: false } | OpKind::DeleteLocal { dir: false } => t.deleted += 1,
            }
        } else if let Some(why) = &c.skipped {
            if why == transfer::CHANGED {
                t.changed_since_preview += 1;
            } else {
                t.other_skipped.push((op.rel.clone(), why.clone()));
            }
        } else if let Some(e) = &c.error {
            t.failed.push((op.rel.clone(), e.clone()));
        }
        if let Some(record) = &mut self.record
            && record_completed(record, &op, c.ok, c.target)
        {
            self.dirty = true;
        }
        true
    }

    /// Writes the record when it changed and the last write was about a second ago, on
    /// another thread so a large record doesn't stall the window. When the run has finished
    /// it is written before this returns: its folder pair is unlocked next. `Err` is the save
    /// failure text, possibly from an earlier background save.
    pub fn save_if_due(&mut self, now: Instant) -> Result<(), String> {
        if self.finished() {
            // The final write decides: an earlier failure it repairs isn't worth reporting.
            self.saver.failure.lock().take();
            return self.save_now();
        }
        if let Some(e) = self.saver.failure.lock().take() {
            self.save_failed = true;
            return Err(e);
        }
        // One background save at a time: on a slow disk they would pile up. The change
        // stays to save on a later call.
        if !record_save_due(self.dirty, false, self.last_save, now) || self.saver.busy.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        self.dirty = false;
        self.last_save = now;
        let (Some(path), Some(record)) = (self.record_path.clone(), self.record.clone()) else { return Ok(()) };
        let saver = self.saver.clone();
        let ticket = saver.writer.ticket();
        saver.busy.store(true, std::sync::atomic::Ordering::Release);
        std::thread::spawn(move || {
            let r = saver.writer.write(ticket, || crate::sync::save_record(&path, &record));
            *saver.failure.lock() = r.err().map(|e| record_save_error(&e));
            saver.busy.store(false, std::sync::atomic::Ordering::Release);
        });
        Ok(())
    }

    /// Writes the record now if it changed or a background save may not have landed (exit,
    /// Ctrl+C, the run's end).
    pub fn save_now(&mut self) -> Result<(), String> {
        if !self.dirty && !self.saver.writer.pending() {
            return Ok(());
        }
        self.dirty = false;
        self.last_save = Instant::now();
        let (Some(path), Some(record)) = (&self.record_path, &self.record) else { return Ok(()) };
        let ticket = self.saver.writer.ticket();
        self.saver.writer.write(ticket, || crate::sync::save_record(path, record)).map(|()| *self.saver.failure.lock() = None).map_err(|e| {
            self.save_failed = true;
            record_save_error(&e)
        })
    }

    /// Forgets pending items no longer queued (cancelled or removed): they no longer keep the
    /// run going, and a later manual retry of one doesn't touch the record or the tally.
    pub fn forget_missing(&mut self, still_queued: impl Fn(u64) -> bool) {
        self.ops_by_transfer.retain(|id, _| still_queued(*id));
    }

    /// A record save has already failed during this run (so the user has been told once).
    pub fn save_failed(&self) -> bool {
        self.save_failed
    }

    /// Nothing of this run is still pending.
    pub fn finished(&self) -> bool {
        self.ops_by_transfer.is_empty()
    }

    /// The ops queued at start.
    pub fn total(&self) -> usize {
        self.total
    }

    /// The completions seen.
    pub fn done(&self) -> usize {
        self.done
    }
}

/// Feeds the queue's completions to `run`, then forgets its items no longer queued (cancelled
/// items leave the queue without a completion and mustn't keep the run going).
pub fn feed(run: &mut Run, queue: &mut TransferQueue, retries: u32) {
    for c in queue.poll(retries) {
        run.on_completed(&c);
    }
    let pending: std::collections::HashSet<u64> = queue.active.iter().map(|t| t.id).collect();
    run.forget_missing(|id| pending.contains(&id));
}

/// After `cancel_all`: keeps feeding completions until nothing of the run is pending or
/// `budget` has passed, so items that finished as the cancel landed reach the record.
pub fn drain_after_cancel(run: &mut Run, queue: &mut TransferQueue, retries: u32, budget: std::time::Duration) {
    let until = Instant::now() + budget;
    loop {
        feed(run, queue, retries);
        if run.finished() || Instant::now() >= until {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// An exclusive lock on a folder pair, held while the value lives. The OS releases it when the
/// process ends, so a crash leaves nothing behind.
pub struct PairLock {
    _file: std::fs::File,
}

/// The folder pair's lock file: its record's path with `.lock`, so every spelling the record
/// treats as one folder shares it.
fn lock_path(site_id: uuid::Uuid, local_root: &Path, remote_root: &str) -> PathBuf {
    crate::sync::record_path(site_id, &local_root.to_string_lossy(), remote_root).with_extension("lock")
}

/// Takes the folder pair's lock (for every sync mode). `Ok(None)` when another process or
/// handle holds it.
pub fn lock_pair(site_id: uuid::Uuid, local_root: &Path, remote_root: &str) -> std::io::Result<Option<PairLock>> {
    let path = lock_path(site_id, local_root, remote_root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    lock_file(&path)
}

pub(crate) fn lock_file(path: &Path) -> std::io::Result<Option<PairLock>> {
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(PairLock { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// The local and remote paths of a sync op: `rel` joined under the local root one segment at
/// a time, `remote_rel` under the remote root. `None` when a part of `rel` isn't a safe local
/// name, which would leave the local root (see [`crate::local::join_rel`]).
pub(crate) fn op_paths(local_root: &Path, remote_root: &str, op: &Op) -> Option<(PathBuf, String)> {
    let local = crate::local::join_rel(local_root, &op.rel)?;
    Some((local, rjoin(remote_root, &op.remote_rel)))
}

/// Nothing for the preview to show: no work, and no conflicts, assumed-identical or
/// can't-sync items for the user to see first.
pub(crate) fn already_in_sync(plan: &crate::sync::Plan, local: &crate::sync::Tree, remote: &crate::sync::Tree) -> bool {
    use crate::sync::Action;
    crate::sync::ops(plan, local, remote).is_empty()
        && !plan.items.iter().any(|i| matches!(i.action, Action::Conflict | Action::AssumedIdentical | Action::CantSync(_)))
}

/// The queue side and item kind of a sync op: server-side changes are uploads, local ones
/// downloads.
pub(crate) fn op_side(kind: &OpKind) -> (Direction, Kind) {
    match *kind {
        OpKind::Upload => (Direction::Upload, Kind::File),
        OpKind::Download => (Direction::Download, Kind::File),
        OpKind::MkdirRemote => (Direction::Upload, Kind::Mkdir),
        OpKind::MkdirLocal => (Direction::Download, Kind::Mkdir),
        OpKind::DeleteRemote { dir } => (Direction::Upload, Kind::Delete { dir }),
        OpKind::DeleteLocal { dir } => (Direction::Download, Kind::Delete { dir }),
    }
}

/// A run's record saves: their order, and a failure from the background not reported yet.
#[derive(Default)]
struct RecordSaver {
    writer: crate::config::OrderedWriter,
    failure: parking_lot::Mutex<Option<String>>,
    /// A background save is running.
    busy: std::sync::atomic::AtomicBool,
}

fn record_save_error(e: &anyhow::Error) -> String {
    format!("Could not save the sync record: {e:#}")
}

/// How often at most a running two-way sync rewrites its record.
const RECORD_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a run's record should be written now: it changed, and the run has finished (nothing
/// pending, or it is being dropped) or the last write was long enough ago.
pub(crate) fn record_save_due(dirty: bool, finished: bool, last_save: Instant, now: Instant) -> bool {
    dirty && (finished || now.duration_since(last_save) >= RECORD_SAVE_EVERY)
}

/// Updates a two-way record for one finished op. `target` is the state of the side the
/// transfer wrote. Failed or skipped items change nothing. Returns whether it changed.
pub(crate) fn record_completed(record: &mut Record, op: &Op, ok: bool, target: Option<crate::sync::FileState>) -> bool {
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
    use crate::config::Site;
    use crate::sync::{Action, Expect, FileState, Node, PlanItem};

    fn op(kind: OpKind, rel: &str, remote_rel: &str, source: Option<FileState>) -> Op {
        Op { kind, rel: rel.into(), remote_rel: remote_rel.into(), size: source.map_or(0, |s| s.size), source, expect: Expect::Absent }
    }

    fn st(size: u64, mtime: i64) -> FileState {
        FileState { size, mtime: Some(mtime), precision: crate::sync::TimePrecision::Seconds }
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
        let (l, r) = op_paths(Path::new("C:/l"), "/r", &o).unwrap();
        assert_eq!(l, Path::new("C:/l").join("a").join("b.txt"));
        assert_eq!(r, "/r/a/B.txt");
        let (_, r) = op_paths(Path::new("C:/l"), "/", &o).unwrap();
        assert_eq!(r, "/a/B.txt");
    }

    #[test]
    fn op_paths_never_leave_the_local_folder() {
        for rel in ["../../evil.txt", "a/../../b", "..", "a/./b", "c:x"] {
            let o = op(OpKind::Download, rel, rel, None);
            assert!(op_paths(Path::new("C:/l"), "/r", &o).is_none(), "{rel}");
        }
    }

    #[test]
    fn unsafe_names_anywhere_in_a_key_are_left_out() {
        let st = crate::sync::FileState { size: 1, mtime: Some(1), precision: crate::sync::TimePrecision::Seconds };
        let mut remote = Tree::new();
        remote.insert("ok.txt".into(), Node::File(st));
        remote.insert("../../evil.txt".into(), Node::File(st));
        remote.insert("a/../../b.txt".into(), Node::File(st));
        leave_out_unsafe_names(&mut remote);
        for (k, n) in &remote {
            if k.split('/').any(|p| !crate::local::safe_name(p)) {
                assert_eq!(*n, Node::Unreadable, "{k}");
            }
        }
        assert!(matches!(remote["ok.txt"], Node::File(_)));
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

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swftp-run-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn params() -> Arc<ConnectParams> {
        Arc::new(ConnectParams { site: Site::default(), password: String::new() })
    }

    fn tree(entries: &[(&str, Node)]) -> Tree {
        entries.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    }

    fn plan_item(rel: &str, action: Action, is_dir: bool, local: Option<FileState>, remote: Option<FileState>) -> PlanItem {
        PlanItem { rel: rel.into(), remote_rel: rel.into(), action, is_dir, local, remote, checked: true, choice: Default::default() }
    }

    fn done(id: u64, run: u64, ok: bool, target: Option<FileState>) -> Completed {
        Completed {
            id,
            dir: Direction::Upload,
            ok,
            local: PathBuf::new(),
            remote: String::new(),
            site: params(),
            after: After::Nothing,
            sync_run: Some(run),
            target,
            skipped: None,
            error: None,
        }
    }

    /// The queued id of the op at `rel`.
    fn id_of(run: &Run, rel: &str) -> u64 {
        run.ops_by_transfer.iter().find(|(_, o)| o.rel == rel).map(|(id, _)| *id).unwrap()
    }

    #[test]
    fn prepare_matches_the_app() {
        let local = tree(&[("a.txt", Node::File(st(1, 10))), ("d", Node::Dir)]);
        let remote = tree(&[("b.txt", Node::File(st(2, 20)))]);
        let mirror = SyncOptions { mode: SyncMode::Upload, delete: true };
        let p = prepare(&crate::config::Site::default(), Path::new("C:/l"), "/r", mirror, local.clone(), remote.clone(), false);
        let expected = crate::sync::build_plan(&local, &remote, None, mirror, cfg!(windows));
        assert!(!expected.items.is_empty());
        assert_eq!(p.plan.items, expected.items);
        assert_eq!((p.record_path, p.record, p.record_problem), (None, None, None));
        assert!(!p.in_sync);
        assert_eq!((p.local, p.remote), (local.clone(), remote.clone()));

        // Two-way over a damaged record: told, and planned as a first sync.
        let path = temp_dir().join("pair.json");
        std::fs::write(&path, "not json").unwrap();
        let two_way = SyncOptions { mode: SyncMode::TwoWay, delete: false };
        let p = prepare_at(Some(path.clone()), "ftp://u@h:21", two_way, local.clone(), remote.clone(), cfg!(windows), false);
        assert!(p.record_problem.is_some());
        assert_eq!(p.record, None);
        assert_eq!(p.record_path.as_ref(), Some(&path));
        assert_eq!(p.plan.items, crate::sync::build_plan(&local, &remote, None, two_way, cfg!(windows)).items);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn run_tallies_completions() {
        let s = Some(st(1, 1));
        let plan = Plan {
            items: vec![
                plan_item("up.txt", Action::Upload, false, s, None),
                plan_item("down.txt", Action::Download, false, None, s),
                plan_item("dir", Action::MkdirRemote, true, Some(st(0, 0)), None),
                plan_item("x1", Action::DeleteRemote, false, None, s),
                plan_item("x2", Action::DeleteRemote, false, None, s),
            ],
            ..Plan::default()
        };
        let prepared = Prepared {
            plan,
            local: Tree::new(),
            remote: Tree::new(),
            record_path: None,
            record: None,
            record_problem: None,
            in_sync: false,
            endpoint: String::new(),
            read_as: None,
        };
        let mut q = TransferQueue::default();
        let (mut run, saved) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 7);
        assert_eq!(saved, Ok(()));
        assert_eq!((run.total(), q.active.len()), (5, 5));
        assert!(q.active.iter().all(|t| t.forced == Some(OverwriteAction::Overwrite) && t.sync.as_ref().is_some_and(|i| i.run == Some(7))));
        // A downloaded file keeps the server's time; nothing else is given one.
        for t in &q.active {
            let want = (t.dir == Direction::Download && t.kind == Kind::File).then(|| chrono::DateTime::from_timestamp(1, 0).unwrap());
            assert_eq!(t.remote_mtime.map(|m| m.to_utc()), want, "{}", t.remote);
        }
        assert!(!run.finished());

        for rel in ["up.txt", "down.txt", "dir", "x1"] {
            assert!(run.on_completed(&done(id_of(&run, rel), 7, true, None)));
        }
        let mut skipped = done(id_of(&run, "x2"), 7, false, None);
        skipped.skipped = Some("changed since preview".into());
        assert!(!run.on_completed(&done(1, 8, true, None)), "another run's item");
        assert!(run.on_completed(&skipped));

        let want = Tally { uploaded: 1, downloaded: 1, folders_made: 1, deleted: 1, changed_since_preview: 1, ..Tally::default() };
        assert_eq!(run.tally, want);
        assert_eq!(run.done(), 5);
        assert!(run.finished());
        assert_eq!(run.save_now(), Ok(()), "no record to write");
    }

    #[test]
    fn other_skips_are_listed_with_their_reason() {
        let plan = Plan { items: vec![plan_item("d", Action::DeleteRemote, true, None, Some(st(0, 0)))], ..Plan::default() };
        let prepared = Prepared {
            plan,
            local: Tree::new(),
            remote: Tree::new(),
            record_path: None,
            record: None,
            record_problem: None,
            in_sync: false,
            endpoint: String::new(),
            read_as: None,
        };
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        let mut skipped = done(id_of(&run, "d"), 1, false, None);
        skipped.skipped = Some("folder not empty".into());
        assert!(run.on_completed(&skipped));
        assert_eq!(run.tally, Tally { other_skipped: vec![("d".into(), "folder not empty".into())], ..Tally::default() });
    }

    #[test]
    fn deleted_folders_are_counted_apart_from_files() {
        let s = Some(st(1, 1));
        let plan = Plan {
            items: vec![plan_item("d", Action::DeleteRemote, true, None, Some(st(0, 0))), plan_item("d/f.txt", Action::DeleteRemote, false, None, s)],
            ..Plan::default()
        };
        let prepared = Prepared {
            plan,
            local: Tree::new(),
            remote: Tree::new(),
            record_path: None,
            record: None,
            record_problem: None,
            in_sync: false,
            endpoint: String::new(),
            read_as: None,
        };
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        for rel in ["d", "d/f.txt"] {
            assert!(run.on_completed(&done(id_of(&run, rel), 1, true, None)));
        }
        assert_eq!(run.tally, Tally { deleted: 1, folders_deleted: 1, ..Tally::default() });
    }

    #[test]
    fn forget_missing_lets_a_cancelled_run_finish() {
        let path = temp_dir().join("pair.json");
        let mut old = Record::default();
        old.files.insert("b.txt".into(), (st(1, 1), st(1, 1)));
        crate::sync::save_record(&path, &old).unwrap();
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let remote = tree(&[("b.txt", Node::File(st(1, 1)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, remote, cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 4);
        let (a, b) = (id_of(&run, "a.txt"), id_of(&run, "b.txt"));
        assert!(run.on_completed(&done(a, 4, true, Some(st(5, 6)))));
        run.forget_missing(|id| id != b);
        assert!(run.finished(), "the cancelled item no longer counts as pending");
        // A later manual retry of the forgotten item changes neither the record nor the tally.
        run.on_completed(&done(b, 4, true, Some(st(2, 3))));
        assert_eq!((run.tally.uploaded, run.done()), (1, 1));
        assert_eq!(run.save_now(), Ok(()));

        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files["a.txt"], (st(5, 5), st(5, 6)));
        assert_eq!(on_disk.files["b.txt"], (st(1, 1), st(1, 1)), "the forgotten item keeps its old entry");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn run_lists_failures() {
        let plan = Plan { items: vec![plan_item("up.txt", Action::Upload, false, Some(st(1, 1)), None)], ..Plan::default() };
        let prepared = Prepared {
            plan,
            local: Tree::new(),
            remote: Tree::new(),
            record_path: None,
            record: None,
            record_problem: None,
            in_sync: false,
            endpoint: String::new(),
            read_as: None,
        };
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        let mut failed = done(id_of(&run, "up.txt"), 1, false, None);
        failed.error = Some("boom".into());
        assert!(run.on_completed(&failed));
        assert_eq!(run.tally, Tally { failed: vec![("up.txt".into(), "boom".into())], ..Tally::default() });
        assert!(run.finished());
    }

    #[test]
    fn interrupted_run_keeps_finished_items() {
        let path = temp_dir().join("pair.json");
        let mut old = Record::default();
        old.files.insert("b.txt".into(), (st(1, 1), st(1, 1)));
        crate::sync::save_record(&path, &old).unwrap();
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let remote = tree(&[("b.txt", Node::File(st(1, 1)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, remote, cfg!(windows), false);
        assert_eq!(prepared.record, Some(old));

        let mut q = TransferQueue::default();
        let (mut run, saved) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 3);
        assert_eq!(saved, Ok(()));
        assert_eq!(run.total(), 2);
        assert!(run.on_completed(&done(id_of(&run, "a.txt"), 3, true, Some(st(5, 6)))));
        assert!(!run.finished());
        assert_eq!(run.save_now(), Ok(()));

        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files["a.txt"], (st(5, 5), st(5, 6)), "the finished item's new state");
        assert_eq!(on_disk.files["b.txt"], (st(1, 1), st(1, 1)), "the pending item's old entry");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Saves during a run happen in the background; the last one, as the run ends (and its
    /// folder pair is unlocked), is on disk before the call returns.
    #[test]
    fn a_finished_run_has_everything_on_disk_when_it_ends() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        let t0 = Instant::now();
        assert!(run.on_completed(&done(id_of(&run, "a.txt"), 1, true, Some(st(5, 6)))));
        assert_eq!(run.save_if_due(t0 + RECORD_SAVE_EVERY * 2), Ok(()));
        assert!(run.on_completed(&done(id_of(&run, "b.txt"), 1, true, Some(st(2, 3)))));
        assert!(run.finished());
        assert_eq!(run.save_if_due(t0 + RECORD_SAVE_EVERY * 2), Ok(()));
        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files.len(), 2, "{on_disk:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An earlier background save failed: the run's end still writes the record (its folder
    /// pair is unlocked right after), and the healed failure isn't reported.
    #[test]
    fn a_run_ends_with_its_record_saved_even_after_a_background_failure() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        assert!(run.on_completed(&done(id_of(&run, "a.txt"), 1, true, Some(st(5, 6)))));
        *run.saver.failure.lock() = Some("Could not save the sync record: locked".into());
        assert!(run.on_completed(&done(id_of(&run, "b.txt"), 1, true, Some(st(2, 3)))));
        assert!(run.finished());
        assert_eq!(run.save_if_due(Instant::now()), Ok(()));
        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files.len(), 2, "{on_disk:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Nothing changed since a background save that may not have landed: the end still writes.
    #[test]
    fn a_run_ends_with_its_record_saved_while_a_background_save_may_be_running() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        assert!(run.on_completed(&done(id_of(&run, "a.txt"), 1, true, Some(st(5, 6)))));
        // A background save took the change and hasn't written it.
        run.dirty = false;
        let _ = run.saver.writer.ticket();
        assert_eq!(run.save_if_due(Instant::now()), Ok(()));
        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files.len(), 1, "{on_disk:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_failed_background_save_is_reported_on_a_later_call() {
        let dir = temp_dir();
        // The record's folder can't be made: a file has that name.
        std::fs::write(dir.join("blocked"), "").unwrap();
        let path = dir.join("blocked").join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let prepared = prepare_at(Some(path), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        let t0 = Instant::now();
        assert!(run.on_completed(&done(id_of(&run, "a.txt"), 1, true, Some(st(5, 6)))));
        assert_eq!(run.save_if_due(t0 + RECORD_SAVE_EVERY * 2), Ok(()), "written on another thread");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let err = loop {
            if let Err(e) = run.save_if_due(t0 + RECORD_SAVE_EVERY * 2) {
                break e;
            }
            assert!(Instant::now() < deadline, "the failure was never reported");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(err.contains("Could not save the sync record"), "{err}");
        assert!(run.save_failed());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stopped_run_keeps_what_finished_before_the_cancel_landed() {
        let path = temp_dir().join("pair.json");
        crate::sync::save_record(&path, &Record::default()).unwrap();
        let local = tree(&[("a.txt", Node::File(st(5, 5))), ("b.txt", Node::File(st(2, 2)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (mut run, _) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 5);
        // "a.txt" was running and finished just as Ctrl+C came; "b.txt" was still queued.
        q.finish_running_for_test(id_of(&run, "a.txt"), Some(st(5, 6)));
        q.cancel_all();
        let started = Instant::now();
        drain_after_cancel(&mut run, &mut q, 0, std::time::Duration::from_secs(1));
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "nothing left active: no waiting");
        assert!(run.finished());
        assert_eq!((run.tally.uploaded, run.done()), (1, 1));
        assert_eq!(run.save_now(), Ok(()));
        let on_disk = crate::sync::load_record(&path).unwrap().unwrap();
        assert_eq!(on_disk.files["a.txt"], (st(5, 5), st(5, 6)), "the finished item is recorded");
        assert!(!on_disk.files.contains_key("b.txt"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_record_is_set_aside_at_start() {
        let path = temp_dir().join("pair.json");
        std::fs::write(&path, "not json").unwrap();
        let local = tree(&[("a.txt", Node::File(st(5, 5)))]);
        let prepared =
            prepare_at(Some(path.clone()), "ftp://u@h:21", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (_run, saved) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        assert_eq!(saved, Ok(()));
        assert_eq!(std::fs::read_to_string(path.with_extension("json.bad")).unwrap(), "not json");
        assert!(crate::sync::load_record(&path).unwrap().is_some());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn record_changed_compares_what_the_preview_read() {
        let mut a = Record::default();
        a.files.insert("a.txt".into(), (st(1, 1), st(1, 1)));
        let mut b = a.clone();
        b.files.insert("b.txt".into(), (st(2, 2), st(2, 2)));
        let unreadable = || -> anyhow::Result<Option<Record>> { Err(anyhow::anyhow!("bad json")) };
        // Unchanged: both absent, equal values, unreadable then and now.
        assert!(!record_changed(None, false, &Ok(None)));
        assert!(!record_changed(Some(&a), false, &Ok(Some(a.clone()))));
        assert!(!record_changed(None, true, &unreadable()));
        // Changed: written, rewritten, removed, newly unreadable, or replaced after being unreadable.
        assert!(record_changed(None, false, &Ok(Some(a.clone()))));
        assert!(record_changed(Some(&a), false, &Ok(Some(b))));
        assert!(record_changed(Some(&a), false, &Ok(None)));
        assert!(record_changed(Some(&a), false, &unreadable()));
        assert!(record_changed(None, false, &unreadable()));
        assert!(record_changed(None, true, &Ok(Some(a))));
        assert!(record_changed(None, true, &Ok(None)));
    }

    #[test]
    fn prepared_notices_a_record_written_since_the_preview() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5)))]);
        let two_way = SyncOptions { mode: SyncMode::TwoWay, delete: false };
        let prepared = prepare_at(Some(path.clone()), "ftp://u@h:21", two_way, local.clone(), Tree::new(), cfg!(windows), false);
        assert!(!prepared.record_changed_since_preview(), "still no record");
        // Another run synced the pair and saved its record.
        let mut other = Record::default();
        other.files.insert("a.txt".into(), (st(5, 5), st(5, 6)));
        crate::sync::save_record(&path, &other).unwrap();
        assert!(prepared.record_changed_since_preview());
        assert!(!prepare_at(Some(path.clone()), "ftp://u@h:21", two_way, local.clone(), Tree::new(), cfg!(windows), false).record_changed_since_preview());
        // Outside two-way there is no record to go stale.
        assert!(!prepare_at(None, "ftp://u@h:21", SyncOptions::default(), local, Tree::new(), cfg!(windows), false).record_changed_since_preview());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_record_made_with_another_server_is_not_trusted() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5)))]);
        let two_way = SyncOptions { mode: SyncMode::TwoWay, delete: false };
        // The record says a.txt was on both sides; the server now has nothing. With the same
        // server that is a delete on the server, to be repeated locally.
        let mut old = Record { endpoint: "ftp://u@old:21".into(), ..Record::default() };
        old.files.insert("a.txt".into(), (st(5, 5), st(5, 5)));
        crate::sync::save_record(&path, &old).unwrap();
        let same = prepare_at(Some(path.clone()), "ftp://u@old:21", two_way, local.clone(), Tree::new(), cfg!(windows), false);
        assert_eq!(same.record_problem, None);
        assert!(same.plan.items.iter().any(|i| i.action == Action::DeleteLocal));
        // The site now points at another server: the record is set aside and nothing is deleted.
        let moved = prepare_at(Some(path.clone()), "ftp://u@new:21", two_way, local.clone(), Tree::new(), cfg!(windows), false);
        let why = moved.record_problem.clone().expect("a problem");
        assert!(why.contains("ftp://u@old:21") && why.contains("ftp://u@new:21"), "{why}");
        assert_eq!(moved.record, None);
        assert!(!moved.record_changed_since_preview(), "Start isn't refused: the record is as the preview read it");
        assert!(!moved.plan.items.iter().any(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote)));
        // A record from before servers were noted is still used.
        old.endpoint.clear();
        crate::sync::save_record(&path, &old).unwrap();
        assert_eq!(prepare_at(Some(path.clone()), "ftp://u@new:21", two_way, local, Tree::new(), cfg!(windows), false).record_problem, None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unsafe_server_names_are_left_out_only_where_written_locally() {
        let remote = tree(&[("a:b", Node::File(st(1, 1))), ("d:x", Node::Dir), ("d:x/in.txt", Node::File(st(1, 1))), ("ok.txt", Node::File(st(1, 1)))]);
        for mode in [SyncMode::Download, SyncMode::TwoWay] {
            let p = prepare_at(None, "h", SyncOptions { mode, delete: false }, Tree::new(), remote.clone(), cfg!(windows), false);
            assert_eq!(p.remote["a:b"], Node::Unreadable);
            assert_eq!(p.remote["d:x"], Node::Unreadable);
            assert!(!p.remote.contains_key("d:x/in.txt"));
            assert!(matches!(p.remote["ok.txt"], Node::File(_)));
        }
        // An upload writes nothing locally: a mirror still removes such files from the server.
        let up = prepare_at(None, "h", SyncOptions { mode: SyncMode::Upload, delete: true }, Tree::new(), remote.clone(), cfg!(windows), false);
        assert_eq!(up.remote, remote);
        assert!(up.plan.items.iter().any(|i| i.rel == "a:b" && i.action == Action::DeleteRemote));
    }

    #[test]
    fn a_started_run_notes_its_server_in_the_record() {
        let path = temp_dir().join("pair.json");
        let local = tree(&[("a.txt", Node::File(st(5, 5)))]);
        let prepared =
            prepare_at(Some(path.clone()), "sftp://u@h:22", SyncOptions { mode: SyncMode::TwoWay, delete: false }, local, Tree::new(), cfg!(windows), false);
        let mut q = TransferQueue::default();
        let (_run, saved) = Run::start(&mut q, &params(), Path::new("C:/l"), "/r", &prepared, 1);
        assert_eq!(saved, Ok(()));
        assert_eq!(crate::sync::load_record(&path).unwrap().unwrap().endpoint, "sftp://u@h:22");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pair_lock_is_exclusive_across_handles() {
        let dir = temp_dir();
        let (one, two) = (dir.join("one.lock"), dir.join("two.lock"));
        let first = lock_file(&one).unwrap();
        assert!(first.is_some());
        assert!(lock_file(&one).unwrap().is_none(), "held by the first handle");
        assert!(lock_file(&two).unwrap().is_some(), "another pair is independent");
        drop(first);
        assert!(lock_file(&one).unwrap().is_some(), "released when dropped");
        let _ = std::fs::remove_dir_all(&dir);

        // The lock is named after the record, so spellings of one folder share it.
        #[cfg(windows)]
        {
            let site = uuid::Uuid::new_v4();
            assert_eq!(lock_path(site, Path::new("c:/Work/"), "/r"), lock_path(site, Path::new("C:\\work"), "/r"));
        }
    }
}
