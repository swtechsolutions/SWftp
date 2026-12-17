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
                    // Test servers without TLS: allowed for the session, as a user would.
                    Prompt::PlainFtp { reply, .. } => {
                        let _ = reply.send(TrustDecision::AcceptOnce);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    be
}

fn ctl() -> TransferCtl {
    TransferCtl { progress: Arc::new(AtomicU64::new(0)), cancel: Arc::new(AtomicBool::new(false)), limiter: None, ascii: false }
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
    // rename guard: an existing target is detected; a case-only change of the same file is
    // allowed on case-insensitive servers, but not when both names exist on case-sensitive ones
    let other = rjoin(&dir, "other.bin");
    c.upload(&src, &other, 0, &ctl()).await.expect("upload other");
    assert!(remote::rename_target_taken(&mut c, &renamed, &other).await.unwrap(), "existing target");
    let upper = rjoin(&dir, "RENAMED.bin");
    let taken = remote::rename_target_taken(&mut c, &renamed, &upper).await.unwrap();
    assert!(!taken, "case-only rename of a file with no differently-cased twin");
    c.delete_file(&other).await.expect("delete other");
    // an existing directory is a taken target too (S3 and FTP `stat` only see files)
    let sub3 = rjoin(&dir, "sub3");
    c.mkdir(&sub3).await.expect("mkdir sub3");
    assert!(remote::rename_target_taken(&mut c, &rjoin(&dir, "sub"), &sub3).await.unwrap(), "existing directory target");
    c.delete_dir(&sub3).await.expect("delete sub3");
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

// ---------------------------------------------------------------- proxy / charset / ASCII

use swftp::config::ProxyKind;
use swftp::remote::proxy::ProxyConfig;

/// Minimal proxy speaking HTTP CONNECT and SOCKS5 (no auth). Counts the tunnels it opens,
/// so tests can prove traffic really went through it.
async fn start_test_proxy() -> (u16, Arc<AtomicU64>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let count = Arc::new(AtomicU64::new(0));
    let c2 = count.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let c3 = c2.clone();
            tokio::spawn(async move {
                let mut first = [0u8; 1];
                if s.read_exact(&mut first).await.is_err() {
                    return;
                }
                let socks = first[0] == 5;
                let target = if socks {
                    let mut n = [0u8; 1];
                    s.read_exact(&mut n).await.unwrap();
                    let mut methods = vec![0u8; n[0] as usize];
                    s.read_exact(&mut methods).await.unwrap();
                    s.write_all(&[5, 0]).await.unwrap();
                    let mut h = [0u8; 4];
                    s.read_exact(&mut h).await.unwrap();
                    let host = match h[3] {
                        1 => {
                            let mut a = [0u8; 4];
                            s.read_exact(&mut a).await.unwrap();
                            std::net::Ipv4Addr::from(a).to_string()
                        }
                        3 => {
                            let mut len = [0u8; 1];
                            s.read_exact(&mut len).await.unwrap();
                            let mut d = vec![0u8; len[0] as usize];
                            s.read_exact(&mut d).await.unwrap();
                            String::from_utf8(d).unwrap()
                        }
                        _ => return,
                    };
                    let mut p = [0u8; 2];
                    s.read_exact(&mut p).await.unwrap();
                    format!("{host}:{}", u16::from_be_bytes(p))
                } else {
                    let mut head = vec![first[0]];
                    let mut b = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        s.read_exact(&mut b).await.unwrap();
                        head.push(b[0]);
                    }
                    String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap().to_string()
                };
                let Ok(mut up) = tokio::net::TcpStream::connect(&target).await else { return };
                if socks {
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                } else {
                    s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
                }
                c3.fetch_add(1, Ordering::Relaxed);
                let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
            });
        }
    });
    (port, count)
}

fn proxy_cfg(kind: ProxyKind, port: u16) -> Option<ProxyConfig> {
    Some(ProxyConfig { kind, host: "127.0.0.1".into(), port, user: String::new(), password: String::new() })
}

