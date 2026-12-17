//! `swftp-cli`: runs a sync job saved in the app, with nobody at the screen (for example from
//! Windows Task Scheduler). A console program: no `windows_subsystem` attribute.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use swftp::backend::{Backend, LogLevel, LogLine};
use swftp::cli::{self, Command};
use swftp::config::{self, Settings, SiteStore};
use swftp::local;
use swftp::remote::{self, ConnectParams};
use swftp::sync::{Action, CantSync, SyncMode, Tree};
use swftp::sync_run::{self, Run};
use swftp::transfer::TransferQueue;

/// The source name of the tool's own log lines.
const SOURCE: &str = "swftp-cli";
/// How long the connections get to close on the way out, as the app allows on exit.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a stopped run waits for completions of items cancelled mid-transfer.
const STOP_DRAIN: Duration = Duration::from_secs(1);

fn main() {
    // A damaged settings or sites file is left for the app to report and set aside.
    config::leave_damaged_files();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = cli::run_guarded(|| run(&args));
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    match cli::parse_args(args) {
        Err(e) => {
            eprintln!("swftp-cli: {e}\n");
            eprint!("{}", cli::USAGE);
            2
        }
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            0
        }
        Ok(Command::List) => {
            let sites = SiteStore::load();
            for w in config::take_load_warnings() {
                eprintln!("swftp-cli: {w}");
            }
            let lines = cli::list_lines(&sites);
            if lines.is_empty() {
                println!("No sync jobs are saved. Save one in the app: Sync, then Save as job.");
            }
            for line in lines {
                println!("{line}");
            }
            0
        }
        Ok(Command::Sync { job, dry_run, allow_mass_delete }) => sync(&job, dry_run, allow_mass_delete),
    }
}

/// Where the run's messages go: every `Backend` log line is copied to the log file, errors
/// also to stderr; the console otherwise gets only what [`Out::say`] prints.
struct Out {
    be: Backend,
    file: Option<File>,
}

impl Out {
    /// Copies the lines logged since the last call to the log file, errors also to stderr.
    fn flush(&mut self) {
        for line in self.be.take_log() {
            if line.level == LogLevel::Error {
                eprintln!("{}", line.text);
            }
            if let Some(f) = &mut self.file {
                let _ = writeln!(f, "{}", format_line(&line));
            }
        }
    }

    /// Prints `text` on the console and logs it.
    fn say(&mut self, text: &str) {
        println!("{text}");
        self.log(LogLevel::Status, text);
    }

    /// Logs `text` without printing it (errors are printed by [`Out::flush`]).
    fn log(&mut self, level: LogLevel, text: &str) {
        for part in text.lines() {
            self.be.log(level, SOURCE, part);
        }
        self.flush();
    }

    fn error(&mut self, text: &str) {
        self.log(LogLevel::Error, text);
    }

    /// Answers every waiting prompt (trust is refused, a password isn't given) and logs why.
    fn answer_prompts(&mut self) {
        while let Some(p) = self.be.take_prompt() {
            let text = cli::answer_prompt(p);
            self.error(&text);
        }
        self.flush();
    }
}

fn format_line(l: &LogLine) -> String {
    let level = match l.level {
        LogLevel::Status => "Status",
        LogLevel::Command => "Command",
        LogLevel::Response => "Response",
        LogLevel::Error => "Error",
        LogLevel::Success => "Success",
    };
    format!("{} {level:<8} [{}] {}", l.time.format("%Y-%m-%d %H:%M:%S"), l.source, l.text)
}

