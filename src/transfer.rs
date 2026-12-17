//! The transfer queue: concurrent uploads/downloads over pooled connections, with
//! overwrite handling, resume, retries, speed limits and progress/ETA tracking.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::backend::{Backend, FileInfo, LogLevel, OverwriteReply, Prompt, TransferCtl, is_cancelled};
use crate::config::{OverwriteAction, Settings, Site};
use crate::model::{rjoin, rparent};
use crate::remote::{self, Conn, ConnectParams};
use crate::sync::{self, Expect, FileState, TimePrecision};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    File,
    /// Create an (empty) directory on the target side.
    Mkdir,
    /// Delete a file, or an empty folder (`dir`). `Upload` deletes on the server,
    /// `Download` locally. Never prompts and ignores the overwrite policy.
    Delete {
        dir: bool,
    },
}

/// Marks a transfer that is one step of a folder sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncInfo {
    /// The sync run that queued it; `None` once restored from disk.
    #[serde(skip)]
    pub run: Option<u64>,
    /// The target as the preview saw it. If it is different now, the item is skipped.
    pub expect: Expect,
}

/// The reason a sync item is skipped when its target changed after the preview.
pub(crate) const CHANGED: &str = "changed since preview";

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Queued,
    Running,
    Done,
    Skipped(String),
    Failed(String),
    Cancelled,
}

/// What to do after a download finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    Nothing,
    /// Open with the default application and watch for changes ("View/Edit").
    Edit,
}

pub struct Transfer {
    pub id: u64,
    pub dir: Direction,
    pub kind: Kind,
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
    pub site: Arc<ConnectParams>,
    pub status: Status,
    pub progress: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
    pub started: Option<Instant>,
    pub attempts: u32,
    pub after: After,
    pub forced: Option<OverwriteAction>,
    pub remote_mtime: Option<DateTime<Local>>,
    pub speed: f64,
    last_sample: Option<(Instant, u64)>,
    /// bytes already present when resuming (excluded from speed)
    pub resumed_from: Arc<AtomicU64>,
    /// The (local, remote) paths actually written by the last attempt, once the overwrite
    /// decision was made (they differ from `local`/`remote` after a rename).
    resolved: Arc<Mutex<Option<(PathBuf, String)>>>,
    /// A target an earlier attempt renamed to but wrote nothing into. The next attempt
    /// reuses it only if it is still missing or empty (see [`reusable_local`]).
    reuse: Option<(PathBuf, String)>,
    pub sync: Option<SyncInfo>,
    /// An earlier attempt passed its checks and started writing its target, so the target
    /// is this transfer's own partial work, not a change made by someone else.
    acted: bool,
    /// A download's last attempt wrote into its target itself (resuming it), not into a
    /// partial file beside it: where a resumed attempt finds its data.
    pub in_place: Arc<AtomicBool>,
}

impl Transfer {
    /// What the next attempt must find at its target before acting, if anything: sync items
    /// check, except when they continue their own partial target from an earlier attempt.
    fn recheck(&self) -> Option<Expect> {
        let own_target = self.acted || self.forced == Some(OverwriteAction::Resume) || self.reuse.is_some();
        self.sync.as_ref().filter(|_| !own_target).map(|s| s.expect)
    }

    /// After an interrupted attempt: if it had already written data to its target, make the
    /// next attempt resume that target. If nothing was written, the original overwrite
    /// decision is kept, so an unrelated existing file is never "resumed" (appended to). After
    /// a "Rename" to a new name, that name is remembered so the next attempt can reuse it
    /// instead of leaving an empty `name (1)` behind and picking `name (2)`, but only if it
    /// is still missing or empty then: another transfer or another client may have taken it.
    fn prepare_resume(&mut self) {
        let resolved = self.resolved.lock().take();
        self.acted |= resolved.is_some();
        if self.progress.load(Ordering::Relaxed) == 0 {
            match resolved {
                Some((local, remote)) if local != self.local || remote != self.remote => self.reuse = Some((local, remote)),
                // The attempt got past the overwrite decision on its own target, and opening
                // it may have emptied it: keep the decision instead of deciding again against
                // that empty file (which would say "up to date" and leave it empty). A download
                // that wasn't resuming hasn't touched its target (it writes a partial file
                // first), so it decides again.
                Some(_) if self.forced != Some(OverwriteAction::Resume) => {
                    let resuming = self.resumed_from.load(Ordering::Relaxed) > 0;
                    if resuming {
                        self.forced = Some(OverwriteAction::Resume);
                    } else if self.dir == Direction::Upload {
                        self.forced = Some(OverwriteAction::Overwrite);
                    }
                }
                _ => {}
            }
            return;
        }
        self.reuse = None;
        if let Some((local, remote)) = resolved {
            self.local = local;
            self.remote = remote;
        }
        self.forced = Some(OverwriteAction::Resume);
    }

    pub fn done_bytes(&self) -> u64 {
        self.progress.load(Ordering::Relaxed) + self.resumed_from.load(Ordering::Relaxed)
    }
    pub fn fraction(&self) -> f32 {
        if self.size == 0 {
            return if self.status == Status::Done { 1.0 } else { 0.0 };
        }
        (self.done_bytes() as f64 / self.size as f64).min(1.0) as f32
    }
    pub fn eta_secs(&self) -> f64 {
        if self.speed <= 1.0 {
            return f64::INFINITY;
        }
        (self.size.saturating_sub(self.done_bytes())) as f64 / self.speed
    }
}

/// Spec for a new transfer.
pub struct NewTransfer {
    pub dir: Direction,
    pub kind: Kind,
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
    pub site: Arc<ConnectParams>,
    pub after: After,
    pub forced: Option<OverwriteAction>,
    pub remote_mtime: Option<DateTime<Local>>,
    pub sync: Option<SyncInfo>,
}

/// State of a transfer as saved in `queue.json` so the queue survives a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SavedState {
    Queued,
    Failed(String),
    Cancelled,
}

/// The queue as written to disk: each site once, and the items that use it by id. Never
/// contains a password: sites are stored without their fallback password and secrets are
/// looked up again on restore.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedQueue {
    pub sites: Vec<Site>,
    pub items: Vec<SavedTransfer>,
}

/// A queued or failed transfer as written to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTransfer {
    pub dir: Direction,
    pub kind: Kind,
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
    /// The id of its site in [`SavedQueue::sites`].
    pub site: Uuid,
    #[serde(default)]
    pub remote_mtime: Option<DateTime<Local>>,
    #[serde(default)]
    pub forced: Option<OverwriteAction>,
    pub state: SavedState,
    #[serde(default)]
    pub sync: Option<SyncInfo>,
    /// See [`Transfer::in_place`]. Versions before 0.5.7 always downloaded in place.
    #[serde(default = "yes")]
    pub in_place: bool,
}

fn yes() -> bool {
    true
}

/// An item as earlier versions wrote it: a list of these, each with its whole site.
#[derive(Deserialize)]
struct OldSavedTransfer {
    dir: Direction,
    kind: Kind,
    local: PathBuf,
    remote: String,
    size: u64,
    site: Site,
    #[serde(default)]
    remote_mtime: Option<DateTime<Local>>,
    #[serde(default)]
    forced: Option<OverwriteAction>,
    state: SavedState,
    #[serde(default)]
    sync: Option<SyncInfo>,
}

/// The queue file in either form: a list is the old one.
enum QueueFileIn {
    Now(SavedQueue),
    Old(Vec<OldSavedTransfer>),
}

impl<'de> Deserialize<'de> for QueueFileIn {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error;
        // Chosen by shape, so a damaged file reports what is actually wrong in it.
        let v = serde_json::Value::deserialize(d)?;
        if v.is_array() {
            serde_json::from_value(v).map(QueueFileIn::Old).map_err(D::Error::custom)
        } else {
            serde_json::from_value(v).map(QueueFileIn::Now).map_err(D::Error::custom)
        }
    }
}

impl Default for QueueFileIn {
    fn default() -> Self {
        QueueFileIn::Now(SavedQueue::default())
    }
}

impl From<QueueFileIn> for SavedQueue {
    fn from(f: QueueFileIn) -> Self {
        let old = match f {
            QueueFileIn::Now(q) => return q,
            QueueFileIn::Old(old) => old,
        };
        let mut q = SavedQueue::default();
        for t in old {
            if !q.sites.iter().any(|s| s.id == t.site.id) {
                q.sites.push(t.site.clone());
            }
            q.items.push(SavedTransfer {
                dir: t.dir,
                kind: t.kind,
                local: t.local,
                remote: t.remote,
                size: t.size,
                site: t.site.id,
                remote_mtime: t.remote_mtime,
                forced: t.forced,
                state: t.state,
                sync: t.sync,
                in_place: true,
            });
        }
        q
    }
}

const QUEUE_FILE: &str = "queue.json";

/// Transfers saved by the previous session (empty if none).
pub fn load_saved() -> SavedQueue {
    crate::config::load_json::<QueueFileIn>(QUEUE_FILE).into()
}

/// The queue file's contents: compact, as nobody edits it by hand and it can be large.
fn queue_file_bytes(q: &SavedQueue) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(q)?)
}

static QUEUE_WRITER: std::sync::LazyLock<crate::config::OrderedWriter> = std::sync::LazyLock::new(Default::default);

/// Saves the queue now (on quit).
pub fn save_saved(q: &SavedQueue) -> Result<()> {
    let ticket = QUEUE_WRITER.ticket();
    QUEUE_WRITER.write(ticket, || crate::config::save_bytes(QUEUE_FILE, &queue_file_bytes(q)?))
}

/// A background queue save is running.
static QUEUE_SAVING: AtomicBool = AtomicBool::new(false);

/// Whether a background queue save is running: then don't start another (on a slow disk they
/// would pile up); the caller tries again later.
pub fn queue_save_running() -> bool {
    QUEUE_SAVING.load(Ordering::Acquire)
}

/// Saves the queue on another thread, so a large queue doesn't stall the window. A failure
/// is logged.
pub fn save_saved_in_background(q: SavedQueue, be: Backend) {
    let ticket = QUEUE_WRITER.ticket();
    QUEUE_SAVING.store(true, Ordering::Release);
    std::thread::spawn(move || {
        if let Err(e) = QUEUE_WRITER.write(ticket, || crate::config::save_bytes(QUEUE_FILE, &queue_file_bytes(&q)?)) {
            be.log(LogLevel::Error, "SWftp", format!("Saving the transfer queue failed: {e:#}"));
        }
        QUEUE_SAVING.store(false, Ordering::Release);
    });
}

pub struct Completed {
    pub id: u64,
    pub dir: Direction,
    pub ok: bool,
    pub local: PathBuf,
    pub remote: String,
    pub site: Arc<ConnectParams>,
    pub after: After,
    /// The sync run the item belonged to (`None` outside a sync or after a restart).
    pub sync_run: Option<u64>,
    /// The target's state after a successful sync file transfer, if it could be read.
    pub target: Option<FileState>,
    /// Why the item was skipped (`ok` is false), e.g. [`CHANGED`].
    pub skipped: Option<String>,
    /// Why the item failed (`ok` is false).
    pub error: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Done,
    Skipped(String),
}

struct Finished {
    id: u64,
    result: Result<Outcome, (String, bool)>, // (message, cancelled)
    target: Option<FileState>,
}

#[derive(Default)]
pub struct Pool {
    idle: tokio::sync::Mutex<HashMap<Uuid, Vec<(Conn, Instant)>>>,
    made_dirs: Mutex<HashMap<Uuid, HashSet<String>>>,
}

