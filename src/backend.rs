//! Shared plumbing between the async protocol/transfer code and the UI thread:
//! the message log, interactive prompts (host keys, certificates, overwrite),
//! speed limiting and cancellable progress-tracked copying.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::util::Mutex;
use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use std::future::Future;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

use crate::config::{OverwriteAction, TrustDecision, TrustStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Status,
    Command,
    Response,
    Error,
    Success,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub time: DateTime<Local>,
    pub level: LogLevel,
    pub source: String,
    pub text: String,
}

/// Information shown in the "Target file already exists" dialog.
#[derive(Debug, Clone)]
pub struct FileInfo {
    pub path: String,
    pub size: Option<u64>,
    pub modified: Option<DateTime<Local>>,
}

#[derive(Debug, Clone)]
pub struct OverwriteReply {
    pub action: OverwriteAction,
    pub apply_to_all: bool,
    pub new_name: Option<String>,
}

/// Requests from background tasks that need a decision from the user.
pub enum Prompt {
    HostKey {
        host: String,
        algorithm: String,
        fingerprint: String,
        changed_from: Option<String>,
        reply: oneshot::Sender<TrustDecision>,
    },
    Certificate {
        host: String,
        fingerprint: String,
        subject: String,
        error: String,
        reply: oneshot::Sender<TrustDecision>,
    },
    /// An FTP server set to "explicit TLS if available" says it doesn't support TLS: connect
    /// without encryption? `AcceptAlways` remembers the answer for this server.
    PlainFtp {
        host: String,
        reply: oneshot::Sender<TrustDecision>,
    },
    Overwrite {
        download: bool,
        source: FileInfo,
        target: FileInfo,
        reply: oneshot::Sender<OverwriteReply>,
    },
    Password {
        site_name: String,
        message: String,
        reply: oneshot::Sender<Option<String>>,
    },
}

#[derive(Clone)]
pub struct Backend {
    pub rt: tokio::runtime::Handle,
    pub ctx: egui::Context,
    log: Arc<Mutex<VecDeque<LogLine>>>,
    prompts: Arc<Mutex<VecDeque<Prompt>>>,
    pub trust: Arc<Mutex<TrustStore>>,
    pub timeout: Arc<AtomicU64>,
    pub limit_down: Arc<RateLimiter>,
    pub limit_up: Arc<RateLimiter>,
    proxy: Arc<Mutex<Option<crate::remote::proxy::ProxyConfig>>>,
}

const MAX_LOG: usize = 5000;

impl Backend {
    pub fn new(rt: tokio::runtime::Handle, ctx: egui::Context, timeout_secs: u64) -> Self {
        Self {
            rt,
            ctx,
            log: Arc::new(Mutex::new(VecDeque::new())),
            prompts: Arc::new(Mutex::new(VecDeque::new())),
            trust: Arc::new(Mutex::new(TrustStore::load())),
            timeout: Arc::new(AtomicU64::new(timeout_secs)),
            limit_down: Arc::new(RateLimiter::new(0)),
            limit_up: Arc::new(RateLimiter::new(0)),
            proxy: Arc::new(Mutex::new(None)),
        }
    }

    /// Applies the timeout, speed limits and proxy from the settings.
    pub fn apply_settings(&self, s: &crate::config::Settings) {
        self.timeout.store(s.timeout_secs, Ordering::Relaxed);
        self.limit_down.set_rate(s.speed_limit_down * 1024);
        self.limit_up.set_rate(s.speed_limit_up * 1024);
        self.set_proxy(crate::remote::proxy::ProxyConfig::from_settings(s));
    }

    pub fn set_proxy(&self, proxy: Option<crate::remote::proxy::ProxyConfig>) {
        *self.proxy.lock() = proxy;
    }

