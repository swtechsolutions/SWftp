# Command Line (`swftp-cli`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A console program, `swftp-cli.exe`, that lists and runs the sync jobs saved in SWftp. It runs unattended (Task Scheduler), with the same engine and safety rules as the app.

**Architecture:**
- A new library module, `src/sync_run.rs`, takes the "after Start" logic out of `src/app.rs`: planning from scanned trees, queueing ops, following the two-way record, throttled saves, counting outcomes and the per-pair lock. The app is refactored onto it without changing behaviour, apart from the lock.
- A new library module, `src/cli.rs`, holds the tool's pure parts: arguments, job lookup, password rules, exit code, summary, log-file naming and pruning, automatic prompt answers.
- `src/bin/swftp-cli.rs` wires them up with a headless `Backend`, the tokio runtime and a `TransferQueue` driven by a `pump`/`poll` loop.

**Tech Stack:** Rust 2024 (rustc 1.100, so `File::try_lock` is available), tokio (with signal, via the `full` feature), the existing crate modules. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-09-command-line-design.md`

## Global Constraints

- **Commands:** `swftp-cli list`, `swftp-cli sync <job> [--dry-run] [--allow-mass-delete]`, `--help`. No arguments prints usage. An unknown option is exit 2.
- **Job lookup:** names match ignoring case. A name on more than one site needs `<site>/<job>`, and the error lists the matches.
- **Options:** the job's options are used as saved, through the app's `effective_options` rule (two-way ignores `delete`).
- **Exit codes:**
  - 0: everything done, or nothing to do. "Changed since preview" skips count as fine.
  - 1: finished, but there was a failed item, a skipped conflict, a can't-sync item, or an unreadable record.
  - 2: didn't start or was stopped.
- **Refuse to start (exit 2):**
  - logon "Ask for password";
  - a site that needs a password but has none stored (the rules are in `cli::password_for`, Task 3);
  - the pair lock is taken;
  - an untrusted host key or certificate (the prompt is rejected);
  - a connection or scan failure;
  - the guard tripping without `--allow-mass-delete`;
  - Ctrl+C.
- **Exact messages:**
  - Guard: `This sync would delete {N} of the {M} files {on the server|in the local folder}; add --allow-mass-delete to allow it`
  - Lock: `This folder pair is being synced by SWftp or another scheduled run`
  - Trust: `the server's identity isn't trusted yet: connect once in the app to accept it`
- **Log files:** `config_dir()/logs/sync-YYYYMMDD-HHMMSS-<job>.log`, with the job name made safe for a file name. Files there older than 30 days are deleted at the start of each run.
- **Lock file:** `record_path(site, local, remote)` with the extension `.lock`. It's taken for every mode. The app takes it at Start and holds it until its run's last item finishes.
- **`queue.json`:** the tool never reads or writes it.
- **Unreadable two-way record:** set it aside (`.json.bad`), run as a first sync, log a warning, exit 1.
- **Settings:** concurrency, retries, timeout, speed limits and proxy all come from the app's settings. The config folder honours `SWFTP_CONFIG_DIR`.
- **Installer:** puts `swftp-cli.exe` next to `swftp.exe`, not on PATH.
- **Line endings:** keep each file's own.

## Review Focus

1. **The app and a scheduled run sync the same pair at the same moment.** The second one refuses and the record isn't corrupted. Pinned by `pair_lock_is_exclusive_across_handles` (Task 1). Task 4's manual step checks the app-versus-tool case.
2. **A scheduled two-way run where the local folder was emptied (an unplugged drive).** The guard stops the run, exit 2, nothing changed, and the record isn't saved. Pinned by `guard_stops_before_anything_changes` (Task 3).
3. **A job name that exists on two sites, or differs only in case.** The tool picks deterministically or refuses with the list, never the wrong site silently. Pinned by `find_job_rules` (Task 3).
4. **A run that only had "changed since preview" skips.** Exit 0, not 1. Pinned by `exit_code_rules` (Task 3).
5. **Ctrl+C mid-run.** Finished items stay in the record, the exit code is 2, and the lock is released. Pinned by `interrupted_run_keeps_finished_items` (Task 1, at the engine level). Task 4's manual step covers the console.

---

### Task 1: The shared run engine, `src/sync_run.rs`

**Files:**
- Create: `src/sync_run.rs` (add `pub mod sync_run;` to `src/lib.rs`).
- Modify: `src/transfer.rs`. Add two fields to `Completed` and fill them where `Completed` is built (about lines 727 and 756):
  - `pub skipped: Option<String>`: the reason when the item was skipped, e.g. `"changed since preview"`;
  - `pub error: Option<String>`: the message when it failed.
- Modify: `src/app.rs`. Move out, unchanged in behaviour:
  - `op_paths`, `op_side`, `record_completed`, `record_save_due`, `RECORD_SAVE_EVERY` and `already_in_sync`;
  - their tests (`op_paths_join_rel`, `op_sides_map_kinds`, `record_saves_are_throttled_but_never_lost_at_the_end` and the `already_in_sync` tests).

**Interfaces (Produces):**

```rust
pub struct Prepared {
    pub plan: crate::sync::Plan,
    pub local: crate::sync::Tree,
    pub remote: crate::sync::Tree,
    pub record_path: Option<std::path::PathBuf>, // two-way only
    pub record: Option<crate::sync::Record>,
    pub record_problem: Option<String>,          // the record existed but couldn't be read
    pub in_sync: bool,
}
/// What finish_sync_scan does today: load the record (two-way), build the plan with fold_case = cfg!(windows).
pub fn prepare(site_id: uuid::Uuid, local_root: &std::path::Path, remote_root: &str,
               opts: crate::sync::SyncOptions, local: crate::sync::Tree, remote: crate::sync::Tree) -> Prepared;