fn run_proxied(kind: ProxyKind, env: &str, protocol: Protocol, mode: FtpMode, label: &str) {
    let Ok(addr) = std::env::var(env) else {
        println!("{env} not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let mut s = site(protocol, &addr);
    s.encryption = FtpEncryption::Plain;
    s.ftp_mode = mode;
    rt.block_on(async {
        let (port, tunnels) = start_test_proxy().await;
        be.set_proxy(proxy_cfg(kind, port));
        println!("{label}");
        exercise(ConnectParams { site: s, password: "test".into() }, &be, "").await;
        let n = tunnels.load(Ordering::Relaxed);
        println!("  {n} connection(s) went through the proxy");
        // FTP: control + one per data transfer; SFTP: one per session (it reconnects once)
        assert!(n >= 2, "traffic did not go through the proxy");
    });
}

#[test]
#[ignore]
fn ftp_via_http_proxy() {
    run_proxied(ProxyKind::Http, "SWFTP_FTP", Protocol::Ftp, FtpMode::Passive, "FTP through HTTP CONNECT proxy (passive)");
}

#[test]
#[ignore]
fn ftp_via_socks5_proxy_epsv() {
    run_proxied(ProxyKind::Socks5, "SWFTP_FTP", Protocol::Ftp, FtpMode::ExtendedPassive, "FTP through SOCKS5 proxy (EPSV)");
}

#[test]
#[ignore]
fn ftp_active_via_proxy_falls_back_to_passive() {
    run_proxied(ProxyKind::Socks5, "SWFTP_FTP", Protocol::Ftp, FtpMode::Active, "FTP active mode through SOCKS5 proxy");
}

#[test]
#[ignore]
fn sftp_via_socks5_proxy() {
    run_proxied(ProxyKind::Socks5, "SWFTP_SFTP", Protocol::Sftp, FtpMode::Passive, "SFTP through SOCKS5 proxy");
}

#[test]
#[ignore]
fn sftp_via_http_proxy() {
    run_proxied(ProxyKind::Http, "SWFTP_SFTP", Protocol::Sftp, FtpMode::Passive, "SFTP through HTTP CONNECT proxy");
}

#[test]
#[ignore]
fn bypass_proxy_connects_directly() {
    let Ok(addr) = std::env::var("SWFTP_FTP") else { return };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let mut s = site(Protocol::Ftp, &addr);
    s.encryption = FtpEncryption::Plain;
    s.bypass_proxy = true;
    rt.block_on(async {
        let (port, tunnels) = start_test_proxy().await;
        be.set_proxy(proxy_cfg(ProxyKind::Http, port));
        let mut c = remote::connect(&ConnectParams { site: s, password: "test".into() }, &be).await.expect("connect");
        c.list("/").await.expect("list");
        c.close().await;
        assert_eq!(tunnels.load(Ordering::Relaxed), 0, "bypassed site must not use the proxy");
    });
}

#[test]
#[ignore]
fn s3_via_socks5_proxy() {
    let Ok(endpoint) = std::env::var("SWFTP_S3") else { return };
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
        let (port, tunnels) = start_test_proxy().await;
        be.set_proxy(proxy_cfg(ProxyKind::Socks5, port));
        let mut c = remote::connect(&p, &be).await.expect("connect (ListBuckets via proxy)");
        let bucket = format!("/swftp-px-{}", uuid::Uuid::new_v4().simple());
        c.mkdir(&bucket).await.expect("create bucket via proxy");
        assert!(c.list("/").await.unwrap().iter().any(|e| format!("/{}", e.name) == bucket));
        println!("S3 through SOCKS5 proxy (bucket {bucket})");
        exercise(p.clone(), &be, &bucket).await;
        c.delete_dir(&bucket).await.expect("delete bucket");
        let n = tunnels.load(Ordering::Relaxed);
        println!("  {n} connection(s) went through the proxy");
        assert!(n >= 1, "traffic did not go through the proxy");
    });
}

