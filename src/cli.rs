//! The logic of `swftp-cli`, kept apart from the binary so it can be tested.

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::backend::{OverwriteReply, Prompt};
use crate::config::{OverwriteAction, Site, SiteStore, SyncJob, TrustDecision};
use crate::model::LogonType;
use crate::sync::{Plan, SyncMode};
use crate::sync_run::Tally;

#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    List,
    Sync { job: String, dry_run: bool, allow_mass_delete: bool },
}

pub const USAGE: &str = "\
swftp-cli: run SWftp's saved sync jobs without the app

Usage:
  swftp-cli list                          List the saved sync jobs
  swftp-cli sync <job> [options]          Run a sync job
  swftp-cli --help                        Show this help

<job> is the job's name, or <site>/<job> when more than one site has a job of that name.
Names match ignoring case.

Options for sync:
  --dry-run             Show what would happen without changing anything
  --allow-mass-delete   Allow a sync that would delete most of the files on a side

Exit codes:
  0  Everything is done, or there was nothing to do
  1  Finished, but an item failed, a conflict was skipped, an item can't be synced,
     the sync record could not be read, or the sync record couldn't be saved
  2  The run did not start, or was stopped
";

/// Reads the command line (without the program name).
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first() else { return Ok(Command::Help) };
    match first.as_str() {
        "--help" | "-h" | "help" => Ok(Command::Help),
        "list" if args.len() == 1 => Ok(Command::List),
        "list" => Err("list takes no arguments".into()),
        "sync" => {
            let (mut job, mut dry_run, mut allow_mass_delete) = (None, false, false);
            for a in &args[1..] {
                match a.as_str() {
                    "--dry-run" => dry_run = true,
                    "--allow-mass-delete" => allow_mass_delete = true,
                    o if o.starts_with("--") => return Err(format!("unknown option {o}")),
                    name => {
                        if job.replace(name.to_string()).is_some() {
                            return Err("sync takes one job name".into());
                        }
                    }
                }
            }
            let job = job.ok_or("sync needs a job name")?;
            Ok(Command::Sync { job, dry_run, allow_mass_delete })
        }
        other => Err(format!("unknown command {other}")),
    }
}

/// Runs the tool, turning a crash into exit code 2 (the default would be 101) so a
/// scheduled task sees "the run did not happen". Unwinding drops the folder pair's lock.
pub fn run_guarded(f: impl FnOnce() -> i32 + std::panic::UnwindSafe) -> i32 {
    std::panic::catch_unwind(f).unwrap_or(2)
}

/// Finds a job by "<job>" or "<site>/<job>", ignoring case.
pub fn find_job(sites: &SiteStore, name: &str) -> Result<(Site, SyncJob), String> {
    let want = name.trim().to_lowercase();
    let mut found: Vec<(&Site, &SyncJob)> = Vec::new();
    for site in &sites.sites {
        for job in &site.sync_jobs {
            let job_name = job.name.trim().to_lowercase();
            let qualified = format!("{}/{job_name}", site.name.trim().to_lowercase());
            if job_name == want || qualified == want {
                found.push((site, job));
            }
        }
    }
    match found.as_slice() {
        [] => Err(format!("no sync job named \"{name}\" (run `swftp-cli list` to see them)")),
        [(s, j)] => Ok(((*s).clone(), (*j).clone())),
        many => {
            let names: Vec<String> = many.iter().map(|(s, j)| format!("{}/{}", s.name, j.name)).collect();
            Err(format!("more than one sync job is named \"{name}\"; use one of: {}", names.join(", ")))
        }
    }
}

fn mode_label(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::Upload => "Upload",
        SyncMode::Download => "Download",
        SyncMode::TwoWay => "Two-way",
    }
}

/// One line per saved job: site, job, mode, local folder, remote folder.
pub fn list_lines(sites: &SiteStore) -> Vec<String> {
    let mut lines = Vec::new();
    for site in &sites.sites {
        for job in &site.sync_jobs {
            lines.push(format!("{}  {}  {}  {}  {}", site.name, job.name, mode_label(job.options.mode), job.local, job.remote));
        }
    }
    lines
}

