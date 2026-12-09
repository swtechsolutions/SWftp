# Command line (`swftp-cli`): design

Status: approved approach; awaiting the user's review of this document (2026-12-09). Last of five planned features (exclusions ✓ → folder sync ✓ → checksum verification (skipped for now) → update check ✓ → command line).

## Intent

Run a saved sync job with nobody at the screen, typically from Windows Task Scheduler for nightly backups or deployments. Everything is set up and tested in the app (Sync → Save as job); the command-line tool only runs what was saved there. It must be at least as safe as the app's Start button, because nobody sees a preview.

## Goals

- `swftp-cli list` and `swftp-cli sync <job> [--dry-run] [--allow-mass-delete]`.
- The same scan, plan, safety checks, transfers and two-way record as the app, from one shared engine.
- When it can't run safely without a person, it stops with nothing changed and says why.
- A clear result: a console summary, a log file per run, and an exit code Task Scheduler can show.

## Non-goals

- Direct commands (upload, download, ad-hoc sync with folders on the command line). This was the user's choice ("A for now"); it can be added later without changing this design.
- Creating or editing sites and jobs from the command line.
- Scheduling inside SWftp: Task Scheduler does that.
- Emailing or otherwise notifying anyone. The exit code and log are the interface.

## Anti-goals

- A tool that deletes or overwrites something the app's preview would not have done by default.
- Hanging forever waiting for an answer nobody can give.

## Approaches

1. **A separate `swftp-cli.exe` sharing one sync engine with the app (chosen).** The "after Start" steps move out of `src/app.rs` into a shared module used by both the app and the tool: queueing the plan's work, following the two-way record as items finish, and saving it. Scanning, planning, the deletion check and the re-check are already in the library. The cost is a refactor of the app's sync run, so the app must be re-tested.
2. **A separate exe with its own simpler runner.** Rejected: the code that decides deletions and keeps the record would exist twice and could drift.
3. **A `--sync` switch on `swftp.exe`.** Rejected: a Windows GUI-subsystem exe can't print to a console, so `list`, `--dry-run` and the summary would be invisible.

## How it works today (for the builder)

- **The crate:** `swftp` is a library (`src/lib.rs`) plus a GUI binary (`src/main.rs`, `windows_subsystem = "windows"` in release).
- **Configuration:**
  - Sites and their `sync_jobs` (`SyncJob { name, local, remote, options }`) live in `sites.json`.
  - Settings live in `settings.json`, both under `config_dir()`. `SWFTP_CONFIG_DIR` overrides that folder.
  - Passwords are in the OS keyring (`Site::load_password`).
- **Scanning:**
  - the local side with `local::scan_tree(root, exclusions, cancel)`
  - the remote side with `remote::scan_dyn`/`scan_tree` over a `Conn` from `remote::connect`, using the site's exclusions

  The app does the remote scan through a tab's session, but the tool can connect directly.
- **Planning:**
  - `sync::build_plan(local, remote, record, options, fold_case)` gives the items, the "unchanged" list and the mass-deletion `guard`.
  - Two-way reads the record from `sync::record_path(site_id, local_root, remote_root)` with `sync::load_record`.
- **Running** (`App::start_sync`, `App::save_record_at_start`, `App::process_completed`, `record_completed`, `SyncRun`, `record_save_due` in `src/app.rs`):
  1. `record_at_start` is saved.
  2. `sync::ops` becomes `NewTransfer`s with `forced: Some(Overwrite)` and `SyncInfo { run, expect }`.
  3. `TransferQueue::pump` and `poll` run them, with the re-check before each item.
  4. Each `Completed` updates the record, which is saved about once a second and at the end.
- **The `Backend`** (`src/backend.rs`) carries a tokio handle, an `egui::Context` (only used to request repaints, so a default context works headless), the log, and a prompt queue. Its prompts are `HostKey`, `Certificate`, `Overwrite` and `Password`.

## Behaviour

### Commands

- **`swftp-cli list`** prints every saved job: site name, job name, mode, local folder and server folder.
- **`swftp-cli sync <job>`** runs the job named `<job>`.
  - If that name exists on more than one site, `<site>/<job>` is required, and the error lists the matches.
  - Names match ignoring case.
- **`--dry-run`** scans and plans, prints what would happen (counts and the item list), and changes nothing: no transfers and no record saved.
- **`--allow-mass-delete`** lets a run go ahead when the mass-deletion check trips. Without it, the run stops before changing anything.
- **`--help`** and no arguments print usage. An unknown option is an error (exit 2).

### A run, step by step

1. Load settings and sites from the config folder (respecting `SWFTP_CONFIG_DIR`) and find the job.
2. **Refuse to start (exit 2)** when:
   - the site's logon is "Ask for password"
   - a password is needed but none is stored (keyring and fallback both empty)
   - the folder pair is locked by another run (see Locking)
3. Connect and scan both sides with the site's exclusions. A trust prompt (unknown or changed host key or certificate) is **rejected**, which fails the connection with "the server's identity isn't trusted yet: connect once in the app to accept it" (exit 2). A `Password` prompt is answered with no password (fails, exit 2).
4. Build the plan, exactly as the app does: the same record and the same `fold_case` (`cfg!(windows)`).
5. Apply what the preview would do by default:
   - Every item that is checked by default runs.
   - Conflicts stay on Skip and are listed in the summary.
   - "Assumed identical" items are left alone (recorded as matching, as Start does).
   - Can't-sync items are listed.