/// Outcome counts for the summary.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Tally {
    pub uploaded: usize, pub downloaded: usize, pub folders_made: usize, pub deleted: usize,
    pub changed_since_preview: usize,
    pub failed: Vec<(String, String)>, // (rel path, error)
}

/// A started run: what save_record_at_start + start_sync + SyncRun did, for both callers.
pub struct Run { /* record_path, record, ops_by_transfer: HashMap<u64, Op>, dirty, last_save, save_failed, pub tally: Tally, total: usize */ }

impl Run {
    /// Saves record_at_start (when the plan is two-way; first sets an unreadable record aside
    /// with sync::set_aside_record) and queues every op as today's start_sync does. `Err` is
    /// the record-save failure text: the run still starts, as in the app.
    pub fn start(queue: &mut crate::transfer::TransferQueue, site: &std::sync::Arc<crate::remote::ConnectParams>,
                 local_root: &std::path::Path, remote_root: &str, prepared: &Prepared, run_id: u64)
                 -> (Run, Result<(), String>);
    /// Feeds one completion. Returns false if it isn't this run's (Completed.sync_run != run_id).
    pub fn on_completed(&mut self, c: &crate::transfer::Completed) -> bool;
    /// Writes the record when record_save_due says so; Err is the save failure text.
    pub fn save_if_due(&mut self, now: std::time::Instant) -> Result<(), String>;
    /// Writes the record now if it changed (exit, Ctrl+C).
    pub fn save_now(&mut self) -> Result<(), String>;
    pub fn finished(&self) -> bool; // nothing of this run still pending
    pub fn total(&self) -> usize;   // ops queued at start
    pub fn done(&self) -> usize;    // completions seen
}