impl Pool {
    async fn get(&self, p: &ConnectParams, be: &Backend) -> Result<Conn> {
        loop {
            let candidate = {
                let mut idle = self.idle.lock().await;
                idle.get_mut(&p.site.id).and_then(|v| v.pop())
            };
            match candidate {
                Some((mut c, since)) => {
                    if c.usable() && (since.elapsed().as_secs() < 20 || c.keepalive().await.is_ok()) {
                        return Ok(c);
                    }
                    c.close().await; // stale; try the next one
                }
                None => return remote::connect(p, be).await,
            }
        }
    }

    async fn put(&self, id: Uuid, mut c: Conn) {
        if !c.usable() {
            c.close().await;
            return;
        }
        let mut idle = self.idle.lock().await;
        let v = idle.entry(id).or_default();
        if v.len() < 10 {
            v.push((c, Instant::now()));
        }
    }

    pub async fn close_all(&self) {
        let mut idle = self.idle.lock().await;
        for (_, v) in idle.drain() {
            for (mut c, _) in v {
                c.close().await;
            }
        }
    }

    fn dir_known(&self, site: Uuid, dir: &str) -> bool {
        self.made_dirs.lock().get(&site).is_some_and(|s| s.contains(dir))
    }
    fn mark_dir(&self, site: Uuid, dir: &str) {
        self.made_dirs.lock().entry(site).or_default().insert(dir.to_string());
    }
}

pub struct TransferQueue {
    pub active: Vec<Transfer>,
    pub finished: Vec<Transfer>,
    pub failed: Vec<Transfer>,
    pub paused: bool,
    next_id: u64,
    tx: std_mpsc::Sender<Finished>,
    rx: std_mpsc::Receiver<Finished>,
    pub pool: Arc<Pool>,
    /// Set while a folder download is still being scanned: more items are coming, so an
    /// empty queue is not the end of the batch.
    pub scanning: bool,
    /// Bumped by [`TransferQueue::cancel_all`] so folder scans in progress stop adding items.
    pub cancel_epoch: u64,
    /// "apply to all" overwrite choices for [download, upload] in the current batch
    overwrite_all: Arc<Mutex<[Option<OverwriteAction>; 2]>>,
    /// serialises overwrite prompts so only one dialog is shown at a time
    prompt_lock: Arc<tokio::sync::Mutex<()>>,
    pub total_bytes_done: u64,
    /// The paths index `waits` built, kept between pumps while the queue holds the same items.
    wait_index: Option<((usize, u64), WaitIndex)>,
}

/// Every active item's path per (site, server side).
type WaitIndex = BTreeSet<(Uuid, bool, String)>;

impl Default for TransferQueue {
    fn default() -> Self {
        let (tx, rx) = std_mpsc::channel();
        Self {
            active: Vec::new(),
            finished: Vec::new(),
            failed: Vec::new(),
            paused: false,
            next_id: 1,
            tx,
            rx,
            pool: Arc::new(Pool::default()),
            scanning: false,
            cancel_epoch: 0,
            overwrite_all: Arc::new(Mutex::new([None, None])),
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            total_bytes_done: 0,
            wait_index: None,
        }
    }
}

