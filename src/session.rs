//! A browsing session: one long-lived connection per tab, driven by commands from the
//! UI. Transfers use their own pooled connections (see `transfer.rs`) so browsing
//! stays responsive while the queue runs, like FileZilla.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::backend::{Backend, LogLevel, TransferCtl};
use crate::exclude::Exclusions;
use crate::model::Entry;
use crate::remote::{self, Capabilities, Conn, ConnectParams, TreeItem};

pub enum SessionCmd {
    List {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Delete {
        items: Vec<(String, bool)>,
    },
    Rename {
        from: String,
        to: String,
        is_dir: bool,
    },
    Chmod {
        items: Vec<(String, bool)>,
        mode: u32,
        recursive: bool,
        apply_to: ChmodApply,
    },
    CreateFile {
        path: String,
    },
    Raw(String),
    /// Walk folders for download, skipping `exclusions` inside them. Setting `cancel` stops
    /// the walk after the folder being listed.
    Tree {
        id: u64,
        roots: Vec<(String, bool)>,
        exclusions: Exclusions,
        cancel: Arc<AtomicBool>,
    },
    Find {
        root: String,
        pattern: String,
    },
    /// Scan a remote folder for sync, skipping `exclusions`. Setting `cancel` stops the scan
    /// after the folder being listed.
    SyncScan {
        id: u64,
        root: String,
        exclusions: Exclusions,
        cancel: Arc<AtomicBool>,
    },
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChmodApply {
    All,
    FilesOnly,
    DirsOnly,
}

pub enum SessionEvent {
    Connected {
        home: String,
        caps: Capabilities,
    },
    Listing {
        path: String,
        entries: Vec<Entry>,
    },
    ListFailed {
        path: String,
        error: String,
    },
    Error(String),
    /// A directory's contents changed; refresh it if visible.
    Changed {
        dir: String,
    },
    Busy(bool),
    /// Part of a `Tree` walk, sent as it goes so big folders queue up visibly. A walk
    /// that is retried after a lost connection sends items it already sent again.
    Tree {
        id: u64,
        items: Vec<TreeItem>,
        done: bool,
    },
    Found {
        items: Vec<TreeItem>,
        done: bool,
    },
    /// Files found so far by a `SyncScan`.
    SyncProgress {
        id: u64,
        files: usize,
    },
    /// A `SyncScan` finished: the remote tree, or why it couldn't be made.
    SyncScanned {
        id: u64,
        result: Result<crate::sync::Tree, String>,
    },
    RawReply(String),
    Disconnected(Option<String>),
}

pub struct SessionHandle {
    tx: mpsc::UnboundedSender<SessionCmd>,
    pub rx: std_mpsc::Receiver<SessionEvent>,
}

impl SessionHandle {
    pub fn send(&self, cmd: SessionCmd) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(SessionCmd::Disconnect);
    }
}

pub fn spawn(params: ConnectParams, be: Backend, keepalive: bool, follow_links: bool) -> SessionHandle {
    let (tx, rx) = mpsc::unbounded_channel();
    let (etx, erx) = std_mpsc::channel();
    let be2 = be.clone();
    be.rt.spawn(async move {
        run(params, be2, rx, etx, keepalive, follow_links).await;
    });
    SessionHandle { tx, rx: erx }
}

struct Ctx {
    be: Backend,
    etx: std_mpsc::Sender<SessionEvent>,
    label: String,
    follow_links: bool,
}

impl Ctx {
    fn send(&self, ev: SessionEvent) {
        let _ = self.etx.send(ev);
        self.be.ctx.request_repaint();
    }
}

async fn run(
    params: ConnectParams,
    be: Backend,
    mut rx: mpsc::UnboundedReceiver<SessionCmd>,
    etx: std_mpsc::Sender<SessionEvent>,
    keepalive: bool,
    follow_links: bool,
) {
    let cx = Ctx { be: be.clone(), etx, label: params.label(), follow_links };
    let mut conn = match remote::connect(&params, &be).await {
        Ok(c) => c,
        Err(e) => {
            cx.send(SessionEvent::Disconnected(Some(format!("{e:#}"))));
            return;
        }
    };
    let caps = conn.capabilities();
    let home =
        if !params.site.remote_dir.trim().is_empty() { params.site.remote_dir.trim().to_string() } else { conn.home().await.unwrap_or_else(|_| "/".into()) };
    cx.send(SessionEvent::Connected { home, caps });

    let mut ticker = tokio::time::interval(Duration::from_secs(45));
    ticker.tick().await;
    let mut alive = true;
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                if matches!(cmd, SessionCmd::Disconnect) { break; }
                cx.send(SessionEvent::Busy(true));
                if !alive {
                    match reconnect(&params, &be, &cx).await {
                        Some(c) => { conn = c; alive = true; }
                        None => {
                            if let SessionCmd::Tree { id, .. } = &cmd {
                                cx.send(SessionEvent::Tree { id: *id, items: Vec::new(), done: true });
                            }
                            if let SessionCmd::SyncScan { id, .. } = &cmd {
                                cx.send(SessionEvent::SyncScanned { id: *id, result: Err("Not connected".into()) });
                            }
                            cx.send(SessionEvent::Busy(false));
                            continue;
                        }
                    }
                }
                let result = exec(&mut conn, &cmd, &cx).await;
                if let Err(e) = result {
                    // Was it the connection? Probe and retry once on a fresh connection.
                    if conn.keepalive().await.is_err() {
                        be.log(LogLevel::Status, &cx.label, "Connection lost, reconnecting");
                        if let Some(c) = reconnect(&params, &be, &cx).await {
                            conn = c;
                            if let Err(e2) = exec(&mut conn, &cmd, &cx).await {
                                report(&cmd, e2, &cx);
                            }
                        } else {
                            alive = false;
                            report(&cmd, e, &cx);
                        }
                    } else {
                        report(&cmd, e, &cx);
                    }
                }
                cx.send(SessionEvent::Busy(false));
            }
            _ = ticker.tick(), if keepalive && alive => {
                if conn.keepalive().await.is_err() {
                    be.log(LogLevel::Status, &cx.label, "Keep-alive failed; will reconnect on next action");
                    alive = false;
                }
            }
        }
    }
    conn.close().await;
    be.log(LogLevel::Status, &cx.label, "Disconnected");
    cx.send(SessionEvent::Disconnected(None));
}