/// The password to connect with, or why the run can't start.
pub fn password_for(site: &Site) -> Result<String, String> {
    match site.logon {
        LogonType::AskPassword => Err("the site asks for its password at each connection, so it can't run unattended".into()),
        LogonType::Anonymous | LogonType::Agent => Ok(String::new()),
        LogonType::KeyFile => Ok(site.load_password().unwrap_or_default()),
        _ => site.load_password().ok_or_else(|| "no password is saved for this site".to_string()),
    }
}

/// The guard message, or `None` when the run may go ahead.
pub fn guard_refusal(plan: &Plan, allow_mass_delete: bool) -> Option<String> {
    let g = plan.guard.as_ref().filter(|_| !allow_mass_delete)?;
    let place = if g.on_server { "on the server" } else { "in the local folder" };
    Some(format!("This sync would delete {} of the {} files {place}; add --allow-mass-delete to allow it", g.deletes, g.files))
}

/// The warning when the two-way record can't be read. A dry run sets nothing aside, so it says
/// what a real run would do.
pub fn unreadable_record_warning(path: &str, why: &str, dry_run: bool) -> String {
    let then = if dry_run { "a real run would set it aside and be treated as a first sync" } else { "it is set aside and this run is treated as a first sync" };
    format!("Warning: the sync record {path} can't be read ({why}); {then}")
}

/// 0 when everything is done; 1 when an item failed, a conflict or can't-sync item was skipped,
/// or the record was unreadable. Items "changed since preview" or skipped for other reasons
/// are left for the next run.
pub fn exit_code(tally: &Tally, conflicts_skipped: usize, cant_sync: usize, record_problem: bool) -> i32 {
    i32::from(!tally.failed.is_empty() || conflicts_skipped > 0 || cant_sync > 0 || record_problem)
}

/// The counts, then each failed, skipped and can't-sync item by path.
pub fn summary(tally: &Tally, conflicts: &[String], cant_sync: &[String]) -> String {
    let counts = [
        (tally.uploaded, "uploaded"),
        (tally.downloaded, "downloaded"),
        (tally.folders_made, if tally.folders_made == 1 { "folder created" } else { "folders created" }),
        (tally.deleted, "deleted"),
        (tally.folders_deleted, if tally.folders_deleted == 1 { "folder deleted" } else { "folders deleted" }),
        (tally.changed_since_preview, "changed since preview"),
        (tally.other_skipped.len(), "skipped"),
        (tally.failed.len(), "failed"),
        (conflicts.len(), if conflicts.len() == 1 { "conflict skipped" } else { "conflicts skipped" }),
        (cant_sync.len(), "can't sync"),
    ];
    let parts: Vec<String> = counts.iter().filter(|(n, _)| *n > 0).map(|(n, l)| format!("{n} {l}")).collect();
    let mut out = if parts.is_empty() { "Nothing to do".to_string() } else { parts.join(", ") };
    for (path, err) in &tally.failed {
        out.push_str(&format!("\nFailed: {path}: {err}"));
    }
    for path in conflicts {
        out.push_str(&format!("\nConflict skipped: {path}"));
    }
    for path in cant_sync {
        out.push_str(&format!("\nCan't sync: {path}"));
    }
    for (path, why) in &tally.other_skipped {
        out.push_str(&format!("\nSkipped: {path}: {why}"));
    }
    out
}

/// How long an unattended run may go with no bytes moved and no item finished before it is
/// stopped (exit 2), so a scheduled task can't hang and keep the folder pair locked.
pub const STALL_LIMIT: Duration = Duration::from_secs(15 * 60);

/// Notices a run that has stopped moving.
pub struct Watchdog {
    limit: Duration,
    last: (usize, u64),
    since: std::time::Instant,
}

impl Watchdog {
    pub fn new(limit: Duration, now: std::time::Instant) -> Self {
        Self { limit, last: (0, 0), since: now }
    }

    /// `state` is (items done, bytes moved by running items). True once it has stayed the same
    /// for the limit.
    pub fn stalled(&mut self, state: (usize, u64), now: std::time::Instant) -> bool {
        if state != self.last {
            (self.last, self.since) = (state, now);
            return false;
        }
        now.duration_since(self.since) >= self.limit
    }
}