impl TransferQueue {
    pub fn add(&mut self, t: NewTransfer) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.active.push(Transfer {
            id,
            dir: t.dir,
            kind: t.kind,
            local: t.local,
            remote: t.remote,
            size: t.size,
            site: t.site,
            status: Status::Queued,
            progress: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            started: None,
            attempts: 0,
            after: t.after,
            forced: t.forced,
            remote_mtime: t.remote_mtime,
            speed: 0.0,
            last_sample: None,
            resumed_from: Arc::new(AtomicU64::new(0)),
            resolved: Arc::new(Mutex::new(None)),
            reuse: None,
            sync: t.sync,
            acted: false,
            in_place: Arc::new(AtomicBool::new(false)),
        });
        id
    }

    /// Queued, running and failed transfers in a form that can be saved to disk.
    /// "View/Edit" downloads are temporary and left out; running transfers come back as
    /// queued and resume where they stopped.
    pub fn snapshot(&self) -> SavedQueue {
        let mut sites: Vec<Site> = Vec::new();
        let mut saved = |t: &Transfer, state: SavedState| {
            let site = t.site.site.id;
            // Few sites, many items: a list beats a map here.
            if !sites.iter().any(|s| s.id == site) {
                let mut s = t.site.site.clone();
                s.fallback_password = None;
                sites.push(s);
            }
            let (mut forced, mut local, mut remote) = (t.forced, t.local.clone(), t.remote.clone());
            // A running transfer that has written data resumes its target after a restart.
            if t.status == Status::Running && t.progress.load(Ordering::Relaxed) > 0 {
                forced = Some(OverwriteAction::Resume);
                if let Some((l, r)) = t.resolved.lock().clone() {
                    (local, remote) = (l, r);
                }
            }
            SavedTransfer {
                dir: t.dir,
                kind: t.kind,
                local,
                remote,
                size: t.size,
                site,
                remote_mtime: t.remote_mtime,
                forced,
                state,
                // Restored items still re-check their target, but belong to no live run.
                sync: t.sync.as_ref().map(|s| SyncInfo { run: None, expect: s.expect }),
                in_place: t.in_place.load(Ordering::Relaxed),
            }
        };
        let mut items = Vec::new();
        for t in self.active.iter().filter(|t| t.after == After::Nothing) {
            items.push(saved(t, SavedState::Queued));
        }
        for t in self.failed.iter().filter(|t| t.after == After::Nothing) {
            let state = match &t.status {
                Status::Failed(m) => SavedState::Failed(m.clone()),
                _ => SavedState::Cancelled,
            };
            items.push(saved(t, state));
        }
        SavedQueue { sites, items }
    }

    /// Cheap fingerprint of what [`snapshot`](Self::snapshot) would save, used to decide
    /// when the queue file needs rewriting. Ignores progress and queued→running changes.
    pub fn persist_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (list, t) in self.active.iter().map(|t| (0u8, t)).chain(self.failed.iter().map(|t| (1u8, t))) {
            if t.after != After::Nothing {
                continue;
            }
            (list, t.id, t.forced.map(|f| f as u8)).hash(&mut h);
        }
        h.finish()
    }

    /// Re-add transfers saved by a previous session. `params` supplies the connection
    /// details (with the password resolved) for each saved site.
    /// Returns how many saved items were left out because the file is missing their site.
    pub fn restore(&mut self, saved: SavedQueue, mut params: impl FnMut(&Site) -> Arc<ConnectParams>) -> usize {
        let mut left_out = 0;
        for s in saved.items {
            let Some(site) = saved.sites.iter().find(|x| x.id == s.site) else {
                log::warn!("A saved transfer of {} names a site the queue file doesn't have; left out", s.remote);
                left_out += 1;
                continue;
            };
            let site = params(site);
            self.add(NewTransfer {
                dir: s.dir,
                kind: s.kind,
                local: s.local,
                remote: s.remote,
                size: s.size,
                site,
                after: After::Nothing,
                forced: s.forced,
                remote_mtime: s.remote_mtime,
                sync: s.sync.map(|s| SyncInfo { run: None, ..s }),
            });
            if let Some(t) = self.active.last() {
                t.in_place.store(s.in_place, Ordering::Relaxed);
            }
            let status = match s.state {
                SavedState::Queued => continue,
                SavedState::Failed(m) => Status::Failed(m),
                SavedState::Cancelled => Status::Cancelled,
            };
            if let Some(mut t) = self.active.pop() {
                t.status = status;
                self.failed.push(t);
            }
        }
        left_out
    }

    /// Supply connection details (e.g. a password typed in later) for every queued or
    /// failed transfer of one site.
    pub fn set_site_params(&mut self, site_id: Uuid, params: Arc<ConnectParams>) {
        for t in self.active.iter_mut().chain(self.failed.iter_mut()) {
            if t.site.site.id == site_id && t.status != Status::Running {
                t.site = params.clone();
            }
        }
    }

    pub fn running(&self) -> usize {
        self.active.iter().filter(|t| t.status == Status::Running).count()
    }
    pub fn queued(&self) -> usize {
        self.active.iter().filter(|t| t.status == Status::Queued).count()
    }
    pub fn queued_bytes(&self) -> u64 {
        self.active.iter().map(|t| t.size.saturating_sub(t.done_bytes())).sum()
    }
    pub fn speed(&self, dir: Direction) -> f64 {
        self.active.iter().filter(|t| t.status == Status::Running && t.dir == dir).map(|t| t.speed).sum()
    }

    pub fn cancel(&mut self, id: u64) {
        if let Some(pos) = self.active.iter().position(|t| t.id == id) {
            let t = &mut self.active[pos];
            t.cancel.store(true, Ordering::Relaxed);
            if t.status == Status::Queued {
                let mut t = self.active.remove(pos);
                t.status = Status::Cancelled;
                self.failed.push(t);
            }
        }
    }

    pub fn cancel_all(&mut self) {
        self.cancel_epoch += 1;
        // Cancelling ends the batch, even while a cancelled folder scan is still running:
        // an "apply to all" answer must not carry over to the next download.
        *self.overwrite_all.lock() = [None, None];
        self.pool.made_dirs.lock().clear();
        // One pass: running items are told to stop, queued ones move to the failed list.
        for mut t in std::mem::take(&mut self.active) {
            t.cancel.store(true, Ordering::Relaxed);
            if t.status == Status::Queued {
                t.status = Status::Cancelled;
                self.failed.push(t);
            } else {
                self.active.push(t);
            }
        }
    }

    pub fn move_item(&mut self, id: u64, to_top: bool) {
        if let Some(pos) = self.active.iter().position(|t| t.id == id && t.status == Status::Queued) {
            let t = self.active.remove(pos);
            if to_top {
                let first_q = self.active.iter().position(|t| t.status == Status::Queued).unwrap_or(self.active.len());
                self.active.insert(first_q, t);
            } else {
                self.active.push(t);
            }
        }
    }

    pub fn retry_failed(&mut self) {
        for mut t in self.failed.drain(..) {
            t.status = Status::Queued;
            t.attempts = 0;
            t.cancel.store(false, Ordering::Relaxed);
            t.progress.store(0, Ordering::Relaxed);
            t.resumed_from.store(0, Ordering::Relaxed);
            self.active.push(t);
        }
    }

    /// Removes one failed or cancelled item (`Some(id)`) or all of them from the queue, with
    /// the partial file a download left behind for resuming.
    pub fn discard_failed(&mut self, id: Option<u64>) {
        let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.failed).into_iter().partition(|t| id.is_none_or(|id| t.id == id));
        self.failed = keep;
        // Not while another download of the same file is queued or running: it's using it.
        let in_use = |p: &Path| self.active.iter().chain(&self.failed).any(|a| a.dir == Direction::Download && a.local == p);
        for t in gone.iter().filter(|t| t.dir == Direction::Download && t.kind == Kind::File && !in_use(&t.local)) {
            let _ = std::fs::remove_file(part_path(&t.local));
        }
    }

    pub fn retry_one(&mut self, id: u64) {
        if let Some(pos) = self.failed.iter().position(|t| t.id == id) {
            let mut t = self.failed.remove(pos);
            t.status = Status::Queued;
            t.attempts = 0;
            t.cancel.store(false, Ordering::Relaxed);
            t.progress.store(0, Ordering::Relaxed);
            t.resumed_from.store(0, Ordering::Relaxed);
            self.active.push(t);
        }
    }

    /// Start queued transfers up to the configured concurrency.
    pub fn pump(&mut self, be: &Backend, settings: &Settings) {
        if self.active.is_empty() && !self.scanning {
            *self.overwrite_all.lock() = [None, None];
            // Forget which remote directories exist: they may be deleted before the next batch.
            self.pool.made_dirs.lock().clear();
        }
        if self.paused {
            return;
        }
        let max = settings.concurrent_transfers.clamp(1, 10);
        let mut running = self.running();
        let mut per_site: HashMap<Uuid, usize> = HashMap::new();
        for t in self.active.iter().filter(|t| t.status == Status::Running) {
            *per_site.entry(t.site.site.id).or_default() += 1;
        }
        // File transfers create their own parent directories, so Mkdir items (empty
        // directories) need no ordering guarantees. Folder deletes wait for everything
        // queued inside them (see `waits`).
        let mut index = self.take_wait_index();
        let mut busy: HashSet<(Uuid, String)> = self.active.iter().filter(|t| t.status == Status::Running && t.kind == Kind::File).map(write_key).collect();
        for i in 0..self.active.len() {
            if running >= max {
                break;
            }
            let t = &self.active[i];
            let site_id = t.site.site.id;
            if t.status != Status::Queued || self.waits(i, &mut index) {
                continue;
            }
            // Another item is writing the same file (perhaps under another case): wait for it.
            if t.kind == Kind::File && !busy.insert(write_key(t)) {
                continue;
            }
            let site_max = if t.site.site.max_connections > 0 { t.site.site.max_connections as usize } else { max };
            if per_site.get(&site_id).copied().unwrap_or(0) >= site_max {
                continue;
            }
            *per_site.entry(site_id).or_default() += 1;
            running += 1;
            self.start(i, be, settings);
        }
        self.keep_wait_index(index);
    }

    /// Which items are active: ids only grow and are never reused, so the same count and id
    /// sum means the same items (any swap adds larger ids than it removes).
    fn wait_key(&self) -> (usize, u64) {
        (self.active.len(), self.active.iter().fold(0u64, |s, t| s.wrapping_add(t.id)))
    }

    /// The index kept from the last pump, if the queue still holds the same items.
    fn take_wait_index(&mut self) -> Option<WaitIndex> {
        let key = self.wait_key();
        self.wait_index.take().filter(|(k, _)| *k == key).map(|(_, i)| i)
    }

    fn keep_wait_index(&mut self, index: Option<WaitIndex>) {
        let key = self.wait_key();
        self.wait_index = index.map(|i| (key, i));
    }

    /// Whether item `i` is a folder delete that must wait: some other queued or running item
    /// of the same site has a path inside that folder on the same side. A folder is removed
    /// only when empty, so removing it before the deletes inside it have run would skip it as
    /// "folder not empty". Containment is strict, so nested folders go deepest first and
    /// can't wait on each other. `index` is built on first use and kept while the queue holds
    /// the same items (see `take_wait_index`).
    fn waits(&self, i: usize, index: &mut Option<WaitIndex>) -> bool {
        let t = &self.active[i];
        if t.kind != (Kind::Delete { dir: true }) {
            return false;
        }
        let index = index.get_or_insert_with(|| {
            let mut set = BTreeSet::new();
            for t in &self.active {
                set.insert((t.site.site.id, true, side_key(t, true)));
                set.insert((t.site.site.id, false, side_key(t, false)));
            }
            set
        });
        let (site, server) = (t.site.site.id, t.dir == Direction::Upload);
        let prefix = format!("{}/", side_key(t, server));
        index.range((site, server, prefix.clone())..).next().is_some_and(|(s, sv, k)| *s == site && *sv == server && k.starts_with(&prefix))
    }

    #[cfg(test)]
    fn must_wait(&self, i: usize) -> bool {
        self.waits(i, &mut None)
    }

    /// Tests: marks item `id` running and posts its successful finish, as a transfer task would.
    #[cfg(test)]
    pub(crate) fn finish_running_for_test(&mut self, id: u64, target: Option<FileState>) {
        if let Some(t) = self.active.iter_mut().find(|t| t.id == id) {
            t.status = Status::Running;
        }
        let _ = self.tx.send(Finished { id, result: Ok(Outcome::Done), target });
    }

    fn start(&mut self, idx: usize, be: &Backend, settings: &Settings) {
        let t = &mut self.active[idx];
        t.status = Status::Running;
        t.started = Some(Instant::now());
        t.attempts += 1;
        t.progress.store(0, Ordering::Relaxed);
        t.resumed_from.store(0, Ordering::Relaxed);
        *t.resolved.lock() = None;
        t.last_sample = None;
        let ascii = t.site.site.protocol == crate::model::Protocol::Ftp && t.kind == Kind::File && settings.is_ascii(crate::model::rname(&t.remote));
        let mut policy = t.forced.unwrap_or(match t.dir {
            Direction::Download => settings.default_overwrite_download,
            Direction::Upload => settings.default_overwrite_upload,
        });
        if ascii && policy == OverwriteAction::Resume {
            // Byte offsets don't line up after line-ending conversion: start over.
            policy = OverwriteAction::Overwrite;
        }
        let job = Job {
            id: t.id,
            dir: t.dir,
            kind: t.kind,
            local: t.local.clone(),
            remote: t.remote.clone(),
            size: t.size,
            site: t.site.clone(),
            remote_mtime: t.remote_mtime,
            policy,
            forced: t.forced.is_some(),
            preserve_times: settings.preserve_timestamps,
            ctl: TransferCtl {
                progress: t.progress.clone(),
                cancel: t.cancel.clone(),
                limiter: if settings.speed_limit_enabled {
                    Some(match t.dir {
                        Direction::Download => be.limit_down.clone(),
                        Direction::Upload => be.limit_up.clone(),
                    })
                } else {
                    None
                },
                ascii,
            },
            resumed_from: t.resumed_from.clone(),
            resolved: t.resolved.clone(),
            reuse: t.reuse.clone(),
            expect: t.recheck(),
            sync: t.sync.is_some(),
            delete_to_trash: settings.delete_to_trash,
            in_place: t.in_place.clone(),
        };
        let pool = self.pool.clone();
        let tx = self.tx.clone();
        let be2 = be.clone();
        let ow = self.overwrite_all.clone();
        let plock = self.prompt_lock.clone();
        be.rt.spawn(async move {
            let id = job.id;
            let label = job.site.label();
            let mut target = None;
            let result = run_job(&job, &pool, &be2, &ow, &plock, &mut target).await;
            // Local folders and deletes are named by their local path, the rest by the remote one.
            let path = match (job.dir, job.kind) {
                (Direction::Download, Kind::Mkdir | Kind::Delete { .. }) => job.local.display().to_string(),
                _ => job.remote.clone(),
            };
            let result = match result {
                Ok(o) => {
                    match &o {
                        Outcome::Done => be2.log(
                            LogLevel::Success,
                            &label,
                            match (job.kind, job.dir) {
                                (Kind::Delete { .. }, _) => format!("Deleted {path}"),
                                (_, Direction::Download) => format!("Download of {path} finished"),
                                (_, Direction::Upload) => format!("Upload of {path} finished"),
                            },
                        ),
                        Outcome::Skipped(why) => be2.log(LogLevel::Status, &label, format!("Skipped {path}: {why}")),
                    }
                    Ok(o)
                }
                Err(e) => {
                    let c = is_cancelled(&e);
                    if !c {
                        let what = if matches!(job.kind, Kind::Delete { .. }) { "Deleting" } else { "Transfer of" };
                        be2.log(LogLevel::Error, &label, format!("{what} {path} failed: {e:#}"));
                    }
                    Err((format!("{e:#}"), c))
                }
            };
            let _ = tx.send(Finished { id, result, target });
            be2.ctx.request_repaint();
        });
    }

    /// Process finished jobs and update speed estimates. Returns completed transfers.
    /// Records how one item ended. Returns it when it should be tried again.
    fn settle(&mut self, mut t: Transfer, f: Finished, retries: u32, out: &mut Vec<Completed>) -> Option<Transfer> {
        match f.result {
            Ok(o) => {
                self.total_bytes_done += t.progress.load(Ordering::Relaxed);
                if let Some((local, remote)) = t.resolved.lock().take() {
                    (t.local, t.remote) = (local, remote);
                }
                let skipped = match &o {
                    Outcome::Done => None,
                    Outcome::Skipped(s) => Some(s.clone()),
                };
                t.status = match o {
                    Outcome::Done => Status::Done,
                    Outcome::Skipped(s) => Status::Skipped(s),
                };
                out.push(Completed {
                    id: t.id,
                    dir: t.dir,
                    ok: t.status == Status::Done,
                    local: t.local.clone(),
                    remote: t.remote.clone(),
                    site: t.site.clone(),
                    after: t.after,
                    sync_run: t.sync.as_ref().and_then(|s| s.run),
                    target: f.target,
                    skipped,
                    error: None,
                });
                t.speed = 0.0;
                self.finished.push(t);
                if self.finished.len() > 2000 {
                    self.finished.drain(..500);
                }
            }
            Err((msg, cancelled)) => {
                t.prepare_resume();
                if cancelled {
                    t.status = Status::Cancelled;
                    self.failed.push(t);
                } else if t.attempts <= retries {
                    // retry later, resuming where we stopped
                    t.status = Status::Queued;
                    return Some(t);
                } else {
                    t.status = Status::Failed(msg.clone());
                    t.speed = 0.0;
                    out.push(Completed {
                        id: t.id,
                        dir: t.dir,
                        ok: false,
                        local: t.local.clone(),
                        remote: t.remote.clone(),
                        site: t.site.clone(),
                        after: t.after,
                        sync_run: t.sync.as_ref().and_then(|s| s.run),
                        target: None,
                        skipped: None,
                        error: Some(msg),
                    });
                    self.failed.push(t);
                }
            }
        }
        None
    }

    pub fn poll(&mut self, retries: u32) -> Vec<Completed> {
        let mut out = Vec::new();
        // Gather what finished, then settle it in one pass over the queue: removing each item
        // on its own shifted the whole queue every time.
        let mut arrived: HashMap<u64, Finished> = HashMap::new();
        while let Ok(f) = self.rx.try_recv() {
            arrived.entry(f.id).or_insert(f);
        }
        if !arrived.is_empty() {
            let mut again = Vec::new();
            for t in std::mem::take(&mut self.active) {
                match arrived.remove(&t.id) {
                    None => self.active.push(t),
                    Some(f) => again.extend(self.settle(t, f, retries, &mut out)),
                }
            }
            // Retries go to the back, as before.
            self.active.extend(again);
        }
        // speed: exponentially weighted moving average
        let now = Instant::now();
        for t in self.active.iter_mut().filter(|t| t.status == Status::Running) {
            let bytes = t.progress.load(Ordering::Relaxed);
            match t.last_sample {
                None => t.last_sample = Some((now, bytes)),
                Some((at, b)) => {
                    let dt = now.duration_since(at).as_secs_f64();
                    if dt >= 0.5 {
                        let inst = (bytes.saturating_sub(b)) as f64 / dt;
                        t.speed = if t.speed == 0.0 { inst } else { t.speed * 0.6 + inst * 0.4 };
                        t.last_sample = Some((now, bytes));
                    }
                }
            }
        }
        out
    }
}

struct Job {
    id: u64,
    dir: Direction,
    kind: Kind,
    local: PathBuf,
    remote: String,
    size: u64,
    site: Arc<ConnectParams>,
    remote_mtime: Option<DateTime<Local>>,
    policy: OverwriteAction,
    forced: bool,
    preserve_times: bool,
    ctl: TransferCtl,
    resumed_from: Arc<AtomicU64>,
    resolved: Arc<Mutex<Option<(PathBuf, String)>>>,
    reuse: Option<(PathBuf, String)>,
    /// What the target must still be before acting (sync items, see [`Transfer::recheck`]).
    expect: Option<Expect>,
    /// A sync item: report the target's state after a successful file transfer.
    sync: bool,
    delete_to_trash: bool,
    in_place: Arc<AtomicBool>,
}