/// An exclusive per-folder-pair lock, held while the value lives.
pub struct PairLock { /* std::fs::File */ }
/// Opens record_path(..) with extension "lock" (creating config_dir()/sync if needed) and
/// File::try_lock()s it. Ok(None) when another process or handle holds it.
pub fn lock_pair(site_id: uuid::Uuid, local_root: &std::path::Path, remote_root: &str) -> std::io::Result<Option<PairLock>>;
```

The tally counts by `OpKind`: Upload goes to `uploaded`, Download to `downloaded`, MkdirRemote and MkdirLocal to `folders_made`, and DeleteRemote and DeleteLocal to `deleted`. A folder delete counts each file it removes, as the ops already expand them. A skip with reason `"changed since preview"` goes to `changed_since_preview`, and a failure goes to `failed`. The tally needs the op for every queued item, so keep `ops_by_transfer` for all modes, not only two-way. Only the two-way run has a record.

- [ ] **Step 1: Move the existing tests with their functions** into `sync_run.rs`'s test module (no behaviour change). Run `cargo test --lib sync_run::`. Expected: the moved tests pass.

- [ ] **Step 2: Write the failing tests** in `sync_run.rs`. Use `TransferQueue::default()` and build `Completed` values by hand; no network.
  - `prepare_matches_the_app`: an upload-mirror plan over two small trees gives the same `plan.items` as `sync::build_plan`. With two-way and a damaged record file under `SWFTP_CONFIG_DIR`, `record_problem` is `Some`, `record` is `None`, and `record_path` is `Some`. Use a temp config dir set in the test process.
  - `run_tallies_completions`:
    - Start a run of 1 upload, 1 download, 1 mkdir and 2 file deletes.
    - Feed `Completed { ok: true }` for each, and one with `skipped: Some("changed since preview")` in place of the second delete.
    - Expect a tally of uploaded 1, downloaded 1, folders_made 1, deleted 1, changed_since_preview 1, and `failed` empty.
    - `on_completed` for another run's id returns false.
    - `finished()` is true at the end.
  - `interrupted_run_keeps_finished_items`: in a two-way run, feed one of two completions, then call `save_now()`. The record file on disk holds the finished item's new state and the pending item's old entry (`record_at_start` semantics).
  - `pair_lock_is_exclusive_across_handles`: `lock_pair` gives `Some`; a second `lock_pair` for the same pair gives `Ok(None)`. After dropping the first, a third gives `Some`. A different pair is independent. On Windows also check `c:/Work/` against `C:\work`: same lock (it follows `record_path`'s normalisation).

  Run `cargo test --lib sync_run::`. Expected: compile errors (not defined).

- [ ] **Step 3: Implement `src/sync_run.rs`** and the `Completed` fields. `Run::start` performs the body of today's `start_sync` loop, including `forced: Some(OverwriteAction::Overwrite)`, `remote_mtime` via `sync::downloaded_mtime`, and `SyncInfo { run: Some(run_id), expect }`.

- [ ] **Step 4: Run** `cargo test --lib` and `cargo clippy --all-targets`. Expected: all pass, no warnings.

- [ ] **Step 5: Commit** with `git commit -m "Sync: shared run engine (plan, queue, record, tally, pair lock)"`.

### Task 2: The app runs syncs through the engine and takes the pair lock

**Files:**
- Modify: `src/app.rs`:
  - `finish_sync_scan` uses `sync_run::prepare`.
  - `save_record_at_start`, `start_sync` and the `SyncRun` handling in `process_completed` (the `sync_runs` retain loop, around line 1020) use `sync_run::Run`.
  - `on_exit` uses `Run::save_now`.
  - `pair_running` is removed in favour of the lock.
- Modify: `src/ui/sync_view.rs` if `Preview` needs to hold the pieces of a `Prepared`.

**Interfaces:**
- Consumes: Task 1's `prepare`, `Run`, `lock_pair` and `PairLock`.
- Produces: `sync_runs: HashMap<u64, (sync_run::Run, sync_run::PairLock)>` in the app. The lock drops when the run is removed (finished).

Behaviour:
- The app's notices and texts stay as they are today ("Queued N sync item(s)", "Nothing to transfer; the sync state was recorded", the save-failure notice).
- On Start:
  1. Call `lock_pair`. If it returns `Ok(None)`, show `This folder pair is being synced by SWftp or another scheduled run` as an error notice and keep the preview open. If it returns `Err`, show `Could not lock the folder pair: {e}` and keep the preview open.
  2. Otherwise start the run and keep the lock in `sync_runs` until `run.finished()`.
- `begin_sync_scan` no longer checks `pair_running`.
- A run with zero ops releases its lock at once.

- [ ] **Step 1: Write the failing test** `start_refuses_a_locked_pair` in `app.rs` tests, against a small pure helper:
  - `fn start_lock(site_id, local_root, remote_root) -> Result<sync_run::PairLock, String>`. It returns `Err` with the exact lock message when `lock_pair` gives `None`.
  - Hold a `lock_pair` for a pair, then assert that `start_lock` for the same pair is `Err(msg)` with the exact text.
  - Drop the held lock, then assert `start_lock` is `Ok`.

  Run `cargo test --lib start_refuses`. Expected: compile error.
- [ ] **Step 2: Refactor and implement.** The existing app tests (`a_pair_with_a_run_still_queued_is_running` goes away with `pair_running`) and all sync tests must stay green.
- [ ] **Step 3: Run** `cargo test`, `cargo clippy --all-targets` and `cargo build`. Expected: all pass. Also run the live SFTP queue tests if the test server is available: `SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_queue -- --ignored`.
- [ ] **Step 4: Manual check.** Use `target\debug\swftp.exe` with a test config: an Upload mirror run twice (the second shows "Already in sync"), and a two-way run with a conflict.
- [ ] **Step 5: Commit** with `git commit -m "Sync: the app runs syncs through the shared engine and locks the folder pair"`.

### Task 3: Pure command-line logic, `src/cli.rs`

**Files:**
- Create: `src/cli.rs` (add `pub mod cli;` to `src/lib.rs`).
- Modify: `src/backend.rs`. Add `pub fn apply_settings(&self, s: &Settings)` with the body of `App::apply_limits`, and make `apply_limits` call it.

**Interfaces (Produces):**

```rust
#[derive(Debug, PartialEq)]
pub enum Command { Help, List, Sync { job: String, dry_run: bool, allow_mass_delete: bool } }
pub fn parse_args(args: &[String]) -> Result<Command, String>; // args without argv[0]
pub const USAGE: &str; // the three commands, the options and the exit codes