    /// The proxy to use for `site`, or `None` for a direct connection.
    pub fn proxy_for(&self, site: &crate::config::Site) -> Option<crate::remote::proxy::ProxyConfig> {
        if site.bypass_proxy {
            return None;
        }
        self.proxy.lock().clone()
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout.load(Ordering::Relaxed).max(5))
    }

    pub fn log(&self, level: LogLevel, source: &str, text: impl Into<String>) {
        let text = text.into();
        if level == LogLevel::Error {
            log::warn!("[{source}] {text}");
        }
        let mut l = self.log.lock();
        l.push_back(LogLine { time: Local::now(), level, source: source.to_string(), text });
        while l.len() > MAX_LOG {
            l.pop_front();
        }
        drop(l);
        self.ctx.request_repaint();
    }

    pub fn with_log<R>(&self, f: impl FnOnce(&VecDeque<LogLine>) -> R) -> R {
        f(&self.log.lock())
    }

    pub fn clear_log(&self) {
        self.log.lock().clear();
    }

    /// Takes every line logged so far, leaving the log empty (`swftp-cli` copies each line to
    /// its log file; reading by index would stall once the log is full and drops old lines).
    pub fn take_log(&self) -> Vec<LogLine> {
        self.log.lock().drain(..).collect()
    }

    pub fn take_prompt(&self) -> Option<Prompt> {
        self.prompts.lock().pop_front()
    }

    /// Queue a prompt for the UI and wait for the answer.
    pub async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Prompt) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.prompts.lock().push_back(make(tx));
        self.ctx.request_repaint();
        rx.await.ok()
    }

    /// Blocking variant for use inside synchronous callbacks (e.g. the TLS verifier),
    /// which always run on a multi-threaded runtime worker.
    pub fn ask_blocking<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Prompt) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.prompts.lock().push_back(make(tx));
        self.ctx.request_repaint();
        tokio::task::block_in_place(|| rx.blocking_recv().ok())
    }
}

/// Token-bucket speed limiter shared by all transfers in one direction.
pub struct RateLimiter {
    /// bytes per second, 0 = unlimited
    rate: AtomicU64,
    state: Mutex<(Instant, f64)>,
}

impl RateLimiter {
    pub fn new(rate: u64) -> Self {
        Self { rate: AtomicU64::new(rate), state: Mutex::new((Instant::now(), 0.0)) }
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Account for `n` bytes and return how long the caller should pause.
    pub fn reserve(&self, n: usize) -> Duration {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return Duration::ZERO;
        }
        let rate = rate as f64;
        let mut st = self.state.lock();
        let now = Instant::now();
        let elapsed = now.duration_since(st.0).as_secs_f64();
        st.0 = now;
        // allow at most ~0.25s of burst
        st.1 = (st.1 + elapsed * rate).min(rate * 0.25);
        st.1 -= n as f64;
        if st.1 < 0.0 { Duration::from_secs_f64(-st.1 / rate) } else { Duration::ZERO }
    }

    pub async fn acquire(&self, n: usize) {
        let wait = self.reserve(n);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Read chunk size that keeps throttled transfers smooth (~8 steps per second).
    pub fn chunk_size(&self, max: usize) -> usize {
        match self.rate() {
            0 => max,
            r => ((r / 8) as usize).clamp(4096, max.max(4096)).min(max),
        }
    }
}

/// Marker error used when the user cancels a transfer.
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Transfer cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some() || e.chain().any(|c| c.to_string().contains("Transfer cancelled"))
}

/// Progress/cancel handle passed into every transfer.
#[derive(Clone)]
pub struct TransferCtl {
    pub progress: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
    pub limiter: Option<Arc<RateLimiter>>,
    /// FTP only: transfer in ASCII mode (line endings converted).
    pub ascii: bool,
}

/// Line-ending conversion for ASCII-mode transfers. Stateful so a CR/LF pair split
/// across two chunks is handled correctly.
#[derive(Debug, Clone, Copy)]
pub enum Eol {
    /// Uploads: the FTP wire format is CRLF; bare LFs get a CR added.
    ToCrlf { last_cr: bool },
    /// Downloads on Unix: CRLF becomes LF.
    ToLf { pending_cr: bool },
}