/// A path as compared by [`TransferQueue::waits`]: the remote path, or the local one with
/// `/` separators (and, on Windows, ignoring case). No trailing separator.
fn side_key(t: &Transfer, server: bool) -> String {
    let s = if server {
        t.remote.clone()
    } else {
        let s = t.local.to_string_lossy();
        if cfg!(windows) { s.replace('\\', "/").to_lowercase() } else { s.into_owned() }
    };
    s.trim_end_matches('/').to_string()
}

/// The file an item writes, ignoring case: local files are shared by all sites, remote ones
/// belong to their site. Two items with the same key may be writing one file (case-insensitive
/// drives and servers), so they never run at once.
fn write_key(t: &Transfer) -> (Uuid, String) {
    let server = t.dir == Direction::Upload;
    (if server { t.site.site.id } else { Uuid::nil() }, side_key(t, server).to_lowercase())
}

/// What a sync item finds at its target now.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Absent,
    File(FileState),
    Dir,
    /// Something a scan doesn't list as a file or folder (e.g. a link to a folder).
    Other,
}

/// Whether the target is still what the preview saw.
fn matches(expect: &Expect, now: &Target) -> bool {
    match (expect, now) {
        (Expect::Absent, Target::Absent) | (Expect::Dir, Target::Dir) => true,
        (Expect::File(was), Target::File(is)) => sync::same(was, is),
        _ => false,
    }
}

fn changed() -> Outcome {
    Outcome::Skipped(CHANGED.into())
}

/// A local file's state as the sync scanner records it.
fn local_file_state(m: &std::fs::Metadata) -> FileState {
    let mtime = m.modified().ok().map(|t| DateTime::<chrono::Utc>::from(t).timestamp());
    FileState { size: m.len(), mtime, precision: TimePrecision::Seconds }
}

/// The local target as the sync scanner would see it: links to files count as files, links to
/// folders and broken links are not listed by a scan.
fn local_target(path: &Path) -> std::io::Result<Target> {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Target::Absent),
        Err(e) => return Err(e),
    };
    if m.is_dir() {
        return Ok(Target::Dir);
    }
    if !m.file_type().is_symlink() {
        return Ok(Target::File(local_file_state(&m)));
    }
    Ok(match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => Target::Other,
        Ok(m) => Target::File(local_file_state(&m)),
        Err(_) => Target::Other,
    })
}

/// Create a local folder. For a sync item a folder already there is fine; anything else in
/// the way is a change.
fn local_mkdir(path: &Path, expect: Option<&Expect>) -> Result<Outcome> {
    if expect.is_some() {
        match local_target(path)? {
            Target::Dir => return Ok(Outcome::Done),
            Target::Absent => {}
            _ => return Ok(changed()),
        }
    }
    std::fs::create_dir_all(path)?;
    Ok(Outcome::Done)
}

/// Delete a local file (to the trash if asked), or a local folder only if it is empty.
fn local_delete(path: &Path, dir: bool, expect: Option<&Expect>, to_trash: bool, on_fallback: impl FnOnce(String)) -> Result<Outcome> {
    if let Some(e) = expect
        && !matches(e, &local_target(path)?)
    {
        return Ok(changed());
    }
    if dir {
        // Excluded files and files added after the preview were never queued for deletion:
        // they keep their folder.
        if std::fs::read_dir(path)?.next().is_some() {
            return Ok(Outcome::Skipped("folder not empty".into()));
        }
        // Nothing in it to recover, so no trash.
        std::fs::remove_dir(path)?;
    } else {
        crate::local::delete_reporting(path, to_trash, on_fallback)?;
    }
    Ok(Outcome::Done)
}

/// A remote file's state as the sync scanner records it.
fn remote_file_state(e: &crate::model::Entry, precision: TimePrecision) -> FileState {
    let precision = remote::listed_precision(e.modified.as_ref(), precision);
    FileState { size: e.size, mtime: e.modified.map(|t| t.timestamp()), precision }
}

/// Whether the remote target is still what the preview saw. `stat` answers most cases. When
/// it disagrees, the parent's listing decides, as the scan used listings: `stat` doesn't
/// see folders on S3 or most FTP servers, and FTP's SIZE/MDTM can differ from its LIST.
async fn remote_matches(conn: &mut (impl crate::remote::RemoteFs + ?Sized), path: &str, expect: &Expect) -> Result<bool> {
    Ok(matches(expect, &remote_target(conn, path, expect).await?))
}

/// What is at `path` now, as far as checking `expect` needs: `stat` answers when it agrees;
/// otherwise the parent's listing (as the scan saw it) decides.
async fn remote_target(conn: &mut (impl crate::remote::RemoteFs + ?Sized), path: &str, expect: &Expect) -> Result<Target> {
    let now = match conn.stat(path).await? {
        None => Target::Absent,
        Some(e) if e.is_dir() => Target::Dir,
        Some(e) => Target::File(remote_file_state(&e, conn.mtime_precision())),
    };
    if matches(expect, &now) || *expect == Expect::Absent {
        return Ok(now); // for Absent, stat found something
    }
    // A file is there, its time just read another way: its own listing line, when the
    // server can give one, is what the scan saw, without listing the whole folder.
    if matches!(now, Target::File(_))
        && let Ok(Some(e)) = conn.list_one(path).await
        && !e.is_dir()
    {
        return Ok(Target::File(remote_file_state(&e, conn.mtime_precision())));
    }
    // A parent that can't be listed (e.g. gone) holds nothing the preview expected.
    let Ok((entries, complete)) = conn.list_for_sync(&rparent(path)).await else { return Ok(Target::Other) };
    let precision = conn.mtime_precision();
    let name = crate::model::rname(path);
    Ok(match entries.iter().find(|e| e.name == name) {
        None if complete => Target::Absent,
        None => Target::Other,
        Some(e) if e.is_dir() => Target::Dir,
        Some(e) => Target::File(remote_file_state(e, precision)),
    })
}

/// The state of a just-written remote file, as a sync record keeps it: as the next scan will
/// see it. Without exact listing times (FTP without MLSD) that is the parent's listing, since
/// `stat` (MDTM) can differ from LIST by the server's time zone; `stat` answers otherwise.
async fn remote_state_after(conn: &mut (impl crate::remote::RemoteFs + ?Sized), path: &str) -> Option<FileState> {
    let precision = conn.mtime_precision();
    if precision != TimePrecision::Seconds {
        // The file alone when the server can list it: the folder may hold thousands.
        if let Ok(Some(e)) = conn.list_one(path).await
            && !e.is_dir()
        {
            return Some(remote_file_state(&e, precision));
        }
        if let Ok((entries, _)) = conn.list_for_sync(&rparent(path)).await {
            let name = crate::model::rname(path);
            return entries.iter().find(|e| e.name == name && !e.is_dir()).map(|e| remote_file_state(e, precision));
        }
    }
    match conn.stat(path).await {
        Ok(Some(e)) if !e.is_dir() => Some(remote_file_state(&e, precision)),
        _ => None,
    }
}

/// Delete a remote file, or a remote folder only if it is empty.
async fn remote_delete(conn: &mut Conn, path: &str, dir: bool, expect: Option<&Expect>) -> Result<Outcome> {
    if let Some(e) = expect {
        match remote_target(conn.as_mut(), path, e).await? {
            now if matches(e, &now) => {}
            // On S3 a folder without a marker is gone once its files are: nothing left to do.
            Target::Absent if dir && *e == Expect::Dir => return Ok(Outcome::Done),
            _ => return Ok(changed()),
        }
    }
    if !dir {
        conn.delete_file(path).await?;
        return Ok(Outcome::Done);
    }
    // Re-list: files added after the preview, or excluded from it (or hidden from a plain
    // listing), keep the folder.
    let (left, complete) = conn.list_for_sync(path).await?;
    if !left.is_empty() || !complete {
        return Ok(Outcome::Skipped("folder not empty".into()));
    }
    conn.delete_dir(path).await?;
    Ok(Outcome::Done)
}

/// Create a remote folder (a `Mkdir` item). For a sync item a folder already there is fine,
/// but a file in the way is a change.
async fn remote_mkdir(conn: &mut Conn, pool: &Pool, site: Uuid, path: &str, expect: Option<&Expect>, sync: bool) -> Result<Outcome> {
    if expect.is_some() && conn.stat(path).await?.is_some_and(|e| !e.is_dir()) {
        return Ok(changed());
    }
    if conn.capabilities().needs_mkdir {
        ensure_remote_dir(conn, pool, site, path).await?;
    } else if sync {
        // S3 needs no folders for uploads, but an empty synced folder must exist (as a `key/`
        // marker) or the next scan wouldn't see it and would plan deleting it on the other side.
        conn.mkdir(path).await?;
    }
    Ok(Outcome::Done)
}

/// Whether a local target left by an earlier attempt can be written without asking: it is
/// gone, or still an empty regular file (not a link, folder or file with data in it).
fn reusable_local(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(m) => m.is_file() && m.len() == 0,
    }
}

async fn run_job(
    job: &Job,
    pool: &Pool,
    be: &Backend,
    ow: &Mutex<[Option<OverwriteAction>; 2]>,
    plock: &tokio::sync::Mutex<()>,
    target: &mut Option<FileState>,
) -> Result<Outcome> {
    // Local folders and local deletes need no connection.
    if job.dir == Direction::Download && job.kind != Kind::File {
        let (kind, path, expect, trash) = (job.kind, job.local.clone(), job.expect, job.delete_to_trash);
        let (be, label) = (be.clone(), job.site.label());
        return tokio::task::spawn_blocking(move || match kind {
            Kind::Delete { dir } => local_delete(&path, dir, expect.as_ref(), trash, |msg| be.log(LogLevel::Error, &label, msg)),
            _ => local_mkdir(&path, expect.as_ref()),
        })
        .await?;
    }
    let mut conn = pool.get(&job.site, be).await?;
    let r = run_with_conn(job, &mut conn, pool, be, ow, plock, target).await;
    match &r {
        Ok(_) => pool.put(job.site.site.id, conn).await,
        Err(_) => conn.close().await, // state unknown after an error; don't reuse
    }
    r
}

fn local_info(path: &Path) -> Option<(u64, Option<DateTime<Local>>)> {
    let m = std::fs::metadata(path).ok()?;
    if m.is_dir() {
        return None;
    }
    Some((m.len(), m.modified().ok().map(DateTime::<Local>::from)))
}

/// Resolve the overwrite action, prompting the user if needed.
async fn decide(
    job: &Job,
    source: FileInfo,
    target: FileInfo,
    be: &Backend,
    ow: &Mutex<[Option<OverwriteAction>; 2]>,
    plock: &tokio::sync::Mutex<()>,
) -> Result<(OverwriteAction, Option<String>)> {
    let slot = if job.dir == Direction::Download { 0 } else { 1 };
    if job.forced || job.policy != OverwriteAction::Ask {
        return Ok((job.policy, None));
    }
    if let Some(a) = ow.lock()[slot] {
        return Ok((a, None));
    }
    // one dialog at a time; re-check "apply to all" after waiting
    let _g = plock.lock().await;
    if let Some(a) = ow.lock()[slot] {
        return Ok((a, None));
    }
    let reply = be.ask(|reply| Prompt::Overwrite { download: job.dir == Direction::Download, source, target, reply }).await.unwrap_or(OverwriteReply {
        action: OverwriteAction::Skip,
        apply_to_all: false,
        new_name: None,
    });
    if reply.apply_to_all {
        ow.lock()[slot] = Some(reply.action);
    }
    Ok((reply.action, reply.new_name))
}