/// Finds a job: "<job>" or "<site>/<job>", case-insensitive. Err lists "<site>/<job>" for every match when ambiguous, or says none matched.
pub fn find_job(sites: &crate::config::SiteStore, name: &str) -> Result<(crate::config::Site, crate::config::SyncJob), String>;
/// One line per job: site, job, mode label, local, remote.
pub fn list_lines(sites: &crate::config::SiteStore) -> Vec<String>;

/// The password to connect with, or why the run can't start:
/// AskPassword -> Err("the site asks for its password at each connection, so it can't run unattended");
/// Anonymous | Agent -> Ok("");
/// KeyFile -> Ok(stored or "") (the key's passphrase is optional);
/// Normal (and any other) -> stored, or Err("no password is saved for this site").
pub fn password_for(site: &crate::config::Site) -> Result<String, String>; // uses Site::load_password

/// The guard message, or None when the run may go ahead.
pub fn guard_refusal(plan: &crate::sync::Plan, allow_mass_delete: bool) -> Option<String>;

pub fn exit_code(tally: &crate::sync_run::Tally, conflicts_skipped: usize, cant_sync: usize, record_problem: bool) -> i32; // 0 or 1
/// Counts, then every failed item, skipped conflict and can't-sync item by path.
pub fn summary(tally: &crate::sync_run::Tally, conflicts: &[String], cant_sync: &[String]) -> String;

/// "sync-YYYYMMDD-HHMMSS-<safe job>.log"; safe = characters other than letters, digits, '-', '_', '.', space replaced by '_', trimmed, at most 60 chars, "job" if empty.
pub fn log_file_name(job: &str, at: chrono::DateTime<chrono::Local>) -> String;
/// Deletes files named "sync-*.log" in `dir` modified more than `days` ago; returns how many.
pub fn prune_logs(dir: &std::path::Path, days: u64, now: std::time::SystemTime) -> usize;