/// Opens (or appends to) this run's log file, after deleting logs older than 30 days.
fn open_log(job: &str) -> Result<(PathBuf, File), String> {
    let dir = config::config_dir().join("logs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    cli::prune_logs(&dir, 30, SystemTime::now());
    let path = dir.join(cli::log_file_name(job, chrono::Local::now()));
    let file = File::options().create(true).append(true).open(&path).map_err(|e| format!("could not open the log file {}: {e}", path.display()))?;
    Ok((path, file))
}

/// A run that doesn't start: the reason goes to stderr and to the log file (Task Scheduler
/// keeps no console output). Returns exit code 2.
fn refuse(file: &mut Option<File>, text: &str) -> i32 {
    eprintln!("swftp-cli: {text}");
    if let Some(f) = file {
        let line = LogLine { time: chrono::Local::now(), level: LogLevel::Error, source: SOURCE.into(), text: text.to_string() };
        let _ = writeln!(f, "{}", format_line(&line));
    }
    2
}

fn sync(name: &str, dry_run: bool, allow_mass_delete: bool) -> i32 {
    // Opened first, named after the job as typed, so even a refusal is logged.
    let mut file = match open_log(name) {
        Ok((_, f)) => Some(f),
        Err(e) => {
            // A run without its log file still runs: the console and exit code still tell.
            eprintln!("swftp-cli: warning: {e}");
            None
        }
    };
    let settings = Settings::load();
    let sites = SiteStore::load();
    // Unattended, a run on settings or sites it couldn't read is refused rather than guessed.
    let warnings = config::take_load_warnings();
    if !warnings.is_empty() {
        return refuse(&mut file, &warnings.join("\n"));
    }
    let (site, job) = match cli::find_job(&sites, name) {
        Ok(found) => found,
        Err(e) => return refuse(&mut file, &e),
    };
    let password = match cli::password_for(&site) {
        Ok(p) => p,
        Err(e) => return refuse(&mut file, &format!("{}: {e}", site.name)),
    };
    let local_root = PathBuf::from(&job.local);
    let remote_root = job.remote.clone();
    // Held until this function returns, on every path.
    let _lock = match sync_run::lock_pair(site.id, &local_root, &remote_root) {
        Ok(Some(lock)) => lock,
        Ok(None) => return refuse(&mut file, sync_run::PAIR_BUSY),
        Err(e) => return refuse(&mut file, &format!("could not lock the folder pair: {e}")),
    };

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => return refuse(&mut file, &format!("could not start: {e}")),
    };
    let be = Backend::new(rt.handle().clone(), egui::Context::default(), settings.timeout_secs);
    be.apply_settings(&settings);
    let mut out = Out { be: be.clone(), file };

    // Ctrl+C (or the console closing) asks the run to stop.
    let stop = Arc::new(AtomicBool::new(false));
    watch_for_stop(&rt, stop.clone());

    let code = sync_job(&rt, &mut out, &settings, &site, &job, password, &stop, dry_run, allow_mass_delete);
    out.flush();
    if stop.load(Ordering::SeqCst) {
        // Stopping has already spent its time closing the pool: don't wait again.
        rt.shutdown_background();
    } else {
        rt.shutdown_timeout(CLOSE_TIMEOUT);
    }
    code
}

fn watch_for_stop(rt: &tokio::runtime::Runtime, stop: Arc<AtomicBool>) {
    let s = stop.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            s.store(true, Ordering::SeqCst);
        }
    });
    // Windows: Ctrl+Break and the console window closing too.
    #[cfg(windows)]
    {
        let s = stop.clone();
        rt.spawn(async move {
            if let Ok(mut brk) = tokio::signal::windows::ctrl_break() {
                brk.recv().await;
                s.store(true, Ordering::SeqCst);
            }
        });
        rt.spawn(async move {
            if let Ok(mut close) = tokio::signal::windows::ctrl_close() {
                close.recv().await;
                stop.store(true, Ordering::SeqCst);
            }
        });
    }
    #[cfg(not(windows))]
    drop(stop);
}

/// A scan's result once its task has ended.
type Scanned = Result<Tree, String>;

