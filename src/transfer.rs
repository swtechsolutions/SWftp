//! The transfer queue: concurrent uploads/downloads over pooled connections, with
//! overwrite handling, resume, retries, speed limits and progress/ETA tracking.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Instant, SystemTime};

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::backend::{Backend, FileInfo, LogLevel, OverwriteReply, Prompt, TransferCtl, is_cancelled};
use crate::config::{OverwriteAction, Settings, Site};
use crate::model::{rjoin, rparent};
use crate::remote::{self, Conn, ConnectParams};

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
}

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
}

impl Transfer {
    /// After an interrupted attempt: if it had already written data to its target, make the
    /// next attempt resume that target. If nothing was written, the original overwrite
    /// decision is kept, so an unrelated existing file is never "resumed" (appended to). After
    /// a "Rename" to a new name, that name is remembered so the next attempt can reuse it
    /// instead of leaving an empty `name (1)` behind and picking `name (2)`, but only if it
    /// is still missing or empty then: another transfer or another client may have taken it.
    fn prepare_resume(&mut self) {
        let resolved = self.resolved.lock().take();
        if self.progress.load(Ordering::Relaxed) == 0 {
            if let Some((local, remote)) = resolved
                && (local != self.local || remote != self.remote)
            {
                self.reuse = Some((local, remote));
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
}

/// State of a transfer as saved in `queue.json` so the queue survives a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SavedState {
    Queued,
    Failed(String),
    Cancelled,
}

/// A queued or failed transfer as written to disk. Never contains a password: the site is
/// stored without its fallback password and secrets are looked up again on restore.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTransfer {
    pub dir: Direction,
    pub kind: Kind,
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
    pub site: Site,
    #[serde(default)]
    pub remote_mtime: Option<DateTime<Local>>,
    #[serde(default)]
    pub forced: Option<OverwriteAction>,
    pub state: SavedState,
}

const QUEUE_FILE: &str = "queue.json";

/// Transfers saved by the previous session (empty if none).
pub fn load_saved() -> Vec<SavedTransfer> {
    crate::config::load_json(QUEUE_FILE)
}

pub fn save_saved(items: &[SavedTransfer]) -> Result<()> {
    crate::config::save_json(QUEUE_FILE, &items)
}

pub struct Completed {
    pub dir: Direction,
    pub ok: bool,
    pub local: PathBuf,
    pub remote: String,
    pub site: Arc<ConnectParams>,
    pub after: After,
}

enum Outcome {
    Done,
    Skipped(String),
}

struct Finished {
    id: u64,
    result: Result<Outcome, (String, bool)>, // (message, cancelled)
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
                    if since.elapsed().as_secs() < 20 || c.keepalive().await.is_ok() {
                        return Ok(c);
                    }
                    c.close().await; // stale; try the next one
                }
                None => return remote::connect(p, be).await,
            }
        }
    }

    async fn put(&self, id: Uuid, c: Conn) {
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
}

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
        });
        id
    }

    /// Queued, running and failed transfers in a form that can be saved to disk.
    /// "View/Edit" downloads are temporary and left out; running transfers come back as
    /// queued and resume where they stopped.
    pub fn snapshot(&self) -> Vec<SavedTransfer> {
        let saved = |t: &Transfer, state: SavedState| {
            let mut site = t.site.site.clone();
            site.fallback_password = None;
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
            }
        };
        let active = self.active.iter().filter(|t| t.after == After::Nothing).map(|t| saved(t, SavedState::Queued));
        let failed = self.failed.iter().filter(|t| t.after == After::Nothing).map(|t| {
            saved(
                t,
                match &t.status {
                    Status::Failed(m) => SavedState::Failed(m.clone()),
                    _ => SavedState::Cancelled,
                },
            )
        });
        active.chain(failed).collect()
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
    pub fn restore(&mut self, items: Vec<SavedTransfer>, mut params: impl FnMut(&Site) -> Arc<ConnectParams>) {
        for s in items {
            let site = params(&s.site);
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
            });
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
        let ids: Vec<u64> = self.active.iter().map(|t| t.id).collect();
        for id in ids {
            self.cancel(id);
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
        // directories) need no ordering guarantees.
        for i in 0..self.active.len() {
            if running >= max {
                break;
            }
            let t = &self.active[i];
            let site_id = t.site.site.id;
            if t.status != Status::Queued {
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
        let ascii = t.site.site.protocol == crate::model::Protocol::Ftp
            && t.kind == Kind::File
            && settings.is_ascii(crate::model::rname(&t.remote));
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
        };
        let pool = self.pool.clone();
        let tx = self.tx.clone();
        let be2 = be.clone();
        let ow = self.overwrite_all.clone();
        let plock = self.prompt_lock.clone();
        be.rt.spawn(async move {
            let id = job.id;
            let label = job.site.label();
            let result = run_job(&job, &pool, &be2, &ow, &plock).await;
            let result = match result {
                Ok(o) => {
                    match &o {
                        Outcome::Done => be2.log(
                            LogLevel::Success,
                            &label,
                            format!("{} {} finished", if job.dir == Direction::Download { "Download of" } else { "Upload of" }, job.remote),
                        ),
                        Outcome::Skipped(why) => be2.log(LogLevel::Status, &label, format!("Skipped {}: {why}", job.remote)),
                    }
                    Ok(o)
                }
                Err(e) => {
                    let c = is_cancelled(&e);
                    if !c {
                        be2.log(LogLevel::Error, &label, format!("Transfer of {} failed: {e:#}", job.remote));
                    }
                    Err((format!("{e:#}"), c))
                }
            };
            let _ = tx.send(Finished { id, result });
            be2.ctx.request_repaint();
        });
    }

    /// Process finished jobs and update speed estimates. Returns completed transfers.
    pub fn poll(&mut self, retries: u32) -> Vec<Completed> {
        let mut out = Vec::new();
        while let Ok(f) = self.rx.try_recv() {
            let Some(pos) = self.active.iter().position(|t| t.id == f.id) else { continue };
            let mut t = self.active.remove(pos);
            match f.result {
                Ok(o) => {
                    self.total_bytes_done += t.progress.load(Ordering::Relaxed);
                    if let Some((local, remote)) = t.resolved.lock().take() {
                        (t.local, t.remote) = (local, remote);
                    }
                    t.status = match o {
                        Outcome::Done => Status::Done,
                        Outcome::Skipped(s) => Status::Skipped(s),
                    };
                    out.push(Completed {
                        dir: t.dir,
                        ok: t.status == Status::Done,
                        local: t.local.clone(),
                        remote: t.remote.clone(),
                        site: t.site.clone(),
                        after: t.after,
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
                        self.active.push(t);
                    } else {
                        t.status = Status::Failed(msg);
                        t.speed = 0.0;
                        out.push(Completed {
                            dir: t.dir,
                            ok: false,
                            local: t.local.clone(),
                            remote: t.remote.clone(),
                            site: t.site.clone(),
                            after: t.after,
                        });
                        self.failed.push(t);
                    }
                }
            }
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
) -> Result<Outcome> {
    if job.kind == Kind::Mkdir && job.dir == Direction::Download {
        tokio::fs::create_dir_all(&job.local).await?;
        return Ok(Outcome::Done);
    }
    let mut conn = pool.get(&job.site, be).await?;
    let r = run_with_conn(job, &mut conn, pool, be, ow, plock).await;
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
    let reply = be
        .ask(|reply| Prompt::Overwrite { download: job.dir == Direction::Download, source, target, reply })
        .await
        .unwrap_or(OverwriteReply { action: OverwriteAction::Skip, apply_to_all: false, new_name: None });
    if reply.apply_to_all {
        ow.lock()[slot] = Some(reply.action);
    }
    Ok((reply.action, reply.new_name))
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
) -> Result<Outcome> {
    let caps = conn.capabilities();
    let site_id = job.site.site.id;

    match job.dir {
        Direction::Download => {
            if let Some(parent) = job.local.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut local = job.local.clone();
            let mut offset = 0u64;
            if let Some((own, _)) = job.reuse.as_ref().filter(|(l, _)| reusable_local(l)) {
                local = own.clone();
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
                        offset = lsize;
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
            *job.resolved.lock() = Some((local.clone(), job.remote.clone()));
            conn.download(&job.remote, &local, offset, &job.ctl).await?;
            if job.preserve_times
                && let Some(t) = job.remote_mtime
                && let Ok(f) = std::fs::File::options().write(true).open(&local)
            {
                let _ = f.set_modified(SystemTime::from(t));
            }
            Ok(Outcome::Done)
        }
        Direction::Upload => {
            if job.kind == Kind::Mkdir {
                if caps.needs_mkdir {
                    ensure_remote_dir(conn, pool, site_id, &job.remote).await?;
                }
                return Ok(Outcome::Done);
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
                        if caps.resume_upload {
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

    fn params(name: &str) -> Arc<ConnectParams> {
        let site = Site { name: name.into(), host: "example.com".into(), fallback_password: Some("hunter2".into()), ..Site::default() };
        Arc::new(ConnectParams { site, password: "hunter2".into() })
    }

    fn item(q: &mut TransferQueue, site: &Arc<ConnectParams>, remote: &str, after: After) -> u64 {
        q.add(NewTransfer {
            dir: Direction::Download,
            kind: Kind::File,
            local: PathBuf::from(format!("C:/tmp{remote}")),
            remote: remote.into(),
            size: 42,
            site: site.clone(),
            after,
            forced: None,
            remote_mtime: None,
        })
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
        assert_eq!(saved.len(), 3, "View/Edit downloads are not persisted");
        let two = saved.iter().find(|s| s.remote == "/two").unwrap();
        assert_eq!(two.state, SavedState::Queued);
        assert_eq!(two.forced, Some(OverwriteAction::Resume), "interrupted transfers resume");

        // Starting a transfer must not count as a change worth saving.
        q.active[0].status = Status::Running;
        assert_eq!(q.persist_fingerprint(), fp);

        let loaded: Vec<SavedTransfer> = serde_json::from_str(&json).unwrap();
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

        // nothing written to the original target: unchanged
        let plain = item(&mut q, &a, "/plain", After::Nothing);
        let t = q.active.iter_mut().find(|t| t.id == plain).unwrap();
        *t.resolved.lock() = Some((t.local.clone(), t.remote.clone()));
        t.prepare_resume();
        assert_eq!((t.forced, &t.reuse), (None, &None));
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
