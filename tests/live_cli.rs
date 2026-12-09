//! `swftp-cli` against a live SFTP server (see live_protocols.rs):
//!
//!   python tests/servers.py <root-dir>
//!   SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_cli -- --ignored --nocapture

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use swftp::backend::{Backend, Prompt};
use swftp::config::{Site, SiteStore, SyncJob, TrustDecision};
use swftp::model::{LogonType, Protocol};
use swftp::remote::{self, ConnectParams};
use swftp::sync::{SyncMode, SyncOptions};

const JOB: &str = "CLI test job";
const MIRROR: &str = "CLI mirror job";
const TWO_WAY: &str = "CLI two-way job";

fn run_cli(config: &Path, args: &[&str]) -> (i32, String) {
    let Output { status, stdout, stderr } = Command::new(env!("CARGO_BIN_EXE_swftp-cli"))
        .env("SWFTP_CONFIG_DIR", config)
        .args(args)
        .output()
        .expect("run swftp-cli");
    let text = format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    println!("swftp-cli {args:?} -> {:?}\n{text}", status.code());
    (status.code().unwrap_or(-1), text)
}

/// The names in a remote folder.
fn remote_names(rt: &tokio::runtime::Runtime, be: &Backend, params: &ConnectParams, dir: &str) -> Vec<String> {
    rt.block_on(async {
        let mut c = remote::connect(params, be).await.unwrap();
        let mut names: Vec<String> = c.list(dir).await.unwrap().into_iter().map(|e| e.name).collect();
        c.close().await;
        names.sort();
        names
    })
}