6. **The mass-deletion guard:** if it trips and `--allow-mass-delete` isn't given, stop with "This sync would delete N of the M files on the server/in the local folder; add --allow-mass-delete to allow it" (exit 2). Nothing is changed, and the record isn't touched.
7. **Already in sync:** print that and exit 0. Two-way still saves the record, as the app does.
8. **Otherwise run** it through the shared engine, with the app's settings for concurrency, retries, timeout, speed limits and proxy. Print a progress line now and then (items done of total), then the summary.
9. **The summary** gives counts of uploaded, downloaded, created folders, deleted, conflicts skipped, can't-sync items, "changed since preview" skips and failed items. Each failed item and skipped conflict is listed by path.

### Exit codes

- **0:** everything planned was done (or there was nothing to do). "Changed since preview" skips count as fine: the file moved on and the next run handles it.
- **1:** the run finished, but at least one item failed, at least one conflict was skipped, or at least one item was "can't sync".
- **2:** the run didn't start or was stopped: bad arguments, an unknown job, the guard, locking, a password or trust problem, a failed connection or scan, or an internal error.

### Log files

- Each run writes `config_dir()/logs/sync-YYYYMMDD-HHMMSS-<job>.log`, with the job name made safe for a file name.
- It holds the same lines the app's message log would show for the run, the plan, every item's result and the summary.
- Log files older than 30 days are deleted at the start of each run.
- The console gets the summary and errors, not the full log.

### Locking

- A run on a folder pair holds `config_dir()/sync/<site>-<hash>.lock`, the same name as the record with `.lock`, for every mode. It is opened exclusively; on Windows that means a share mode that refuses other opens.
- **The app takes the same lock** when Start is pressed and releases it when its run finishes.
- If the lock is taken:
  - the tool exits 2 with "This folder pair is being synced by SWftp or another scheduled run";
  - the app shows its existing "still running" message. This replaces the current in-memory `pair_running` check.
- A lock left behind by a crash is released by the OS when the process ends, because it's an open-file lock rather than a marker file's existence.

### Shared engine

The steps the app runs after Start become a library module that both binaries use. The module's API is left to the builder. It covers:
- saving the record at start,
- turning ops into queue items,
- feeding completions into the record,
- throttled record saves and the final save,
- counting outcomes for the summary.

The app keeps its own UI around it: notices, refreshing panes and the queue view. Its behaviour doesn't change, apart from the cross-process lock.

### Installing

- The installer copies `swftp-cli.exe` next to `swftp.exe`. It is not added to PATH.
- The README gets a "Command line" section with the commands, the exit codes, and a Task Scheduler example (program `"C:\Program Files\SWftp\swftp-cli.exe"`, arguments `sync "Nightly backup"`).
- The example notes that the task must run as the Windows user who saved the passwords. With "Run whether user is logged on or not", leave "Do not store password" unticked, or the saved passwords can't be read.
- `swftp-cli.exe` is a console program with no window; it is built by the same `installer\build.ps1`.

## Constraints

- **Rust 2024 in the same crate.** The new binary is `src/bin/swftp-cli.rs` or a `[[bin]]` entry. It must not pull in eframe's window creation. Linking the library, egui included, is acceptable.
- **No new dependencies** unless needed. Argument parsing can be hand-written for three options.
- **Every existing sync safety rule applies unchanged:** the guard, the re-check, can't-sync, folder-delete waits and the record rules.
- **Line endings:** keep each file's own.

## Decisions settled after the builder check

Marked *(my call)* where the conversation didn't settle them.

- **The job's options are used as saved** (`SyncJob.options` through the same `effective_options` rule as the app, so two-way ignores `delete`). There are no overrides besides `--allow-mass-delete`.
- **The transfer queue file:** the tool never reads or writes `queue.json`. Its queue lives only for the run, so it never picks up the app's leftover transfers and the app never picks up the tool's. *(my call)*
- **An unreadable two-way record** (damaged or locked): the tool does what the app does after its warning. It sets the old file aside as `.json.bad`, runs as a first sync (which never deletes, and leaves conflicts and same-size files alone), and logs a warning. It finishes with exit 1, so the run shows as "needs a look" in Task Scheduler. *(my call: a nightly backup keeps running safely instead of stopping until someone opens the app)*
- **Connections:** the remote scan connects directly with `remote::connect`. Transfers use the queue's own connection pool, as in the app, so the site's "maximum connections" and the global concurrency setting apply. Building `ConnectParams` (site plus password) and setting the `Backend` proxy from settings move to shared code if they now live only in `app.rs`. That extraction is in scope. *(my call)*
- **Lock scope:**
  - The lock is keyed by the same normalised path as the record (`record_path` with `.lock`), so the app and the tool agree.
  - The app takes it when Start is pressed and holds it until its run's last item finishes; the scan and preview don't hold it.
  - It applies to every mode, so the app also refuses a second sync of a folder pair already running, mirrors included. That replaces the two-way-only check. *(my call)*
- **Ctrl+C or the console closing:** cancel the queue, save the record (finished items only, as the app does on exit), and exit 2. There is no overall run timeout: stalled connections are ended by the existing timeout and retry settings. *(my call)*
- **The log file gets every line** the run's `Backend` log produces, connection chatter included, as in the app's message log, plus the plan and the summary. Only one run uses a `Backend` in the tool, so nothing needs filtering. *(my call)*

## Left to the builder

- The shared module's name and API, and how the tool drives the queue (a loop of `pump`/`poll` with a short sleep is fine).
- How often the progress line prints, and the exact summary layout.
- How to rebuild the `Backend` headless, so that trust and password prompts are answered automatically as above.
