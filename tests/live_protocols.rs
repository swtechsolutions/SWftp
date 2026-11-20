//! End-to-end protocol tests against live servers. Ignored by default; run with
//!
//!   SWFTP_FTP=127.0.0.1:2121 SWFTP_SFTP=127.0.0.1:2222 SWFTP_S3=http://127.0.0.1:9000 \
//!   cargo test --test live_protocols -- --ignored --nocapture --test-threads=1
//!
//! FTP/SFTP use user `test` / password `test`; S3 uses any key pair (e.g. moto).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use swftp::backend::{Backend, OverwriteReply, Prompt, TransferCtl};
use swftp::config::{OverwriteAction, Site, TrustDecision};
use swftp::model::{FtpEncryption, FtpMode, LogonType, Protocol, rjoin};
use swftp::remote::{self, ConnectParams};

fn backend(rt: &tokio::runtime::Runtime) -> Backend {
    let be = Backend::new(rt.handle().clone(), egui::Context::default(), 15);
    // Auto-answer interactive prompts (host keys / certificates) like a user clicking "OK once".
    let be2 = be.clone();
    rt.spawn(async move {
        loop {
            while let Some(p) = be2.take_prompt() {
                match p {
                    Prompt::HostKey { fingerprint, reply, .. } => {
                        println!("  [prompt] host key {fingerprint} -> accept once");
                        let _ = reply.send(TrustDecision::AcceptOnce);
                    }
                    Prompt::Certificate { fingerprint, reply, .. } => {
                        println!("  [prompt] certificate {fingerprint} -> accept once");
                        let _ = reply.send(TrustDecision::AcceptOnce);
                    }
                    Prompt::Overwrite { reply, .. } => {
                        let _ = reply.send(OverwriteReply { action: OverwriteAction::Overwrite, apply_to_all: false, new_name: None });
                    }
                    Prompt::Password { reply, .. } => {
                        let _ = reply.send(None);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    be
}

fn ctl() -> TransferCtl {
    TransferCtl { progress: Arc::new(AtomicU64::new(0)), cancel: Arc::new(AtomicBool::new(false)), limiter: None }
}

/// Full round trip: mkdir, upload, list, stat, resume-upload, download, resume-download,
/// cancel, rename (file + dir), chmod, recursive delete.
async fn exercise(p: ConnectParams, be: &Backend, base: &str) {
    let mut c = remote::connect(&p, be).await.expect("connect");
    let home = c.home().await.expect("home");
    println!("  home = {home}");
    let base = if base.is_empty() { home.clone() } else { base.to_string() };
    let dir = rjoin(&base, &format!("swftp-test-{}", uuid::Uuid::new_v4().simple()));
    c.mkdir(&dir).await.expect("mkdir");
    c.mkdir(&rjoin(&dir, "sub")).await.expect("mkdir sub");

    let tmp = std::env::temp_dir().join(format!("swftp-it-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let src = tmp.join("src.bin");
    std::fs::write(&src, &data).unwrap();

    // upload
    let remote_file = rjoin(&dir, "file one.bin");
    let k = ctl();
    c.upload(&src, &remote_file, 0, &k).await.expect("upload");
    assert_eq!(k.progress.load(Ordering::Relaxed), data.len() as u64);
    c.upload(&src, &rjoin(&dir, "sub/nested.txt"), 0, &ctl()).await.expect("upload nested");

    // list + stat
    let list = c.list(&dir).await.expect("list");
    let names: Vec<_> = list.iter().map(|e| (e.name.clone(), e.is_dir(), e.size)).collect();
    println!("  list = {names:?}");
    assert!(list.iter().any(|e| e.name == "file one.bin" && !e.is_dir() && e.size == data.len() as u64));
    assert!(list.iter().any(|e| e.name == "sub" && e.is_dir()));
    let st = c.stat(&remote_file).await.expect("stat").expect("exists");
    assert_eq!(st.size, data.len() as u64);
    assert!(c.stat(&rjoin(&dir, "missing")).await.expect("stat missing").is_none());

    // resumed upload (where supported): upload first part, then resume from offset
    if c.capabilities().resume_upload {
        let half = tmp.join("half.bin");
        std::fs::write(&half, &data[..100_000]).unwrap();
        let r2 = rjoin(&dir, "resumed.bin");
        c.upload(&half, &r2, 0, &ctl()).await.expect("upload half");
        c.upload(&src, &r2, 100_000, &ctl()).await.expect("resume upload");
        let back = tmp.join("resumed-back.bin");
        c.download(&r2, &back, 0, &ctl()).await.expect("download resumed");
        assert_eq!(std::fs::read(&back).unwrap(), data, "resumed upload content mismatch");
        println!("  resume upload OK");
    }

    // download + resumed download
    let dst = tmp.join("dst.bin");
    c.download(&remote_file, &dst, 0, &ctl()).await.expect("download");
    assert_eq!(std::fs::read(&dst).unwrap(), data, "download content mismatch");
    std::fs::write(&dst, &data[..123_456]).unwrap();
    c.download(&remote_file, &dst, 123_456, &ctl()).await.expect("resume download");
    assert_eq!(std::fs::read(&dst).unwrap(), data, "resumed download content mismatch");
    println!("  download + resume download OK");

    // cancellation is reported as such (on its own file: a Windows test server may keep
    // the aborted file open for a moment, which would make a later rename fail)
    let cancel_file = rjoin(&dir, "cancel-me.bin");
    c.upload(&src, &cancel_file, 0, &ctl()).await.expect("upload for cancel");
    // Throttle to 200 KB/s with the speed limiter and cancel mid-transfer, like a user would.
    let mut k = ctl();
    k.limiter = Some(Arc::new(swftp::backend::RateLimiter::new(200 * 1024)));
    let (cancel, progress) = (k.cancel.clone(), k.progress.clone());
    tokio::spawn(async move {
        while progress.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.store(true, Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let r = c.download(&cancel_file, &tmp.join("cancelled.bin"), 0, &k).await;
    let got = k.progress.load(Ordering::Relaxed);
    assert!(r.is_err() && swftp::backend::is_cancelled(&r.unwrap_err()), "expected cancellation");
    assert!(got > 0 && got < data.len() as u64, "cancelled mid-transfer (got {got} bytes)");
    // the limiter must have slowed things down: >= ~0.25s for what we received
    assert!(started.elapsed() >= Duration::from_millis(250), "speed limit not applied");
    println!("  speed-limited cancel OK ({got} of {} bytes in {:?})", data.len(), started.elapsed());

    // the transfer engine discards connections after errors, so do the same here
    c.close().await;
    let mut c = remote::connect(&p, be).await.expect("reconnect after cancel");
    // Some servers (notably on Windows) keep an aborted file open for a while; deleting it
    // fails with 550 until they notice. Retry like a user would.
    let start = std::time::Instant::now();
    loop {
        match c.delete_file(&cancel_file).await {
            Ok(()) => break,
            Err(e) if start.elapsed() < Duration::from_secs(20) => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => panic!("could not delete aborted file: {e}"),
        }
    }
    println!("  aborted file released by server after {:?}", start.elapsed());

    // rename file and directory
    let renamed = rjoin(&dir, "renamed.bin");
    c.rename(&remote_file, &renamed, false).await.expect("rename file");
    assert!(c.stat(&renamed).await.unwrap().is_some());
    let sub2 = rjoin(&dir, "sub2");
    c.rename(&rjoin(&dir, "sub"), &sub2, true).await.expect("rename dir");
    let l = c.list(&sub2).await.expect("list sub2");
    assert!(l.iter().any(|e| e.name == "nested.txt"), "nested file moved with directory");
    println!("  rename OK");

    if c.capabilities().chmod {
        match c.chmod(&renamed, 0o640).await {
            Ok(()) => println!("  chmod OK"),
            Err(e) => println!("  chmod refused by server: {e}"),
        }
    }

    // recursive delete
    remote::delete_recursive(&mut c, &dir, true, be, "test").await.expect("recursive delete");
    let parent = c.list(&base).await.expect("list base");
    assert!(!parent.iter().any(|e| rjoin(&base, &e.name) == dir), "directory deleted");
    println!("  recursive delete OK");
    c.close().await;
    let _ = std::fs::remove_dir_all(&tmp);
}

fn site(protocol: Protocol, hostport: &str) -> Site {
    let (host, port) = hostport.rsplit_once(':').unwrap();
    Site {
        name: format!("{protocol:?}"),
        protocol,
        host: host.into(),
        port: port.parse().unwrap(),
        user: "test".into(),
        logon: LogonType::Normal,
        ..Site::default()
    }
}

fn run_ftp(enc: FtpEncryption, mode: FtpMode, label: &str) {
    let Ok(addr) = std::env::var("SWFTP_FTP") else {
        println!("SWFTP_FTP not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let mut s = site(Protocol::Ftp, &addr);
    s.encryption = enc;
    s.ftp_mode = mode;
    println!("{label}");
    rt.block_on(exercise(ConnectParams { site: s, password: "test".into() }, &be, ""));
}

#[test]
#[ignore]
fn ftp_plain_passive() {
    run_ftp(FtpEncryption::Plain, FtpMode::Passive, "FTP plain / passive");
}

#[test]
#[ignore]
fn ftp_plain_epsv() {
    run_ftp(FtpEncryption::Plain, FtpMode::ExtendedPassive, "FTP plain / EPSV");
}

#[test]
#[ignore]
fn ftp_plain_active() {
    run_ftp(FtpEncryption::Plain, FtpMode::Active, "FTP plain / active");
}

#[test]
#[ignore]
fn ftps_explicit() {
    run_ftp(FtpEncryption::RequireExplicit, FtpMode::Passive, "FTPS explicit (self-signed certificate)");
}

#[test]
#[ignore]
fn ftp_tls_if_available() {
    run_ftp(FtpEncryption::ExplicitIfAvailable, FtpMode::Passive, "FTP with TLS if available");
}

#[test]
#[ignore]
fn sftp_password() {
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    println!("SFTP");
    rt.block_on(exercise(ConnectParams { site: site(Protocol::Sftp, &addr), password: "test".into() }, &be, ""));
}

#[test]
#[ignore]
fn s3_compatible() {
    let Ok(endpoint) = std::env::var("SWFTP_S3") else {
        println!("SWFTP_S3 not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let s = Site {
        name: "S3".into(),
        protocol: Protocol::S3,
        s3_endpoint: endpoint,
        s3_region: "us-east-1".into(),
        s3_path_style: true,
        user: "testing".into(),
        logon: LogonType::Normal,
        ..Site::default()
    };
    let p = ConnectParams { site: s, password: "testing".into() };
    rt.block_on(async {
        let mut c = remote::connect(&p, &be).await.expect("connect");
        // mkdir at the root creates a bucket
        let bucket = format!("/swftp-it-{}", uuid::Uuid::new_v4().simple());
        c.mkdir(&bucket).await.expect("create bucket");
        let roots = c.list("/").await.expect("list buckets");
        assert!(roots.iter().any(|e| format!("/{}", e.name) == bucket), "bucket listed");
        println!("S3 (bucket {bucket})");
        exercise(p.clone(), &be, &bucket).await;
        c.delete_dir(&bucket).await.expect("delete bucket");
        println!("  bucket deleted");
    });
}
