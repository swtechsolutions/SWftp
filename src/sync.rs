//! Folder sync: the pure planning core. No UI and no I/O; scanning and
//! running a plan live elsewhere.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SyncMode {
    #[default]
    Upload,
    Download,
    TwoWay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SyncOptions {
    pub mode: SyncMode,
    pub delete: bool,
}

impl SyncOptions {
    /// The options that apply: two-way never deletes on its own say-so. The app and
    /// `swftp-cli` both plan with these, so the deletion rules can't drift apart.
    pub fn effective(self) -> SyncOptions {
        SyncOptions { delete: self.delete && self.mode != SyncMode::TwoWay, ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TimePrecision {
    #[default]
    Seconds,
    Minutes,
    Day,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub size: u64,
    /// Unix seconds.
    pub mtime: Option<i64>,
    pub precision: TimePrecision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Node {
    File(FileState),
    Dir,
    Unreadable,
}

/// Keys are `/`-separated paths relative to the sync root. A folder's key
/// sorts before its children's.
pub type Tree = BTreeMap<String, Node>;

/// Both sides as they were after the last two-way sync of a folder pair.
/// Keys use the local spelling.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// `(local, remote)` per file.
    #[serde(default)]
    pub files: BTreeMap<String, (FileState, FileState)>,
    /// Folders present on both sides.
    #[serde(default)]
    pub dirs: BTreeSet<String>,
    /// The server the record was made with ([`crate::config::Site::endpoint`]); empty in
    /// records from before it was noted.
    #[serde(default)]
    pub endpoint: String,
}

impl Record {
    /// Records the outcome of one finished item. With both states it sets the
    /// entry; otherwise it forgets `rel` and everything under it, files and
    /// folders, so the path counts as new next time (never as deleted).
    pub fn done(&mut self, rel: &str, local: Option<FileState>, remote: Option<FileState>) {
        if let (Some(l), Some(r)) = (local, remote) {
            self.files.insert(rel.to_string(), (l, r));
            return;
        }
        let prefix = format!("{rel}/");
        let gone = |k: &String| k == rel || k.starts_with(&prefix);
        self.files.retain(|k, _| !gone(k));
        self.dirs.retain(|k| !gone(k));
    }

    /// Records a folder that now exists on both sides.
    pub fn done_dir(&mut self, rel: &str) {
        self.dirs.insert(rel.to_string());
    }
}

/// FNV-1a 64-bit: stable across Rust versions, unlike `DefaultHasher`.
fn fnv1a64(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// A folder pair as the record knows it: trailing separators dropped (a root keeps its own),
/// and on Windows the local folder in one spelling, since `C:\Www` and `c:/www/` are the same
/// folder there. Server paths keep their case.
fn record_key(local_root: &str, remote_root: &str) -> String {
    let local = if cfg!(windows) {
        local_root.replace('/', "\\").to_lowercase()
    } else {
        local_root.to_string()
    };
    let trim = |s: &str, sep: &[char]| {
        let t = s.trim_end_matches(sep);
        // Keep a root's separator (`/`, `C:\`) so it stays distinct from no path at all.
        if t.is_empty() || t.ends_with(':') { &s[..(t.len() + 1).min(s.len())] } else { t }.to_string()
    };
    format!("{}\n{}", trim(&local, &['\\', '/']), trim(remote_root, &['/']))
}

/// Where the record of a folder pair lives.
pub fn record_path(site: uuid::Uuid, local_root: &str, remote_root: &str) -> PathBuf {
    let hash = fnv1a64(&record_key(local_root, remote_root));
    crate::config::config_dir()
        .join("sync")
        .join(format!("{site}-{hash:016x}.json"))
}

/// `Ok(None)` when there is no record yet; an error when one exists but can't be read or
/// parsed (locked, damaged), so the user can be told rather than get a silent first sync.
pub fn load_record(path: &Path) -> anyhow::Result<Option<Record>> {
    use anyhow::Context;
    let s = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("can't read it"),
    };
    let r = serde_json::from_str(s.strip_prefix('\u{feff}').unwrap_or(&s)).context("it is damaged")?;
    Ok(Some(r))
}

/// Moves an unreadable record to `<name>.json.bad`, keeping its history, before a new one
/// takes its place.
pub fn set_aside_record(path: &Path) -> std::io::Result<()> {
    std::fs::rename(path, path.with_extension("json.bad"))
}

/// Writes a temp file beside the target, then renames it over the target.
pub fn save_record(path: &Path, r: &Record) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::config::write_atomic(path, serde_json::to_string(r)?.as_bytes())?;
    Ok(())
}

impl PlanItem {
    /// Whether this conflict's choice deletes a file: keeping the side that no longer has it.
    pub fn choice_deletes(&self) -> bool {
        self.action == Action::Conflict
            && match self.choice {
                Choice::KeepLocal => self.local.is_none(),
                Choice::KeepServer => self.remote.is_none(),
                Choice::Skip => false,
            }
    }
}

impl Plan {
    /// Recomputes the mass-deletion guard: the planned deletes plus those the conflict choices
    /// now make. Call it whenever a choice changes.
    pub fn refresh_guard(&mut self) {
        let (mut del_local, mut del_remote) = (self.counts.del_local, self.counts.del_remote);
        for it in self.items.iter().filter(|i| i.choice_deletes()) {
            if it.local.is_none() {
                del_remote += 1;
            } else {
                del_local += 1;
            }
        }
        self.guard = guard_for(&self.counts, del_local, del_remote);
    }


    /// Turns an "assumed identical" item into a conflict (unchecked, Skip).
    pub fn make_conflict(&mut self, idx: usize) {
        if let Some(it) = self.items.get_mut(idx)
            && it.action == Action::AssumedIdentical
        {
            it.action = Action::Conflict;
            it.checked = false;
            it.choice = Choice::Skip;
        }
    }
}

/// The record to save when Start is pressed: what matched at preview time,
/// plus the old entries of everything still pending. Entries are dropped only
/// for paths that both scans saw to be missing; paths at or under an
/// unreadable folder or a can't-sync item keep their old entries.
pub fn record_at_start(old: Option<&Record>, plan: &Plan, local: &Tree, remote: &Tree) -> Record {
    let fold = |k: &str| {
        if plan.fold_case {
            k.to_lowercase()
        } else {
            k.to_string()
        }
    };
    let (lidx, ridx) = (index(local, plan.fold_case), index(remote, plan.fold_case));
    let unreadable: HashSet<&str> = lidx
        .iter()
        .chain(&ridx)
        .filter(|(_, v)| v.iter().any(|(_, n)| matches!(n, Node::Unreadable)))
        .map(|(k, _)| k.as_str())
        .collect();
    let cant: HashSet<String> = plan
        .items
        .iter()
        .filter(|i| matches!(i.action, Action::CantSync(_)))
        .flat_map(|i| [fold(&i.rel), fold(&i.remote_rel)])
        .collect();
    let keep = |k: &str| {
        let fk = fold(k);
        lidx.contains_key(&fk)
            || ridx.contains_key(&fk)
            || ancestors(&fk)
                .chain([fk.as_str()])
                .any(|a| unreadable.contains(a) || cant.contains(a))
    };

    // The spelling this plan uses per folded path: the items' `rel` and the
    // local names. Kept old entries are re-spelt with it, so the queue's
    // `done(item.rel, ..)` updates them instead of adding a case variant.
    let mut spelling: HashMap<String, &str> = HashMap::new();
    for it in &plan.items {
        spelling.insert(fold(&it.rel), &it.rel);
    }
    for k in local.keys() {
        spelling.insert(fold(k), k);
    }
    // Re-spells the longest prefix of `k` that this plan has a spelling for.
    let respell = |k: &str| -> String {
        let parts: Vec<&str> = k.split('/').collect();
        (1..=parts.len())
            .rev()
            .find_map(|i| {
                let s = spelling.get(&fold(&parts[..i].join("/")))?;
                Some(
                    std::iter::once(*s)
                        .chain(parts[i..].iter().copied())
                        .collect::<Vec<_>>()
                        .join("/"),
                )
            })
            .unwrap_or_else(|| k.to_string())
    };
    // Keyed by folded path, so a fresh entry replaces an old one spelt
    // differently.
    let mut files: HashMap<String, (String, (FileState, FileState))> = HashMap::new();
    let mut dirs: HashMap<String, String> = HashMap::new();
    if let Some(old) = old {
        for (k, v) in old.files.iter().filter(|(k, _)| keep(k)) {
            files.insert(fold(k), (respell(k), *v));
        }
        for k in old.dirs.iter().filter(|k| keep(k)) {
            dirs.insert(fold(k), respell(k));
        }
    }
    // The only remote entry for a folded key, if it has exactly one.
    let remote_one = |rel: &str| match ridx.get(&fold(rel)).map(Vec::as_slice) {
        Some([(_, n)]) => Some(**n),
        _ => None,
    };
    for rel in &plan.unchanged {
        if let (Some(Node::File(l)), Some(Node::File(r))) = (local.get(rel), remote_one(rel)) {
            files.insert(fold(rel), (rel.clone(), (*l, r)));
        }
    }
    for it in &plan.items {
        if it.action == Action::AssumedIdentical
            && it.checked
            && let (Some(l), Some(r)) = (it.local, it.remote)
        {
            files.insert(fold(&it.rel), (it.rel.clone(), (l, r)));
        }
    }
    for (k, n) in local {
        if *n == Node::Dir && remote_one(k) == Some(Node::Dir) {
            dirs.insert(fold(k), k.clone());
        }
    }
    // The run notes its server (`Run::start`).
    Record { files: files.into_values().collect(), dirs: dirs.into_values().collect(), endpoint: String::new() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Upload,
    Download,
    MkdirRemote,
    MkdirLocal,
    DeleteRemote,
    DeleteLocal,
    Conflict,
    AssumedIdentical,
    CantSync(CantSync),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CantSync {
    TypeClash,
    CaseClash,
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    #[default]
    Skip,
    KeepLocal,
    KeepServer,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    /// The local spelling when both sides exist.
    pub rel: String,
    /// The remote spelling: the same as `rel` unless the case differs.
    pub remote_rel: String,
    pub action: Action,
    pub is_dir: bool,
    pub local: Option<FileState>,
    pub remote: Option<FileState>,
    pub checked: bool,
    pub choice: Choice,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    pub on_server: bool,
    pub deletes: usize,
    pub files: usize,
}

/// What the mass-deletion guard is worked out from, besides the conflict choices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuardCounts {
    pub two_way: bool,
    pub delete: bool,
    pub upload: bool,
    /// Files on each side.
    pub local_files: usize,
    pub remote_files: usize,
    /// Planned deletes, counted in files.
    pub del_local: usize,
    pub del_remote: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    /// Rels of files that need nothing done.
    pub unchanged: Vec<String>,
    pub guard: Option<Guard>,
    pub counts: GuardCounts,
    /// Whether names were matched ignoring case.
    pub fold_case: bool,
}

/// The margin for `Seconds` and `Minutes` (`Day` compares calendar days instead).
fn margin(p: TimePrecision) -> i64 {
    if p == TimePrecision::Minutes { 60 } else { 2 }
}

fn coarser(a: TimePrecision, b: TimePrecision) -> TimePrecision {
    let rank = |p| match p {
        TimePrecision::Seconds => 0,
        TimePrecision::Minutes => 1,
        TimePrecision::Day => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

/// The calendar day of a file's time, for comparing at `Day` precision. A day-only listing
/// time is UTC midnight of the listed date (suppaftp reads LIST times as UTC civil time), so
/// its date is taken in UTC; any other time is dated in local time, as the user sees it.
fn day_of(s: &FileState, t: i64) -> Option<chrono::NaiveDate> {
    use chrono::TimeZone;
    if s.precision == TimePrecision::Day {
        chrono::DateTime::from_timestamp(t, 0).map(|d| d.date_naive())
    } else {
        chrono::Local
            .timestamp_opt(t, 0)
            .single()
            .map(|d| d.date_naive())
    }
}

/// The time to give a downloaded copy of `remote`, so the next scan finds it the same. A
/// day-only time becomes local noon of the listed date: the local copy is dated in local time,
/// and UTC midnight would fall on the day before west of UTC.
pub fn downloaded_mtime(remote: &FileState) -> Option<i64> {
    use chrono::TimeZone;
    let t = remote.mtime?;
    if remote.precision != TimePrecision::Day {
        return Some(t);
    }
    let date = chrono::DateTime::from_timestamp(t, 0)?.date_naive();
    let noon = date.and_hms_opt(12, 0, 0)?;
    chrono::Local
        .from_local_datetime(&noon)
        .earliest()
        .map(|d| d.timestamp())
        .or(Some(t))
}

/// Equal size, and times within the margin (same calendar day for `Day`).
/// With a time missing, only the size counts.
pub fn same(a: &FileState, b: &FileState) -> bool {
    if a.size != b.size {
        return false;
    }
    let (Some(x), Some(y)) = (a.mtime, b.mtime) else {
        return true;
    };
    match coarser(a.precision, b.precision) {
        TimePrecision::Day => day_of(a, x) == day_of(b, y),
        p => (x - y).abs() <= margin(p),
    }
}

/// True when `a` is newer than `b` by more than the margin.
pub fn newer(a: &FileState, b: &FileState) -> bool {
    let (Some(x), Some(y)) = (a.mtime, b.mtime) else {
        return false;
    };
    match coarser(a.precision, b.precision) {
        TimePrecision::Day => day_of(a, x) > day_of(b, y),
        p => x - y > margin(p),
    }
}

fn item(rel: &str, remote_rel: &str, action: Action, is_dir: bool) -> PlanItem {
    PlanItem {
        rel: rel.to_string(),
        remote_rel: remote_rel.to_string(),
        action,
        is_dir,
        local: None,
        remote: None,
        checked: !matches!(action, Action::Conflict | Action::CantSync(_)),
        choice: Choice::Skip,
    }
}

fn file_of(n: Option<&Node>) -> Option<FileState> {
    match n {
        Some(Node::File(s)) => Some(*s),
        _ => None,
    }
}

fn is_dir_node(n: Option<&Node>) -> bool {
    matches!(n, Some(Node::Dir | Node::Unreadable))
}

type Entry<'a> = (&'a String, &'a Node);

/// Groups a tree by (optionally case-folded) key.
fn index(t: &Tree, fold_case: bool) -> BTreeMap<String, Vec<Entry<'_>>> {
    let mut m: BTreeMap<String, Vec<Entry<'_>>> = BTreeMap::new();
    for (k, n) in t {
        let fk = if fold_case {
            k.to_lowercase()
        } else {
            k.clone()
        };
        m.entry(fk).or_default().push((k, n));
    }
    m
}

fn ancestors(key: &str) -> impl Iterator<Item = &str> {
    key.match_indices('/').map(move |(i, _)| &key[..i])
}

fn files_under(t: &BTreeMap<String, Vec<Entry<'_>>>, key: &str) -> usize {
    let prefix = format!("{key}/");
    t.range(prefix.clone()..)
        .take_while(|(k, _)| k.starts_with(&prefix))
        .flat_map(|(_, v)| v.iter())
        .filter(|(_, n)| matches!(n, Node::File(_)))
        .count()
}

fn has_unreadable_under(t: &BTreeMap<String, Vec<Entry<'_>>>, key: &str) -> bool {
    let prefix = format!("{key}/");
    t.range(prefix.clone()..)
        .take_while(|(k, _)| k.starts_with(&prefix))
        .any(|(_, v)| v.iter().any(|(_, n)| matches!(n, Node::Unreadable)))
}

/// The guard for these deletes, or `None` when they don't need confirming.
fn guard_for(c: &GuardCounts, del_local: usize, del_remote: usize) -> Option<Guard> {
    let (lfiles, rfiles) = (c.local_files, c.remote_files);
    let mass = |deletes: usize, files: usize| deletes > 10 && deletes * 2 > files;
    if c.two_way {
        // Per side; when both trip, the side losing more files is shown. An
        // empty other side (emptied or unmounted folder) trips it at once.
        let trips = |deletes: usize, files: usize, other: usize| {
            mass(deletes, files) || (other == 0 && deletes > 0)
        };
        let server = trips(del_remote, rfiles, lfiles).then_some(Guard {
            on_server: true,
            deletes: del_remote,
            files: rfiles,
        });
        let here = trips(del_local, lfiles, rfiles).then_some(Guard {
            on_server: false,
            deletes: del_local,
            files: lfiles,
        });
        match (server, here) {
            (Some(s), Some(h)) => Some(if h.deletes > s.deletes { h } else { s }),
            (s, h) => s.or(h),
        }
    } else if c.delete {
        let (src_files, files, deletes) = if c.upload {
            (lfiles, rfiles, del_remote)
        } else {
            (rfiles, lfiles, del_local)
        };
        let triggered = (src_files == 0 && files > 0) || mass(deletes, files);
        (triggered && deletes > 0).then_some(Guard {
            on_server: c.upload,
            deletes,
            files,
        })
    } else {
        None
    }
}

pub fn build_plan(
    local: &Tree,
    remote: &Tree,
    record: Option<&Record>,
    opts: SyncOptions,
    fold_case: bool,
) -> Plan {
    let two_way = opts.mode == SyncMode::TwoWay;
    let upload = opts.mode == SyncMode::Upload;
    let lidx = index(local, fold_case);
    let ridx = index(remote, fold_case);
    let mut keys: Vec<&String> = lidx.keys().chain(ridx.keys()).collect();
    keys.sort();
    keys.dedup();

    // The record, by folded key. Only two-way reads it.
    let fold = |k: &str| {
        if fold_case {
            k.to_lowercase()
        } else {
            k.to_string()
        }
    };
    let record = record.filter(|_| two_way);
    let rec_files: HashMap<String, (FileState, FileState)> = record
        .map(|r| r.files.iter().map(|(k, v)| (fold(k), *v)).collect())
        .unwrap_or_default();
    let rec_dirs: HashSet<String> = record
        .map(|r| r.dirs.iter().map(|k| fold(k)).collect())
        .unwrap_or_default();
    // True when nothing under folder `fk` on one side has changed since the
    // record: every file matches its recorded state for that side, every
    // subfolder is recorded, and nothing is unreadable or case-clashing.
    let untouched_under = |idx: &BTreeMap<String, Vec<Entry<'_>>>, fk: &str, is_local: bool| {
        let prefix = format!("{fk}/");
        idx.range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .all(|(k, v)| match v.as_slice() {
                [(_, Node::File(s))] => rec_files
                    .get(k)
                    .is_some_and(|(rl, rr)| same(s, if is_local { rl } else { rr })),
                [(_, Node::Dir)] => rec_dirs.contains(k),
                _ => false,
            })
    };

    let mut plan = Plan {
        fold_case,
        ..Plan::default()
    };
    // Paths under these get no item at all.
    let mut blocked: HashSet<String> = HashSet::new();
    // Paths under these get no delete.
    let mut no_delete: HashSet<String> = HashSet::new();
    // Planned deletes, counted in files, per side.
    let (mut del_local, mut del_remote) = (0usize, 0usize);
    // Per folded path: the (local, remote) spelling.
    let mut spelling: HashMap<String, (String, String)> = HashMap::new();

    for fk in keys {
        if ancestors(fk).any(|a| blocked.contains(a)) {
            continue;
        }
        let can_delete = !ancestors(fk).any(|a| no_delete.contains(a));
        let deletable = opts.delete && can_delete;
        let l = lidx.get(fk);
        let r = ridx.get(fk);

        // Names that differ only in case, on either side: matched ignoring case, they can't
        // be told apart, so none of them is synced.
        if fold_case && (l.is_some_and(|v| v.len() > 1) || r.is_some_and(|v| v.len() > 1)) {
            let mut by_name: BTreeMap<&str, (Option<&Node>, Option<&Node>)> = BTreeMap::new();
            for (k, n) in l.into_iter().flatten() {
                by_name.entry(k.as_str()).or_default().0 = Some(*n);
            }
            for (k, n) in r.into_iter().flatten() {
                by_name.entry(k.as_str()).or_default().1 = Some(*n);
            }
            for (k, (ln, rn)) in by_name {
                let mut it = item(
                    k,
                    k,
                    Action::CantSync(CantSync::CaseClash),
                    is_dir_node(ln.or(rn)),
                );
                it.local = file_of(ln);
                it.remote = file_of(rn);
                plan.items.push(it);
            }
            blocked.insert(fk.clone());
            continue;
        }

        let l = l.and_then(|v| v.first());
        let r = r.and_then(|v| v.first());
        let (lk, ln) = (l.map(|e| e.0), l.map(|e| e.1));
        let (rk, rn) = (r.map(|e| e.0), r.map(|e| e.1));
        // A side missing this path spells it under the other side's spelling
        // of the parent folder, which may differ in case.
        let (pl, pr) = match fk.rfind('/').and_then(|i| spelling.get(&fk[..i])) {
            Some((pl, pr)) => (Some(pl.as_str()), Some(pr.as_str())),
            None => (None, None),
        };
        let name_of = |k: &str| k.rsplit('/').next().unwrap_or(k).to_string();
        let under = |parent: Option<&str>, k: &str| match parent {
            Some(p) => format!("{p}/{}", name_of(k)),
            None => k.to_string(),
        };
        let rel = match (lk, rk) {
            (Some(k), _) => k.clone(),
            (None, Some(k)) => under(pl, k),
            _ => unreachable!("key from one side"),
        };
        let remote_rel = match (rk, lk) {
            (Some(k), _) => k.clone(),
            (None, Some(k)) => under(pr, k),
            _ => unreachable!("key from one side"),
        };
        spelling.insert(fk.clone(), (rel.clone(), remote_rel.clone()));
        let (lf, rf) = (file_of(ln), file_of(rn));
        let mk = |action: Action, is_dir: bool| {
            let mut it = item(&rel, &remote_rel, action, is_dir);
            it.local = lf;
            it.remote = rf;
            it
        };

        if matches!(ln, Some(Node::Unreadable)) || matches!(rn, Some(Node::Unreadable)) {
            plan.items
                .push(mk(Action::CantSync(CantSync::Unreadable), true));
            no_delete.insert(fk.clone());
            if two_way {
                // The other side's items can't be compared with anything.
                blocked.insert(fk.clone());
            }
            continue;
        }

        match (ln, rn) {
            (Some(Node::File(_)), Some(Node::Dir)) | (Some(Node::Dir), Some(Node::File(_))) => {
                plan.items
                    .push(mk(Action::CantSync(CantSync::TypeClash), true));
                blocked.insert(fk.clone());
            }
            (Some(Node::File(lfs)), Some(Node::File(rfs))) if two_way => {
                let a = match rec_files.get(fk) {
                    Some((rl, rr)) => match (!same(lfs, rl), !same(rfs, rr)) {
                        (false, false) => None,
                        (true, false) => Some(Action::Upload),
                        (false, true) => Some(Action::Download),
                        (true, true) => Some(Action::Conflict),
                    },
                    None if same(lfs, rfs) => None,
                    // First-sync size rule.
                    None if record.is_none() && lfs.size == rfs.size => {
                        Some(Action::AssumedIdentical)
                    }
                    None => Some(Action::Conflict),
                };
                match a {
                    Some(a) => plan.items.push(mk(a, false)),
                    None => plan.unchanged.push(rel.clone()),
                }
            }
            (Some(n), None) | (None, Some(n)) if two_way => {
                let is_local = ln.is_some();
                let (copy, mkdir, del) = if is_local {
                    (Action::Upload, Action::MkdirRemote, Action::DeleteLocal)
                } else {
                    (Action::Download, Action::MkdirLocal, Action::DeleteRemote)
                };
                let count = if is_local {
                    &mut del_local
                } else {
                    &mut del_remote
                };
                let idx = if is_local { &lidx } else { &ridx };
                match n {
                    Node::File(s) => match rec_files.get(fk) {
                        None => plan.items.push(mk(copy, false)),
                        Some((rl, rr)) if !same(s, if is_local { rl } else { rr }) => {
                            plan.items.push(mk(Action::Conflict, false))
                        }
                        // Unchanged here, deleted on the other side.
                        Some(_) if can_delete => {
                            plan.items.push(mk(del, false));
                            *count += 1;
                        }
                        Some(_) => {}
                    },
                    Node::Dir if !rec_dirs.contains(fk) => plan.items.push(mk(mkdir, true)),
                    Node::Dir if can_delete && untouched_under(idx, fk, is_local) => {
                        plan.items.push(mk(del, true));
                        *count += files_under(idx, fk);
                        blocked.insert(fk.clone());
                    }
                    // Deleted on the other side but changed here: the folder
                    // is kept and its contents are planned one by one.
                    Node::Dir => {}
                    Node::Unreadable => unreachable!("handled above"),
                }
            }
            (Some(Node::File(lfs)), Some(Node::File(rfs))) => {
                let (src, tgt) = if upload { (lfs, rfs) } else { (rfs, lfs) };
                if src.size != tgt.size || newer(src, tgt) {
                    let a = if upload {
                        Action::Upload
                    } else {
                        Action::Download
                    };
                    plan.items.push(mk(a, false));
                } else {
                    plan.unchanged.push(rel.clone());
                }
            }
            (Some(Node::Dir), Some(Node::Dir)) => {}
            (Some(n), None) | (None, Some(n)) => {
                let is_src = (ln.is_some()) == upload;
                let is_dir = matches!(n, Node::Dir);
                if is_src {
                    let a = match (upload, is_dir) {
                        (true, false) => Action::Upload,
                        (false, false) => Action::Download,
                        (true, true) => Action::MkdirRemote,
                        (false, true) => Action::MkdirLocal,
                    };
                    plan.items.push(mk(a, is_dir));
                } else if deletable {
                    let a = if upload {
                        Action::DeleteRemote
                    } else {
                        Action::DeleteLocal
                    };
                    let tidx = if upload { &ridx } else { &lidx };
                    let deletes = if upload {
                        &mut del_remote
                    } else {
                        &mut del_local
                    };
                    if !is_dir {
                        plan.items.push(mk(a, false));
                        *deletes += 1;
                    } else if !has_unreadable_under(tidx, fk) {
                        plan.items.push(mk(a, true));
                        *deletes += files_under(tidx, fk);
                        blocked.insert(fk.clone());
                    }
                    // A folder with an unreadable part is kept; its readable
                    // children are handled one by one.
                }
            }
            _ => {}
        }
    }

    let count = |t: &Tree| t.values().filter(|n| matches!(n, Node::File(_))).count();
    plan.counts = GuardCounts {
        two_way,
        delete: opts.delete,
        upload,
        local_files: count(local),
        remote_files: count(remote),
        del_local,
        del_remote,
    };
    plan.refresh_guard();
    plan
}

/// The state of the target an op will change, as scanned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expect {
    Absent,
    File(FileState),
    Dir,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OpKind {
    Upload,
    Download,
    MkdirRemote,
    MkdirLocal,
    DeleteRemote { dir: bool },
    DeleteLocal { dir: bool },
}

/// One step of a run. `rel` is the local spelling, `remote_rel` the remote.
#[derive(Debug, Clone, PartialEq)]
pub struct Op {
    pub kind: OpKind,
    pub rel: String,
    pub remote_rel: String,
    /// The source size for transfers, 0 otherwise.
    pub size: u64,
    /// The source's scanned state for transfers.
    pub source: Option<FileState>,
    pub expect: Expect,
}

fn depth(rel: &str) -> usize {
    rel.matches('/').count()
}

/// Everything under `folder` in `tree`, as `(key, node, tail)`.
/// Everything under `folder` in `tree`, with each key's tail below it. `folder` is the tree's
/// own spelling, and every key under it starts with exactly that spelling (keys are built
/// from their parent's), so the sorted range after `folder/` holds them all.
fn under<'a>(tree: &'a Tree, folder: &str) -> impl Iterator<Item = (&'a str, &'a Node, &'a str)> {
    let prefix = format!("{folder}/");
    let start = prefix.len();
    tree.range(prefix.clone()..)
        .take_while(move |(k, _)| k.starts_with(&prefix))
        .map(move |(k, n)| (k.as_str(), n, &k[start..]))
}

/// Turns a plan into the ordered operations to run: mkdirs shallow first,
/// transfers, file deletes, then folder removals deepest first.
///
/// The order is only the order they are queued in. With more than one transfer at a time a
/// delete can start while transfers still run; the only hard wait is a folder removal waiting
/// for the items inside it (`TransferQueue::waits`). That is safe because a plan never both
/// copies and deletes one path. Anything that needs a delete to follow a transfer must add a
/// wait for it.
pub fn ops(plan: &Plan, local: &Tree, remote: &Tree) -> Vec<Op> {
    let (mut mkdirs, mut moves, mut files, mut dirs) = (vec![], vec![], vec![], vec![]);
    for it in plan.items.iter().filter(|i| i.checked) {
        let mut op = Op {
            kind: OpKind::Upload,
            rel: it.rel.clone(),
            remote_rel: it.remote_rel.clone(),
            size: 0,
            source: None,
            expect: Expect::Absent,
        };
        let state = |s: Option<FileState>| s.map_or(Expect::Absent, Expect::File);
        let kind = match (it.action, it.choice) {
            (Action::Upload, _) | (Action::Conflict, Choice::KeepLocal) if it.local.is_some() => {
                OpKind::Upload
            }
            (Action::Download, _) | (Action::Conflict, Choice::KeepServer)
                if it.remote.is_some() =>
            {
                OpKind::Download
            }
            (Action::MkdirRemote, _) => OpKind::MkdirRemote,
            (Action::MkdirLocal, _) => OpKind::MkdirLocal,
            (Action::DeleteRemote, _) | (Action::Conflict, Choice::KeepLocal) => {
                OpKind::DeleteRemote { dir: it.is_dir }
            }
            (Action::DeleteLocal, _) | (Action::Conflict, Choice::KeepServer) => {
                OpKind::DeleteLocal { dir: it.is_dir }
            }
            _ => continue,
        };
        match kind {
            OpKind::Upload => {
                op.source = it.local;
                op.expect = state(it.remote);
            }
            OpKind::Download => {
                op.source = it.remote;
                op.expect = state(it.local);
            }
            OpKind::DeleteRemote { dir: false } => op.expect = state(it.remote),
            OpKind::DeleteLocal { dir: false } => op.expect = state(it.local),
            OpKind::DeleteRemote { dir: true } | OpKind::DeleteLocal { dir: true } => {
                let on_remote = matches!(kind, OpKind::DeleteRemote { .. });
                let (tree, own, other) = if on_remote {
                    (remote, &it.remote_rel, &it.rel)
                } else {
                    (local, &it.rel, &it.remote_rel)
                };
                // The other side's spelling of a child is its folder plus the tail.
                for (key, node, tail) in under(tree, own) {
                    let (rel, remote_rel) = match on_remote {
                        true => (format!("{other}/{tail}"), key.to_string()),
                        false => (key.to_string(), format!("{other}/{tail}")),
                    };
                    let (dir, expect) = match node {
                        Node::File(s) => (false, Expect::File(*s)),
                        _ => (true, Expect::Dir),
                    };
                    let kind = match on_remote {
                        true => OpKind::DeleteRemote { dir },
                        false => OpKind::DeleteLocal { dir },
                    };
                    let list = if dir { &mut dirs } else { &mut files };
                    list.push(Op {
                        kind,
                        rel,
                        remote_rel,
                        size: 0,
                        source: None,
                        expect,
                    });
                }
                op.expect = Expect::Dir;
            }
            _ => {}
        }
        op.size = op.source.map_or(0, |s| s.size);
        op.kind = kind;
        match op.kind {
            OpKind::MkdirRemote | OpKind::MkdirLocal => mkdirs.push(op),
            OpKind::Upload | OpKind::Download => moves.push(op),
            OpKind::DeleteRemote { dir: true } | OpKind::DeleteLocal { dir: true } => dirs.push(op),
            _ => files.push(op),
        }
    }
    mkdirs.sort_by_key(|o: &Op| depth(&o.rel));
    dirs.sort_by_key(|o: &Op| std::cmp::Reverse(depth(&o.rel)));
    [mkdirs, moves, files, dirs].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(size: u64, mtime: i64) -> FileState {
        FileState {
            size,
            mtime: Some(mtime),
            precision: TimePrecision::Seconds,
        }
    }

    fn fnode(size: u64, mtime: i64) -> Node {
        Node::File(f(size, mtime))
    }

    #[test]
    fn effective_options_never_delete_in_two_way() {
        let two_way = SyncOptions { mode: SyncMode::TwoWay, delete: true };
        assert_eq!(two_way.effective(), SyncOptions { mode: SyncMode::TwoWay, delete: false });
        for mode in [SyncMode::Upload, SyncMode::Download] {
            assert_eq!(SyncOptions { mode, delete: true }.effective(), SyncOptions { mode, delete: true });
            assert_eq!(SyncOptions { mode, delete: false }.effective(), SyncOptions { mode, delete: false });
        }
    }

    fn tree(items: &[(&str, Node)]) -> Tree {
        items.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    }

    fn acts(p: &Plan) -> Vec<(String, Action)> {
        let mut v: Vec<_> = p.items.iter().map(|i| (i.rel.clone(), i.action)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn opts(mode: SyncMode, delete: bool) -> SyncOptions {
        SyncOptions { mode, delete }
    }

    fn up(l: &Tree, r: &Tree, delete: bool) -> Plan {
        build_plan(l, r, None, opts(SyncMode::Upload, delete), false)
    }

    fn down(l: &Tree, r: &Tree, delete: bool) -> Plan {
        build_plan(l, r, None, opts(SyncMode::Download, delete), false)
    }

    #[test]
    fn same_within_margin() {
        assert!(same(&f(5, 100), &f(5, 102)));
        assert!(!same(&f(5, 100), &f(5, 103)));
        let min = FileState {
            precision: TimePrecision::Minutes,
            ..f(5, 159)
        };
        assert!(same(&f(5, 100), &min));
        let min = FileState {
            precision: TimePrecision::Minutes,
            ..f(5, 161)
        };
        assert!(!same(&f(5, 100), &min));
        let none = FileState {
            mtime: None,
            ..f(5, 0)
        };
        assert!(same(&f(5, 100), &none));
        assert!(!same(&f(6, 100), &none));
    }

    /// A day-only listing time is UTC midnight of its date (suppaftp reads LIST times as UTC).
    fn day(y: i32, m: u32, d: u32) -> FileState {
        use chrono::TimeZone;
        let t = chrono::Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap().timestamp();
        FileState {
            precision: TimePrecision::Day,
            ..f(5, t)
        }
    }

    /// A local file's time: local civil time.
    fn local_at(y: i32, m: u32, d: u32, h: u32) -> FileState {
        use chrono::TimeZone;
        f(5, chrono::Local.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap().timestamp())
    }

    #[test]
    fn day_precision_compares_the_listed_date_with_the_local_date() {
        assert!(same(&local_at(2024, 5, 1, 1), &day(2024, 5, 1)));
        assert!(same(&local_at(2024, 5, 1, 23), &day(2024, 5, 1)));
        assert!(!same(&local_at(2024, 5, 2, 1), &day(2024, 5, 1)));
        assert!(!newer(&local_at(2024, 5, 1, 23), &day(2024, 5, 1)));
        assert!(newer(&local_at(2024, 5, 2, 1), &day(2024, 5, 1)));
        assert!(!newer(&day(2024, 5, 1), &local_at(2024, 5, 1, 23)));
        assert!(newer(&day(2024, 5, 2), &local_at(2024, 5, 1, 23)));
        // Both day-only: both dates as listed.
        assert!(same(&day(2024, 5, 1), &day(2024, 5, 1)));
        assert!(newer(&day(2024, 5, 2), &day(2024, 5, 1)));
        assert!(!newer(&day(2024, 5, 1), &day(2024, 5, 2)));
    }

    #[test]
    fn day_only_download_is_the_same_on_the_next_scan() {
        // West of UTC, the listed date's UTC midnight falls on the day before locally: a copy
        // stamped with it would look older and be downloaded again on every run.
        let remote = day(2024, 5, 1);
        let local = f(5, downloaded_mtime(&remote).unwrap());
        assert!(same(&local, &remote));
        assert!(!newer(&remote, &local));
        assert!(!newer(&local, &remote));
        // Times from a precise listing are kept as they are.
        assert_eq!(downloaded_mtime(&f(5, 1234)), Some(1234));
    }

    #[test]
    fn newer_at_minutes_precision() {
        let m = |t| FileState {
            precision: TimePrecision::Minutes,
            ..f(1, t)
        };
        assert!(!newer(&f(1, 160), &m(100)));
        assert!(newer(&f(1, 161), &m(100)));
        assert!(!newer(&m(161), &m(101)));
        assert!(newer(&m(162), &m(101)));
    }

    #[test]
    fn newer_respects_margin() {
        assert!(newer(&f(1, 200), &f(1, 100)));
        assert!(!newer(&f(1, 101), &f(1, 100)));
        let none = FileState {
            mtime: None,
            ..f(1, 0)
        };
        assert!(!newer(&f(1, 500), &none));
    }

    #[test]
    fn upload_new_changed_and_newer() {
        let l = tree(&[
            ("new.txt", fnode(1, 100)),
            ("changed.txt", fnode(2, 100)),
            ("newer.txt", fnode(1, 500)),
            ("same.txt", fnode(1, 100)),
        ]);
        let r = tree(&[
            ("changed.txt", fnode(1, 100)),
            ("newer.txt", fnode(1, 100)),
            ("same.txt", fnode(1, 100)),
        ]);
        let p = up(&l, &r, false);
        assert_eq!(
            acts(&p),
            vec![
                ("changed.txt".into(), Action::Upload),
                ("new.txt".into(), Action::Upload),
                ("newer.txt".into(), Action::Upload),
            ]
        );
        assert_eq!(p.unchanged, vec!["same.txt".to_string()]);
    }

    #[test]
    fn upload_twice_sends_nothing_when_remote_is_newer() {
        let l = tree(&[("a", fnode(10, 100))]);
        let r = tree(&[("a", fnode(10, 900))]);
        let p = up(&l, &r, true);
        assert!(p.items.is_empty());
        assert_eq!(p.unchanged, vec!["a".to_string()]);
    }

    fn remote_with_old() -> Tree {
        tree(&[
            ("old", Node::Dir),
            ("old/x", fnode(1, 1)),
            ("old/y", fnode(1, 1)),
            ("z", fnode(1, 1)),
        ])
    }

    #[test]
    fn remote_only_ignored_without_delete() {
        let p = up(&Tree::new(), &remote_with_old(), false);
        assert!(p.items.is_empty());
        assert!(p.guard.is_none());
    }

    #[test]
    fn remote_only_deleted_with_delete() {
        let p = up(&Tree::new(), &remote_with_old(), true);
        assert_eq!(
            acts(&p),
            vec![
                ("old".into(), Action::DeleteRemote),
                ("z".into(), Action::DeleteRemote)
            ]
        );
        let old = p.items.iter().find(|i| i.rel == "old").unwrap();
        assert!(old.is_dir);
        assert!(!p.items.iter().find(|i| i.rel == "z").unwrap().is_dir);
    }

    #[test]
    fn download_mirror_is_symmetric() {
        let r = tree(&[
            ("new.txt", fnode(1, 100)),
            ("changed.txt", fnode(2, 100)),
            ("newer.txt", fnode(1, 500)),
        ]);
        let l = tree(&[
            ("changed.txt", fnode(1, 100)),
            ("newer.txt", fnode(1, 100)),
            ("gone.txt", fnode(1, 1)),
        ]);
        let p = down(&l, &r, true);
        assert_eq!(
            acts(&p),
            vec![
                ("changed.txt".into(), Action::Download),
                ("gone.txt".into(), Action::DeleteLocal),
                ("new.txt".into(), Action::Download),
                ("newer.txt".into(), Action::Download),
            ]
        );
    }

    #[test]
    fn mkdir_for_source_only_folders() {
        let l = tree(&[("empty", Node::Dir)]);
        let p = up(&l, &Tree::new(), false);
        assert_eq!(acts(&p), vec![("empty".into(), Action::MkdirRemote)]);
        assert!(p.items[0].is_dir);
        let p = down(&Tree::new(), &l, false);
        assert_eq!(acts(&p), vec![("empty".into(), Action::MkdirLocal)]);
    }

    #[test]
    fn type_clash_cant_sync() {
        let l = tree(&[("p", fnode(1, 1))]);
        let r = tree(&[("p", Node::Dir), ("p/q", fnode(1, 1))]);
        let p = up(&l, &r, true);
        assert_eq!(
            acts(&p),
            vec![("p".into(), Action::CantSync(CantSync::TypeClash))]
        );
        assert!(!p.items[0].checked);
    }

    #[test]
    fn case_fold_pairs_names() {
        let l = tree(&[("Index.html", fnode(1, 100))]);
        let r = tree(&[("index.html", fnode(1, 100))]);
        let p = build_plan(&l, &r, None, opts(SyncMode::Upload, true), true);
        assert!(p.items.is_empty());
        assert_eq!(p.unchanged, vec!["Index.html".to_string()]);
    }

    #[test]
    fn case_fold_upload_keeps_remote_name() {
        let l = tree(&[("Index.html", fnode(1, 500))]);
        let r = tree(&[("index.html", fnode(1, 100))]);
        let p = build_plan(&l, &r, None, opts(SyncMode::Upload, false), true);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].action, Action::Upload);
        assert_eq!(p.items[0].rel, "Index.html");
        assert_eq!(p.items[0].remote_rel, "index.html");
    }

    #[test]
    fn case_clash_cant_sync() {
        let r = tree(&[("a.txt", fnode(1, 1)), ("A.txt", fnode(1, 1))]);
        let p = build_plan(
            &Tree::new(),
            &r,
            None,
            opts(SyncMode::Download, false),
            true,
        );
        assert_eq!(
            acts(&p),
            vec![
                ("A.txt".into(), Action::CantSync(CantSync::CaseClash)),
                ("a.txt".into(), Action::CantSync(CantSync::CaseClash)),
            ]
        );
    }

    #[test]
    fn ops_with_many_folder_deletes_stays_fast() {
        // Upload mirror with delete against a server with 1500 extra folders of 10 files each.
        let mut remote = Tree::new();
        for d in 0..1500 {
            remote.insert(format!("Old{d:04}"), Node::Dir);
            for f in 0..10 {
                remote.insert(format!("Old{d:04}/F{f}.txt"), fnode(1, 1));
            }
        }
        let p = build_plan(&Tree::new(), &remote, None, opts(SyncMode::Upload, true), true);
        let t = std::time::Instant::now();
        let o = ops(&p, &Tree::new(), &remote);
        let took = t.elapsed();
        assert_eq!(o.len(), 1500 * 11);
        assert!(took < std::time::Duration::from_millis(300), "ops took {took:?}");
    }
    #[test]
    fn local_case_twins_cant_sync() {
        // A case-sensitive local folder (WSL, setCaseSensitiveInfo) matched ignoring case.
        let l = tree(&[("a.txt", fnode(1, 1)), ("A.txt", fnode(2, 1))]);
        let r = tree(&[("a.txt", fnode(3, 9))]);
        for mode in [SyncMode::Upload, SyncMode::Download, SyncMode::TwoWay] {
            let p = build_plan(&l, &r, None, opts(mode, true), true);
            assert_eq!(
                acts(&p),
                vec![
                    ("A.txt".into(), Action::CantSync(CantSync::CaseClash)),
                    ("a.txt".into(), Action::CantSync(CantSync::CaseClash)),
                ],
                "{mode:?}"
            );
            let a = p.items.iter().find(|i| i.rel == "a.txt").unwrap();
            assert_eq!((a.local.map(|s| s.size), a.remote.map(|s| s.size)), (Some(1), Some(3)));
        }
    }
    #[test]
    fn unreadable_blocks_deletes() {
        let l = tree(&[("secret", Node::Unreadable)]);
        let r = tree(&[("secret", Node::Dir), ("secret/f", fnode(1, 1))]);
        let p = down(&l, &r, true);
        assert!(acts(&p).contains(&("secret".into(), Action::CantSync(CantSync::Unreadable))));
        assert!(
            !p.items
                .iter()
                .any(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote))
        );
        // An unreadable remote folder is reported too.
        let p = up(
            &tree(&[("secret", Node::Dir), ("secret/f", fnode(1, 1))]),
            &tree(&[("secret", Node::Unreadable)]),
            true,
        );
        assert!(
            !p.items
                .iter()
                .any(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote))
        );
    }