/// Where a download is written until it completes: beside its target, so a cancelled, failed
/// or crashed download never leaves a cut-short file under the real name.
use crate::local::part_path;

/// Whether the server's file (`now_size`, `now_mtime`) is still the one a partial copy came
/// from: the size listed when queued, and not changed after the partial copy was last written.
fn source_unchanged(queued_size: u64, now_size: u64, now_mtime: Option<DateTime<Local>>, partial_mtime: Option<DateTime<Local>>) -> bool {
    let changed_after = matches!((now_mtime, partial_mtime), (Some(_), Some(_)) if newer(now_mtime, partial_mtime));
    now_size == queued_size && !changed_after
}

fn newer(a: Option<DateTime<Local>>, b: Option<DateTime<Local>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.timestamp() > b.timestamp() + 1,
        (Some(_), None) => true,
        _ => false,
    }
}

async fn run_with_conn(
    job: &Job,
    conn: &mut Conn,
    pool: &Pool,
    be: &Backend,
    ow: &Mutex<[Option<OverwriteAction>; 2]>,
    plock: &tokio::sync::Mutex<()>,
    target: &mut Option<FileState>,
) -> Result<Outcome> {
    let caps = conn.capabilities();
    let site_id = job.site.site.id;

    match job.dir {
        Direction::Download => {
            // (Local folders and deletes were handled in `run_job`.)
            if let Some(e) = &job.expect
                && !matches(e, &local_target(&job.local)?)
            {
                return Ok(changed());
            }
            if let Some(parent) = job.local.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut local = job.local.clone();
            let mut offset = 0u64;
            // Resuming in place: the existing file at the target is continued (the Resume
            // policy). Otherwise the download goes to a `.swftp-part` file beside it.
            let mut in_place = false;
            // A partial file that already holds the whole file: only the move into place is left.
            let mut complete = false;
            // Our own earlier attempt was interrupted: continue its data (in its partial file,
            // or in the target itself if it was resuming that) if the server's file hasn't
            // changed since, otherwise start over. The overwrite decision was made by that
            // attempt.
            let own_resume = job.forced && job.policy == OverwriteAction::Resume;
            if let Some((own, _)) = job.reuse.as_ref().filter(|(l, _)| reusable_local(l)) {
                local = own.clone();
            } else if own_resume {
                let was_in_place = job.in_place.load(Ordering::Relaxed);
                let data = if was_in_place { local.clone() } else { part_path(&local) };
                if !job.ctl.ascii
                    && let Some((psize, pmod)) = local_info(&data)
                    && psize > 0
                    && (psize < job.size || (psize == job.size && !was_in_place))
                    && let Some(now) = conn.stat(&job.remote).await?
                    && source_unchanged(job.size, now.size, now.modified, pmod)
                {
                    (offset, in_place, complete) = (psize, was_in_place, psize == job.size);
                }
            } else if let Some((lsize, lmod)) = local_info(&local) {
                let (action, new_name) = decide(
                    job,
                    FileInfo { path: job.remote.clone(), size: Some(job.size), modified: job.remote_mtime },
                    FileInfo { path: local.to_string_lossy().to_string(), size: Some(lsize), modified: lmod },
                    be,
                    ow,
                    plock,
                )
                .await?;
                match action {
                    OverwriteAction::Ask | OverwriteAction::Overwrite => {}
                    OverwriteAction::Skip => return Ok(Outcome::Skipped("target exists".into())),
                    OverwriteAction::OverwriteIfNewer => {
                        if !newer(job.remote_mtime, lmod) {
                            return Ok(Outcome::Skipped("target is up to date".into()));
                        }
                    }
                    OverwriteAction::OverwriteIfDifferentSize => {
                        if lsize == job.size {
                            return Ok(Outcome::Skipped("same size".into()));
                        }
                    }
                    // ASCII transfers can't resume (sizes differ after conversion): overwrite.
                    OverwriteAction::Resume if job.ctl.ascii => {}
                    OverwriteAction::Resume => {
                        if job.size > 0 && lsize >= job.size {
                            return Ok(Outcome::Skipped("already complete".into()));
                        }
                        // Only onto the same file: one changed on the server since the local
                        // copy was written is downloaded again instead.
                        if let Some(now) = conn.stat(&job.remote).await?
                            && source_unchanged(job.size, now.size, now.modified, lmod)
                        {
                            (offset, in_place) = (lsize, true);
                        }
                    }
                    OverwriteAction::Rename => {
                        local = match new_name {
                            Some(n) if !n.trim().is_empty() => local.with_file_name(n.trim()),
                            _ => crate::local::unique_path(&local),
                        };
                    }
                }
            }
            job.resumed_from.store(offset, Ordering::Relaxed);
            job.in_place.store(in_place, Ordering::Relaxed);
            *job.resolved.lock() = Some((local.clone(), job.remote.clone()));
            let write_to = if in_place { local.clone() } else { part_path(&local) };
            if !complete && let Err(e) = conn.download(&job.remote, &write_to, offset, &job.ctl).await {
                // Nothing new arrived: don't leave an empty partial file behind.
                if !in_place && job.ctl.progress.load(Ordering::Relaxed) == 0 && offset == 0 {
                    let _ = std::fs::remove_file(&write_to);
                }
                return Err(e);
            }
            // A resumed download must add up to the file it continued.
            if offset > 0
                && !job.ctl.ascii
                && let Ok(m) = std::fs::metadata(&write_to)
                && m.len() != job.size
            {
                if !in_place {
                    let _ = std::fs::remove_file(&write_to);
                }
                bail!("The resumed download of {} came to {} bytes instead of {}: download it again", job.remote, m.len(), job.size);
            }
            if !in_place {
                crate::local::finish_part(&write_to, &local).with_context(|| format!("Cannot move the finished download to {}", local.display()))?;
            }
            if job.preserve_times
                && let Some(t) = job.remote_mtime
                && let Ok(f) = std::fs::File::options().write(true).open(&local)
            {
                let _ = f.set_modified(SystemTime::from(t));
            }
            if job.sync {
                *target = std::fs::metadata(&local).ok().map(|m| local_file_state(&m));
            }
            Ok(Outcome::Done)
        }
        Direction::Upload => {
            if let Kind::Delete { dir } = job.kind {
                return remote_delete(conn, &job.remote, dir, job.expect.as_ref()).await;
            }
            if job.kind == Kind::Mkdir {
                return remote_mkdir(conn, pool, site_id, &job.remote, job.expect.as_ref(), job.sync).await;
            }
            if let Some(e) = &job.expect
                && !remote_matches(conn.as_mut(), &job.remote, e).await?
            {
                return Ok(changed());
            }
            if caps.needs_mkdir {
                ensure_remote_dir(conn, pool, site_id, &rparent(&job.remote)).await?;
            }
            let mut remote_path = job.remote.clone();
            let mut offset = 0u64;
            let lmeta = std::fs::metadata(&job.local)?;
            let lmod = lmeta.modified().ok().map(DateTime::<Local>::from);
            let own = match &job.reuse {
                Some((_, r)) => match conn.stat(r).await? {
                    None => Some(r.clone()),
                    Some(e) if !e.is_dir() && e.size == 0 => Some(r.clone()),
                    Some(_) => None,
                },
                None => None,
            };
            if let Some(own) = own {
                remote_path = own;
            } else if let Some(existing) = conn.stat(&remote_path).await? {
                let (action, new_name) = decide(
                    job,
                    FileInfo { path: job.local.to_string_lossy().to_string(), size: Some(lmeta.len()), modified: lmod },
                    FileInfo { path: remote_path.clone(), size: Some(existing.size), modified: existing.modified },
                    be,
                    ow,
                    plock,
                )
                .await?;
                match action {
                    OverwriteAction::Ask | OverwriteAction::Overwrite => {}
                    OverwriteAction::Skip => return Ok(Outcome::Skipped("target exists".into())),
                    OverwriteAction::OverwriteIfNewer => {
                        if !newer(lmod, existing.modified) {
                            return Ok(Outcome::Skipped("target is up to date".into()));
                        }
                    }
                    OverwriteAction::OverwriteIfDifferentSize => {
                        if existing.size == lmeta.len() {
                            return Ok(Outcome::Skipped("same size".into()));
                        }
                    }
                    OverwriteAction::Resume if job.ctl.ascii => {}
                    OverwriteAction::Resume => {
                        if existing.size >= lmeta.len() {
                            return Ok(Outcome::Skipped("already complete".into()));
                        }
                        // Only onto the same file: a local file changed after the partial copy
                        // on the server was written is sent again from the start.
                        if caps.resume_upload && source_unchanged(job.size, lmeta.len(), lmod, existing.modified) {
                            offset = existing.size;
                        }
                    }
                    OverwriteAction::Rename => {
                        remote_path = match new_name {
                            Some(n) if !n.trim().is_empty() => rjoin(&rparent(&remote_path), n.trim()),
                            _ => unique_remote(conn, &remote_path).await?,
                        };
                    }
                }
            }
            job.resumed_from.store(offset, Ordering::Relaxed);
            *job.resolved.lock() = Some((job.local.clone(), remote_path.clone()));
            conn.upload(&job.local, &remote_path, offset, &job.ctl).await?;
            if job.preserve_times
                && let Ok(m) = lmeta.modified()
            {
                let _ = conn.set_mtime(&remote_path, m).await;
            }
            if job.sync {
                *target = remote_state_after(conn.as_mut(), &remote_path).await;
            }
            Ok(Outcome::Done)
        }
    }
}

async fn unique_remote(conn: &mut Conn, path: &str) -> Result<String> {
    let dir = rparent(path);
    let name = crate::model::rname(path).to_string();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for n in 1..1000 {
        let cand = rjoin(&dir, &format!("{stem} ({n}){ext}"));
        if conn.stat(&cand).await?.is_none() {
            return Ok(cand);
        }
    }
    bail!("Could not find a free file name")
}