impl Eol {
    pub fn to_crlf() -> Self {
        Eol::ToCrlf { last_cr: false }
    }
    pub fn to_lf() -> Self {
        Eol::ToLf { pending_cr: false }
    }

    pub fn convert(&mut self, input: &[u8], out: &mut Vec<u8>) {
        match self {
            Eol::ToCrlf { last_cr } => {
                for &b in input {
                    if b == b'\n' && !*last_cr {
                        out.push(b'\r');
                    }
                    out.push(b);
                    *last_cr = b == b'\r';
                }
            }
            Eol::ToLf { pending_cr } => {
                for &b in input {
                    if *pending_cr {
                        *pending_cr = false;
                        if b != b'\n' {
                            out.push(b'\r'); // a lone CR is kept
                        }
                    }
                    if b == b'\r' {
                        *pending_cr = true;
                    } else {
                        out.push(b);
                    }
                }
            }
        }
    }

    /// Bytes held back at the end of the stream.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if let Eol::ToLf { pending_cr } = self
            && std::mem::take(pending_cr)
        {
            out.push(b'\r');
        }
    }
}

impl TransferCtl {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Copy `r` into `w` reporting progress, honouring cancellation and the speed limit.
pub async fn pump<R, W>(r: &mut R, w: &mut W, ctl: &TransferCtl) -> Result<u64>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    pump_eol(r, w, ctl, None).await
}

/// [`pump`] with optional line-ending conversion. Progress counts bytes read, so it
/// matches the size of the source file.
pub async fn pump_eol<R, W>(r: &mut R, w: &mut W, ctl: &TransferCtl, mut eol: Option<Eol>) -> Result<u64>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    const MAX_CHUNK: usize = 256 * 1024;
    let mut buf = vec![0u8; MAX_CHUNK];
    let mut converted = Vec::new();
    let mut total = 0u64;
    loop {
        if ctl.cancelled() {
            bail!(Cancelled);
        }
        let chunk = ctl.limiter.as_ref().map_or(MAX_CHUNK, |l| l.chunk_size(MAX_CHUNK));
        let n = r.read(&mut buf[..chunk]).await?;
        if n == 0 {
            break;
        }
        if let Some(l) = &ctl.limiter {
            l.acquire(n).await;
        }
        match &mut eol {
            Some(c) => {
                converted.clear();
                c.convert(&buf[..n], &mut converted);
                w.write_all(&converted).await?;
            }
            None => w.write_all(&buf[..n]).await?,
        }
        total += n as u64;
        ctl.progress.fetch_add(n as u64, Ordering::Relaxed);
    }
    if let Some(c) = &mut eol {
        converted.clear();
        c.finish(&mut converted);
        w.write_all(&converted).await?;
    }
    w.flush().await?;
    Ok(total)
}

type Pause = Option<std::pin::Pin<Box<tokio::time::Sleep>>>;

/// Wait out a pending speed-limit pause. Returns `Pending` while paused.
fn poll_pause(pause: &mut Pause, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
    if let Some(p) = pause {
        if p.as_mut().poll(cx).is_pending() {
            return std::task::Poll::Pending;
        }
        *pause = None;
    }
    std::task::Poll::Ready(())
}

fn schedule_pause(ctl: &TransferCtl, n: usize, pause: &mut Pause) {
    if let Some(l) = &ctl.limiter {
        let d = l.reserve(n);
        if !d.is_zero() {
            *pause = Some(Box::pin(tokio::time::sleep(d)));
        }
    }
}

/// How long a transfer under a speed limit may wait for its turn: the limit is shared by all
/// transfers in a direction, so at a low rate each can go a long time without a chunk.
const LIMITED_STALL: Duration = Duration::from_secs(300);

