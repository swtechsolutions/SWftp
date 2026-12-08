# Folder Sync Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sync a local folder and a remote folder in three modes:
- one-way upload
- one-way download
- two-way with a last-sync record

Every sync shows a preview and runs its work through the transfer queue. Folder pairs can be saved as per-site sync jobs.

**Architecture:**
- **Planning:** a UI-free module `src/sync.rs` turns two scanned trees, an optional record and the options into a `Plan` (the preview's contents). It then turns the plan into ordered `Op`s. Everything there is a pure function with unit tests.
- **Scanning:** `local::scan_tree` and `remote::scan_tree` produce the trees. Hidden files are included, exclusions applied and unreadable folders marked.
- **Queue:** gains delete items, and a re-check of each item's expected target state.
- **App:** runs the scan, preview, start and record updates, plus the sync jobs on `Site`.

**Tech Stack:** Rust 2024, egui/egui_extras, tokio, serde JSON.
- Unit tests: `cargo test`.
- Live SFTP test: `tests/live_queue.rs`, run with `SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_queue -- --ignored` while `python tests/servers.py <dir>` runs.

**Spec:** `docs/superpowers/specs/2026-12-08-folder-sync-design.md`

## Global Constraints

### Modes and options

- Mode labels:
  - **Upload (mirror local → server)**
  - **Download (mirror server → local)**
  - **Two-way**
- Option label: **Delete files that don't exist on the source side**. One-way modes only, off by default.

### Comparison

- **Equality:** sizes equal, and times within the **margin**.
  - The margin is 2 s for `Seconds` precision and 60 s for `Minutes`.
  - For `Day` precision, the two times must fall on the same calendar day.
  - If either time is missing, only the size is compared. When the two sides' precisions differ, use the coarser one.
- **One-way:**
  - Copy when the sizes differ, or when the source is newer than the target by more than the margin.
  - A newer target with the same size: nothing.
  - Target-only items are deleted only when the delete option is on.
- **Two-way:**
  - Follow the spec's table exactly.
  - With no record, nothing is ever deleted.
  - **First-sync rule:** with no record, a file present on both sides with equal size but different times becomes **Assumed identical**.

### Scope of a scan

- Hidden files are always included on both sides.
- Exclusions are applied on both sides.
- A folder that can't be read is `Unreadable`. Nothing under it may be deleted, on either side.

### Can't sync

These are always skipped and only reported:
- **Type clash:** a name that is a file on one side and a folder on the other.
- **Case clash:** remote names equal ignoring case, when names are matched ignoring case, in Download or Two-way.
- **Unreadable** folders.

### Matching names

Names are matched ignoring case when `cfg!(windows)`, and exactly otherwise.

### Mass-deletion guard

- It triggers when:
  - in a one-way sync with delete on, the source side has 0 files and the target has more than 0; or
  - the deletes planned on one side are more than half of that side's files, **and** more than 10.
- While it is triggered, **Start** is disabled until the checkbox "I understand this deletes N files" is ticked.

### Queue behaviour

- Sync transfers use `forced: Some(OverwriteAction::Overwrite)`.
- Each item re-checks its target against the state the plan expected. If the target changed, the item ends as `Skipped("changed since preview")`.
- **A folder delete becomes one delete per file the scan saw under it, then removal of the folder and its subfolders, deepest first.**
  - Each file delete re-checks its file.
  - A folder is removed only if it is empty by then. Otherwise it is skipped as "folder not empty".
  - Excluded files, and files added after the preview, were never scanned, so they survive and their folder is kept, as the spec requires.

### The record

- Only two-way writes a record.
- It is stored at `config_dir()/sync/<site-uuid>-<fnv64 hex of "local_root\nremote_root">.json`.
- Items that complete after an app restart or from a manual retry don't update it.

### Preview groups

The groups, in this order:
1. Upload
2. Download
3. Delete on server
4. Delete locally
5. Conflicts
6. Assumed identical (same size), collapsed by default
7. Can't sync

When there is nothing to do, show "Already in sync".

### Conflicts

- Each conflict's choice is one of **Keep local**, **Keep server** or **Skip**. The default is Skip.
- Buttons: **Keep all local**, **Keep all server**, **Skip all**.

### Files

Source files use CRLF line endings except `src/local.rs`, `src/ui/pane.rs`, `src/ui/settings_view.rs` and `src/ui/site_manager.rs`, which are LF. Keep each file's endings. When editing from a shell, never write `\n` escapes through heredocs or `re.sub` replacements: they become real line breaks. That bit us last time.

## Review Focus

1. **Wrong folder pair.**
   - *Situation:* mirroring a nearly empty local folder up to a full site.
   - *Expected:* the guard blocks Start until the user ticks to confirm.
   - *Test:* `guard_blocks_mass_delete` (Task 1).
2. **Server can't set times.**
   - *Situation:* a second Upload sync right after the first, where every remote file is newer.
   - *Expected:* nothing is re-sent.
   - *Test:* `upload_twice_sends_nothing_when_remote_is_newer` (Task 1).
3. **A file appears after the preview.**
   - *Situation:* a file is added inside a folder being deleted, between preview and Start.
   - *Expected:* that file and the folder survive.
   - *Test:* `folder_delete_expands_to_files_then_dirs` (Task 3) and the live test in Task 5.
4. **Two-way sync interrupted halfway.**
   - *Situation:* some items have finished, and the rest never ran.
   - *Expected:* on the next sync nothing is deleted. Finished items show as nothing to do, the rest as one-sided changes.
   - *Test:* `interrupted_two_way_never_deletes` (Task 2).
5. **Hidden server files with the default view settings.**
   - *Situation:* `.htaccess` exists on the server, Upload sync with delete on, and local has `.htaccess` hidden.
   - *Expected:* it is matched, not deleted.
   - *Test:* `scan_tree_includes_hidden` (Task 4).

---

### Task 1: Sync model, equality rules and one-way plans

**Files:**
- Create: `src/sync.rs` (add `pub mod sync;` to `src/lib.rs`)

**Interfaces:**
- Produces, all in `src/sync.rs`:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum SyncMode { #[default] Upload, Download, TwoWay }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub struct SyncOptions { pub mode: SyncMode, pub delete: bool }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum TimePrecision { #[default] Seconds, Minutes, Day }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub struct FileState { pub size: u64, pub mtime: Option<i64>, pub precision: TimePrecision }`, where `mtime` is Unix seconds.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Node { File(FileState), Dir, Unreadable }`
  - `pub type Tree = std::collections::BTreeMap<String, Node>;` Keys are `/`-separated paths relative to the sync root, without the root's own name. A folder's key comes before its children's.
  - `pub fn same(a: &FileState, b: &FileState) -> bool`
  - `pub fn newer(a: &FileState, b: &FileState) -> bool` returns true when `a` is newer than `b` by more than the margin. With a time missing, it returns false.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Action { Upload, Download, MkdirRemote, MkdirLocal, DeleteRemote, DeleteLocal, Conflict, AssumedIdentical, CantSync(CantSync) }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum CantSync { TypeClash, CaseClash, Unreadable }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)] pub enum Choice { #[default] Skip, KeepLocal, KeepServer }`
  - `#[derive(Debug, Clone, PartialEq)] pub struct PlanItem { pub rel: String, pub remote_rel: String, pub action: Action, pub is_dir: bool, pub local: Option<FileState>, pub remote: Option<FileState>, pub checked: bool, pub choice: Choice }`
    - `rel` is the local spelling when both sides exist.
    - `remote_rel` is the remote spelling: the same as `rel` unless the case differs.
    - `checked` defaults to true, and to false for `Conflict` and `CantSync`.
  - `#[derive(Debug, Clone, PartialEq)] pub struct Guard { pub on_server: bool, pub deletes: usize, pub files: usize }`
  - `#[derive(Debug, Clone, Default, PartialEq)] pub struct Plan { pub items: Vec<PlanItem>, pub unchanged: Vec<String>, pub guard: Option<Guard> }`
    - `unchanged` holds the rels of files equal on both sides.
  - `pub fn build_plan(local: &Tree, remote: &Tree, record: Option<&Record>, opts: SyncOptions, fold_case: bool) -> Plan`
    - The two-way branch is added in Task 2. In Task 1, `record` is ignored and `TwoWay` may `todo!()`.
  - `pub struct Record` is declared here as an empty placeholder so the signature compiles. Task 2 fills it in.
- **Rules for `build_plan` in one-way modes:**
  - **Unreadable:**
    - An `Unreadable` node on either side becomes an item `CantSync(Unreadable)`.
    - Every path under an `Unreadable` folder, on either side, gets no Delete action.
  - **Type clash:** `File` on one side and `Dir` on the other becomes `CantSync(TypeClash)`. Nothing under that path is planned.
  - **Case clash:** with `fold_case` true and mode Download, two or more remote keys that are equal ignoring case all become `CantSync(CaseClash)`.
  - **Folders:**
    - A source-only `Dir` gives one `MkdirRemote` (Upload) or `MkdirLocal` (Download) item. Its files get their own items.
    - A target-only `Dir`, with delete on, gives **one** `DeleteRemote` or `DeleteLocal` item with `is_dir: true`. Nothing under it gets an item.
  - **The guard:** computed after planning, per the Global Constraints. `files` is the number of `File` nodes on the side being deleted from. `deletes` counts the files under deleted folders plus deleted files.

- [ ] **Step 1: Write the failing tests** in `src/sync.rs`, `mod tests`.
  - **Helpers:**
    - `f(size, mtime)` builds a `Seconds` `FileState`.
    - `tree(&[("a.txt", Node::File(..)), ("d", Node::Dir), ..])` builds a `Tree`.
    - `acts(&plan)` returns `Vec<(String, Action)>`, sorted.
  - **Equality and newer:**
    - `same_within_margin`:
      - `same(&f(5,100), &f(5,102))` is true.
      - `same(&f(5,100), &f(5,103))` is false.
      - With `Minutes` on one side, `100` vs `159` is true and `100` vs `161` is false.
      - With `Day`, `0` vs `86399` is true.
      - With a `None` mtime, the result depends on size only.
    - `newer_respects_margin`:
      - `newer(&f(1,200), &f(1,100))` is true.
      - `newer(&f(1,101), &f(1,100))` is false.
      - `newer(&f(1,500), &FileState{mtime: None, ..})` is false.
  - **One-way plans:**
    - `upload_new_changed_and_newer`. Local has `new.txt`, `changed.txt` (size 2) and `newer.txt` (mtime 500). Remote has `changed.txt` (size 1) and `newer.txt` (mtime 100). The plan is:
      - `Upload` for all three
      - nothing for the others
    - `upload_twice_sends_nothing_when_remote_is_newer`: local `a` = `f(10,100)`, remote `a` = `f(10,900)`. The plan has no items, and `unchanged == ["a"]`.
    - `remote_only_ignored_without_delete`, then `remote_only_deleted_with_delete`. Remote has dir `old/` with `old/x` and `old/y`, plus file `z`. With delete on, the plan is exactly:
      - `[("old", DeleteRemote, is_dir), ("z", DeleteRemote)]`
    - `download_mirror_is_symmetric`: the same shape as the upload case, with the sides swapped.
    - `mkdir_for_source_only_folders`: local `empty/` gives `MkdirRemote`.
  - **Can't sync:**
    - `type_clash_cant_sync`: local file `p`, remote dir `p` with `p/q`. The only item is `CantSync(TypeClash)`.
    - `case_fold_pairs_names`: with `fold_case`, local `Index.html` and remote `index.html`, equal. The plan has no items.
    - `case_fold_upload_keeps_remote_name`: local `Index.html` is newer. The `Upload` item has `rel == "Index.html"` and `remote_rel == "index.html"`.
    - `case_clash_cant_sync`: with `fold_case`, Download, remote `a.txt` and `A.txt` give two `CantSync(CaseClash)` items.
    - `unreadable_blocks_deletes`: local `secret` is `Unreadable`, and remote has `secret/f`. With delete on, Download mode, the result is:
      - `CantSync(Unreadable)` for `secret`
      - no Delete items
  - **The guard:**
    - `guard_blocks_mass_delete`: Upload with delete on, local empty, remote with 3 files. `guard == Some(Guard{on_server: true, deletes: 3, files: 3})`.
    - `guard_threshold`: remote has 30 files and the plan deletes 15. Result: `None`, since 15 is not more than half. Deleting 16 gives `Some`. With 12 files and 7 deletes the guard is `Some`; with 8 files and 6 deletes it is `None`.
- [ ] **Step 2: Run** `cargo test --lib sync`. Expected: it fails to compile.
- [ ] **Step 3: Implement** Task 1's interface and rules.
- [ ] **Step 4: Run** `cargo test --lib sync`. Expected: all pass.
- [ ] **Step 5: Commit** with the message `Sync: model, comparison rules and one-way plans`.

### Task 2: Two-way plans and the sync record

**Files:**
- Modify: `src/sync.rs`

**Interfaces:**
- Consumes: Task 1's types.
- Produces:
  - `#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)] pub struct Record { pub files: BTreeMap<String, (FileState, FileState)>, pub dirs: BTreeSet<String> }`
    - The pair is `(local, remote)`. Keys use the local spelling.
  - `pub fn record_path(site: uuid::Uuid, local_root: &str, remote_root: &str) -> PathBuf`
    - It returns `crate::config::config_dir().join("sync").join(format!("{site}-{:016x}.json", fnv1a64(..)))`, using FNV-1a 64-bit over `local_root + "\n" + remote_root`.
    - Implement the FNV hash inline. Don't use `DefaultHasher`, which isn't stable across versions.
  - `pub fn load_record(path: &Path) -> Option<Record>` returns `None` when the file is missing or unreadable.
  - `pub fn save_record(path: &Path, r: &Record) -> anyhow::Result<()>` writes to a temp file and then renames it.
  - `impl Plan { pub fn make_conflict(&mut self, idx: usize) }` turns an `AssumedIdentical` item into `Conflict` with `checked: false` and `choice: Skip`.
  - `pub fn record_at_start(old: Option<&Record>, plan: &Plan, local: &Tree, remote: &Tree) -> Record`
    - **Included:** `unchanged` files, plus `AssumedIdentical` items that are still checked, each taking both scanned states.
    - **Kept:** every old entry for items that have a pending or skipped action.
    - **Dropped:** entries whose path is missing on both sides.
    - **Folders:** `dirs` holds folders present on both sides.
  - `impl Record { pub fn done(&mut self, rel: &str, local: Option<FileState>, remote: Option<FileState>) }`
    - With both states `Some`, it sets the entry.
    - With both `None`, it removes the entry and every key under `rel/`.
- **Two-way rules in `build_plan`:** these are the spec's table, row for row. Also:
  - **Folders:** a folder present on one side only and absent from `record.dirs` gives a Mkdir on the other side. When it is in `record.dirs`, the other side deleted it: give one Delete folder item on this side, **only if** every file under it is unchanged against the record. Otherwise its changed files become `Conflict`s and the folder is kept.
  - **No record at all** (`record == None`):
    - no Delete actions
    - equal files go to `unchanged`
    - equal size with different time gives `AssumedIdentical`
    - other differences give `Conflict`
    - one-sided items give Upload, Download or Mkdir
  - **The guard** applies to each side's deletes.

- [ ] **Step 1: Write failing tests.** Use `rec(&[("a", lstate, rstate)])` to build records.
  - **One test per table row:**
    - `two_way_unchanged_nothing`
    - `two_way_local_changed_uploads`
    - `two_way_server_changed_downloads`
    - `two_way_both_changed_conflict`
    - `two_way_deleted_on_server_deletes_local`
    - `two_way_deleted_on_server_but_changed_here_conflict`
    - `two_way_deleted_locally_deletes_server`
    - `two_way_deleted_locally_but_changed_there_conflict`
    - `two_way_new_local_uploads`
    - `two_way_new_remote_downloads`
    - `two_way_both_new_equal_nothing`
    - `two_way_both_new_different_conflict`
    - `two_way_gone_both_sides_dropped`: `record_at_start` doesn't contain it.
  - **First sync:**
    - `first_sync_never_deletes`: no record, remote-only `x`. Expected: `Download`, never `DeleteRemote`.
    - `first_sync_assumes_same_size_identical`: no record, `a` is `f(5,100)` locally and `f(5,9000)` remotely. Expected: `AssumedIdentical`. After `make_conflict(0)` it is a `Conflict` with `Choice::Skip`.
  - **Record handling:**
    - `interrupted_two_way_never_deletes`:
      - Start: record R0 is empty. The plan uploads `n1` and `n2`, then `record_at_start`.
      - Only `n1` completes: `done("n1", Some(l), Some(r))`.
      - Re-plan with server `n1` present and `n2` absent.
      - Expected: `n1` is nothing, `n2` is `Upload`, and there are no Delete items.
    - `record_roundtrip`: `save_record` then `load_record` gives an equal `Record`. A missing file gives `None`.
    - `record_path_is_stable`: the same inputs give the same file name, and different remote roots give different names.
- [ ] **Step 2: Run** `cargo test --lib sync`. Expected: the new tests fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --lib sync`. Expected: all pass.
- [ ] **Step 5: Commit** with the message `Sync: two-way plans and the last-sync record`.

### Task 3: From plan to ordered operations

**Files:**
- Modify: `src/sync.rs`

**Interfaces:**
- Consumes: `Plan`, `PlanItem`, `Choice`.
- Produces:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] pub enum Expect { Absent, File(FileState), Dir }`
  - `#[derive(Debug, Clone, PartialEq)] pub enum OpKind { Upload, Download, MkdirRemote, MkdirLocal, DeleteRemote { dir: bool }, DeleteLocal { dir: bool } }`
  - `#[derive(Debug, Clone, PartialEq)] pub struct Op { pub kind: OpKind, pub rel: String, pub remote_rel: String, pub size: u64, pub source: Option<FileState>, pub expect: Expect }`
    - `expect` is the state of the **target** that this op will change.
  - `pub fn ops(plan: &Plan, local: &Tree, remote: &Tree) -> Vec<Op>`
    - A checked **folder** delete item expands into one file delete per `File` node under it in the target tree, each with `expect: Expect::File(state)`. It then adds one `{ dir: true }` delete per folder node under it, plus the folder itself, each with `expect: Expect::Dir`.
    - Only checked items are included.
    - Conflicts resolve through `choice`:
      - `KeepLocal`: Upload, or `DeleteRemote` if the local file is absent.
      - `KeepServer`: Download, or `DeleteLocal` if the server file is absent.
      - `Skip`: no op.
    - `AssumedIdentical` and `CantSync` give no op.
    - **Order:**
      1. Mkdirs, shallow before deep.
      2. Transfers, in the plan's order.
      3. Deletes: file deletes first, then folder removals, deepest first.

- [ ] **Step 1: Write failing tests.**
  - `ops_order_mkdir_transfer_delete`: a plan with a delete, an upload and a mkdir of `a/b` and `a`. `ops` kinds are, in order: `MkdirRemote a`, `MkdirRemote a/b`, `Upload`, `DeleteRemote`.
  - `folder_delete_expands_to_files_then_dirs`:
    - The remote tree holds `old`, `old/x`, `old/s` and `old/s/y`, and the plan has one checked `DeleteRemote` folder item for `old`.
    - The ops are, in order: `DeleteRemote{dir:false}` for `old/x` and `old/s/y` (any order between them), then `DeleteRemote{dir:true}` for `old/s`, then for `old`.
    - The file ops have `Expect::File`, and the folder ops `Expect::Dir`.
  - `conflict_choices_map_to_ops`:
    - Choices `Skip`, `KeepLocal` and `KeepServer` on a both-present conflict give no op, then `Upload`, then `Download`.
    - `KeepLocal` on a "deleted locally, changed there" conflict gives `DeleteRemote { dir: false }`.
  - `unchecked_items_have_no_ops`.
  - `expect_is_target_state`:
    - an Upload over remote `f(1,5)` has `expect == Expect::File(f(1,5))`
    - an Upload of a new file has `Expect::Absent`
    - a `DeleteRemote` folder has `Expect::Dir`
- [ ] **Step 2: Run** `cargo test --lib sync`. Expected: they fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --lib sync`. Expected: they pass.
- [ ] **Step 5: Commit** with the message `Sync: turn a plan into ordered operations`.

### Task 4: Scanning both sides for sync

**Files:**
- Modify: `src/local.rs`
- Modify: `src/remote/mod.rs`
- Modify: `src/remote/ftp.rs`
- Modify: `src/session.rs`
- Test: `src/local.rs` tests, `tests/live_queue.rs`

**Interfaces:**
- Consumes: `sync::{Tree, Node, FileState, TimePrecision}`, `exclude::Exclusions`.
- Produces:
  - `pub fn local::scan_tree(root: &Path, ex: &Exclusions) -> std::io::Result<sync::Tree>`
    - Hidden files are included.
    - A subfolder whose `read_dir` fails becomes `Node::Unreadable`, while the root failing is an `Err`.
    - Directory links are not followed (as `walk` does).
    - `mtime` comes from `modified()` as Unix seconds, with precision `Seconds`.
  - `RemoteFs` gains `fn mtime_precision(&self) -> sync::TimePrecision { TimePrecision::Seconds }` as a default method. FTP overrides it with `Minutes` when `!self.mlsd`.
  - `pub async fn remote::scan_tree(conn: &mut Conn, root: &str, ex: &Exclusions, follow_links: bool, mut progress: impl FnMut(usize) -> bool) -> Result<sync::Tree>`
    - Keys are relative to `root`.
    - A listing error on a **subfolder** becomes `Node::Unreadable`; on the root it is an `Err`.
    - `progress(files_found)` is called after each folder. Returning false stops the scan with `Err(anyhow!("cancelled"))`.
    - Under `Minutes` precision, an entry whose local time is exactly 00:00:00 gets `Day` precision. A LIST without a time-of-day parses to midnight.
  - `SessionCmd::SyncScan { id: u64, root: String, exclusions: Exclusions, cancel: Arc<AtomicBool> }`
    - It sends `SessionEvent::SyncProgress { id, files: usize }`, throttled to 250 ms.
    - It ends with `SessionEvent::SyncScanned { id, result: Result<sync::Tree, String> }`.

- [ ] **Step 1: Write failing tests.**
  - `local.rs`, `scan_tree_includes_hidden`: a temp dir with `.htaccess`, `a/b.txt` and `skip.tmp`, scanned with `*.tmp` excluded. The keys are exactly `[".htaccess", "a", "a/b.txt"]`, and `a` is `Node::Dir`.
  - `local.rs`, `scan_tree_root_missing_is_err`.
  - Unreadable subfolders can't be portably simulated on Windows. The live test covers the remote case instead.
  - `tests/live_queue.rs`, after the upload:
    - `remote::scan_tree(&mut c, &rjoin(&remote_base,"tree"), &Exclusions::default(), true, |_| true)` gives keys including `"a/b/two.bin"` and `"empty-dir"`, with no `"tree/"` prefix.
    - The file sizes match `write_tree`'s.
    - A `progress` closure returning false gives `Err`.
- [ ] **Step 2: Run** `cargo test --lib local`. Expected: it fails to compile.
- [ ] **Step 3: Implement** the interface. `SyncScan` in `session.rs` follows the `Tree` command's pattern (cancel flag, throttled progress).
- [ ] **Step 4: Run** `cargo test`, then the live test. Expected: both pass.
- [ ] **Step 5: Commit** with the message `Sync: scan both sides (hidden files included, unreadable folders marked)`.

### Task 5: Queue — delete items and expected-target checks

**Files:**
- Modify: `src/transfer.rs`
- Modify: `src/ui/queue_view.rs` (status text)
- Modify: every `NewTransfer { .. }` literal in `src/app.rs` and `tests/`
- Test: `src/transfer.rs` tests, `tests/live_queue.rs`

**Interfaces:**
- Consumes: `sync::{Expect, FileState, same}`.
- Produces:
  - `Kind` gains `Delete { dir: bool }`. The existing `Direction` names the side: `Upload` deletes on the server, and `Download` deletes locally.
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] pub struct SyncInfo { pub run: Option<u64>, pub expect: sync::Expect }`
    - `run` is `None` when restored from disk, and is skipped when saving.
  - `NewTransfer`, `Transfer` and `SavedTransfer` gain `sync: Option<SyncInfo>`. On `SavedTransfer` it is `#[serde(default)]`. Every existing literal passes `sync: None`.
  - `Completed` gains `pub id: u64`, `pub sync_run: Option<u64>` and `pub target: Option<sync::FileState>`.
    - `target` is the target's state after a successful sync file transfer. For an upload it comes from `conn.stat`; for a download from local metadata.
  - **Re-check:** in `run_job` / `run_with_conn`, before acting, when `sync.is_some()`, compare the current target with `expect`:
    - `Absent` requires the target to be missing.
    - `File(s)` requires a file that is `sync::same` as `s`.
    - `Dir` requires a folder.
    - On a mismatch, return `Outcome::Skipped("changed since preview".into())`.
- **Running delete items:**
  - **A file delete** calls `conn.delete_file`, or `local::delete(path, settings.delete_to_trash)` for the local side.
  - **A folder delete** (`dir: true`) removes the folder only when it is empty: `conn.delete_dir`, or `std::fs::remove_dir`.
    - When it isn't empty, it returns `Outcome::Skipped("folder not empty")`. That is expected when excluded or newly added files are inside.
    - Before checking for empty, re-list or `read_dir` it.
  - `delete_to_trash` must reach the job: add it to `Job` from `Settings`.
  - `queue_view` status text:
    - Running `Delete` reads "Deleting"
    - Finished `Delete` reads "Deleted"
    - A `Kind::Delete { dir: true }` row shows the folder icon
- **Queue persistence:** `snapshot()` and restore keep `sync` without `run`, so restored items still re-check.

- [ ] **Step 1: Write failing tests.**
  - `transfer.rs`, `saved_sync_info_roundtrips_without_run`:
    - A transfer with `SyncInfo{run: Some(7), expect: Expect::Absent}` goes through `snapshot` → JSON → restore.
    - Afterwards: `sync == Some(SyncInfo{run: None, ..same})`.
  - `tests/live_queue.rs`, `sync_queue_items`, running the queue with `run_queue`:
    1. **Folder delete keeps a file added after the preview.**
       - Upload `tree/a/late.txt` first. This is the file added after the preview.
       - Queue upload-side delete items as `sync::ops` would emit them for a scan taken before `late.txt` existed:
         - `Delete{dir:false}` for `tree/a/one.bin` with `expect: File(<its scanned state>)`
         - `Delete{dir:true}` for `tree/a/b/c`, then `tree/a/b`, then `tree/a`
       - The plan had excluded nothing, so `tree/a/b/two.bin` and `tree/a/b/c/three.bin` also get file deletes, ahead of the folder removals.
       - After the run:
         - the files are gone
         - `tree/a/b` and its subfolders are gone
         - `tree/a` still exists with `late.txt` in it, and its item is `Skipped("folder not empty")`
    2. An `Upload` item with `expect: File(<wrong size>)` over an existing remote file. Expected: `Skipped("changed since preview")`, with the remote file unchanged.
    3. An `Upload` with `expect: Absent` to a new path. Expected: `Done`, and `Completed.target` is `Some` with the uploaded size.
- [ ] **Step 2: Run** `cargo test --lib`. Expected: it fails to compile.
- [ ] **Step 3: Implement.** Add `sync: None` to every existing `NewTransfer` literal (`grep -rn "NewTransfer {" src tests`).
- [ ] **Step 4: Run** `cargo test`, `cargo clippy --all-targets`, then the live test. Expected: everything passes with no warnings.
- [ ] **Step 5: Commit** with the message `Queue: delete items and expected-target checks for sync`.

### Task 6: Sync jobs on sites

**Files:**
- Modify: `src/config.rs`
- Modify: `src/ui/site_manager.rs` (new editor tab 5, **Sync jobs**)

**Interfaces:**
- Consumes: `sync::{SyncMode, SyncOptions}`.
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)] #[serde(default)] pub struct SyncJob { pub name: String, pub local: String, pub remote: String, pub options: SyncOptions }`
  - `Site.sync_jobs: Vec<SyncJob>`, defaulting to empty, and still loading from older `sites.json` files.
  - Site Manager tab index 5, labelled **Sync jobs**. Each job is listed with:
    - its name
    - local and remote paths, as editable single-line fields
    - a mode combo using the Global Constraints labels
    - the delete checkbox, disabled for Two-way
    - a **Remove** button
  - Update the `set_tab` doc comment.