/// Scans both sides at once, answering prompts and copying the log while they run.
fn scan(
    rt: &tokio::runtime::Runtime,
    out: &mut Out,
    settings: &Settings,
    params: &Arc<ConnectParams>,
    local_root: &Path,
    remote_root: &str,
    stop: &AtomicBool,
) -> (Scanned, Scanned) {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut local_task = Some({
        let (root, ex, cancel) = (local_root.to_path_buf(), params.site.exclusions_or(&settings.exclusions), cancel.clone());
        rt.spawn_blocking(move || local::scan_tree(&root, &ex, &cancel).map_err(|e| format!("Could not scan the local folder {}: {e}", root.display())))
    });
    let mut remote_task = Some({
        let (p, be, root, ex, cancel) =
            (params.clone(), out.be.clone(), remote_root.to_string(), params.site.exclusions_or(&settings.exclusions), cancel.clone());
        let follow = settings.follow_symlinks;
        rt.spawn(async move {
            let mut conn = remote::connect(&p, &be).await.map_err(|e| format!("Could not connect to {}: {e:#}", p.site.name))?;
            let tree = remote::scan_tree(&mut conn, &root, &ex, follow, |_| !cancel.load(Ordering::Relaxed)).await;
            conn.close().await;
            tree.map_err(|e| format!("Could not scan the server folder {root}: {e:#}"))
        })
    });
    let (mut local, mut remote) = (None, None);
    while local.is_none() || remote.is_none() {
        out.answer_prompts();
        if stop.load(Ordering::SeqCst) {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(t) = local_task.take_if(|t| t.is_finished()) {
            local = Some(rt.block_on(t).unwrap_or_else(|e| Err(format!("The local scan stopped: {e}"))));
        }
        if let Some(t) = remote_task.take_if(|t| t.is_finished()) {
            remote = Some(rt.block_on(t).unwrap_or_else(|e| Err(format!("The server scan stopped: {e}"))));
        }
        // One side failing stops the other.
        if local.as_ref().is_some_and(Result::is_err) || remote.as_ref().is_some_and(Result::is_err) {
            cancel.store(true, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    out.answer_prompts();
    (local.unwrap_or_else(|| Err("not scanned".into())), remote.unwrap_or_else(|| Err("not scanned".into())))
}

fn action_label(a: Action) -> &'static str {
    match a {
        Action::Upload => "Upload",
        Action::Download => "Download",
        Action::MkdirRemote => "Create folder on the server",
        Action::MkdirLocal => "Create local folder",
        Action::DeleteRemote => "Delete on the server",
        Action::DeleteLocal => "Delete locally",
        Action::Conflict => "Conflict (skipped)",
        Action::AssumedIdentical => "Assumed identical (left alone)",
        Action::CantSync(CantSync::TypeClash) => "Can't sync (a file on one side, a folder on the other)",
        Action::CantSync(CantSync::CaseClash) => "Can't sync (names that differ only in case)",
        Action::CantSync(CantSync::Unreadable) => "Can't sync (couldn't be read)",
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_job(
    rt: &tokio::runtime::Runtime,
    out: &mut Out,
    settings: &Settings,
    site: &swftp::config::Site,
    job: &swftp::config::SyncJob,
    password: String,
    stop: &AtomicBool,
    dry_run: bool,
    allow_mass_delete: bool,
) -> i32 {
    let local_root = PathBuf::from(&job.local);
    let remote_root = job.remote.as_str();
    let mode = match job.options.mode {
        SyncMode::Upload => "upload",
        SyncMode::Download => "download",
        SyncMode::TwoWay => "two-way",
    };
    out.log(
        LogLevel::Status,
        &format!("Sync job \"{}\" on {} ({mode}): {} <-> {remote_root}{}", job.name, site.name, job.local, if dry_run { ", dry run" } else { "" }),
    );
    let params = Arc::new(ConnectParams { site: site.clone(), password });

    // Scan
    let (local, remote) = scan(rt, out, settings, &params, &local_root, remote_root, stop);
    if stop.load(Ordering::SeqCst) {
        out.say("Stopped");
        return 2;
    }
    let (local, remote) = match (local, remote) {
        (Ok(l), Ok(r)) => (l, r),
        (l, r) => {
            for e in [l.err(), r.err()].into_iter().flatten() {
                out.error(&e);
            }
            return 2;
        }
    };

    // Plan, as the app does: two-way never deletes by the "delete" option.
    let prepared = sync_run::prepare(site, &local_root, remote_root, job.options.effective(), local, remote, !dry_run);
    if let (Some(path), Some(why)) = (&prepared.record_path, &prepared.record_problem) {
        out.error(&cli::unreadable_record_warning(&path.display().to_string(), why, dry_run));
    }
    for it in &prepared.plan.items {
        let note = if it.checked { "" } else { " (not checked)" };
        out.log(LogLevel::Status, &format!("Plan: {}{note}: {}", action_label(it.action), it.rel));
    }
    let refusal = cli::guard_refusal(&prepared.plan, allow_mass_delete);
    if dry_run {
        // The plan is shown even when the guard would stop the run.
        print_dry_run(out, &prepared);
    }
    if let Some(msg) = refusal {
        out.error(&msg);
        return 2;
    }
    if dry_run {
        return 0;
    }

    let mut queue = TransferQueue::default();
    let mut save_error = false;
    if prepared.in_sync {
        out.say("Already in sync");
        if prepared.record_path.is_some() {
            // Two-way records the state, as the app does; nothing is queued.
            let (run, saved) = Run::start(&mut queue, &params, &local_root, remote_root, &prepared, 1);
            if let Some(e) = &run.set_aside_error {
                out.error(e);
            }
            if let Err(e) = saved {
                out.error(&e);
                save_error = true;
            }
        }
        return i32::from(prepared.record_problem.is_some() || save_error);
    }

    let (mut run, saved) = Run::start(&mut queue, &params, &local_root, remote_root, &prepared, 1);
    if let Some(e) = &run.set_aside_error {
        out.error(e);
    }
    if let Err(e) = saved {
        out.error(&e);
        save_error = true;
    }
    out.say(&format!("Syncing {} item(s)", run.total()));
    let mut last_progress = Instant::now();
    let mut watchdog = cli::Watchdog::new(cli::STALL_LIMIT, Instant::now());
    while !run.finished() {
        let moved: u64 = queue.active.iter().map(|t| t.progress.load(Ordering::Relaxed)).sum();
        let stalled = watchdog.stalled((run.done(), moved), Instant::now());
        if stalled {
            out.error(&format!("Nothing has moved for {} minutes; stopping the run", cli::STALL_LIMIT.as_secs() / 60));
        }
        if stalled || stop.load(Ordering::SeqCst) {
            queue.cancel_all();
            // Items that finished as the cancel landed still reach the record. Windows gives a
            // closing console about 5 s: this second, the pool's close, and no wait at shutdown.
            sync_run::drain_after_cancel(&mut run, &mut queue, settings.retries, STOP_DRAIN);
            if let Err(e) = run.save_now() {
                out.error(&e);
            }
            // A later run starts these over, so their partial files would only take up room.
            queue.discard_failed(None);
            close_pool(rt, &queue);
            out.say(&format!("Stopped after {} of {} item(s)", run.done(), run.total()));
            return 2;
        }
        queue.pump(&out.be, settings);
        sync_run::feed(&mut run, &mut queue, settings.retries);
        if let Err(e) = run.save_if_due(Instant::now()) {
            out.error(&e);
            save_error = true;
        }
        out.answer_prompts();
        if last_progress.elapsed() >= Duration::from_secs(5) && !run.finished() {
            println!("{}/{}", run.done(), run.total());
            last_progress = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if let Err(e) = run.save_now() {
        out.error(&e);
        save_error = true;
    }
    queue.discard_failed(None);
    close_pool(rt, &queue);

    let rels = |f: fn(&Action) -> bool| -> Vec<String> { prepared.plan.items.iter().filter(|i| f(&i.action)).map(|i| i.rel.clone()).collect() };
    let conflicts = rels(|a| *a == Action::Conflict);
    let cant_sync = rels(|a| matches!(a, Action::CantSync(_)));
    out.say(&cli::summary(&run.tally, &conflicts, &cant_sync));
    let code = cli::exit_code(&run.tally, conflicts.len(), cant_sync.len(), prepared.record_problem.is_some());
    // A run whose record couldn't be saved needs a look.
    if save_error { code.max(1) } else { code }
}

/// Prints each plan item (action and path) and the counts per action. Writes nothing.
fn print_dry_run(out: &mut Out, prepared: &sync_run::Prepared) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for it in &prepared.plan.items {
        let note = if it.checked { "" } else { " (not checked)" };
        println!("{}{note}: {}", action_label(it.action), it.rel);
        *counts.entry(action_label(it.action)).or_default() += 1;
    }
    let text = if prepared.in_sync || counts.is_empty() {
        "Already in sync".to_string()
    } else {
        counts.iter().map(|(label, n)| format!("{label}: {n}")).collect::<Vec<_>>().join(", ")
    };
    out.say(&format!("Dry run, nothing changed. {text}"));
}

/// Closes the queue's idle connections, waiting at most [`CLOSE_TIMEOUT`].
fn close_pool(rt: &tokio::runtime::Runtime, queue: &TransferQueue) {
    let pool = queue.pool.clone();
    let _ = rt.block_on(async move { tokio::time::timeout(CLOSE_TIMEOUT, pool.close_all()).await });
}