/// "sync-YYYYMMDD-HHMMSS-<safe job>.log".
pub fn log_file_name(job: &str, at: chrono::DateTime<chrono::Local>) -> String {
    let safe: String = job.chars().map(|c| if c.is_alphanumeric() && c.is_ascii() || "-_. ".contains(c) { c } else { '_' }).collect();
    let safe: String = safe.trim().chars().take(60).collect();
    let safe = if safe.is_empty() { "job" } else { safe.as_str() };
    format!("sync-{}-{safe}.log", at.format("%Y%m%d-%H%M%S"))
}

/// Deletes "sync-*.log" files in `dir` last modified more than `days` days before `now`.
pub fn prune_logs(dir: &Path, days: u64, now: SystemTime) -> usize {
    let Some(cutoff) = now.checked_sub(Duration::from_secs(days * 86400)) else { return 0 };
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("sync-") && name.ends_with(".log")) {
            continue;
        }
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < cutoff);
        if old && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

const NOT_TRUSTED: &str = "the server's identity isn't trusted yet: connect once in the app to accept it";

/// Answers a prompt without a person: trust is refused, a password isn't given. Returns the text to log.
pub fn answer_prompt(p: Prompt) -> String {
    match p {
        Prompt::HostKey { reply, .. } | Prompt::Certificate { reply, .. } => {
            let _ = reply.send(TrustDecision::Reject);
            NOT_TRUSTED.to_string()
        }
        Prompt::PlainFtp { reply, .. } => {
            let _ = reply.send(TrustDecision::Reject);
            "the server doesn't offer encryption, and plain FTP hasn't been allowed for it: connect once in the app to allow it, or set the site's encryption to plain FTP".to_string()
        }
        Prompt::Password { reply, .. } => {
            let _ = reply.send(None);
            "the server asked for a password that can't be given unattended".to_string()
        }
        Prompt::Overwrite { reply, .. } => {
            let _ = reply.send(OverwriteReply { action: OverwriteAction::Overwrite, apply_to_all: false, new_name: None });
            "a file already exists; overwriting it".to_string()
        }
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn watchdog_trips_only_after_a_long_time_without_any_movement() {
        let start = Instant::now();
        let mut w = Watchdog::new(Duration::from_secs(60), start);
        assert!(!w.stalled((0, 0), start + Duration::from_secs(59)));
        // Bytes moved: the clock starts again.
        assert!(!w.stalled((0, 100), start + Duration::from_secs(59)));
        assert!(!w.stalled((0, 100), start + Duration::from_secs(118)));
        // An item finished: likewise.
        assert!(!w.stalled((1, 100), start + Duration::from_secs(118)));
        assert!(w.stalled((1, 100), start + Duration::from_secs(178)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Site, SiteStore, SyncJob};
    use crate::model::LogonType;
    use crate::sync::{Guard, Plan, SyncMode, SyncOptions};
    use crate::sync_run::Tally;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_rules() {
        assert_eq!(parse_args(&args(&[])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["list"])), Ok(Command::List));
        assert_eq!(parse_args(&args(&["sync", "Nightly"])), Ok(Command::Sync { job: "Nightly".into(), dry_run: false, allow_mass_delete: false }));
        assert_eq!(
            parse_args(&args(&["sync", "Nightly", "--dry-run", "--allow-mass-delete"])),
            Ok(Command::Sync { job: "Nightly".into(), dry_run: true, allow_mass_delete: true })
        );
        for bad in [&["sync"][..], &["sync", "a", "b"], &["sync", "a", "--force"], &["frob"]] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    fn job(name: &str) -> SyncJob {
        SyncJob { name: name.into(), local: "C:/l".into(), remote: "/r".into(), options: SyncOptions::default() }
    }

    fn site(name: &str, jobs: &[&str]) -> Site {
        Site { name: name.into(), sync_jobs: jobs.iter().map(|j| job(j)).collect(), ..Site::default() }
    }

    #[test]
    fn find_job_rules() {
        let store = SiteStore { sites: vec![site("Web", &["Nightly", "Deploy"]), site("Backup", &["Nightly"]), site("A/B", &["J"])], folders: vec![] };
        let (s, j) = find_job(&store, "deploy").unwrap();
        assert_eq!((s.name.as_str(), j.name.as_str()), ("Web", "Deploy"));
        let e = find_job(&store, "Nightly").unwrap_err();
        assert!(e.contains("Web/Nightly") && e.contains("Backup/Nightly"), "{e}");
        let (s, _) = find_job(&store, "backup/nightly").unwrap();
        assert_eq!(s.name, "Backup");
        assert!(find_job(&store, "nope").is_err());
        let (s, j) = find_job(&store, "A/B/J").unwrap();
        assert_eq!((s.name.as_str(), j.name.as_str()), ("A/B", "J"));
    }

    #[test]
    fn find_job_ignores_spaces_around_saved_names() {
        let store = SiteStore { sites: vec![site(" Web ", &[" Nightly "])], folders: vec![] };
        assert_eq!(find_job(&store, "nightly").unwrap().1.name, " Nightly ");
        assert_eq!(find_job(&store, "web/nightly").unwrap().0.name, " Web ");
    }

    #[test]
    fn a_panic_exits_with_code_2() {
        assert_eq!(run_guarded(|| 1), 1);
        assert_eq!(run_guarded(|| panic!("test panic")), 2);
    }

    #[test]
    fn list_lines_show_each_job() {
        let mut s = site("Web", &["Nightly"]);
        s.sync_jobs[0].options.mode = SyncMode::TwoWay;
        let lines = list_lines(&SiteStore { sites: vec![s], folders: vec![] });
        assert_eq!(lines.len(), 1);
        for part in ["Web", "Nightly", "Two-way", "C:/l", "/r"] {
            assert!(lines[0].contains(part), "{}", lines[0]);
        }
    }

    #[test]
    fn password_rules() {
        let make = |logon, pw: Option<&str>| Site { id: uuid::Uuid::new_v4(), logon, fallback_password: pw.map(String::from), ..Site::default() };
        assert!(password_for(&make(LogonType::AskPassword, Some("x"))).unwrap_err().contains("unattended"));
        assert_eq!(password_for(&make(LogonType::Anonymous, None)), Ok(String::new()));
        assert_eq!(password_for(&make(LogonType::Anonymous, Some("x"))), Ok(String::new()));
        assert_eq!(password_for(&make(LogonType::Agent, Some("x"))), Ok(String::new()));
        assert_eq!(password_for(&make(LogonType::KeyFile, None)), Ok(String::new()));
        assert_eq!(password_for(&make(LogonType::KeyFile, Some("pp"))), Ok("pp".into()));
        assert_eq!(password_for(&make(LogonType::Normal, Some("pw"))), Ok("pw".into()));
        assert_eq!(password_for(&make(LogonType::Normal, None)), Err("no password is saved for this site".into()));
    }

    #[test]
    fn guard_stops_before_anything_changes() {
        let mut plan = Plan::default();
        assert_eq!(guard_refusal(&plan, false), None);
        plan.guard = Some(Guard { on_server: true, deletes: 12, files: 12 });
        assert_eq!(
            guard_refusal(&plan, false).as_deref(),
            Some("This sync would delete 12 of the 12 files on the server; add --allow-mass-delete to allow it")
        );
        assert_eq!(guard_refusal(&plan, true), None);
        plan.guard = Some(Guard { on_server: false, deletes: 3, files: 4 });
        assert_eq!(
            guard_refusal(&plan, false).as_deref(),
            Some("This sync would delete 3 of the 4 files in the local folder; add --allow-mass-delete to allow it")
        );
    }

    #[test]
    fn exit_code_rules() {
        assert_eq!(exit_code(&Tally::default(), 0, 0, false), 0);
        assert_eq!(exit_code(&Tally { changed_since_preview: 2, ..Tally::default() }, 0, 0, false), 0);
        assert_eq!(exit_code(&Tally { other_skipped: vec![("a".into(), "r".into())], ..Tally::default() }, 0, 0, false), 0);
        assert_eq!(exit_code(&Tally { failed: vec![("a".into(), "e".into())], ..Tally::default() }, 0, 0, false), 1);
        assert_eq!(exit_code(&Tally::default(), 1, 0, false), 1);
        assert_eq!(exit_code(&Tally::default(), 0, 1, false), 1);
        assert_eq!(exit_code(&Tally::default(), 0, 0, true), 1);
    }

    #[test]
    fn summary_mentions_every_nonzero_count() {
        let t = Tally {
            uploaded: 3,
            downloaded: 2,
            folders_made: 1,
            deleted: 4,
            folders_deleted: 2,
            changed_since_preview: 5,
            other_skipped: vec![("skip.txt".into(), "too odd".into())],
            failed: vec![("bad.txt".into(), "denied".into())],
        };
        let s = summary(&t, &["conf.txt".into()], &["cant.txt".into()]);
        for part in [
            "3 uploaded",
            "2 downloaded",
            "1 folder created",
            "4 deleted",
            "2 folders deleted",
            "5 changed since preview",
            "1 failed",
            "1 conflict skipped",
            "1 can't sync",
            "1 skipped",
            "bad.txt",
            "denied",
            "conf.txt",
            "cant.txt",
            "skip.txt",
            "too odd",
        ] {
            assert!(s.contains(part), "missing {part:?} in:\n{s}");
        }
        assert!(!summary(&Tally::default(), &[], &[]).contains("uploaded"));
        assert!(summary(&Tally { folders_deleted: 1, ..Tally::default() }, &[], &[]).starts_with("1 folder deleted"));
        assert!(summary(&Tally { folders_deleted: 2, ..Tally::default() }, &[], &[]).starts_with("2 folders deleted"));
    }

    #[test]
    fn log_file_name_is_safe() {
        use chrono::TimeZone;
        let at = chrono::Local.with_ymd_and_hms(2026, 12, 9, 1, 2, 3).unwrap();
        assert_eq!(log_file_name("Nightly backup", at), "sync-20261209-010203-Nightly backup.log");
        assert_eq!(log_file_name("a/b:c*?", at), "sync-20261209-010203-a_b_c__.log");
        assert_eq!(log_file_name("  ", at), "sync-20261209-010203-job.log");
        assert!(log_file_name(&"x".repeat(100), at).len() <= "sync-20261209-010203-.log".len() + 60);
    }

    #[test]
    fn prune_logs_keeps_recent_and_other_files() {
        let dir = std::env::temp_dir().join(format!("swftp-cli-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now();
        let old = now - std::time::Duration::from_secs(40 * 86400);
        for (name, mtime) in [("sync-x.log", old), ("sync-y.log", now), ("other.txt", old)] {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_modified(mtime).unwrap();
        }
        assert_eq!(prune_logs(&dir, 30, now), 1);
        assert!(!dir.join("sync-x.log").exists());
        assert!(dir.join("sync-y.log").exists());
        assert!(dir.join("other.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_record_warning_says_what_a_dry_run_does() {
        let real = unreadable_record_warning("C:/r.json", "bad json", false);
        assert_eq!(real, "Warning: the sync record C:/r.json can't be read (bad json); it is set aside and this run is treated as a first sync");
        let dry = unreadable_record_warning("C:/r.json", "bad json", true);
        assert_eq!(dry, "Warning: the sync record C:/r.json can't be read (bad json); a real run would set it aside and be treated as a first sync");
    }

    #[test]
    fn usage_names_every_exit_code_reason() {
        assert!(USAGE.contains("or the sync record couldn't be saved"), "{USAGE}");
    }

    #[test]
    fn answer_prompt_rejects_trust() {
        use crate::backend::Prompt;
        use crate::config::TrustDecision;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let text = answer_prompt(Prompt::HostKey { host: "h".into(), algorithm: "a".into(), fingerprint: "f".into(), changed_from: None, reply: tx });
        assert!(text.contains("the server's identity isn't trusted yet: connect once in the app to accept it"), "{text}");
        assert_eq!(rx.blocking_recv().unwrap(), TrustDecision::Reject);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let text = answer_prompt(Prompt::Certificate { host: "h".into(), fingerprint: "f".into(), subject: "s".into(), error: "e".into(), reply: tx });
        assert!(text.contains("isn't trusted yet"));
        assert_eq!(rx.blocking_recv().unwrap(), TrustDecision::Reject);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let text = answer_prompt(Prompt::PlainFtp { host: "h:21".into(), reply: tx });
        assert!(text.contains("doesn't offer encryption"), "{text}");
        assert_eq!(rx.blocking_recv().unwrap(), TrustDecision::Reject);
        let (tx, rx) = tokio::sync::oneshot::channel();
        answer_prompt(Prompt::Password { site_name: "s".into(), message: "m".into(), reply: tx });
        assert_eq!(rx.blocking_recv().unwrap(), None);
    }
}
