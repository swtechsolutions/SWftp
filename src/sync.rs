//! Folder sync: the pure planning core. No UI and no I/O; scanning and
//! running a plan live elsewhere.

use std::collections::{BTreeMap, HashMap, HashSet};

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

/// What was recorded after the last two-way sync (filled in later).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {}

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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    /// Rels of files that need nothing done.
    pub unchanged: Vec<String>,
    pub guard: Option<Guard>,
}

fn margin(p: TimePrecision) -> i64 {
    match p {
        TimePrecision::Seconds => 2,
        TimePrecision::Minutes => 60,
        TimePrecision::Day => unreachable!("day precision compares calendar days"),
    }
}

fn coarser(a: TimePrecision, b: TimePrecision) -> TimePrecision {
    let rank = |p| match p {
        TimePrecision::Seconds => 0,
        TimePrecision::Minutes => 1,
        TimePrecision::Day => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

/// The local calendar day of a Unix time; day-only listings are local midnight.
fn local_day(t: i64) -> Option<chrono::NaiveDate> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(t, 0)
        .single()
        .map(|d| d.date_naive())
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
        TimePrecision::Day => local_day(x) == local_day(y),
        p => (x - y).abs() <= margin(p),
    }
}

/// True when `a` is newer than `b` by more than the margin.
pub fn newer(a: &FileState, b: &FileState) -> bool {
    let (Some(x), Some(y)) = (a.mtime, b.mtime) else {
        return false;
    };
    match coarser(a.precision, b.precision) {
        TimePrecision::Day => local_day(x) > local_day(y),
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

pub fn build_plan(
    local: &Tree,
    remote: &Tree,
    _record: Option<&Record>,
    opts: SyncOptions,
    fold_case: bool,
) -> Plan {
    let upload = match opts.mode {
        SyncMode::Upload => true,
        SyncMode::Download => false,
        SyncMode::TwoWay => todo!("two-way planning"),
    };
    let lidx = index(local, fold_case);
    let ridx = index(remote, fold_case);
    let mut keys: Vec<&String> = lidx.keys().chain(ridx.keys()).collect();
    keys.sort();
    keys.dedup();

    let mut plan = Plan::default();
    // Paths under these get no item at all.
    let mut blocked: HashSet<String> = HashSet::new();
    // Paths under these get no delete.
    let mut no_delete: HashSet<String> = HashSet::new();
    let mut deletes = 0usize;
    // Per folded path: the (local, remote) spelling.
    let mut spelling: HashMap<String, (String, String)> = HashMap::new();

    for fk in keys {
        if ancestors(fk).any(|a| blocked.contains(a)) {
            continue;
        }
        let deletable = opts.delete && !ancestors(fk).any(|a| no_delete.contains(a));
        let l = lidx.get(fk);
        let r = ridx.get(fk);

        if fold_case
            && let Some(rs) = r
            && rs.len() > 1
        {
            for (k, n) in rs {
                let mut it = item(
                    k,
                    k,
                    Action::CantSync(CantSync::CaseClash),
                    is_dir_node(Some(n)),
                );
                it.remote = file_of(Some(n));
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
            continue;
        }

        match (ln, rn) {
            (Some(Node::File(_)), Some(Node::Dir)) | (Some(Node::Dir), Some(Node::File(_))) => {
                plan.items
                    .push(mk(Action::CantSync(CantSync::TypeClash), true));
                blocked.insert(fk.clone());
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
                    if !is_dir {
                        plan.items.push(mk(a, false));
                        deletes += 1;
                    } else if !has_unreadable_under(tidx, fk) {
                        plan.items.push(mk(a, true));
                        deletes += files_under(tidx, fk);
                        blocked.insert(fk.clone());
                    }
                    // A folder with an unreadable part is kept; its readable
                    // children are handled one by one.
                }
            }
            _ => {}
        }
    }

    if opts.delete {
        let (src, tgt) = if upload {
            (local, remote)
        } else {
            (remote, local)
        };
        let count = |t: &Tree| t.values().filter(|n| matches!(n, Node::File(_))).count();
        let (src_files, files) = (count(src), count(tgt));
        let triggered = (src_files == 0 && files > 0) || (deletes > 10 && deletes * 2 > files);
        if triggered && deletes > 0 {
            plan.guard = Some(Guard {
                on_server: upload,
                deletes,
                files,
            });
        }
    }
    plan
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
        use chrono::TimeZone;
        let midnight = chrono::Local
            .with_ymd_and_hms(2024, 5, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let day = |t| FileState {
            precision: TimePrecision::Day,
            ..f(5, t)
        };
        assert!(same(&f(5, midnight + 100), &day(midnight)));
        assert!(same(&f(5, midnight + 12 * 3600), &day(midnight)));
        assert!(!same(&f(5, midnight + 36 * 3600), &day(midnight)));
        assert!(newer(&f(5, midnight + 36 * 3600), &day(midnight)));
        assert!(!newer(&f(5, midnight + 12 * 3600), &day(midnight)));
        let none = FileState {
            mtime: None,
            ..f(5, 0)
        };
        assert!(same(&f(5, 100), &none));
        assert!(!same(&f(6, 100), &none));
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
}