#[test]
#[ignore]
fn cli_runs_a_saved_upload_job() {
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let tmp = std::env::temp_dir().join(format!("swftp-cli-{}", uuid::Uuid::new_v4().simple()));
    let config = tmp.join("config");
    std::fs::create_dir_all(&config).unwrap();
    // This process's trust store and sites live in the temp config too, never the user's.
    // SAFETY: set before any other thread of this test binary starts.
    unsafe { std::env::set_var("SWFTP_CONFIG_DIR", &config) };

    // Trust the test server's (per-run) host key "always", which writes it to the temp
    // config's trust.json, as connecting once in the app would.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = Backend::new(rt.handle().clone(), egui::Context::default(), 15);
    let be2 = be.clone();
    rt.spawn(async move {
        loop {
            while let Some(p) = be2.take_prompt() {
                match p {
                    Prompt::HostKey { reply, .. } => {
                        let _ = reply.send(TrustDecision::AcceptAlways);
                    }
                    other => drop(other),
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let (host, port) = addr.rsplit_once(':').unwrap();
    let site = Site {
        id: uuid::Uuid::new_v4(),
        name: "cli-test".into(),
        protocol: Protocol::Sftp,
        host: host.into(),
        port: port.parse().unwrap(),
        user: "test".into(),
        logon: LogonType::Normal,
        fallback_password: Some("test".into()),
        exclusions: Some(vec![]),
        ..Site::default()
    };
    let params = Arc::new(ConnectParams { site: site.clone(), password: "test".into() });
    let remote_base = format!("/cli-{}", uuid::Uuid::new_v4().simple());
    rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        c.mkdir(&remote_base).await.unwrap();
        c.close().await;
    });
    assert!(config.join("trust.json").exists(), "host key trusted in the temp config");

    let local = tmp.join("local");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("a.txt"), "first file").unwrap();
    std::fs::write(local.join("b.txt"), "second file, a bit longer").unwrap();

    let job = SyncJob {
        name: JOB.into(),
        local: local.to_string_lossy().into_owned(),
        remote: remote_base.clone(),
        options: SyncOptions { mode: SyncMode::Upload, delete: false },
    };
    // A mirror from an empty folder would delete everything on the server: the guard trips.
    let empty = tmp.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let mirror = SyncJob {
        name: MIRROR.into(),
        local: empty.to_string_lossy().into_owned(),
        remote: remote_base.clone(),
        options: SyncOptions { mode: SyncMode::Upload, delete: true },
    };
    let site_id = site.id;
    let store = SiteStore { sites: vec![Site { sync_jobs: vec![job, mirror], ..site }], folders: vec![] };
    store.save().unwrap();

    // list
    let (code, out) = run_cli(&config, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains(JOB) && out.contains("cli-test") && out.contains(&remote_base), "{out}");

    // First run uploads both files, and writes a log.
    let (code, out) = run_cli(&config, &["sync", JOB]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("2 uploaded"), "{out}");
    assert_eq!(remote_names(&rt, &be, &params, &remote_base), ["a.txt", "b.txt"]);
    let logs: Vec<_> = std::fs::read_dir(config.join("logs"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("sync-") && n.ends_with(".log"))
        .collect();
    assert_eq!(logs.len(), 1, "{logs:?}");
    let log = std::fs::read_to_string(config.join("logs").join(&logs[0])).unwrap();
    assert!(log.contains("2 uploaded"), "the summary is in the log:\n{log}");

    // Second run: nothing to do.
    let (code, out) = run_cli(&config, &["sync", &JOB.to_lowercase()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Already in sync"), "{out}");

    // A dry run names the new file and changes nothing.
    std::fs::write(local.join("c.txt"), "third").unwrap();
    let (code, out) = run_cli(&config, &["sync", JOB, "--dry-run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("c.txt"), "{out}");
    assert_eq!(remote_names(&rt, &be, &params, &remote_base), ["a.txt", "b.txt"], "a dry run uploads nothing");

    // The next real run uploads it.
    let (code, out) = run_cli(&config, &["sync", JOB]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("1 uploaded"), "{out}");
    assert_eq!(remote_names(&rt, &be, &params, &remote_base), ["a.txt", "b.txt", "c.txt"]);

    // A dry run that trips the guard still shows the plan, then refuses; nothing changes.
    let (code, out) = run_cli(&config, &["sync", MIRROR, "--dry-run"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("Delete on the server: a.txt"), "the planned deletes are listed:
{out}");
    assert!(out.contains("add --allow-mass-delete"), "{out}");
    let (code, out) = run_cli(&config, &["sync", MIRROR]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("add --allow-mass-delete"), "{out}");
    assert_eq!(remote_names(&rt, &be, &params, &remote_base), ["a.txt", "b.txt", "c.txt"], "the guard deletes nothing");
    assert!(!config.join("sync").read_dir().is_ok_and(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json"))), "no record written");

    // An unknown job doesn't start, and says why in a log file too (Task Scheduler keeps no
    // console output).
    let (code, out) = run_cli(&config, &["sync", "no such job"]);
    assert_eq!(code, 2, "{out}");
    let log = log_named(&config, "no such job").expect("a log for the refused run");
    assert!(log.contains("no sync job named \"no such job\""), "{log}");

    // A folder pair another run holds doesn't start.
    let held = swftp::sync_run::lock_pair(site_id, &local, &remote_base).unwrap().expect("free");
    let (code, out) = run_cli(&config, &["sync", JOB]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains(swftp::sync_run::PAIR_BUSY), "{out}");
    drop(held);

    // Two-way: the first run syncs and writes the pair's record, the second finds nothing to do.
    let two_local = tmp.join("two-way");
    std::fs::create_dir_all(&two_local).unwrap();
    std::fs::write(two_local.join("t.txt"), "two-way file").unwrap();
    let two_remote = format!("{remote_base}/two-way");
    rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        c.mkdir(&two_remote).await.unwrap();
        c.close().await;
    });
    let mut store = SiteStore::load();
    store.sites[0].sync_jobs.push(SyncJob {
        name: TWO_WAY.into(),
        local: two_local.to_string_lossy().into_owned(),
        remote: two_remote.clone(),
        options: SyncOptions { mode: SyncMode::TwoWay, delete: true },
    });
    store.save().unwrap();
    let (code, out) = run_cli(&config, &["sync", TWO_WAY]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("1 uploaded"), "{out}");
    assert_eq!(remote_names(&rt, &be, &params, &two_remote), ["t.txt"]);
    let records = std::fs::read_dir(config.join("sync")).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")).count();
    assert_eq!(records, 1, "the two-way record is written");
    let (code, out) = run_cli(&config, &["sync", TWO_WAY]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Already in sync"), "{out}");

    let _ = std::fs::remove_dir_all(&tmp);
}

/// The text of the log whose file name contains `part`.
fn log_named(config: &Path, part: &str) -> Option<String> {
    let entry = std::fs::read_dir(config.join("logs")).ok()?.flatten().find(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        n.starts_with("sync-") && n.ends_with(".log") && n.contains(part)
    })?;
    std::fs::read_to_string(entry.path()).ok()
}
