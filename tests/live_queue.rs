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
use swftp::sync::{Expect, FileState, Node};
use swftp::transfer::{After, Completed, Direction, Kind, NewTransfer, Status, SyncInfo, TransferQueue};

fn run_queue(q: &mut TransferQueue, be: &Backend, settings: &Settings) -> Vec<Completed> {
    let start = Instant::now();
    let mut done = Vec::new();
    loop {
        q.pump(be, settings);
        done.extend(q.poll(settings.retries));
        if q.active.is_empty() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "queue did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    done
}

/// A runtime and backend that trust the test server's host key, and the site to use.
/// Overwrite prompts are answered "Skip + apply to all" and counted in `prompts`.
fn connect_setup(addr: &str, prompts: Arc<std::sync::atomic::AtomicUsize>) -> (tokio::runtime::Runtime, Backend, Arc<ConnectParams>) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let be = Backend::new(rt.handle().clone(), egui::Context::default(), 15);
    let be2 = be.clone();
    rt.spawn(async move {
        loop {
            while let Some(p) = be2.take_prompt() {
                match p {
                    Prompt::HostKey { reply, .. } => {
                        let _ = reply.send(TrustDecision::AcceptOnce);
                    }
                    Prompt::Overwrite { reply, .. } => {
                        prompts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = reply.send(OverwriteReply { action: OverwriteAction::Skip, apply_to_all: true, new_name: None });
                    }
                    Prompt::Certificate { reply, .. } => {
                        let _ = reply.send(TrustDecision::Reject);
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
    (rt, be, Arc::new(ConnectParams { site, password: "test".into() }))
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
    // answer prompts: trust the host key; for overwrite prompts choose Skip + apply to all
    let overwrite_prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (rt, be, params) = connect_setup(&addr, overwrite_prompts.clone());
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
            sync: None,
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
        let scanned = remote::scan_tree(&mut c, &rjoin(&remote_base, "tree"), &Exclusions::default(), true, |_| true).await.unwrap();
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
                sync: None,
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
            sync: None,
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
            sync: None,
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

/// Sync items as `sync::ops` emits them: deletes run as one item per file then folders
/// deepest first, and every item re-checks its target against what the preview saw.
#[test]
#[ignore]
fn sync_queue_items() {
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let prompts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (rt, be, params) = connect_setup(&addr, prompts.clone());
    let settings = Settings { concurrent_transfers: 3, ..Settings::default() };
    let tmp = std::env::temp_dir().join(format!("swftp-qs-{}", uuid::Uuid::new_v4().simple()));
    let src = tmp.join("tree");
    write_tree(&src);
    let remote_base = format!("/qs-{}", uuid::Uuid::new_v4().simple());
    let rpath = |rel: &str| rjoin(&remote_base, &format!("tree/{rel}"));
    let transfer = |dir, kind, local: std::path::PathBuf, remote: String, size, sync: Option<SyncInfo>| NewTransfer {
        dir,
        kind,
        local,
        remote,
        size,
        site: params.clone(),
        after: After::Nothing,
        forced: sync.as_ref().map(|_| OverwriteAction::Overwrite),
        remote_mtime: None,
        sync,
    };
    let sync = |expect| Some(SyncInfo { run: Some(1), expect });

    // ---- the server copy, and the preview's scan of it
    let mut q = TransferQueue::default();
    for item in local::walk(&src, false, &Exclusions::default()) {
        let kind = if item.is_dir { Kind::Mkdir } else { Kind::File };
        q.add(transfer(Direction::Upload, kind, item.path, rjoin(&remote_base, &item.rel), item.size, None));
    }
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty());
    let scanned = rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        let t = remote::scan_tree(&mut c, &rjoin(&remote_base, "tree"), &Exclusions::default(), true, |_| true).await.unwrap();
        c.close().await;
        t
    });
    let state = |rel: &str| match scanned[rel] {
        Node::File(s) => s,
        n => panic!("{rel}: {n:?}"),
    };

    // ---- a file added after the preview
    std::fs::write(src.join("a/late.txt"), b"late").unwrap();
    q.add(transfer(Direction::Upload, Kind::File, src.join("a/late.txt"), rpath("a/late.txt"), 4, None));
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty());

    // ---- what the plan queues
    let mut ids = std::collections::HashMap::new();
    for rel in ["a/one.bin", "a/b/two.bin", "a/b/c/three.bin"] {
        let t = transfer(Direction::Upload, Kind::Delete { dir: false }, src.join(rel), rpath(rel), 0, sync(Expect::File(state(rel))));
        ids.insert(q.add(t), rel);
    }
    for rel in ["a/b/c", "a/b", "a"] {
        let t = transfer(Direction::Upload, Kind::Delete { dir: true }, src.join(rel), rpath(rel), 0, sync(Expect::Dir));
        ids.insert(q.add(t), rel);
    }
    // Changed on the server since the preview: the preview saw another size.
    std::fs::write(src.join("top.txt"), b"new local content").unwrap();
    let wrong = FileState { size: 1, ..state("top.txt") };
    let t = transfer(Direction::Upload, Kind::File, src.join("top.txt"), rpath("top.txt"), 17, sync(Expect::File(wrong)));
    ids.insert(q.add(t), "top.txt");
    // New on the server.
    std::fs::write(src.join("new.txt"), b"brand new").unwrap();
    let t = transfer(Direction::Upload, Kind::File, src.join("new.txt"), rpath("new.txt"), 9, sync(Expect::Absent));
    ids.insert(q.add(t), "new.txt");
    // New locally.
    let dl = tmp.join("dl").join("top.txt");
    let t = transfer(Direction::Download, Kind::File, dl.clone(), rpath("top.txt"), 50_000, sync(Expect::Absent));
    ids.insert(q.add(t), "dl top.txt");

    let done = run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty(), "failed: {:?}", q.failed.iter().map(|t| (&t.remote, &t.status)).collect::<Vec<_>>());
    let status = |rel: &str| {
        let id = ids.iter().find(|(_, r)| **r == rel).map(|(id, _)| *id).unwrap();
        q.finished.iter().find(|t| t.id == id).unwrap().status.clone()
    };
    let completed = |rel: &str| {
        let id = ids.iter().find(|(_, r)| **r == rel).map(|(id, _)| *id).unwrap();
        done.iter().find(|c| c.id == id).unwrap()
    };
    for rel in ["a/one.bin", "a/b/two.bin", "a/b/c/three.bin", "a/b/c", "a/b", "new.txt", "dl top.txt"] {
        assert_eq!(status(rel), Status::Done, "{rel}");
        assert_eq!(completed(rel).sync_run, Some(1), "{rel}");
    }
    assert_eq!(status("a"), Status::Skipped("folder not empty".into()));
    assert_eq!(status("top.txt"), Status::Skipped("changed since preview".into()));
    assert_eq!(completed("a/one.bin").target, None, "deletes have no target state");
    assert_eq!(completed("new.txt").target.map(|s| s.size), Some(9));
    assert_eq!(completed("dl top.txt").target.map(|s| s.size), Some(50_000));
    assert_eq!(std::fs::read(&dl).unwrap().len(), 50_000);
    assert_eq!(prompts.load(std::sync::atomic::Ordering::SeqCst), 0, "sync items never ask");

    rt.block_on(async {
        let mut c = remote::connect(&params, &be).await.unwrap();
        for rel in ["a/one.bin", "a/b/two.bin", "a/b/c/three.bin", "a/b/c", "a/b"] {
            assert!(c.stat(&rpath(rel)).await.unwrap().is_none(), "{rel} still there");
        }
        let a: Vec<String> = c.list(&rpath("a")).await.unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(a, ["late.txt"], "the folder keeps the file added after the preview");
        assert_eq!(c.stat(&rpath("top.txt")).await.unwrap().map(|e| e.size), Some(50_000), "changed target untouched");
        assert_eq!(c.stat(&rpath("new.txt")).await.unwrap().map(|e| e.size), Some(9));
        println!("sync items: deletes kept a/late.txt and its folder, changed target skipped, new files copied");

        remote::delete_recursive(&mut c, &remote_base, true, &be, "test").await.unwrap();
        c.close().await;
        q.pool.close_all().await;
    });
    let _ = std::fs::remove_dir_all(&tmp);
}

/// An interrupted download continues its own data: a partial file that is already complete
/// is moved into place without downloading again, and a download that was resuming its target
/// itself (the Resume policy, or a queue saved by an older version) continues that target
/// instead of starting over. A target that isn't the download's own is never appended to.
#[test]
#[ignore]
fn interrupted_downloads_continue_their_own_data() {
    use swftp::transfer::{SavedQueue, SavedState, SavedTransfer};
    let Ok(addr) = std::env::var("SWFTP_SFTP") else {
        println!("SWFTP_SFTP not set; skipping");
        return;
    };
    let (_rt, be, params) = connect_setup(&addr, Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let settings = Settings::default();
    let tmp = std::env::temp_dir().join(format!("swftp-qr-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let data: Vec<u8> = (0..200_000u32).map(|x| (x % 251) as u8).collect();
    let src = tmp.join("src.bin");
    std::fs::write(&src, &data).unwrap();
    let remote = format!("/qr-{}.bin", uuid::Uuid::new_v4().simple());
    let mut q = TransferQueue::default();
    q.add(NewTransfer {
        dir: Direction::Upload,
        kind: Kind::File,
        local: src,
        remote: remote.clone(),
        size: data.len() as u64,
        site: params.clone(),
        after: After::Nothing,
        forced: None,
        remote_mtime: None,
        sync: None,
    });
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty());
    std::thread::sleep(Duration::from_millis(1100)); // local files written after the upload

    let complete = tmp.join("complete.bin");
    std::fs::write(local::part_path(&complete), &data).unwrap();
    let in_place = tmp.join("in-place.bin");
    std::fs::write(&in_place, &data[..80_000]).unwrap();
    let not_ours = tmp.join("not-ours.bin");
    std::fs::write(&not_ours, b"someone else's file").unwrap();
    let saved = |local: &Path, in_place| SavedTransfer {
        dir: Direction::Download,
        kind: Kind::File,
        local: local.to_path_buf(),
        remote: remote.clone(),
        size: data.len() as u64,
        site: params.site.id,
        remote_mtime: None,
        forced: Some(OverwriteAction::Resume),
        state: SavedState::Queued,
        sync: None,
        in_place,
    };
    let mut q = TransferQueue::default();
    let items = vec![saved(&complete, false), saved(&in_place, true), saved(&not_ours, false)];
    q.restore(SavedQueue { sites: vec![params.site.clone()], items }, |_| params.clone());
    run_queue(&mut q, &be, &settings);
    assert!(q.failed.is_empty(), "failed: {:?}", q.failed.iter().map(|t| (&t.local, &t.status)).collect::<Vec<_>>());
    let got = |p: &Path| q.finished.iter().find(|t| t.local == p).map(|t| t.progress.load(std::sync::atomic::Ordering::Relaxed)).unwrap();
    for p in [&complete, &in_place, &not_ours] {
        assert_eq!(std::fs::read(p).unwrap(), data, "{}", p.display());
        assert!(!local::part_path(p).exists(), "{}", p.display());
    }
    assert_eq!(got(&complete), 0, "the complete partial file is not downloaded again");
    assert_eq!(got(&in_place), 120_000, "the target itself is continued");
    assert_eq!(got(&not_ours), data.len() as u64, "downloaded in full and replaced");
    let _ = std::fs::remove_dir_all(&tmp);
}