/// mkdir -p on the remote side, remembering which directories exist.
async fn ensure_remote_dir(conn: &mut Conn, pool: &Pool, site: Uuid, dir: &str) -> Result<()> {
    if dir.is_empty() || dir == "/" || pool.dir_known(site, dir) {
        return Ok(());
    }
    let mut cur = String::new();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        cur = format!("{cur}/{part}");
        if pool.dir_known(site, &cur) {
            continue;
        }
        // Ignore errors: the directory may already exist (or be unlistable but writable).
        let _ = conn.mkdir(&cur).await;
        pool.mark_dir(site, &cur);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An S3-like remote in memory: folders are key prefixes (plus `key/` markers made by
    /// `mkdir`), `stat` sees only files, and no folder needs creating before an upload.
    #[derive(Default)]
    struct MemFs {
        files: std::collections::BTreeMap<String, (u64, Option<DateTime<Local>>)>,
        markers: BTreeSet<String>,
        mkdirs: Vec<String>,
        minutes: bool,
        /// Seconds `stat` adds to a file's time: FTP's MDTM (true UTC) against a LIST in the
        /// server's local time.
        stat_shift: i64,
        /// Stands for an FTP connection that stopped answering.
        dead: bool,
        /// Can list a single file (FTP's `LIST name`).
        single: bool,
        /// Folder listings made.
        lists: usize,
    }

    impl MemFs {
        fn entry(name: &str, size: u64, modified: Option<DateTime<Local>>) -> crate::model::Entry {
            crate::model::Entry { name: name.into(), kind: crate::model::EntryKind::File, size, modified, perms: None, owner: None }
        }
    }

    #[async_trait::async_trait]
    impl remote::RemoteFs for MemFs {
        fn capabilities(&self) -> remote::Capabilities {
            remote::Capabilities::default()
        }
        async fn home(&mut self) -> Result<String> {
            Ok("/".into())
        }
        async fn list(&mut self, path: &str) -> Result<Vec<crate::model::Entry>> {
            self.lists += 1;
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let mut out = Vec::new();
            let mut dirs = BTreeSet::new();
            for k in self.files.keys().chain(self.markers.iter()) {
                if let Some(rest) = k.strip_prefix(&prefix) {
                    match rest.split_once('/') {
                        Some((d, _)) => {
                            dirs.insert(d.to_string());
                        }
                        None if self.files.contains_key(k) => {
                            let (size, m) = self.files[k];
                            out.push(Self::entry(rest, size, m));
                        }
                        None => {
                            dirs.insert(rest.to_string());
                        }
                    }
                }
            }
            for d in dirs {
                out.push(crate::model::Entry { kind: crate::model::EntryKind::Dir, ..Self::entry(&d, 0, None) });
            }
            Ok(out)
        }
        async fn stat(&mut self, path: &str) -> Result<Option<crate::model::Entry>> {
            let shift = chrono::Duration::seconds(self.stat_shift);
            Ok(self.files.get(path).map(|&(size, m)| Self::entry(crate::model::rname(path), size, m.map(|t| t + shift))))
        }
        async fn mkdir(&mut self, path: &str) -> Result<()> {
            self.mkdirs.push(path.into());
            self.markers.insert(path.into());
            Ok(())
        }
        async fn delete_file(&mut self, path: &str) -> Result<()> {
            self.files.remove(path);
            Ok(())
        }
        async fn delete_dir(&mut self, path: &str) -> Result<()> {
            self.markers.remove(path);
            Ok(())
        }
        async fn rename(&mut self, _f: &str, _t: &str, _d: bool) -> Result<()> {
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
        fn usable(&self) -> bool {
            !self.dead
        }
        async fn list_one(&mut self, path: &str) -> Result<Option<crate::model::Entry>> {
            if !self.single {
                return Ok(None);
            }
            Ok(self.files.get(path).map(|&(size, m)| Self::entry(crate::model::rname(path), size, m)))
        }
        async fn close(&mut self) {}
    }

    #[test]
    fn a_connection_that_stopped_answering_is_never_pooled() {
        let pool = Pool::default();
        let id = Uuid::nil();
        block_on(pool.put(id, Box::new(MemFs { dead: true, ..Default::default() })));
        block_on(pool.put(id, Box::<MemFs>::default()));
        assert_eq!(block_on(pool.idle.lock())[&id].len(), 1, "only the working one");
    }

    fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
    }

    #[test]
    fn sync_mkdir_creates_the_folder_even_without_needs_mkdir() {
        let pool = Pool::default();
        let mut conn: Conn = Box::<MemFs>::default();
        let r = block_on(remote_mkdir(&mut conn, &pool, Uuid::nil(), "/b/d", Some(&Expect::Absent), true));
        assert_eq!(r.ok(), Some(Outcome::Done));
        // The folder now shows up in a listing, so the next scan sees it.
        let listed = block_on(conn.list("/b")).unwrap();
        assert!(listed.iter().any(|e| e.name == "d" && e.is_dir()), "{listed:?}");
        // Outside a sync nothing changes: S3 needs no folder before an upload.
        let mut conn: Conn = Box::<MemFs>::default();
        let r = block_on(remote_mkdir(&mut conn, &pool, Uuid::nil(), "/b/e", None, false));
        assert_eq!(r.ok(), Some(Outcome::Done));
        assert!(block_on(conn.list("/b")).unwrap().is_empty());
    }

    #[test]
    fn sync_folder_delete_of_a_prefix_already_gone_is_done() {
        // On S3 a folder with no marker disappears once its files are deleted.
        let mut conn: Conn = Box::<MemFs>::default();
        let r = block_on(remote_delete(&mut conn, "/b/d", true, Some(&Expect::Dir)));
        assert_eq!(r.ok(), Some(Outcome::Done));
        // A file where the folder was is still a change.
        let mut fs = MemFs::default();
        fs.files.insert("/b/d".into(), (1, None));
        let mut conn: Conn = Box::new(fs);
        let r = block_on(remote_delete(&mut conn, "/b/d", true, Some(&Expect::Dir)));
        assert_eq!(r.ok(), Some(changed()));
    }

    /// Checking a target against its preview on a LIST-only server: MDTM's exact time rarely
    /// equals the listed one, so the file's own listing settles it, not its whole folder.
    #[test]
    fn a_listed_target_is_checked_without_listing_its_folder() {
        use chrono::TimeZone;
        let t = Local.with_ymd_and_hms(2024, 5, 1, 12, 30, 0).unwrap();
        let was = FileState { size: 3, mtime: Some(t.timestamp()), precision: TimePrecision::Minutes };
        let mut fs = MemFs { minutes: true, stat_shift: 3 * 3600, single: true, ..Default::default() };
        fs.files.insert("/b/f".into(), (3, Some(t)));
        assert!(block_on(remote_matches(&mut fs, "/b/f", &Expect::File(was))).unwrap());
        assert_eq!(fs.lists, 0, "the folder was listed");
        // Changed since the preview: still seen.
        fs.files.insert("/b/f".into(), (4, Some(t)));
        assert!(!block_on(remote_matches(&mut fs, "/b/f", &Expect::File(was))).unwrap());
    }

    #[test]
    fn day_only_remote_time_still_matches_its_preview() {
        use chrono::TimeZone;
        // A LIST entry with only a date: UTC midnight, scanned as Day precision.
        let t = chrono::Utc.with_ymd_and_hms(2024, 5, 1, 0, 0, 0).unwrap();
        let was = FileState { size: 3, mtime: Some(t.timestamp()), precision: TimePrecision::Day };
        let mut fs = MemFs { minutes: true, ..Default::default() };
        fs.files.insert("/b/f".into(), (3, Some(t.with_timezone(&Local))));
        let mut conn: Conn = Box::new(fs);
        assert!(block_on(remote_matches(conn.as_mut(), "/b/f", &Expect::File(was))).unwrap());
    }

    #[test]
    fn uploaded_state_is_what_the_next_scan_lists() {
        use chrono::TimeZone;
        let t = Local.with_ymd_and_hms(2024, 5, 1, 12, 30, 0).unwrap();
        let listed = FileState { size: 3, mtime: Some(t.timestamp()), precision: TimePrecision::Minutes };
        // LIST-only FTP: the record must hold the listing's time, or the next two-way sync
        // sees every uploaded file as changed on the server.
        let mut fs = MemFs { minutes: true, stat_shift: 3 * 3600, ..Default::default() };
        fs.files.insert("/b/f".into(), (3, Some(t)));
        fs.files.insert("/b/other".into(), (9, Some(t)));
        let mut conn: Conn = Box::new(fs);
        assert_eq!(block_on(remote_state_after(conn.as_mut(), "/b/f")), Some(listed));
        // A server that can list the one file: same state, without listing the folder (with
        // thousands of files, a folder listing after every upload took hours).
        let mut fs = MemFs { minutes: true, stat_shift: 3 * 3600, single: true, ..Default::default() };
        fs.files.insert("/b/f".into(), (3, Some(t)));
        fs.files.insert("/b/other".into(), (9, Some(t)));
        assert_eq!(block_on(remote_state_after(&mut fs, "/b/f")), Some(listed));
        assert_eq!(fs.lists, 0, "the folder was listed");
        // Exact times (MLSD, SFTP, S3): stat answers.
        let mut fs = MemFs { stat_shift: 7, ..Default::default() };
        fs.files.insert("/b/f".into(), (3, Some(t)));
        let mut conn: Conn = Box::new(fs);
        let got = block_on(remote_state_after(conn.as_mut(), "/b/f")).unwrap();
        assert_eq!(got.mtime, Some(t.timestamp() + 7));
    }
    /// Two items writing names that differ only in case may be writing one file (Windows,
    /// exFAT/NTFS/SMB drives on Linux, many servers): they must never run at the same time.
    #[test]
    fn case_twins_share_a_write_key() {
        let (a, b) = (params("A"), params("B"));
        let mut q = TransferQueue::default();
        let one = item(&mut q, &a, "/Report.txt", After::Nothing);
        let two = item(&mut q, &b, "/report.txt", After::Nothing);
        let key = |q: &TransferQueue, id| write_key(q.active.iter().find(|t| t.id == id).unwrap());
        assert_eq!(key(&q, one), key(&q, two), "downloads to one local file, from any site");
        for t in q.active.iter_mut() {
            t.dir = Direction::Upload;
        }
        assert_ne!(key(&q, one), key(&q, two), "uploads to different servers");
        q.active[1].site = a.clone();
        assert_eq!(key(&q, one), key(&q, two), "uploads to one server");
    }

    /// Removing a failed or cancelled download from the queue removes its partial file: it can
    /// no longer be resumed.
    #[test]
    fn discarding_a_failed_download_removes_its_partial_file() {
        let dir = std::env::temp_dir().join(format!("swftp-discard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = params("A");
        let mut q = TransferQueue::default();
        let (one, two) = (item(&mut q, &a, "/one", After::Nothing), item(&mut q, &a, "/two", After::Nothing));
        for t in q.active.iter_mut() {
            t.local = dir.join(t.remote.trim_start_matches('/'));
            std::fs::write(part_path(&t.local), b"partial").unwrap();
            std::fs::write(&t.local, b"the good copy").unwrap();
        }
        q.cancel(one);
        q.cancel(two);
        q.discard_failed(Some(one));
        assert!(!part_path(&dir.join("one")).exists(), "its partial file is gone");
        assert!(dir.join("one").exists(), "the real file is never touched");
        assert!(part_path(&dir.join("two")).exists(), "another item's partial file stays");
        q.discard_failed(None);
        assert!(!part_path(&dir.join("two")).exists());
        assert!(q.failed.is_empty());

        // The same file queued again and downloading: its partial file is that item's now.
        let old = item(&mut q, &a, "/three", After::Nothing);
        let new = item(&mut q, &a, "/three", After::Nothing);
        for t in q.active.iter_mut() {
            t.local = dir.join("three");
        }
        std::fs::write(part_path(&dir.join("three")), b"partial").unwrap();
        q.cancel(old);
        assert!(q.active.iter().any(|t| t.id == new));
        q.discard_failed(Some(old));
        assert!(part_path(&dir.join("three")).exists(), "the queued download of the same file keeps it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A partial download is continued only while the server's file is the one it came from:
    /// same size as when queued, and not changed after the partial file was last written.
    #[test]
    fn resume_only_from_an_unchanged_source() {
        let t = |s: i64| Some(DateTime::<Local>::from(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s as u64)));
        // Unchanged: same size, last changed before the partial file was written.
        assert!(source_unchanged(1000, 1000, t(100), t(200)));
        // Replaced overnight: same size by chance, but changed after the partial file.
        assert!(!source_unchanged(1000, 1000, t(300), t(200)));
        // A different size: a different file.
        assert!(!source_unchanged(1000, 1200, t(100), t(200)));
        // Times unknown: the size has to do.
        assert!(source_unchanged(1000, 1000, None, t(200)));
        assert!(source_unchanged(1000, 1000, t(100), None));
    }

    #[test]
    fn a_download_is_written_beside_its_target_until_complete() {
        assert_eq!(part_path(Path::new("C:/x/report.docx")), PathBuf::from("C:/x/report.docx.swftp-part"));
    }

    fn params(name: &str) -> Arc<ConnectParams> {
        let site = Site { name: name.into(), host: "example.com".into(), fallback_password: Some("hunter2".into()), ..Site::default() };
        Arc::new(ConnectParams { site, password: "hunter2".into() })
    }

    fn new_item(site: &Arc<ConnectParams>, remote: &str) -> NewTransfer {
        NewTransfer {
            dir: Direction::Download,
            kind: Kind::File,
            local: PathBuf::from(format!("C:/tmp{remote}")),
            remote: remote.into(),
            size: 42,
            site: site.clone(),
            after: After::Nothing,
            forced: None,
            remote_mtime: None,
            sync: None,
        }
    }

    fn item(q: &mut TransferQueue, site: &Arc<ConnectParams>, remote: &str, after: After) -> u64 {
        q.add(NewTransfer { after, ..new_item(site, remote) })
    }

    /// Where an interrupted download's data is (its target itself, or a partial file beside
    /// it) survives a restart. Queues saved by versions before partial files always wrote in
    /// place, so their items continue the target itself.
    #[test]
    fn where_a_download_was_writing_survives_a_restart() {
        let a = params("A");
        let mut q = TransferQueue::default();
        let in_place = item(&mut q, &a, "/in-place", After::Nothing);
        let part = item(&mut q, &a, "/part", After::Nothing);
        for t in q.active.iter_mut() {
            t.status = Status::Running;
            t.progress.store(10, Ordering::Relaxed);
            t.in_place.store(t.id == in_place, Ordering::Relaxed);
        }
        let saved = q.snapshot();
        let json = serde_json::to_string(&saved).unwrap();
        let mut back = TransferQueue::default();
        back.restore(serde_json::from_str(&json).unwrap(), |_| a.clone());
        let flags: Vec<bool> = back.active.iter().map(|t| t.in_place.load(Ordering::Relaxed)).collect();
        assert_eq!(flags, [true, false], "{json}");
        let _ = part;

        // An item saved by 0.5.6 or earlier has no such field.
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        for i in v["items"].as_array_mut().unwrap() {
            i.as_object_mut().unwrap().remove("in_place");
        }
        let mut old = TransferQueue::default();
        old.restore(serde_json::from_value(v).unwrap(), |_| a.clone());
        assert!(old.active.iter().all(|t| t.in_place.load(Ordering::Relaxed)));
    }

    fn sync_item(q: &mut TransferQueue, site: &Arc<ConnectParams>, dir: Direction, kind: Kind, paths: (&str, &str), expect: Expect) -> u64 {
        q.add(NewTransfer {
            dir,
            kind,
            local: PathBuf::from(paths.0),
            remote: paths.1.into(),
            size: 0,
            site: site.clone(),
            after: After::Nothing,
            forced: Some(OverwriteAction::Overwrite),
            remote_mtime: None,
            sync: Some(SyncInfo { run: Some(7), expect }),
        })
    }

    /// Cancelling or finishing tens of thousands of items must not shift the whole queue once
    /// per item: that froze the window for tens of seconds.
    #[test]
    fn a_huge_queue_cancels_and_finishes_in_one_pass() {
        const N: usize = 40_000;
        let a = params("A");
        let mut q = TransferQueue::default();
        let ids: Vec<u64> = (0..N).map(|i| item(&mut q, &a, &format!("/f{i}"), After::Nothing)).collect();
        // The first half finish, in no particular order.
        for id in ids[..N / 2].iter().rev() {
            q.tx.send(Finished { id: *id, result: Ok(Outcome::Done), target: None }).unwrap();
        }
        let started = Instant::now();
        let done = q.poll(0);
        assert_eq!(done.len(), N / 2);
        assert_eq!(q.active.len(), N / 2);
        assert_eq!(q.active[0].id, ids[N / 2], "the rest keep their order");
        q.cancel_all();
        assert!(q.active.is_empty());
        let cancelled: Vec<u64> = q.failed.iter().filter(|t| t.status == Status::Cancelled).map(|t| t.id).collect();
        assert_eq!(cancelled, ids[N / 2..], "cancelled in queue order");
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "took {:?}", started.elapsed());
    }

    #[test]
    fn the_saved_queue_holds_each_site_once() {
        let (a, b) = (params("A"), params("B"));
        let mut q = TransferQueue::default();
        for i in 0..3 {
            item(&mut q, &a, &format!("/a{i}"), After::Nothing);
            item(&mut q, &b, &format!("/b{i}"), After::Nothing);
        }
        let saved = q.snapshot();
        assert_eq!(saved.items.len(), 6);
        assert_eq!(saved.sites.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert!(saved.items.iter().all(|t| saved.sites.iter().any(|s| s.id == t.site)));
        let bytes = queue_file_bytes(&saved).unwrap();
        assert!(!bytes.contains(&b'\n'), "written compact");
        assert!(!String::from_utf8(bytes).unwrap().contains("hunter2"));
    }

    #[test]
    fn a_queue_file_from_an_earlier_version_still_loads() {
        let a = params("A");
        let mut q = TransferQueue::default();
        item(&mut q, &a, "/one", After::Nothing);
        item(&mut q, &a, "/two", After::Nothing);
        // Earlier versions wrote a list with the whole site inside every item.
        let new = serde_json::to_value(q.snapshot()).unwrap();
        let site = new["sites"][0].clone();
        let mut old = new["items"].clone();
        for t in old.as_array_mut().unwrap() {
            t["site"] = site.clone();
        }
        let loaded: SavedQueue = serde_json::from_value::<QueueFileIn>(old).unwrap().into();
        assert_eq!(loaded.sites.len(), 1);
        let mut r = TransferQueue::default();
        r.restore(loaded, |s| {
            assert_eq!(s.name, "A");
            a.clone()
        });
        assert_eq!(r.active.iter().map(|t| t.remote.as_str()).collect::<Vec<_>>(), ["/one", "/two"]);
    }

    #[test]
    fn a_damaged_queue_file_says_what_is_wrong() {
        let e = serde_json::from_str::<QueueFileIn>(r#"{"sites": [], "items": [{"dir": "Upload"}]}"#).err().unwrap();
        assert!(e.to_string().contains("missing field"), "{e}");
        let e = serde_json::from_str::<QueueFileIn>(r#"[{"dir": "Upload"}]"#).err().unwrap();
        assert!(e.to_string().contains("missing field"), "{e}");
    }

    #[test]
    fn an_older_save_never_overwrites_a_newer_one() {
        let w = crate::config::OrderedWriter::default();
        let (first, second) = (w.ticket(), w.ticket());
        let written = std::sync::Mutex::new(Vec::new());
        w.write(second, || {
            written.lock().unwrap().push("second");
            Ok(())
        })
        .unwrap();
        // The first save's thread ran late: it is dropped.
        w.write(first, || {
            written.lock().unwrap().push("first");
            Ok(())
        })
        .unwrap();
        assert_eq!(*written.lock().unwrap(), ["second"]);
    }

    #[test]
    fn saved_sync_info_roundtrips_without_run() {
        let a = params("A");
        let mut q = TransferQueue::default();
        sync_item(&mut q, &a, Direction::Upload, Kind::Delete { dir: true }, ("C:/tmp/x", "/x"), Expect::Absent);
        let json = serde_json::to_string(&q.snapshot()).unwrap();
        let mut r = TransferQueue::default();
        r.restore(serde_json::from_str(&json).unwrap(), |_| a.clone());
        assert_eq!(r.active[0].sync, Some(SyncInfo { run: None, expect: Expect::Absent }));
        assert_eq!(r.active[0].kind, Kind::Delete { dir: true });

        // A queue file written before sync existed still loads.
        let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
        old["items"][0].as_object_mut().unwrap().remove("sync");
        let old: SavedQueue = serde_json::from_value(old).unwrap();
        assert_eq!(old.items[0].sync, None);
    }

    /// Retrying a sync item whose own earlier attempt already wrote to its target must not
    /// look like "changed since preview": the target is ours now.
    #[test]
    fn sync_recheck_skipped_when_resuming_own_target() {
        let a = params("A");
        let mut q = TransferQueue::default();
        let s = FileState { size: 5, mtime: Some(1_700_000_000), precision: TimePrecision::Seconds };
        let id = sync_item(&mut q, &a, Direction::Download, Kind::File, ("C:/tmp/f", "/f"), Expect::File(s));
        let t = q.active.iter_mut().find(|t| t.id == id).unwrap();
        assert_eq!(t.recheck(), Some(Expect::File(s)), "a first attempt checks its target");
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.progress.store(10, Ordering::Relaxed);
        t.prepare_resume();
        assert_eq!(t.forced, Some(OverwriteAction::Resume));
        assert_eq!(t.recheck(), None, "resuming its own partial target");

        // Opened (and so possibly truncated) its target, then dropped before any data.
        let id = sync_item(&mut q, &a, Direction::Upload, Kind::File, ("C:/tmp/g", "/g"), Expect::File(s));
        let t = q.active.iter_mut().find(|t| t.id == id).unwrap();
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.prepare_resume();
        assert_eq!(t.forced, Some(OverwriteAction::Overwrite));
        assert_eq!(t.recheck(), None, "its own emptied target is not a change");

        // Failed before touching the target: still checked.
        let id = sync_item(&mut q, &a, Direction::Upload, Kind::File, ("C:/tmp/h", "/h"), Expect::Absent);
        let t = q.active.iter_mut().find(|t| t.id == id).unwrap();
        t.prepare_resume();
        assert_eq!(t.recheck(), Some(Expect::Absent));

        // Restored after a restart while resuming: not checked either.
        let json = serde_json::to_string(&q.snapshot()).unwrap();
        let mut r = TransferQueue::default();
        r.restore(serde_json::from_str(&json).unwrap(), |_| a.clone());
        assert_eq!(r.active[0].recheck(), None);
        assert_eq!(r.active[2].recheck(), Some(Expect::Absent));

        // Items outside a sync never check.
        let plain = item(&mut q, &a, "/plain", After::Nothing);
        assert_eq!(q.active.iter().find(|t| t.id == plain).unwrap().recheck(), None);
    }

    /// A folder is removed only after everything queued inside it has finished, deepest
    /// first, whatever the concurrency.
    #[test]
    fn wait_index_is_kept_between_pumps_until_the_queue_changes() {
        let a = params("A");
        let mut q = TransferQueue::default();
        let file = Expect::File(FileState { size: 1, mtime: None, precision: TimePrecision::Seconds });
        sync_item(&mut q, &a, Direction::Upload, Kind::Delete { dir: false }, ("C:/l/a/f", "/r/a/f"), file);
        sync_item(&mut q, &a, Direction::Upload, Kind::Delete { dir: true }, ("C:/l/a", "/r/a"), Expect::Dir);
        let mut index = q.take_wait_index();
        assert!(q.waits(1, &mut index));
        q.keep_wait_index(index);
        // Nothing changed: the next pump reuses it.
        let index = q.take_wait_index();
        assert!(index.is_some());
        q.keep_wait_index(index);
        // The file inside finished: the old index would still say "wait".
        q.active.remove(0);
        let mut index = q.take_wait_index();
        assert!(index.is_none());
        assert!(!q.waits(0, &mut index));
        q.keep_wait_index(index);
        // Something new inside it: rebuilt again.
        sync_item(&mut q, &a, Direction::Upload, Kind::Delete { dir: false }, ("C:/l/a/g", "/r/a/g"), file);
        let mut index = q.take_wait_index();
        assert!(index.is_none());
        assert!(q.waits(0, &mut index));
    }
    #[test]
    fn folder_delete_waits_for_items_inside_it() {
        let (a, b) = (params("A"), params("B"));
        let mut q = TransferQueue::default();
        let file = Expect::File(FileState { size: 1, mtime: None, precision: TimePrecision::Seconds });
        let del = |dir| Kind::Delete { dir };
        sync_item(&mut q, &a, Direction::Upload, del(false), ("C:/l/a/b/f", "/r/a/b/f"), file);
        sync_item(&mut q, &a, Direction::Upload, del(true), ("C:/l/a/b", "/r/a/b"), Expect::Dir);
        sync_item(&mut q, &a, Direction::Upload, del(true), ("C:/l/a", "/r/a"), Expect::Dir);
        sync_item(&mut q, &a, Direction::Upload, del(true), ("C:/l/ab", "/r/ab"), Expect::Dir);
        sync_item(&mut q, &b, Direction::Upload, del(true), ("C:/l/a/b", "/r/a/b"), Expect::Dir);
        assert!(!q.must_wait(0), "file deletes never wait");
        assert!(q.must_wait(1), "/r/a/b waits for its file");
        assert!(q.must_wait(2), "/r/a waits for /r/a/b");
        assert!(!q.must_wait(3), "/r/ab is not inside /r/a");
        assert!(!q.must_wait(4), "another site's items don't count");
        q.active.remove(0);
        assert!(!q.must_wait(0), "/r/a/b is free once its file is done");
        assert!(q.must_wait(1));

        // Local side: compared by local path.
        let mut q = TransferQueue::default();
        sync_item(&mut q, &a, Direction::Download, del(false), ("/l/x/f", "/elsewhere/f"), file);
        sync_item(&mut q, &a, Direction::Download, del(true), ("/l/x", "/r/x"), Expect::Dir);
        assert!(q.must_wait(1));
        if cfg!(windows) {
            // Either separator, any case.
            let mut q = TransferQueue::default();
            sync_item(&mut q, &a, Direction::Download, del(false), ("C:/L/x/f", "/r/x/f"), file);
            sync_item(&mut q, &a, Direction::Download, del(true), ("c:\\l\\X", "/r/x"), Expect::Dir);
            assert!(q.must_wait(1));
        }
    }

    #[test]
    fn local_sync_items_check_their_target() {
        let dir = std::env::temp_dir().join(format!("swftp-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let changed = Ok(Outcome::Skipped("changed since preview".into()));

        // File delete: only the file the preview saw.
        let f = dir.join("f.txt");
        std::fs::write(&f, b"hello").unwrap();
        let Ok(Target::File(s)) = local_target(&f) else { panic!("not a file") };
        assert_eq!(s.size, 5);
        assert_eq!(s.precision, TimePrecision::Seconds);
        let wrong = Expect::File(FileState { size: 6, ..s });
        assert_eq!(local_delete(&f, false, Some(&wrong), false, |_| {}).map_err(|e| e.to_string()), changed);
        assert!(f.exists(), "a changed file is kept");
        assert_eq!(local_delete(&f, false, Some(&Expect::File(s)), false, |_| {}).ok(), Some(Outcome::Done));
        assert!(!f.exists());
        assert_eq!(local_target(&f).ok(), Some(Target::Absent));

        // Folder delete: only when empty, never recursive.
        let d = dir.join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("late.txt"), b"x").unwrap();
        assert_eq!(local_delete(&d, true, Some(&Expect::Dir), false, |_| {}).ok(), Some(Outcome::Skipped("folder not empty".into())));
        assert!(d.join("late.txt").exists());
        std::fs::remove_file(d.join("late.txt")).unwrap();
        assert_eq!(local_delete(&d, true, Some(&Expect::Dir), false, |_| {}).ok(), Some(Outcome::Done));
        assert!(!d.exists());
        assert_eq!(local_delete(&d, true, Some(&Expect::Dir), false, |_| {}).map_err(|e| e.to_string()), changed, "already gone");

        // Mkdir: a folder already there is fine, a file in the way is a change.
        assert_eq!(local_mkdir(&dir, Some(&Expect::Absent)).ok(), Some(Outcome::Done));
        let g = dir.join("g");
        std::fs::write(&g, b"").unwrap();
        assert_eq!(local_mkdir(&g, Some(&Expect::Absent)).map_err(|e| e.to_string()), changed);
        assert!(g.is_file());
        assert_eq!(local_mkdir(&dir.join("new"), Some(&Expect::Absent)).ok(), Some(Outcome::Done));
        assert!(dir.join("new").is_dir());

        // Expectations against what is there now.
        let g_state = match local_target(&g) {
            Ok(Target::File(s)) => s,
            t => panic!("{t:?}"),
        };
        assert!(!matches(&Expect::Absent, &Target::File(g_state)));
        assert!(matches(&Expect::File(g_state), &Target::File(g_state)));
        assert!(!matches(&Expect::File(g_state), &Target::Dir));
        assert!(matches(&Expect::Dir, &Target::Dir));
        assert!(!matches(&Expect::Dir, &Target::Absent));
        assert!(!matches(&Expect::Absent, &Target::Other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_all_forgets_apply_to_all_answers() {
        let a = params("A");
        let mut q = TransferQueue::default();
        item(&mut q, &a, "/one", After::Nothing);
        *q.overwrite_all.lock() = [Some(OverwriteAction::Overwrite), Some(OverwriteAction::Skip)];
        q.scanning = true; // a folder scan still running must not keep the answers alive
        let epoch = q.cancel_epoch;
        q.cancel_all();
        assert_eq!(*q.overwrite_all.lock(), [None, None]);
        assert_ne!(q.cancel_epoch, epoch, "scans in progress must see the cancel");
    }

    #[test]
    fn snapshot_roundtrip_without_secrets() {
        let a = params("A");
        let mut q = TransferQueue::default();
        item(&mut q, &a, "/one", After::Nothing);
        let running = item(&mut q, &a, "/two", After::Nothing);
        let cancelled = item(&mut q, &a, "/three", After::Nothing);
        item(&mut q, &a, "/edit-temp", After::Edit);
        let t = q.active.iter_mut().find(|t| t.id == running).unwrap();
        t.status = Status::Running;
        t.progress.store(10, Ordering::Relaxed); // has written data
        q.cancel(cancelled);

        let fp = q.persist_fingerprint();
        let saved = q.snapshot();
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("hunter2"), "password leaked into queue file");
        assert_eq!(saved.items.len(), 3, "View/Edit downloads are not persisted");
        let two = saved.items.iter().find(|s| s.remote == "/two").unwrap();
        assert_eq!(two.state, SavedState::Queued);
        assert_eq!(two.forced, Some(OverwriteAction::Resume), "interrupted transfers resume");

        // Starting a transfer must not count as a change worth saving.
        q.active[0].status = Status::Running;
        assert_eq!(q.persist_fingerprint(), fp);

        let loaded: SavedQueue = serde_json::from_str(&json).unwrap();
        let mut r = TransferQueue::default();
        let b = params("B");
        r.restore(loaded, |_| b.clone());
        assert_eq!(r.queued(), 2);
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.failed[0].status, Status::Cancelled);
        assert_eq!(r.active[0].remote, "/one", "order is kept");

        let c = params("C");
        r.set_site_params(b.site.id, c.clone());
        assert!(r.active.iter().chain(&r.failed).all(|t| Arc::ptr_eq(&t.site, &c)));
    }

    #[test]
    fn restore_counts_items_whose_site_details_are_missing() {
        let a = params("A");
        let mut q = TransferQueue::default();
        item(&mut q, &a, "/one", After::Nothing);
        item(&mut q, &a, "/two", After::Nothing);
        let mut saved = q.snapshot();
        saved.items[1].site = Uuid::new_v4(); // a damaged file: this item's site isn't in it
        let mut r = TransferQueue::default();
        let left_out = r.restore(saved, |_| a.clone());
        assert_eq!(left_out, 1);
        assert_eq!(r.queued(), 1);
        assert_eq!(r.active[0].remote, "/one");
    }

    /// A failed or cancelled attempt that never wrote anything must not turn into a
    /// resume: that would append to (or skip) an unrelated file already at the target.
    #[test]
    fn resume_only_after_data_was_written() {
        let a = params("A");
        let mut q = TransferQueue::default();
        let untouched = item(&mut q, &a, "/untouched", After::Nothing);
        let partial = item(&mut q, &a, "/partial", After::Nothing);
        q.cancel(untouched); // cancelled while still queued
        let t = q.active.iter_mut().find(|t| t.id == partial).unwrap();
        t.progress.store(1000, Ordering::Relaxed);
        *t.resolved.lock() = Some((PathBuf::from("C:/tmp/partial (1)"), "/partial".into()));
        t.prepare_resume();
        assert_eq!(t.forced, Some(OverwriteAction::Resume));
        assert_eq!(t.local, PathBuf::from("C:/tmp/partial (1)"), "resumes the renamed target");

        q.retry_failed();
        let t = q.active.iter().find(|t| t.id == untouched).unwrap();
        assert_eq!(t.forced, None, "nothing was written, so the overwrite policy applies again");

        // nothing written, but the attempt had renamed its target: reuse that name
        let renamed = item(&mut q, &a, "/renamed", After::Nothing);
        let t = q.active.iter_mut().find(|t| t.id == renamed).unwrap();
        let original = t.local.clone();
        let own = original.with_file_name("renamed (1)");
        *t.resolved.lock() = Some((own.clone(), "/renamed".into()));
        t.prepare_resume();
        assert_eq!(t.reuse, Some((own, "/renamed".into())), "remembers its own renamed target");
        assert_eq!((&t.local, t.forced), (&original, None), "but doesn't force an overwrite of it");

        // Nothing written, but an upload had decided to overwrite its target (and may have
        // emptied it): the retry keeps that decision. Deciding again against its own empty
        // target would report "up to date" or "target exists" and leave the file empty.
        let up = q.add(NewTransfer { dir: Direction::Upload, ..new_item(&a, "/plain-up") });
        let t = q.active.iter_mut().find(|t| t.id == up).unwrap();
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.prepare_resume();
        assert_eq!((t.forced, &t.reuse), (Some(OverwriteAction::Overwrite), &None));

        // A download never touches its target before it completes, so the next attempt decides
        // again: a file that appeared there meanwhile still gets the prompt or rules.
        let plain = item(&mut q, &a, "/plain", After::Nothing);
        let t = q.active.iter_mut().find(|t| t.id == plain).unwrap();
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.prepare_resume();
        assert_eq!((t.forced, &t.reuse), (None, &None));

        // An attempt that was resuming (from an offset) keeps resuming.
        let resuming = item(&mut q, &a, "/resuming", After::Nothing);
        let t = q.active.iter_mut().find(|t| t.id == resuming).unwrap();
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.resumed_from.store(500, Ordering::Relaxed);
        t.prepare_resume();
        assert_eq!(t.forced, Some(OverwriteAction::Resume));
    }

    /// A renamed target from a failed attempt is only reused while nobody has put data in it.
    #[test]
    fn renamed_target_reused_only_while_empty() {
        let dir = std::env::temp_dir().join(format!("swftp-reuse-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("report (1).pdf");
        assert!(reusable_local(&f), "missing: free to use");
        std::fs::write(&f, b"").unwrap();
        assert!(reusable_local(&f), "the empty file the failed attempt left behind");
        std::fs::write(&f, b"someone else's data").unwrap();
        assert!(!reusable_local(&f), "filled by another transfer: never overwrite");
        assert!(!reusable_local(&dir), "a folder is never reused");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