/// Runs a transfer's data phase. Cancel ends it within a quarter second, even while it waits
/// on the network. With a `limit`, it fails when no data has moved (`ctl.progress` unchanged)
/// for that long (at least [`LIMITED_STALL`] under a speed limit): a connection that silently
/// died would otherwise wait forever. The caller must not reuse the connection after either.
pub async fn stall_guard<T>(fut: impl Future<Output = Result<T>>, ctl: &TransferCtl, limit: Option<Duration>) -> Result<T> {
    let limit = limit.map(|l| if ctl.limiter.is_some() { l.max(LIMITED_STALL) } else { l });
    let tick = limit.map_or(Duration::from_millis(250), |l| (l / 4).clamp(Duration::from_millis(10), Duration::from_millis(250)));
    let mut fut = std::pin::pin!(fut);
    let mut last = ctl.progress.load(Ordering::Relaxed);
    let mut since = tokio::time::Instant::now();
    loop {
        tokio::select! {
            r = &mut fut => return r,
            _ = tokio::time::sleep(tick) => {
                if ctl.cancelled() {
                    bail!(Cancelled);
                }
                let now = ctl.progress.load(Ordering::Relaxed);
                if now != last {
                    (last, since) = (now, tokio::time::Instant::now());
                } else if let Some(limit) = limit
                    && since.elapsed() >= limit
                {
                    bail!("No data moved for {} s: the connection seems to have stopped", limit.as_secs().max(1));
                }
            }
        }
    }
}

/// A download's local file, opened only when the first bytes arrive (created, or cut back to
/// `offset` to resume), so a download the server refuses leaves an existing file as it was.
/// Call [`LazyFile::finish`] after a successful download: it creates the file if no bytes came.
pub struct LazyFile {
    path: std::path::PathBuf,
    offset: u64,
    file: Option<tokio::fs::File>,
}

impl LazyFile {
    pub fn new(path: &std::path::Path, offset: u64) -> Self {
        Self { path: path.to_path_buf(), offset, file: None }
    }

    /// The open file, opening it now if needed. A quick blocking open: tokio's own file
    /// open would hand it to a blocking thread anyway.
    fn file(&mut self) -> std::io::Result<&mut tokio::fs::File> {
        if self.file.is_none() {
            let f =
                open_for_download(&self.path, self.offset).map_err(|e| std::io::Error::new(e.kind(), format!("Cannot create {}: {e}", self.path.display())))?;
            self.file = Some(tokio::fs::File::from_std(f));
        }
        Ok(self.file.as_mut().expect("just opened"))
    }

    /// Creates the file if the download sent no bytes, and flushes it.
    pub async fn finish(&mut self) -> std::io::Result<()> {
        self.file()?.flush().await
    }

    /// Takes back what this download wrote: the file is cut back to where it started (a
    /// resumed file keeps what it had before). A file this download created is left empty.
    pub async fn abandon(&mut self) -> std::io::Result<()> {
        if let Some(mut f) = self.file.take() {
            f.flush().await?;
            f.set_len(self.offset).await?;
        }
        Ok(())
    }
}

fn open_for_download(path: &std::path::Path, offset: u64) -> std::io::Result<std::fs::File> {
    use std::io::Seek;
    if offset == 0 {
        return std::fs::File::create(path);
    }
    let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
    f.set_len(offset)?;
    f.seek(std::io::SeekFrom::Start(offset))?;
    Ok(f)
}

impl AsyncWrite for LazyFile {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        match self.file() {
            Ok(f) => std::pin::Pin::new(f).poll_write(cx, buf),
            Err(e) => std::task::Poll::Ready(Err(e)),
        }
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        match self.file.as_mut() {
            Some(f) => std::pin::Pin::new(f).poll_flush(cx),
            None => std::task::Poll::Ready(Ok(())),
        }
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        match self.file.as_mut() {
            Some(f) => std::pin::Pin::new(f).poll_shutdown(cx),
            None => std::task::Poll::Ready(Ok(())),
        }
    }
}

/// AsyncWrite wrapper that counts bytes, applies the speed limit and aborts on cancel
/// (used for S3 downloads, where the library drives the copy loop).
pub struct ProgressWriter<'a, W> {
    inner: &'a mut W,
    ctl: TransferCtl,
    pause: Pause,
}