    #[test]
    fn unreadable_inside_deleted_folder_keeps_the_folder() {
        let r = tree(&[
            ("old", Node::Dir),
            ("old/x", fnode(1, 1)),
            ("old/priv", Node::Unreadable),
        ]);
        let p = up(&Tree::new(), &r, true);
        assert_eq!(
            acts(&p),
            vec![
                ("old/priv".into(), Action::CantSync(CantSync::Unreadable)),
                ("old/x".into(), Action::DeleteRemote),
            ]
        );
    }

    fn files(n: usize) -> Tree {
        (0..n).map(|i| (format!("f{i:02}"), fnode(1, 1))).collect()
    }

    #[test]
    fn guard_blocks_mass_delete() {
        let p = up(&Tree::new(), &files(3), true);
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: true,
                deletes: 3,
                files: 3
            })
        );
        let p = down(&files(3), &Tree::new(), true);
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: false,
                deletes: 3,
                files: 3
            })
        );
    }

    /// A remote of `total` files of which `deleted` are missing locally.
    fn guard_for(total: usize, deleted: usize) -> Option<Guard> {
        let l = files(total - deleted);
        let mut r = l.clone();
        for i in 0..deleted {
            r.insert(format!("x{i:02}"), fnode(1, 1));
        }
        let p = up(&l, &r, true);
        assert_eq!(p.items.len(), deleted);
        p.guard
    }

    #[test]
    fn guard_threshold() {
        assert_eq!(guard_for(30, 15), None);
        assert!(guard_for(30, 16).is_some());
        assert_eq!(guard_for(12, 7), None);
        assert!(guard_for(22, 12).is_some());
        assert_eq!(guard_for(20, 10), None);
    }

    #[test]
    fn case_fold_children_use_paired_parent_spelling() {
        let l = tree(&[
            ("Docs", Node::Dir),
            ("Docs/new.txt", fnode(1, 1)),
            ("Docs/sub", Node::Dir),
        ]);
        let r = tree(&[("docs", Node::Dir)]);
        let p = build_plan(&l, &r, None, opts(SyncMode::Upload, false), true);
        let get = |rel: &str| {
            p.items
                .iter()
                .find(|i| i.rel == rel)
                .unwrap()
                .remote_rel
                .clone()
        };
        assert_eq!(get("Docs/new.txt"), "docs/new.txt");
        assert_eq!(get("Docs/sub"), "docs/sub");
        // Remote-only items take the local spelling of the parent for `rel`.
        let p = build_plan(&r, &l, None, opts(SyncMode::Download, false), true);
        let it = p
            .items
            .iter()
            .find(|i| i.remote_rel == "Docs/new.txt")
            .unwrap();
        assert_eq!(it.rel, "docs/new.txt");
    }

    #[test]
    fn unreadable_local_blocks_remote_deletes() {
        let l = tree(&[("secret", Node::Unreadable)]);
        let r = tree(&[("secret", Node::Dir), ("secret/f", fnode(1, 1))]);
        let p = up(&l, &r, true);
        assert_eq!(
            acts(&p),
            vec![("secret".into(), Action::CantSync(CantSync::Unreadable))]
        );
    }

    #[test]
    fn unreadable_remote_blocks_local_deletes() {
        let l = tree(&[("secret", Node::Dir), ("secret/f", fnode(1, 1))]);
        let r = tree(&[("secret", Node::Unreadable)]);
        let p = down(&l, &r, true);
        assert_eq!(
            acts(&p),
            vec![("secret".into(), Action::CantSync(CantSync::Unreadable))]
        );
    }

    #[test]
    fn case_clash_in_upload_is_reported() {
        let l = tree(&[("a.txt", fnode(1, 1))]);
        let r = tree(&[("A.txt", fnode(1, 1)), ("a.txt", fnode(1, 1))]);
        let p = build_plan(&l, &r, None, opts(SyncMode::Upload, true), true);
        assert_eq!(
            acts(&p),
            vec![
                ("A.txt".into(), Action::CantSync(CantSync::CaseClash)),
                ("a.txt".into(), Action::CantSync(CantSync::CaseClash)),
            ]
        );
    }

    // ---- Two-way ----

    fn rec(entries: &[(&str, FileState, FileState)]) -> Record {
        Record {
            files: entries
                .iter()
                .map(|(k, l, r)| (k.to_string(), (*l, *r)))
                .collect(),
            dirs: BTreeSet::new(),
            endpoint: String::new(),
        }
    }

    fn two(l: &Tree, r: &Tree, record: Option<&Record>) -> Plan {
        build_plan(l, r, record, opts(SyncMode::TwoWay, false), false)
    }

    fn has_delete(p: &Plan) -> bool {
        p.items
            .iter()
            .any(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote))
    }

    /// The record after the last sync: `a` was (1 byte @100) locally and
    /// (1 byte @900) on the server; the server's clock is far off.
    fn rec_a() -> Record {
        rec(&[("a", f(1, 100), f(1, 900))])
    }

    #[test]
    fn two_way_unchanged_nothing() {
        let p = two(
            &tree(&[("a", fnode(1, 100))]),
            &tree(&[("a", fnode(1, 900))]),
            Some(&rec_a()),
        );
        assert!(p.items.is_empty());
        assert_eq!(p.unchanged, vec!["a".to_string()]);
    }

    #[test]
    fn two_way_local_changed_uploads() {
        // The server's time is newer, but only each side's own record counts.
        let p = two(
            &tree(&[("a", fnode(1, 200))]),
            &tree(&[("a", fnode(1, 900))]),
            Some(&rec_a()),
        );
        assert_eq!(acts(&p), vec![("a".into(), Action::Upload)]);
    }

    #[test]
    fn two_way_server_changed_downloads() {
        // The server's file is "older" than the local one by the clock.
        let p = two(
            &tree(&[("a", fnode(1, 100))]),
            &tree(&[("a", fnode(2, 50))]),
            Some(&rec_a()),
        );
        assert_eq!(acts(&p), vec![("a".into(), Action::Download)]);
    }

    #[test]
    fn two_way_both_changed_conflict() {
        let p = two(
            &tree(&[("a", fnode(2, 200))]),
            &tree(&[("a", fnode(3, 1000))]),
            Some(&rec_a()),
        );
        assert_eq!(acts(&p), vec![("a".into(), Action::Conflict)]);
        assert!(!p.items[0].checked);
        assert_eq!(p.items[0].choice, Choice::Skip);
    }

    #[test]
    fn two_way_deleted_on_server_deletes_local() {
        let p = two(&tree(&[("a", fnode(1, 100))]), &Tree::new(), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("a".into(), Action::DeleteLocal)]);
        assert!(!p.items[0].is_dir);
    }

    #[test]
    fn two_way_deleted_on_server_but_changed_here_conflict() {
        let p = two(&tree(&[("a", fnode(1, 300))]), &Tree::new(), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("a".into(), Action::Conflict)]);
    }

    #[test]
    fn two_way_deleted_locally_deletes_server() {
        let p = two(&Tree::new(), &tree(&[("a", fnode(1, 900))]), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("a".into(), Action::DeleteRemote)]);
    }

    #[test]
    fn two_way_deleted_locally_but_changed_there_conflict() {
        let p = two(&Tree::new(), &tree(&[("a", fnode(5, 900))]), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("a".into(), Action::Conflict)]);
    }

    #[test]
    fn two_way_new_local_uploads() {
        let p = two(&tree(&[("n", fnode(1, 1))]), &Tree::new(), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("n".into(), Action::Upload)]);
    }

    #[test]
    fn two_way_new_remote_downloads() {
        let p = two(&Tree::new(), &tree(&[("n", fnode(1, 1))]), Some(&rec_a()));
        assert_eq!(acts(&p), vec![("n".into(), Action::Download)]);
    }

    #[test]
    fn two_way_both_new_equal_nothing() {
        let p = two(
            &tree(&[("n", fnode(1, 100))]),
            &tree(&[("n", fnode(1, 101))]),
            Some(&rec_a()),
        );
        assert!(p.items.is_empty());
        assert_eq!(p.unchanged, vec!["n".to_string()]);
    }

    #[test]
    fn two_way_both_new_different_conflict() {
        // With a record, equal size alone is not enough: that rule is for the
        // first sync only.
        let p = two(
            &tree(&[("n", fnode(1, 100))]),
            &tree(&[("n", fnode(1, 900))]),
            Some(&rec_a()),
        );
        assert_eq!(acts(&p), vec![("n".into(), Action::Conflict)]);
    }

    #[test]
    fn two_way_gone_both_sides_dropped() {
        let old = rec(&[("a", f(1, 100), f(1, 900)), ("b", f(2, 1), f(2, 1))]);
        let (l, r) = (tree(&[("b", fnode(2, 1))]), tree(&[("b", fnode(2, 1))]));
        let p = two(&l, &r, Some(&old));
        assert!(p.items.is_empty());
        let new = record_at_start(Some(&old), &p, &l, &r);
        assert!(!new.files.contains_key("a"));
        assert!(new.files.contains_key("b"));
    }

    #[test]
    fn first_sync_never_deletes() {
        let p = two(&Tree::new(), &tree(&[("x", fnode(1, 1))]), None);
        assert_eq!(acts(&p), vec![("x".into(), Action::Download)]);
        let p = two(&tree(&[("x", fnode(1, 1))]), &Tree::new(), None);
        assert_eq!(acts(&p), vec![("x".into(), Action::Upload)]);
        assert!(!has_delete(&p));
    }

    #[test]
    fn first_sync_assumes_same_size_identical() {
        let mut p = two(
            &tree(&[("a", fnode(5, 100))]),
            &tree(&[("a", fnode(5, 9000))]),
            None,
        );
        assert_eq!(acts(&p), vec![("a".into(), Action::AssumedIdentical)]);
        assert!(p.items[0].checked);
        p.make_conflict(0);
        assert_eq!(p.items[0].action, Action::Conflict);
        assert!(!p.items[0].checked);
        assert_eq!(p.items[0].choice, Choice::Skip);
        // Equal files are simply unchanged; a different size is a conflict.
        let p = two(
            &tree(&[("a", fnode(5, 100)), ("b", fnode(1, 1))]),
            &tree(&[("a", fnode(5, 101)), ("b", fnode(2, 1))]),
            None,
        );
        assert_eq!(acts(&p), vec![("b".into(), Action::Conflict)]);
        assert_eq!(p.unchanged, vec!["a".to_string()]);
    }

    #[test]
    fn first_sync_records_checked_assumed_identical_only() {
        let l = tree(&[("a", fnode(5, 100)), ("b", fnode(5, 100))]);
        let r = tree(&[("a", fnode(5, 9000)), ("b", fnode(5, 9000))]);
        let mut p = two(&l, &r, None);
        let b = p.items.iter().position(|i| i.rel == "b").unwrap();
        p.items[b].checked = false;
        let new = record_at_start(None, &p, &l, &r);
        assert_eq!(new.files.get("a"), Some(&(f(5, 100), f(5, 9000))));
        assert!(!new.files.contains_key("b"));
    }

    #[test]
    fn interrupted_two_way_never_deletes() {
        let r0 = Record::default();
        let l = tree(&[("n1", fnode(1, 10)), ("n2", fnode(2, 20))]);
        let p = two(&l, &Tree::new(), Some(&r0));
        assert_eq!(
            acts(&p),
            vec![("n1".into(), Action::Upload), ("n2".into(), Action::Upload)]
        );
        let mut r1 = record_at_start(Some(&r0), &p, &l, &Tree::new());
        r1.done("n1", Some(f(1, 10)), Some(f(1, 5000)));
        let p = two(&l, &tree(&[("n1", fnode(1, 5000))]), Some(&r1));
        assert_eq!(acts(&p), vec![("n2".into(), Action::Upload)]);
        assert_eq!(p.unchanged, vec!["n1".to_string()]);
        assert!(!has_delete(&p));
    }

    #[test]
    fn record_roundtrip() {
        let dir = std::env::temp_dir().join(format!("swftp-sync-test-{}", uuid::Uuid::new_v4()));
        let path = dir.join("sub").join("r.json");
        assert_eq!(load_record(&path).unwrap(), None);
        let mut r = rec_a();
        r.dirs.insert("d".into());
        save_record(&path, &r).unwrap();
        assert_eq!(load_record(&path).unwrap(), Some(r.clone()));
        // Saving again replaces the file.
        r.done("a", None, None);
        save_record(&path, &r).unwrap();
        assert_eq!(load_record(&path).unwrap(), Some(r));
        // A damaged record is an error, not "no record": the user is told.
        std::fs::write(&path, "not json").unwrap();
        assert!(load_record(&path).is_err());
        // Set aside before a new one is saved, so its history can still be recovered.
        set_aside_record(&path).unwrap();
        assert_eq!(load_record(&path).unwrap(), None);
        assert_eq!(std::fs::read_to_string(path.with_extension("json.bad")).unwrap(), "not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_path_ignores_trailing_separators_and_local_case() {
        let site = uuid::Uuid::from_u128(0x1234);
        let a = record_path(site, r"C:\work", "/www");
        assert_eq!(a, record_path(site, r"C:\work\", "/www/"));
        assert_ne!(a, record_path(site, r"C:\work", "/WWW"), "server paths keep their case");
        assert_ne!(record_path(site, "C:\\", "/"), record_path(site, "C:", ""));
        #[cfg(windows)]
        assert_eq!(a, record_path(site, "c:/Work/", "/www"));
    }
    #[test]
    fn record_path_is_stable() {
        let site = uuid::Uuid::from_u128(0x1234);
        let a = record_path(site, "C:\\work", "/www");
        assert_eq!(a, record_path(site, "C:\\work", "/www"));
        assert_ne!(a, record_path(site, "C:\\work", "/www2"));
        assert_eq!(a.parent().unwrap().file_name().unwrap(), "sync");
        let name = a.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(
            name,
            format!("{site}-{:016x}.json", fnv1a64(&record_key("C:\\work", "/www")))
        );
        // Known FNV-1a 64 vectors.
        assert_eq!(fnv1a64(""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64("a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn record_done_sets_and_removes_subtree() {
        let mut r = rec(&[
            ("d/x", f(1, 1), f(1, 1)),
            ("d/sub/y", f(1, 1), f(1, 1)),
            ("dd", f(1, 1), f(1, 1)),
        ]);
        r.done_dir("d");
        r.done_dir("d/sub");
        r.done_dir("dz");
        assert!(r.dirs.contains("d"));
        r.done("n", Some(f(2, 2)), Some(f(2, 3)));
        assert_eq!(r.files.get("n"), Some(&(f(2, 2), f(2, 3))));
        r.done("d", None, None);
        assert_eq!(
            r.files.keys().cloned().collect::<Vec<_>>(),
            vec!["dd".to_string(), "n".to_string()]
        );
        assert_eq!(r.dirs.iter().cloned().collect::<Vec<_>>(), vec!["dz"]);
        r.done("n", None, None);
        assert!(!r.files.contains_key("n"));
    }

    #[test]
    fn two_way_unreadable_keeps_record_and_never_deletes() {
        let old = rec(&[("secret/f", f(1, 1), f(1, 1))]);
        let l = tree(&[("secret", Node::Unreadable)]);
        let r = Tree::new();
        let p = two(&l, &r, Some(&old));
        assert!(!has_delete(&p));
        assert_eq!(
            acts(&p),
            vec![("secret".into(), Action::CantSync(CantSync::Unreadable))]
        );
        let new = record_at_start(Some(&old), &p, &l, &r);
        assert!(new.files.contains_key("secret/f"));
        // An unreadable remote folder: the local file, unchanged since the
        // record, is not taken as deleted on the server.
        let l = tree(&[("secret", Node::Dir), ("secret/f", fnode(1, 1))]);
        let r = tree(&[("secret", Node::Unreadable)]);
        let p = two(&l, &r, Some(&old));
        assert!(!has_delete(&p));
        let new = record_at_start(Some(&old), &p, &l, &r);
        assert!(new.files.contains_key("secret/f"));
    }

    #[test]
    fn two_way_record_kept_under_type_clash() {
        let old = rec(&[("p/q", f(1, 1), f(1, 1))]);
        let l = tree(&[("p", fnode(1, 1))]);
        let r = tree(&[("p", Node::Dir)]);
        let p = two(&l, &r, Some(&old));
        assert_eq!(
            acts(&p),
            vec![("p".into(), Action::CantSync(CantSync::TypeClash))]
        );
        let new = record_at_start(Some(&old), &p, &l, &r);
        assert!(new.files.contains_key("p/q"));
    }

    #[test]
    fn two_way_nothing_planned_under_unreadable() {
        // The local side of `secret` is unknown, so nothing is copied into it.
        let l = tree(&[("secret", Node::Unreadable)]);
        let r = tree(&[("secret", Node::Dir), ("secret/g", fnode(1, 1))]);
        let p = two(&l, &r, Some(&Record::default()));
        assert_eq!(
            acts(&p),
            vec![("secret".into(), Action::CantSync(CantSync::Unreadable))]
        );
    }

    fn rec_folder() -> Record {
        let mut r = rec(&[("d/x", f(1, 1), f(1, 1)), ("d/y", f(1, 1), f(1, 1))]);
        r.dirs.insert("d".into());
        r
    }

    fn local_folder(extra: &[(&str, Node)]) -> Tree {
        let mut t = tree(&[("d", Node::Dir), ("d/x", fnode(1, 1)), ("d/y", fnode(1, 1))]);
        t.extend(extra.iter().map(|(k, n)| (k.to_string(), *n)));
        t
    }

    #[test]
    fn two_way_folder_deleted_on_server_deletes_local_folder() {
        let p = two(&local_folder(&[]), &Tree::new(), Some(&rec_folder()));
        assert_eq!(acts(&p), vec![("d".into(), Action::DeleteLocal)]);
        assert!(p.items[0].is_dir);
        // And the mirror case.
        let p = two(&Tree::new(), &local_folder(&[]), Some(&rec_folder()));
        assert_eq!(acts(&p), vec![("d".into(), Action::DeleteRemote)]);
    }

    #[test]
    fn two_way_deleted_folder_with_changed_file_is_kept() {
        let mut l = local_folder(&[]);
        l.insert("d/x".into(), fnode(9, 9));
        let p = two(&l, &Tree::new(), Some(&rec_folder()));
        assert_eq!(
            acts(&p),
            vec![
                ("d/x".into(), Action::Conflict),
                ("d/y".into(), Action::DeleteLocal)
            ]
        );
    }

    #[test]
    fn two_way_deleted_folder_with_new_file_is_kept() {
        let l = local_folder(&[("d/new", fnode(3, 3))]);
        let p = two(&l, &Tree::new(), Some(&rec_folder()));
        assert_eq!(
            acts(&p),
            vec![
                ("d/new".into(), Action::Upload),
                ("d/x".into(), Action::DeleteLocal),
                ("d/y".into(), Action::DeleteLocal),
            ]
        );
        // A new subfolder keeps it too.
        let l = local_folder(&[("d/sub", Node::Dir)]);
        let p = two(&l, &Tree::new(), Some(&rec_folder()));
        assert!(acts(&p).contains(&("d/sub".into(), Action::MkdirRemote)));
        assert!(!acts(&p).contains(&("d".into(), Action::DeleteLocal)));
    }

    #[test]
    fn two_way_new_folder_is_created() {
        let p = two(
            &tree(&[("e", Node::Dir), ("e/z", fnode(1, 1))]),
            &Tree::new(),
            Some(&rec_folder()),
        );
        assert_eq!(
            acts(&p),
            vec![
                ("e".into(), Action::MkdirRemote),
                ("e/z".into(), Action::Upload)
            ]
        );
        let p = two(&Tree::new(), &tree(&[("e", Node::Dir)]), None);
        assert_eq!(acts(&p), vec![("e".into(), Action::MkdirLocal)]);
    }

    #[test]
    fn record_at_start_keeps_pending_and_records_folders() {
        let mut old = rec(&[
            ("a", f(1, 100), f(1, 900)),
            ("u", f(1, 1), f(1, 1)),
            ("same", f(4, 1), f(4, 1)),
        ]);
        old.dirs.insert("gone".into());
        let l = tree(&[
            ("a", fnode(1, 200)),
            ("u", fnode(1, 1)),
            ("same", fnode(4, 2)),
            ("both", Node::Dir),
            ("lonly", Node::Dir),
        ]);
        let r = tree(&[
            ("a", fnode(1, 900)),
            ("same", fnode(4, 3)),
            ("both", Node::Dir),
        ]);
        let p = two(&l, &r, Some(&old));
        let new = record_at_start(Some(&old), &p, &l, &r);
        // Pending upload and pending delete keep their old entries.
        assert_eq!(new.files.get("a"), Some(&(f(1, 100), f(1, 900))));
        assert_eq!(new.files.get("u"), Some(&(f(1, 1), f(1, 1))));
        // Unchanged files take both scanned states.
        assert_eq!(new.files.get("same"), Some(&(f(4, 2), f(4, 3))));
        assert_eq!(new.dirs.iter().cloned().collect::<Vec<_>>(), vec!["both"]);
    }

    #[test]
    fn two_way_case_fold_uses_local_spelling_for_record() {
        let mut old = rec(&[("Docs/A.txt", f(1, 1), f(1, 1))]);
        old.dirs.insert("Docs".into());
        let l = tree(&[("Docs", Node::Dir), ("Docs/A.txt", fnode(1, 1))]);
        let r = tree(&[("docs", Node::Dir), ("docs/a.txt", fnode(1, 1))]);
        let p = build_plan(&l, &r, Some(&old), opts(SyncMode::TwoWay, false), true);
        assert!(p.items.is_empty());
        let new = record_at_start(Some(&old), &p, &l, &r);
        assert_eq!(new, old);
        // Deleted on the server, spelt differently in the record: still a delete.
        let p = build_plan(
            &l,
            &Tree::new(),
            Some(&rec(&[("docs/a.txt", f(1, 1), f(1, 1))])),
            opts(SyncMode::TwoWay, false),
            true,
        );
        assert!(acts(&p).contains(&("Docs/A.txt".into(), Action::DeleteLocal)));
    }

    #[test]
    fn two_way_record_follows_renamed_case() {
        let mut old = rec(&[("docs/a.txt", f(1, 1), f(1, 1))]);
        old.dirs.insert("docs".into());
        let l = tree(&[("Docs", Node::Dir), ("Docs/a.txt", fnode(2, 50))]);
        let r = tree(&[("docs", Node::Dir), ("docs/a.txt", fnode(1, 1))]);
        let plan = |rec: &Record, r: &Tree| {
            build_plan(&l, r, Some(rec), opts(SyncMode::TwoWay, false), true)
        };
        let p = plan(&old, &r);
        assert_eq!(acts(&p), vec![("Docs/a.txt".into(), Action::Upload)]);
        let mut new = record_at_start(Some(&old), &p, &l, &r);
        assert_eq!(new.dirs.iter().cloned().collect::<Vec<_>>(), vec!["Docs"]);
        new.done("Docs/a.txt", Some(f(2, 50)), Some(f(2, 800)));
        let r = tree(&[("docs", Node::Dir), ("docs/a.txt", fnode(2, 800))]);
        let p = plan(&new, &r);
        assert!(p.items.is_empty());
        assert_eq!(
            new.files.keys().cloned().collect::<Vec<_>>(),
            vec!["Docs/a.txt"]
        );
        // Children of a folder delete take the folder item's spelling, so
        // `done` on the folder clears them.
        let l = tree(&[("Top", Node::Dir)]);
        let r = tree(&[
            ("top", Node::Dir),
            ("top/docs", Node::Dir),
            ("top/docs/x", fnode(1, 1)),
        ]);
        let mut old2 = rec(&[("top/docs/x", f(1, 1), f(1, 1))]);
        old2.dirs
            .extend(["top".to_string(), "top/docs".to_string()]);
        let p = build_plan(&l, &r, Some(&old2), opts(SyncMode::TwoWay, false), true);
        assert_eq!(acts(&p), vec![("Top/docs".into(), Action::DeleteRemote)]);
        let mut new = record_at_start(Some(&old2), &p, &l, &r);
        new.done("Top/docs", None, None);
        assert!(new.files.is_empty());
        assert_eq!(new.dirs.iter().cloned().collect::<Vec<_>>(), vec!["Top"]);
    }

    #[test]
    fn two_way_guard_empty_side() {
        let old = rec(&[
            ("f00", f(1, 1), f(1, 1)),
            ("f01", f(1, 1), f(1, 1)),
            ("f02", f(1, 1), f(1, 1)),
        ]);
        let p = two(&Tree::new(), &files(3), Some(&old));
        assert_eq!(acts(&p).len(), 3);
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: true,
                deletes: 3,
                files: 3
            })
        );
        let p = two(&files(3), &Tree::new(), Some(&old));
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: false,
                deletes: 3,
                files: 3
            })
        );
    }

    #[test]
    fn two_way_guard_per_side() {
        let names: Vec<String> = (0..12).map(|i| format!("f{i:02}")).collect();
        let old = rec(&names
            .iter()
            .map(|n| (n.as_str(), f(1, 1), f(1, 1)))
            .collect::<Vec<_>>());
        let p = two(&Tree::new(), &files(12), Some(&old));
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: true,
                deletes: 12,
                files: 12
            })
        );
        let p = two(&files(12), &Tree::new(), Some(&old));
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: false,
                deletes: 12,
                files: 12
            })
        );
        // 10 deletes is below the threshold.
        let mut l = files(12);
        l.remove("f00");
        l.remove("f01");
        let mut r = files(12);
        for i in 2..12 {
            r.remove(&format!("f{i:02}"));
        }
        let p = two(&l, &r, Some(&old));
        assert_eq!(p.guard, None);
    }

    #[test]
    fn conflict_choices_that_delete_count_toward_the_guard() {
        // Local folder emptied, every server file changed since the record: all conflicts, so
        // nothing is planned for deletion until a choice deletes.
        let names: Vec<String> = (0..12).map(|i| format!("f{i:02}")).collect();
        let old = rec(&names
            .iter()
            .map(|n| (n.as_str(), f(1, 1), f(1, 1)))
            .collect::<Vec<_>>());
        let changed: Tree = names.iter().map(|n| (n.clone(), fnode(2, 5))).collect();
        let mut p = two(&Tree::new(), &changed, Some(&old));
        assert!(p.items.iter().all(|i| i.action == Action::Conflict));
        assert_eq!(p.guard, None);
        for it in &mut p.items {
            it.choice = Choice::KeepLocal;
        }
        p.refresh_guard();
        assert_eq!(
            p.guard,
            Some(Guard {
                on_server: true,
                deletes: 12,
                files: 12
            })
        );
        // Keeping the server copies deletes nothing.
        for it in &mut p.items {
            it.choice = Choice::KeepServer;
        }
        p.refresh_guard();
        assert_eq!(p.guard, None);
        // One deleting choice among many files stays below the threshold.
        let mut local = files(20);
        local.remove("f00");
        let mut remote = files(20);
        remote.insert("f00".into(), fnode(2, 5));
        let old = rec(&[("f00", f(1, 1), f(1, 1))]);
        let mut p = two(&local, &remote, Some(&old));
        let c = p.items.iter_mut().find(|i| i.action == Action::Conflict).unwrap();
        c.choice = Choice::KeepLocal;
        assert!(c.choice_deletes());
        p.refresh_guard();
        assert_eq!(p.guard, None);
    }

    fn pi(
        rel: &str,
        action: Action,
        is_dir: bool,
        l: Option<FileState>,
        r: Option<FileState>,
    ) -> PlanItem {
        PlanItem {
            local: l,
            remote: r,
            ..item(rel, rel, action, is_dir)
        }
    }

    fn plan_of(items: Vec<PlanItem>) -> Plan {
        Plan {
            items,
            ..Plan::default()
        }
    }

    fn kinds(o: &[Op]) -> Vec<(OpKind, &str)> {
        o.iter().map(|o| (o.kind.clone(), o.rel.as_str())).collect()
    }

    #[test]
    fn ops_order_mkdir_transfer_delete() {
        let p = plan_of(vec![
            pi("gone", Action::DeleteRemote, false, None, Some(f(1, 1))),
            pi("a/b/new", Action::Upload, false, Some(f(2, 2)), None),
            pi("a/b", Action::MkdirRemote, true, None, None),
            pi("a", Action::MkdirRemote, true, None, None),
        ]);
        let o = ops(&p, &Tree::new(), &Tree::new());
        assert_eq!(
            kinds(&o),
            vec![
                (OpKind::MkdirRemote, "a"),
                (OpKind::MkdirRemote, "a/b"),
                (OpKind::Upload, "a/b/new"),
                (OpKind::DeleteRemote { dir: false }, "gone"),
            ]
        );
        assert_eq!(o[2].size, 2);
        assert_eq!(o[2].source, Some(f(2, 2)));
        assert_eq!(o[0].source, None);
        assert_eq!(o[0].size, 0);
    }

    #[test]
    fn folder_delete_expands_to_files_then_dirs() {
        let r = tree(&[
            ("old", Node::Dir),
            ("old/x", fnode(1, 1)),
            ("old/s", Node::Dir),
            ("old/s/y", fnode(2, 2)),
            ("other", fnode(3, 3)),
        ]);
        let p = plan_of(vec![pi("old", Action::DeleteRemote, true, None, None)]);
        let o = ops(&p, &Tree::new(), &r);
        assert_eq!(
            kinds(&o),
            vec![
                (OpKind::DeleteRemote { dir: false }, "old/s/y"),
                (OpKind::DeleteRemote { dir: false }, "old/x"),
                (OpKind::DeleteRemote { dir: true }, "old/s"),
                (OpKind::DeleteRemote { dir: true }, "old"),
            ]
        );
        assert_eq!(o[0].expect, Expect::File(f(2, 2)));
        assert_eq!(o[1].expect, Expect::File(f(1, 1)));
        assert_eq!(o[2].expect, Expect::Dir);
        assert_eq!(o[3].expect, Expect::Dir);
    }

    #[test]
    fn folder_delete_uses_each_sides_spelling() {
        let l = tree(&[("Old", Node::Dir), ("Old/X", fnode(1, 1))]);
        let r = tree(&[("old", Node::Dir), ("old/x", fnode(1, 1))]);
        let mut it = pi("Old", Action::DeleteLocal, true, None, None);
        it.remote_rel = "old".into();
        let mut p = plan_of(vec![it.clone()]);
        p.fold_case = true;
        let o = ops(&p, &l, &r);
        assert_eq!(
            (o[0].rel.as_str(), o[0].remote_rel.as_str()),
            ("Old/X", "old/X")
        );
        assert_eq!(
            (o[1].rel.as_str(), o[1].remote_rel.as_str()),
            ("Old", "old")
        );
        it.action = Action::DeleteRemote;
        let mut p = plan_of(vec![it]);
        p.fold_case = true;
        let o = ops(&p, &l, &r);
        assert_eq!(
            (o[0].rel.as_str(), o[0].remote_rel.as_str()),
            ("Old/x", "old/x")
        );
    }

    #[test]
    fn conflict_choices_map_to_ops() {
        let mk = |c| {
            let mut i = pi("c", Action::Conflict, false, Some(f(1, 1)), Some(f(2, 9)));
            i.checked = true;
            i.choice = c;
            plan_of(vec![i])
        };
        let t = Tree::new();
        assert!(ops(&mk(Choice::Skip), &t, &t).is_empty());
        let o = ops(&mk(Choice::KeepLocal), &t, &t);
        assert_eq!(o[0].kind, OpKind::Upload);
        assert_eq!(o[0].expect, Expect::File(f(2, 9)));
        let o = ops(&mk(Choice::KeepServer), &t, &t);
        assert_eq!(o[0].kind, OpKind::Download);
        assert_eq!(o[0].expect, Expect::File(f(1, 1)));
        assert_eq!(o[0].source, Some(f(2, 9)));
        assert_eq!(o[0].size, 2);
        let mut i = pi("c", Action::Conflict, false, None, Some(f(2, 9)));
        i.checked = true;
        i.choice = Choice::KeepLocal;
        let o = ops(&plan_of(vec![i.clone()]), &t, &t);
        assert_eq!(o[0].kind, OpKind::DeleteRemote { dir: false });
        assert_eq!(o[0].expect, Expect::File(f(2, 9)));
        i.choice = Choice::KeepServer;
        let o = ops(&plan_of(vec![i]), &t, &t);
        assert_eq!(
            (o[0].kind.clone(), o[0].expect),
            (OpKind::Download, Expect::Absent)
        );
    }

    #[test]
    fn unchecked_items_have_no_ops() {
        let mut a = pi("a", Action::Upload, false, Some(f(1, 1)), None);
        a.checked = false;
        let mut b = pi("b", Action::MkdirRemote, true, None, None);
        b.checked = false;
        let c = pi(
            "c",
            Action::AssumedIdentical,
            false,
            Some(f(1, 1)),
            Some(f(1, 9)),
        );
        let d = pi(
            "d",
            Action::CantSync(CantSync::TypeClash),
            false,
            None,
            None,
        );
        let t = Tree::new();
        assert!(ops(&plan_of(vec![a, b, c, d]), &t, &t).is_empty());
    }

    #[test]
    fn expect_is_target_state() {
        let t = Tree::new();
        let p = plan_of(vec![
            pi("a", Action::Upload, false, Some(f(2, 2)), Some(f(1, 5))),
            pi("b", Action::Upload, false, Some(f(2, 2)), None),
            pi("c", Action::Download, false, Some(f(7, 7)), Some(f(2, 2))),
            pi("d", Action::MkdirLocal, true, None, None),
            pi("e", Action::DeleteLocal, false, Some(f(4, 4)), None),
        ]);
        let o = ops(&p, &t, &t);
        let by = |r: &str| o.iter().find(|o| o.rel == r).unwrap().expect;
        assert_eq!(by("a"), Expect::File(f(1, 5)));
        assert_eq!(by("b"), Expect::Absent);
        assert_eq!(by("c"), Expect::File(f(7, 7)));
        assert_eq!(by("d"), Expect::Absent);
        assert_eq!(by("e"), Expect::File(f(4, 4)));
        let r = tree(&[("old", Node::Dir)]);
        let p = plan_of(vec![pi("old", Action::DeleteRemote, true, None, None)]);
        assert_eq!(ops(&p, &t, &r)[0].expect, Expect::Dir);
    }

    #[test]
    fn folder_deletes_go_deepest_first_after_file_deletes() {
        let r = tree(&[
            ("a", Node::Dir),
            ("a/b", Node::Dir),
            ("a/b/f", fnode(1, 1)),
            ("z", Node::Dir),
            ("z/g", fnode(1, 1)),
        ]);
        let p = plan_of(vec![
            pi("a", Action::DeleteRemote, true, None, None),
            pi("z", Action::DeleteRemote, true, None, None),
        ]);
        let o = ops(&p, &Tree::new(), &r);
        assert_eq!(
            kinds(&o),
            vec![
                (OpKind::DeleteRemote { dir: false }, "a/b/f"),
                (OpKind::DeleteRemote { dir: false }, "z/g"),
                (OpKind::DeleteRemote { dir: true }, "a/b"),
                (OpKind::DeleteRemote { dir: true }, "a"),
                (OpKind::DeleteRemote { dir: true }, "z"),
            ]
        );
    }
}