- [ ] **Step 1: Write failing tests** in `config.rs`:
  - `site_without_sync_jobs_loads_empty`: old JSON deserializes to `sync_jobs.is_empty()`.
  - `sync_job_roundtrip`: a site with one job survives a JSON round trip unchanged.
- [ ] **Step 2: Run** `cargo test --lib config`. Expected: it fails.
- [ ] **Step 3: Implement** the data and the Site Manager tab.
- [ ] **Step 4: Run** `cargo test --lib`, then `cargo clippy --all-targets`. Expected: both pass.
- [ ] **Step 5: Commit** with the message `Sync: saved sync jobs per site`.

### Task 7: The sync flow in the app

**Files:**
- Create: `src/ui/sync_view.rs` (the options dialog and preview window; add it to `src/ui/mod.rs`)
- Modify: `src/app.rs`

**Interfaces:**
- Consumes everything above.
- Produces:
  - `pub struct SyncRequest { pub tab: u64, pub local_root: PathBuf, pub remote_root: String, pub options: SyncOptions, pub job_name: Option<String> }`
  - The app's state machine, held in `App.sync: Option<SyncState>`:
    1. `Options(SyncRequest)`: the dialog with mode radio buttons and the delete checkbox, disabled for Two-way. Buttons: **Scan** and **Cancel**.
    2. `Scanning { .. }`: the local `scan_tree` runs on a thread and the remote one through `SessionCmd::SyncScan`. The window shows "Scanning… N files", and **Cancel** sets the cancel flag.
    3. `Preview { plan, local, remote, record, .. }`:
       - The groups and labels per the Global Constraints, each with item count and total size. Use virtualised rows (`egui_extras::TableBuilder`, as `queue_view` does).
       - Each item has a checkbox.
       - Conflicts show both sides' size and time and a choice combo, plus the three keep/skip-all buttons.
       - Assumed-identical items, in their collapsed group, each have a **Make conflict** button that calls `Plan::make_conflict`.
       - Delete rows use `theme::ERR`.
       - When the guard is set: a warning naming the side and counts, plus the checkbox "I understand this deletes N files".
       - **Start** is disabled while the guard is set and that box is unticked.
       - Other buttons: **Save as job** (asks for a name and appends a `SyncJob` to the site, saving sites), **Rescan** and **Cancel**.
    4. **Start:**
       - `ops(&plan, &local, &remote)` becomes `NewTransfer`s, with paths joined from the roots using `rel` / `remote_rel`.
       - Each carries `forced: Some(Overwrite)` and `sync: Some(SyncInfo{run: Some(run_id), expect})`.
       - For two-way: write `record_at_start` immediately with `save_record`, and keep `App.sync_runs: HashMap<u64, SyncRun { record_path, record, ops_by_transfer: HashMap<u64 /*transfer id*/, Op> }>`.
       - The app already loops over `self.queue.poll(..)` results in `app.rs` (around line 861) and skips `!c.ok`. Add the sync handling to that loop, **before** the `!c.ok` skip.
       - For each `Completed` with `sync_run`:
         - **ok transfer:** `record.done(rel, local_state, remote_state)`. The source side's state is `op.source`, and the target side's is `completed.target`.
         - **ok delete:** `record.done(rel, None, None)`.
         - Save the record.
       - Drop the run once all its transfers have finished.
  - **Entry points:**
    - a **Synchronize** toolbar button (`ic::ARROWS_CLOCKWISE`, hover text "Synchronize these folders")
    - **Sync → Synchronize these folders…**, using the open local and remote folders
    - **Sync → <job name>** for each job of the connected site, using that job's paths and options and skipping the Options dialog
    - All of these are disabled unless the tab is connected and both paths are set.
  - **Edge cases:**
    - **Already in sync:** when `ops` would be empty and there are no conflicts or can't-sync items, the preview shows "Already in sync" and only a **Close** button.
    - **Two-way with nothing to transfer:** the record is still saved on Close, so assumed-identical items are recorded.

