//! Transfer-queue engine test against a live SFTP server (see live_protocols.rs):
//!
//!   SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_queue -- --ignored --nocapture

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use swftp::backend::{Backend, OverwriteReply, Prompt};
use swftp::config::{OverwriteAction, Settings, Site, TrustDecision};
use swftp::exclude::Exclusions;
use swftp::local;
use swftp::model::{LogonType, Protocol, rjoin};
use swftp::remote::{self, ConnectParams};
use swftp::transfer::{After, Direction, Kind, NewTransfer, Status, TransferQueue};

fn run_queue(q: &mut TransferQueue, be: &Backend, settings: &Settings) {
    let start = Instant::now();
    loop {
        q.pump(be, settings);
        q.poll(settings.retries);
        if q.active.is_empty() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "queue did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn write_tree(root: &Path) {
    std::fs::create_dir_all(root.join("a/b/c")).unwrap();
    std::fs::create_dir_all(root.join("empty-dir")).unwrap();
    for (i, p) in ["top.txt", "a/one.bin", "a/b/two.bin", "a/b/c/three.bin"].iter().enumerate() {
        let data: Vec<u8> = (0..(50_000 * (i + 1))).map(|x| (x % 253) as u8).collect();
        std::fs::write(root.join(p), data).unwrap();
    }
}

#[test]
#[ignore]
fn queue_upload_download_tree() {
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = Backend::new(rt.handle().clone(), egui::Context::default(), 15);
    // answer prompts: trust the host key; for overwrite prompts choose Skip + apply to all
    let be2 = be.clone();
    let overwrite_prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let op2 = overwrite_prompts.clone();
    rt.spawn(async move {
        loop {
            while let Some(p) = be2.take_prompt() {
                match p {
                    Prompt::HostKey { reply, .. } => {
                        let _ = reply.send(TrustDecision::AcceptOnce);
                    }
                    Prompt::Overwrite { reply, .. } => {
                        op2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = reply.send(OverwriteReply { action: OverwriteAction::Skip, apply_to_all: true, new_name: None });
                    }
                    Prompt::Certificate { reply, .. } => {
                        let _ = reply.send(TrustDecision::Reject);
                    }
                    Prompt::Password { reply, .. } => {
                        let _ = reply.send(None);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });

    let (host, port) = addr.rsplit_once(':').unwrap();
    let site = Site {
        name: "queue-test".into(),
        protocol: Protocol::Sftp,
        host: host.into(),
        port: port.parse().unwrap(),
        user: "test".into(),
        logon: LogonType::Normal,
        ..Site::default()
    };
    let params = Arc::new(ConnectParams { site, password: "test".into() });
    let settings = Settings { concurrent_transfers: 3, ..Settings::default() };

    let tmp = std::env::temp_dir().join(format!("swftp-q-{}", uuid::Uuid::new_v4().simple()));
    let src = tmp.join("tree");
    write_tree(&src);
    let remote_base = format!("/q-{}", uuid::Uuid::new_v4().simple());

    // ---- upload the whole directory the same way the UI does
    let mut q = TransferQueue::default();
    for item in local::walk(&src, false, &Exclusions::default()) {
        q.add(NewTransfer {
            dir: Direction::Upload,
            kind: if item.is_dir { Kind::Mkdir } else { Kind::File },
            local: item.path,
            remote: rjoin(&remote_base, &item.rel),
            size: item.size,
            site: params.clone(),
            after: After::Nothing,
            forced: None,
            remote_mtime: None,
        });
    }
    let n = q.active.len();
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty(), "failed: {:?}", q.failed.iter().map(|t| (&t.remote, &t.status)).collect::<Vec<_>>());
    assert_eq!(q.finished.len(), n);
    println!("uploaded {n} items (incl. directories) with 3 parallel connections");

    // ---- download it back via a recursive remote walk
    let back = tmp.join("back");
    rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        let mut items = Vec::new();
        remote::walk(&mut c, &rjoin(&remote_base, "tree"), "tree", &mut items, true).await.unwrap();
        assert!(items.iter().any(|i| i.is_dir && i.rel == "tree/empty-dir"), "empty dir uploaded");

        // Streaming walk: each callback sees only what's new, and returning false stops it.
        let mut streamed = Vec::new();
        let mut buf = Vec::new();
        remote::walk_each(&mut c, &rjoin(&remote_base, "tree"), "tree", &mut buf, true, &Exclusions::default(), |out| {
            streamed.append(out);
            true
        })
        .await
        .unwrap();
        assert_eq!(streamed.len() + buf.len(), items.len(), "streamed walk finds the same items");
        let mut calls = 0;
        let mut first = Vec::new();
        remote::walk_each(&mut c, &rjoin(&remote_base, "tree"), "tree", &mut first, true, &Exclusions::default(), |_| {
            calls += 1;
            false
        })
        .await
        .unwrap();
        assert_eq!(calls, 1, "walk stops when told to");
        assert!(first.len() < items.len(), "a stopped walk lists only the first folder");

        // Exclusions prune folders and files while walking.
        let mut kept = Vec::new();
        let ex = Exclusions::new(&["b".into(), "*.bin".into()]);
        remote::walk_each(&mut c, &rjoin(&remote_base, "tree"), "tree", &mut kept, true, &ex, |_| true).await.unwrap();
        let rels: Vec<&str> = kept.iter().map(|i| i.rel.as_str()).collect();
        assert!(rels.iter().all(|r| !r.contains("/b") && !r.ends_with(".bin")), "{rels:?}");
        assert!(rels.contains(&"tree/top.txt") && rels.contains(&"tree/a") && rels.contains(&"tree/empty-dir"), "{rels:?}");

        // Sync scan: keys relative to the root, sizes as written, and cancel stops it.
        let scanned = remote::scan_tree(&mut c, &rjoin(&remote_base, "tree"), &Exclusions::default(), true, |_| true)
            .await
            .unwrap();
        assert!(scanned.contains_key("a/b/two.bin") && scanned.contains_key("empty-dir"), "{:?}", scanned.keys());
        assert!(scanned.keys().all(|k| !k.starts_with("tree/")), "{:?}", scanned.keys());
        assert_eq!(scanned["empty-dir"], swftp::sync::Node::Dir);
        for (p, size) in [("top.txt", 50_000u64), ("a/one.bin", 100_000), ("a/b/two.bin", 150_000), ("a/b/c/three.bin", 200_000)] {
            match &scanned[p] {
                swftp::sync::Node::File(f) => assert_eq!(f.size, size, "{p}"),
                n => panic!("{p}: {n:?}"),
            }
        }
        let cancelled = remote::scan_tree(&mut c, &rjoin(&remote_base, "tree"), &Exclusions::default(), true, |_| false).await;
        assert!(cancelled.is_err(), "a scan told to stop is an error");
        println!("sync scan: {} entries", scanned.len());

        for it in items {
            let mut l = back.clone();
            for part in it.rel.split('/') {
                l.push(part);
            }
            q.add(NewTransfer {
                dir: Direction::Download,
                kind: if it.is_dir { Kind::Mkdir } else { Kind::File },
                local: l,
                remote: it.remote,
                size: it.size,
                site: params.clone(),
                after: After::Nothing,
                forced: None,
                remote_mtime: it.modified,
            });
        }
        c.close().await;
    });
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty());
    for p in ["top.txt", "a/one.bin", "a/b/two.bin", "a/b/c/three.bin"] {
        assert_eq!(std::fs::read(src.join(p)).unwrap(), std::fs::read(back.join("tree").join(p)).unwrap(), "{p} differs");
    }
    assert!(back.join("tree/empty-dir").is_dir());
    println!("downloaded tree back, contents identical");

    // ---- upload again with the default "Ask" policy: one prompt, "Skip + apply to all"
    let before_done = q.finished.len();
    for item in local::walk(&src, false, &Exclusions::default()).into_iter().filter(|i| !i.is_dir) {
        q.add(NewTransfer {
            dir: Direction::Upload,
            kind: Kind::File,
            local: item.path,
            remote: rjoin(&remote_base, &item.rel),
            size: item.size,
            site: params.clone(),
            after: After::Nothing,
            forced: None,
            remote_mtime: None,
        });
    }
    run_queue(&mut q, &be, &settings);
    let skipped = q.finished[before_done..].iter().filter(|t| matches!(t.status, Status::Skipped(_))).count();
    assert_eq!(skipped, 4, "all existing files skipped");
    assert_eq!(overwrite_prompts.load(std::sync::atomic::Ordering::SeqCst), 1, "only one prompt thanks to apply-to-all");
    println!("re-upload: 1 overwrite prompt, {skipped} files skipped");

    // ---- forced "overwrite if size differs": modify one file, only it is transferred
    std::fs::write(src.join("a/one.bin"), b"changed").unwrap();
    let before_done = q.finished.len();
    for item in local::walk(&src, false, &Exclusions::default()).into_iter().filter(|i| !i.is_dir) {
        q.add(NewTransfer {
            dir: Direction::Upload,
            kind: Kind::File,
            local: item.path,
            remote: rjoin(&remote_base, &item.rel),
            size: item.size,
            site: params.clone(),
            after: After::Nothing,
            forced: Some(OverwriteAction::OverwriteIfDifferentSize),
            remote_mtime: None,
        });
    }
    run_queue(&mut q, &be, &settings);
    let done: Vec<_> = q.finished[before_done..].iter().filter(|t| t.status == Status::Done).map(|t| t.remote.clone()).collect();
    assert_eq!(done.len(), 1, "only the changed file uploaded: {done:?}");
    assert!(done[0].ends_with("a/one.bin"));
    println!("size-differs policy: only {} uploaded", done[0]);

    // cleanup
    rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        remote::delete_recursive(&mut c, &remote_base, true, &be, "test").await.unwrap();
        c.close().await;
        q.pool.close_all().await;
    });
    let _ = std::fs::remove_dir_all(&tmp);
}