async fn reconnect(params: &ConnectParams, be: &Backend, cx: &Ctx) -> Option<Conn> {
    match remote::connect(params, be).await {
        Ok(c) => Some(c),
        Err(e) => {
            cx.send(SessionEvent::Error(format!("Reconnect failed: {e:#}")));
            None
        }
    }
}

fn report(cmd: &SessionCmd, e: anyhow::Error, cx: &Ctx) {
    let msg = format!("{e:#}");
    cx.be.log(LogLevel::Error, &cx.label, msg.clone());
    match cmd {
        SessionCmd::List { path } => cx.send(SessionEvent::ListFailed { path: path.clone(), error: msg }),
        SessionCmd::Tree { id, .. } => {
            // Finish the request (what was found so far stays queued), then show the error.
            cx.send(SessionEvent::Tree { id: *id, items: Vec::new(), done: true });
            cx.send(SessionEvent::Error(format!("Couldn't list every folder to download: {msg}")));
        }
        SessionCmd::SyncScan { id, .. } => cx.send(SessionEvent::SyncScanned { id: *id, result: Err(msg) }),
        _ => cx.send(SessionEvent::Error(msg)),
    }
}

async fn exec(conn: &mut Conn, cmd: &SessionCmd, cx: &Ctx) -> Result<()> {
    use crate::model::rparent;
    match cmd {
        SessionCmd::List { path } => {
            let entries = conn.list(path).await?;
            cx.send(SessionEvent::Listing { path: path.clone(), entries });
        }
        SessionCmd::Mkdir { path } => {
            conn.mkdir(path).await?;
            cx.send(SessionEvent::Changed { dir: rparent(path) });
        }
        SessionCmd::Delete { items } => {
            let mut dirs = Vec::new();
            for (p, is_dir) in items {
                let r = remote::delete_recursive(conn, p, *is_dir, &cx.be, &cx.label).await;
                dirs.push(rparent(p));
                if let Err(e) = r {
                    for d in dirs.iter() {
                        cx.send(SessionEvent::Changed { dir: d.clone() });
                    }
                    return Err(e);
                }
            }
            dirs.dedup();
            for d in dirs {
                cx.send(SessionEvent::Changed { dir: d });
            }
        }
        SessionCmd::Rename { from, to, is_dir } => {
            if from.trim_end_matches('/') == to.trim_end_matches('/') {
                // Nothing to do. (On S3 a "rename" onto itself would copy and then delete.)
                return Ok(());
            }
            // Many FTP servers and S3 silently replace an existing target.
            if remote::rename_target_taken(conn, from, to).await? {
                anyhow::bail!("Cannot rename to {to}: it already exists");
            }
            conn.rename(from, to, *is_dir).await?;
            cx.send(SessionEvent::Changed { dir: rparent(from) });
            if rparent(from) != rparent(to) {
                cx.send(SessionEvent::Changed { dir: rparent(to) });
            }
        }
        SessionCmd::Chmod { items, mode, recursive, apply_to } => {
            for (p, is_dir) in items {
                let mut targets: Vec<(String, bool)> = vec![(p.clone(), *is_dir)];
                if *is_dir && *recursive {
                    let mut tree = Vec::new();
                    remote::walk(conn, p, "", &mut tree, false).await?;
                    targets = tree.into_iter().map(|t| (t.remote, t.is_dir)).collect();
                }
                for (t, d) in targets {
                    let ok = match apply_to {
                        ChmodApply::All => true,
                        ChmodApply::FilesOnly => !d,
                        ChmodApply::DirsOnly => d,
                    };
                    if ok {
                        conn.chmod(&t, *mode).await?;
                    }
                }
                cx.send(SessionEvent::Changed { dir: rparent(p) });
            }
        }
        SessionCmd::CreateFile { path } => {
            if conn.stat(path).await?.is_some() {
                anyhow::bail!("{path} already exists");
            }
            let tmp = std::env::temp_dir().join(format!("swftp-empty-{}", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, b"")?;
            let ctl = TransferCtl { progress: Default::default(), cancel: Default::default(), limiter: None, ascii: false };
            let r = conn.upload(&tmp, path, 0, &ctl).await;
            let _ = std::fs::remove_file(&tmp);
            r?;
            cx.send(SessionEvent::Changed { dir: rparent(path) });
        }
        SessionCmd::Raw(c) => {
            cx.be.log(LogLevel::Command, &cx.label, c.clone());
            let reply = conn.raw_command(c).await?;
            cx.be.log(LogLevel::Response, &cx.label, reply.clone());
            cx.send(SessionEvent::RawReply(reply));
        }
        SessionCmd::Tree { id, roots, exclusions, cancel } => {
            let mut items = Vec::new();
            let mut last = std::time::Instant::now();
            for (p, is_dir) in roots {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let name = crate::model::rname(p).to_string();
                if *is_dir {
                    remote::walk_each(conn, p, &name, &mut items, cx.follow_links, exclusions, |out| {
                        if out.len() >= 1000 || (!out.is_empty() && last.elapsed() >= Duration::from_millis(250)) {
                            cx.send(SessionEvent::Tree { id: *id, items: std::mem::take(out), done: false });
                            last = std::time::Instant::now();
                        }
                        !cancel.load(Ordering::Relaxed)
                    })
                    .await?;
                } else {
                    let size = conn.stat(p).await.ok().flatten().map(|e| e.size).unwrap_or(0);
                    items.push(TreeItem { remote: p.clone(), rel: name, size, is_dir: false, modified: None });
                }
            }
            cx.send(SessionEvent::Tree { id: *id, items, done: true });
        }
        SessionCmd::SyncScan { id, root, exclusions, cancel } => {
            let mut last = std::time::Instant::now();
            let res = remote::scan_tree(conn, root, exclusions, cx.follow_links, |files| {
                if last.elapsed() >= Duration::from_millis(250) {
                    cx.send(SessionEvent::SyncProgress { id: *id, files });
                    last = std::time::Instant::now();
                }
                !cancel.load(Ordering::Relaxed)
            })
            .await;
            if cancel.load(Ordering::Relaxed) {
                // Cancelled: never retry on a fresh connection.
                cx.send(SessionEvent::SyncScanned { id: *id, result: Err("cancelled".into()) });
                return Ok(());
            }
            cx.send(SessionEvent::SyncScanned { id: *id, result: Ok(res?) });
        }
        SessionCmd::Find { root, pattern } => {
            let mut stack = vec![root.clone()];
            let mut batch = Vec::new();
            let mut visited = 0usize;
            while let Some(dir) = stack.pop() {
                visited += 1;
                if visited > 20_000 {
                    break;
                }
                let entries = match conn.list(&dir).await {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                for e in entries {
                    let path = crate::model::rjoin(&dir, &e.name);
                    if crate::model::filter_match(pattern, &e.name) {
                        batch.push(TreeItem { remote: path.clone(), rel: e.name.clone(), size: e.size, is_dir: e.is_dir(), modified: e.modified });
                    }
                    if e.is_dir() && !e.is_link() {
                        stack.push(path);
                    }
                }
                if batch.len() >= 50 {
                    cx.send(SessionEvent::Found { items: std::mem::take(&mut batch), done: false });
                }
            }
            cx.send(SessionEvent::Found { items: batch, done: true });
        }
        SessionCmd::Disconnect => {}
    }
    Ok(())
}