#[test]
#[ignore]
fn ftp_ascii_mode() {
    let Ok(addr) = std::env::var("SWFTP_FTP") else { return };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let mut s = site(Protocol::Ftp, &addr);
    s.encryption = FtpEncryption::Plain;
    rt.block_on(async {
        let mut c = remote::connect(&ConnectParams { site: s, password: "test".into() }, &be).await.expect("connect");
        let tmp = std::env::temp_dir().join(format!("swftp-ascii-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("unix.txt");
        std::fs::write(&src, b"line one\nline two\r\nline three\n").unwrap();
        let crlf: &[u8] = b"line one\r\nline two\r\nline three\r\n";
        let native: &[u8] = if cfg!(windows) { crlf } else { b"line one\nline two\nline three\n" };
        let mut ascii = ctl();
        ascii.ascii = true;
        c.upload(&src, "/ascii.txt", 0, &ascii).await.expect("ascii upload");
        // binary download shows what the server stored (its native line ends; it runs here)
        c.download("/ascii.txt", &tmp.join("raw.txt"), 0, &ctl()).await.expect("binary download");
        assert_eq!(std::fs::read(tmp.join("raw.txt")).unwrap(), native, "server stored converted text");
        c.download("/ascii.txt", &tmp.join("back.txt"), 0, &ascii).await.expect("ascii download");
        assert_eq!(std::fs::read(tmp.join("back.txt")).unwrap(), native, "ascii download gives local line ends");
        // and binary mode is restored afterwards: CR/LF bytes survive untouched
        let bin: Vec<u8> = (0..5000u32).map(|i| [b'\r', b'\n', b'x', 0][(i % 4) as usize]).collect();
        std::fs::write(tmp.join("bin.dat"), &bin).unwrap();
        c.upload(&tmp.join("bin.dat"), "/bin.dat", 0, &ctl()).await.expect("binary upload");
        c.download("/bin.dat", &tmp.join("bin-back.dat"), 0, &ctl()).await.expect("binary download 2");
        assert_eq!(std::fs::read(tmp.join("bin-back.dat")).unwrap(), bin, "binary transfer after ASCII is untouched");
        c.delete_file("/ascii.txt").await.unwrap();
        c.delete_file("/bin.dat").await.unwrap();
        c.close().await;
        let _ = std::fs::remove_dir_all(&tmp);
        println!("FTP ASCII mode OK");
    });
}

/// Needs a server that uses Latin-1 file names: SWFTP_FTP_LATIN1=host:port and its root
/// directory on disk in SWFTP_FTP_LATIN1_DIR.
#[test]
#[ignore]
fn ftp_latin1_charset() {
    let (Ok(addr), Ok(dir)) = (std::env::var("SWFTP_FTP_LATIN1"), std::env::var("SWFTP_FTP_LATIN1_DIR")) else {
        println!("SWFTP_FTP_LATIN1 / SWFTP_FTP_LATIN1_DIR not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    let mut s = site(Protocol::Ftp, &addr);
    s.encryption = FtpEncryption::Plain;
    s.charset = "windows-1252".into();
    rt.block_on(async {
        let mut c = remote::connect(&ConnectParams { site: s, password: "test".into() }, &be).await.expect("connect");
        let tmp = std::env::temp_dir().join(format!("swftp-cs-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("f.txt"), b"x").unwrap();
        let name = "café-Ñandú.txt";
        c.upload(&tmp.join("f.txt"), &format!("/{name}"), 0, &ctl()).await.expect("upload with accented name");
        assert!(std::path::Path::new(&dir).join(name).exists(), "server stored the name correctly (not mojibake)");
        assert!(c.list("/").await.unwrap().iter().any(|e| e.name == name), "listing decodes the name");
        let err = c.upload(&tmp.join("f.txt"), "/日本.txt", 0, &ctl()).await.expect_err("not representable in Latin-1");
        println!("  unrepresentable name rejected: {err:#}");
        c.delete_file(&format!("/{name}")).await.unwrap();
        c.close().await;
        let _ = std::fs::remove_dir_all(&tmp);
        println!("FTP Latin-1 file names OK");
    });
}

/// A server that answers "failure" instead of "no such file" for a missing file: the folder
/// listing decides, so new files can still be uploaded and nothing existing is overwritten.
#[test]
#[ignore]
fn sftp_missing_file_reported_as_failure() {
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = backend(&rt);
    rt.block_on(async {
        let mut c = remote::connect(&ConnectParams { site: site(Protocol::Sftp, &addr), password: "test".into() }, &be).await.unwrap();
        let dir = format!("/quirky-{}", uuid::Uuid::new_v4().simple());
        assert!(c.stat(&rjoin(&dir, "x")).await.unwrap().is_none(), "a missing folder holds nothing");
        c.mkdir(&dir).await.unwrap();
        assert!(c.stat(&rjoin(&dir, "new.txt")).await.unwrap().is_none(), "a missing file is absent");
        let tmp = std::env::temp_dir().join(format!("swftp-quirk-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, b"hello").unwrap();
        c.upload(&tmp, &rjoin(&dir, "new.txt"), 0, &ctl()).await.unwrap();
        assert_eq!(c.stat(&rjoin(&dir, "new.txt")).await.unwrap().map(|e| e.size), Some(5));
        let _ = std::fs::remove_file(&tmp);
    });
}