/// Unattended answer for a prompt: HostKey/Certificate -> reject (TrustDecision for "don't trust"),
/// Password -> None/empty (fails), Overwrite -> Overwrite (sync items are already forced; never expected).
/// Returns the text to log for it (for a trust prompt: the trust message from Global Constraints).
pub fn answer_prompt(p: crate::backend::Prompt) -> String;
```

- [ ] **Step 1: Write the failing tests** in `cli.rs`:
  - `parse_args_rules`:
    - `[]` gives `Help`; `["--help"]` gives `Help`; `["list"]` gives `List`.
    - `["sync","Nightly"]` gives `Sync{job:"Nightly",dry_run:false,allow_mass_delete:false}`.
    - `["sync","Nightly","--dry-run","--allow-mass-delete"]` sets both flags.
    - `["sync"]`, `["sync","a","b"]`, `["sync","a","--force"]` and `["frob"]` all give `Err`.
  - `find_job_rules`:
    - Sites "Web" and "Backup" both have a job "Nightly"; "Web" also has "Deploy".
    - `"deploy"` finds Web/Deploy.
    - `"Nightly"` is `Err` containing both `"Web/Nightly"` and `"Backup/Nightly"`.
    - `"backup/nightly"` finds Backup's.
    - `"nope"` is `Err`.
    - A site name containing `/`, e.g. "A/B" with job "J", is found by `"A/B/J"`: split at the last `/`.
  - `password_rules`: each logon type with and without a stored fallback password (`fallback_password`, which `load_password` uses when the keyring has nothing; use a fresh site id so the keyring has no entry).
  - `guard_stops_before_anything_changes`: a two-way plan whose guard trips gives `Some` with the exact text, e.g. `This sync would delete 12 of the 12 files on the server; add --allow-mass-delete to allow it`. With `allow_mass_delete` it gives `None`, and a plan without a guard gives `None`. The run code (Task 4) calls this before `Run::start`.
  - `exit_code_rules`:
    - An empty tally gives 0; only `changed_since_preview` gives 0.
    - A failed item gives 1; one skipped conflict gives 1; one can't-sync item gives 1; `record_problem` gives 1.
  - `summary_mentions_every_nonzero_count`: the text contains "3 uploaded" and "1 conflict skipped", and lists the failed, conflict and can't-sync paths.
  - `log_file_name_is_safe`: `"Nightly backup"` at 2026-12-09 01:02:03 gives `"sync-20261209-010203-Nightly backup.log"`, and `"a/b:c*?"` gives `"sync-…-a_b_c__.log"`.
  - `prune_logs_keeps_recent_and_other_files`: in a temp dir there's an old `sync-x.log` (its mtime set 40 days back with `File::set_modified`), a new `sync-y.log` and an old `other.txt`. Only `sync-x.log` is deleted.

  Run `cargo test --lib cli::`. Expected: compile errors.
- [ ] **Step 2: Implement** `cli.rs` and `Backend::apply_settings`.
- [ ] **Step 3: Run** `cargo test --lib` and `cargo clippy --all-targets`. Expected: all pass, no warnings.
- [ ] **Step 4: Commit** with `git commit -m "CLI: arguments, job lookup, password rules, exit codes, summary, logs"`.

### Task 4: The `swftp-cli` binary

**Files:**
- Create: `src/bin/swftp-cli.rs`. Cargo picks up `src/bin/*.rs` automatically; no `windows_subsystem` attribute, so it's a console program.
- Test: `tests/live_cli.rs` (`#[ignore]`, against the SFTP test server from `tests/servers.py`, like `tests/live_queue.rs`).

**Interfaces:** consumes `cli::*`, `sync_run::*`, `Backend::apply_settings`, `remote::connect`, `remote::scan_tree`, `local::scan_tree`, `TransferQueue::{add via Run::start, pump, poll}`, `config::{Settings::load, SiteStore::load, config_dir}`.

The flow in `main` follows the spec's "A run, step by step":
1. Parse the arguments. `Help` prints `USAGE` and exits 0, or 2 when the arguments were wrong (print the error first). `List` prints `list_lines` and exits 0.
2. Load the settings and sites, find the job, and check `password_for`. Take `lock_pair`; `None` gives the lock message and exit 2.
3. Open the log file:
   - create `config_dir()/logs`;
   - run `prune_logs(dir, 30, now)`;
   - open the file from `log_file_name`.

   Every `Backend` log line is copied there as it appears, by draining `be.with_log` by index after each loop turn. Errors also go to stderr.
4. Build a multi-thread tokio runtime and a headless `Backend::new(rt.handle(), egui::Context::default(), settings.timeout_secs)`, then `be.apply_settings(&settings)`. A thread or loop step answers `be.take_prompt()` with `cli::answer_prompt`, logging what it returns.
5. Scan:
   - the local side with `local::scan_tree` and the site's exclusions (`site.exclusions_or(&settings.exclusions)`), using a cancel flag set by Ctrl+C;
   - the remote side with `remote::connect` then `remote::scan_tree(.., settings.follow_symlinks, |_| !cancelled)`.

   A failure gives exit 2 with its text.
6. `sync_run::prepare(...)`, then `cli::guard_refusal`: if it refuses, print the message and exit 2. Nothing has been written at this point.
   - `--dry-run`: print the plan items (action and path) and the counts, then exit 0 without writing anything.
   - `in_sync`: print "Already in sync". For two-way, still `Run::start` (it saves the record and queues nothing), then exit 0, or 1 when there's a record problem.
7. `Run::start`, then loop until `run.finished()`:
   - `queue.pump(&be, &settings)`, `queue.poll(settings.retries)` and `run.on_completed`;
   - `run.save_if_due(now)`;
   - sleep 100 ms;
   - print `"{done}/{total}"` at most every 5 s.

   On Ctrl+C (`tokio::signal::ctrl_c` on the runtime sets an `AtomicBool`): `queue.cancel_all()`, `run.save_now()`, close the pool with the same 2 s timeout `on_exit` uses, print "Stopped", exit 2.
8. `run.save_now()`, then print `cli::summary` and exit with `cli::exit_code`.
   - Conflicts skipped are the rels of plan items with `Action::Conflict`.
   - Can't-sync items are the rels with `Action::CantSync(_)`.
   - `exit_code` takes their counts.

- [ ] **Step 1: Write the failing live test** `tests/live_cli.rs::cli_runs_a_saved_upload_job` (`#[ignore]`):
  - Make a temp config dir with a `sites.json` holding one SFTP site for `SWFTP_SFTP` (user and password as `tests/live_queue.rs` uses them, password in `fallback_password`) and one Upload job from a temp local folder with 2 files to a fresh remote folder.
  - Run the built binary (`env!("CARGO_BIN_EXE_swftp-cli")`) with `SWFTP_CONFIG_DIR` set to `sync "<job>"`. Expect exit 0, stdout containing "2 uploaded", and a `logs/sync-*.log` file.
  - Run again: exit 0 and "Already in sync".
  - Run with `--dry-run` after adding a local file: exit 0, output naming the file, and the remote unchanged (a third run then uploads 1).
  - `list` contains the job.
  - The host key: pre-seed `trust.json` the way `live_queue.rs` does if it does; otherwise expect the trust refusal (exit 2) and note it.

  Run `SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_cli -- --ignored` with the server running (`python tests/servers.py`). Expected: it fails because the binary doesn't exist.
- [ ] **Step 2: Implement `src/bin/swftp-cli.rs`.**
- [ ] **Step 3: Run** `cargo test`, `cargo clippy --all-targets`, `cargo build`, then the live test. Expected: all pass.
- [ ] **Step 4: Manual checks** with `target\debug\swftp-cli.exe` and a test config:
  - `--help`;
  - an unknown job (exit 2);
  - an ambiguous name (both listed);
  - the guard (two-way job, local folder emptied: exit 2 and no record change);
  - Ctrl+C during a larger upload (exit 2; finished files are in the record and the next run continues);
  - the app syncing the same pair while the tool starts (the lock message, exit 2).

  Report the exit codes seen; `echo %ERRORLEVEL%` in cmd shows the last one.
- [ ] **Step 5: Commit** with `git commit -m "CLI: swftp-cli runs saved sync jobs unattended"`.

### Task 5: Installer and README

**Files:**
- Modify: `installer/swftp.iss` (the `[Files]` section, about line 58). Add `Source: "..\target\release\swftp-cli.exe"; DestDir: "{app}"; Flags: ignoreversion`.
- Modify: `installer/build.ps1`, only if it checks specific files exist. It already runs `cargo build --release`, which builds both binaries.
- Modify: `README.md`. Add a "Command line" section after Features, and a Features bullet pointing to it. The section covers:
  - the three commands and two options;
  - the exit codes;
  - where logs go (`config\logs`, kept 30 days);
  - the unattended rules: conflicts skipped, the guard, Ask-for-password sites, untrusted servers, one run per folder pair;
  - a Task Scheduler example: program `"C:\Program Files\SWftp\swftp-cli.exe"`, arguments `sync "Nightly backup"`, with a note to run as the user who saved the passwords and to leave "Do not store password" unticked when using "Run whether user is logged on or not".

- [ ] **Step 1: Make the changes.**
- [ ] **Step 2: Run** `installer\build.ps1` (with `$USERPROFILE/.cargo/bin` on PATH). Expected: `dist\SWftp-<version>-setup.exe` is built. Check the installer lists `swftp-cli.exe`, e.g. with Inno Setup's compile log or by running the installer to a temporary folder with `/DIR=` and `/CURRENTUSER /VERYSILENT`, then uninstalling.
- [ ] **Step 3: Commit** with `git commit -m "CLI: installer ships swftp-cli.exe; README section"`.