- [ ] **Step 1: Write failing tests** for the pure helper this task adds to `app.rs`:
  - The helper is `fn op_paths(local_root: &Path, remote_root: &str, op: &Op) -> (PathBuf, String)`.
  - Test `op_paths_join_rel`: `("C:/l", "/r", rel "a/b.txt", remote_rel "a/B.txt")` gives `("C:/l/a/b.txt", "/r/a/B.txt")`, with the local path built via `Path::join` per segment.
- [ ] **Step 2: Run** `cargo test --lib app::`. Expected: it fails.
- [ ] **Step 3: Implement** the flow.
- [ ] **Step 4: Run** `cargo test`, then `cargo clippy --all-targets`. Expected: both pass.
- [ ] **Step 5: Commit** with the message `Sync: options, scan, preview and start`.

### Task 8: Docs and manual check

**Files:**
- Modify: `README.md`

- [ ] **Step 1: Update the README.** Add a **Folder sync** bullet group under *File browsing* covering:
  - the three modes
  - deletions being opt-in
  - the preview groups and conflict choices
  - the first-sync rule
  - the mass-deletion guard
  - saved jobs
  - hidden files always syncing, with exclusions respected
- [ ] **Step 2: Manual check** against the local SFTP test server, using `target\debug\swftp.exe`. Report any difference.
  - **Upload mirror:** run it twice. The second preview should say "Already in sync".
  - **Delete with an empty local folder:** the guard should block Start.
  - **Two-way:** edit a file on each side and check that the conflict appears with Skip as the default.
  - **Save as job:** save one and run it from the Sync menu.
- [ ] **Step 3: Commit** with the message `README: folder sync`.