impl<'a, W> ProgressWriter<'a, W> {
    pub fn new(inner: &'a mut W, ctl: TransferCtl) -> Self {
        Self { inner, ctl, pause: None }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for ProgressWriter<'_, W> {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        if self.ctl.cancelled() {
            return std::task::Poll::Ready(Err(std::io::Error::other(Cancelled)));
        }
        let this = &mut *self;
        if poll_pause(&mut this.pause, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        let max = this.ctl.limiter.as_ref().map_or(buf.len(), |l| l.chunk_size(buf.len()));
        let r = std::pin::Pin::new(&mut *this.inner).poll_write(cx, &buf[..max]);
        if let std::task::Poll::Ready(Ok(n)) = &r {
            this.ctl.progress.fetch_add(*n as u64, Ordering::Relaxed);
            schedule_pause(&this.ctl, *n, &mut this.pause);
        }
        r
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

/// AsyncRead wrapper that counts bytes, applies the speed limit and aborts on cancel
/// (used for S3 uploads).
pub struct ProgressReader<R> {
    inner: R,
    ctl: TransferCtl,
    pause: Pause,
}

impl<R> ProgressReader<R> {
    pub fn new(inner: R, ctl: TransferCtl) -> Self {
        Self { inner, ctl, pause: None }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ProgressReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.ctl.cancelled() {
            return std::task::Poll::Ready(Err(std::io::Error::other(Cancelled)));
        }
        let this = &mut *self;
        if poll_pause(&mut this.pause, cx).is_pending() {
            return std::task::Poll::Pending;
        }
        let before = buf.filled().len();
        let r = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        if let std::task::Poll::Ready(Ok(())) = &r {
            let n = buf.filled().len() - before;
            this.ctl.progress.fetch_add(n as u64, Ordering::Relaxed);
            schedule_pause(&this.ctl, n, &mut this.pause);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lazy_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("swftp-lazy-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap()
    }

    fn ctl() -> TransferCtl {
        TransferCtl { progress: Arc::new(AtomicU64::new(0)), cancel: Arc::new(AtomicBool::new(false)), limiter: None, ascii: false }
    }

    /// A resume the server answered with the whole file (S3 servers that ignore Range): what
    /// it wrote after the resume point is taken back, so the file is as it was before.
    #[test]
    fn an_unwanted_resume_is_taken_back() {
        let dir = lazy_dir();
        let p = dir.join("x.bin");
        std::fs::write(&p, b"first half").unwrap();
        rt().block_on(async {
            let mut f = LazyFile::new(&p, 10);
            f.write_all(b"THE WHOLE FILE AGAIN").await.unwrap();
            f.abandon().await.unwrap();
        });
        assert_eq!(std::fs::read(&p).unwrap(), b"first half");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stall_guard_passes_results_through() {
        let c = ctl();
        assert_eq!(rt().block_on(stall_guard(async { Ok(7) }, &c, Some(Duration::from_millis(50)))).unwrap(), 7);
        let e = rt().block_on(stall_guard(async { Err::<(), _>(anyhow::anyhow!("refused")) }, &c, Some(Duration::from_millis(50))));
        assert_eq!(e.unwrap_err().to_string(), "refused");
    }

    #[test]
    fn stall_guard_stops_a_transfer_that_moves_no_data() {
        let e = rt().block_on(stall_guard(std::future::pending::<Result<()>>(), &ctl(), Some(Duration::from_millis(80)))).unwrap_err();
        assert!(e.to_string().contains("No data"), "{e}");
    }

    #[test]
    fn cancel_stops_a_stuck_transfer_at_once() {
        let c = ctl();
        c.cancel.store(true, Ordering::Relaxed);
        let started = std::time::Instant::now();
        // No stall limit (an S3 upload), or a long one: Cancel still ends it within a tick.
        for limit in [None, Some(Duration::from_secs(600))] {
            let e = rt().block_on(stall_guard(std::future::pending::<Result<()>>(), &c, limit)).unwrap_err();
            assert!(e.downcast_ref::<Cancelled>().is_some(), "{e}");
        }
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_speed_limit_gives_a_transfer_more_time_between_chunks() {
        let mut c = ctl();
        c.limiter = Some(Arc::new(RateLimiter::new(1024)));
        // With a limit the transfer may wait its turn for longer than the plain stall limit.
        let quiet = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok("done")
        };
        assert_eq!(rt().block_on(stall_guard(quiet, &c, Some(Duration::from_millis(80)))).unwrap(), "done");
    }

    #[test]
    fn stall_guard_lets_a_slow_but_moving_transfer_finish() {
        let c = ctl();
        let progress = c.progress.clone();
        let p = progress.clone();
        let slow = async move {
            // 800 ms in all, twice the 400 ms limit, but each 50 ms step moves some data. The
            // wide margin keeps this reliable on a busy machine, where a sleep can run long.
            for _ in 0..16 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                p.fetch_add(1, Ordering::Relaxed);
            }
            Ok("done")
        };
        assert_eq!(rt().block_on(stall_guard(slow, &c, Some(Duration::from_millis(400)))).unwrap(), "done");
    }

    #[test]
    fn a_refused_download_leaves_the_local_file_alone() {
        let dir = lazy_dir();
        let path = dir.join("keep.txt");
        std::fs::write(&path, "precious").unwrap();
        // Opened for a download that the server then refuses: nothing is written.
        drop(LazyFile::new(&path, 0));
        drop(LazyFile::new(&path, 3));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lazy_file_replaces_resumes_and_creates_empty_files() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let dir = lazy_dir();
        let path = dir.join("f.txt");
        std::fs::write(&path, "abcdef").unwrap();
        rt.block_on(async {
            let mut f = LazyFile::new(&path, 0);
            f.write_all(b"new").await.unwrap();
            f.finish().await.unwrap();
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");

        std::fs::write(&path, "abcdef").unwrap();
        rt.block_on(async {
            let mut f = LazyFile::new(&path, 3);
            f.write_all(b"XY").await.unwrap();
            f.finish().await.unwrap();
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcXY");

        // An empty object sends no bytes: finishing still creates the file.
        let empty = dir.join("empty.txt");
        rt.block_on(async { LazyFile::new(&empty, 0).finish().await.unwrap() });
        assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0);

        // A folder that doesn't exist: the error names the file.
        let missing = dir.join("no").join("x.txt");
        let e = rt.block_on(async { LazyFile::new(&missing, 0).write_all(b"x").await.unwrap_err() });
        assert!(e.to_string().contains("x.txt"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run(mut eol: Eol, chunks: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for c in chunks {
            eol.convert(c, &mut out);
        }
        eol.finish(&mut out);
        out
    }

    #[test]
    fn eol_to_crlf() {
        assert_eq!(run(Eol::to_crlf(), &[b"a\nb\r\nc"]), b"a\r\nb\r\nc");
        // CRLF split across chunks must not become CRCRLF
        assert_eq!(run(Eol::to_crlf(), &[b"a\r", b"\nb\n"]), b"a\r\nb\r\n");
    }

    #[test]
    fn eol_to_lf() {
        assert_eq!(run(Eol::to_lf(), &[b"a\r\nb\r\n"]), b"a\nb\n");
        assert_eq!(run(Eol::to_lf(), &[b"a\r", b"\nb"]), b"a\nb");
        // lone CRs (old Mac line ends, or a trailing CR) are kept
        assert_eq!(run(Eol::to_lf(), &[b"a\rb\r"]), b"a\rb\r");
    }

    #[tokio::test]
    async fn pump_converts_and_counts_source_bytes() {
        let ctl = TransferCtl { progress: Default::default(), cancel: Default::default(), limiter: None, ascii: true };
        let mut src: &[u8] = b"one\ntwo\n";
        let mut dst = Vec::new();
        let n = pump_eol(&mut src, &mut dst, &ctl, Some(Eol::to_crlf())).await.unwrap();
        assert_eq!(dst, b"one\r\ntwo\r\n");
        assert_eq!(n, 8);
        assert_eq!(ctl.progress.load(Ordering::Relaxed), 8);
    }
}
