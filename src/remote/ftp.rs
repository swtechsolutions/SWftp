//! FTP, explicit FTPS (AUTH TLS) and implicit FTPS via `suppaftp` + rustls.

use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Local, TimeZone, Utc};
use suppaftp::list::{File as FtpFile, PosixPexQuery};
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::{Capabilities, ConnectParams, RemoteFs, proxy, tls};
use crate::backend::{Backend, Eol, LogLevel, TransferCtl, pump_eol, stall_guard};
use crate::model::{Entry, EntryKind, FtpEncryption, FtpMode, LogonType};

type Stream = AsyncRustlsFtpStream;

/// Runs one FTP command within the connection's timeout (`$c.timeout`). A command with no
/// answer in time marks the connection dead (`$c.dead`): its late reply would be read as the
/// next command's answer, so nothing more is sent on it.
/// `ftp!(c, call, limit)` allows `limit` instead (see `FtpFs::long`).
macro_rules! ftp {
    ($c:expr, $call:expr) => {
        ftp!($c, $call, $c.timeout)
    };
    ($c:expr, $call:expr, $limit:expr) => {{
        if $c.dead {
            Err(FtpError::ConnectionError(std::io::Error::new(std::io::ErrorKind::NotConnected, "the server stopped answering earlier")))
        } else {
            let limit: Duration = $limit;
            match tokio::time::timeout(limit, $call).await {
                Ok(r) => r,
                Err(_) => {
                    $c.dead = true;
                    Err(FtpError::ConnectionError(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("the server didn't answer within {} s", limit.as_secs().max(1)),
                    )))
                }
            }
        }
    }};
}

pub struct FtpFs {
    s: Stream,
    mlsd: bool,
    /// Whether `LIST -a` shows hidden files on this server; `None` until a sync scan checked.
    list_a: Option<bool>,
    /// False once `LIST name` failed to list a single file: not tried again.
    list_one: bool,
    /// Current transfer type is ASCII (otherwise binary).
    ascii: bool,
    be: Backend,
    label: String,
    /// How long a command may wait for its answer; data may stall for twice this.
    timeout: Duration,
    /// A command got no answer in time (or ABOR didn't): its reply may still come, so the
    /// connection is not used again.
    dead: bool,
}

/// File name encoding for servers that don't use UTF-8.
#[derive(Debug)]
struct Charset(&'static encoding_rs::Encoding);

impl suppaftp::Encoding for Charset {
    fn decode(&self, bytes: &[u8]) -> String {
        self.0.decode_without_bom_handling(bytes).0.into_owned()
    }
    fn encode(&self, text: &str) -> std::io::Result<Vec<u8>> {
        let (bytes, _, had_errors) = self.0.encode(text);
        if had_errors {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("\"{text}\" contains characters that can't be written in {}", self.0.name()),
            ));
        }
        Ok(bytes.into_owned())
    }
}

/// Whether to go on without encryption after a server set to "explicit TLS if available"
/// refused AUTH TLS: never for one that used TLS before, otherwise as the user allowed or now
/// answers (the command line refuses).
async fn allow_plain_ftp(be: &Backend, host_key: &str) -> Result<()> {
    use crate::config::TrustDecision;
    let state = be.trust.lock().plain_ftp(host_key);
    match state {
        crate::config::PlainFtp::Allowed => Ok(()),
        crate::config::PlainFtp::Refuse => bail!(
            "{host_key} has used encryption (TLS) before but now says it doesn't support it, so SWftp won't connect without encryption: someone may be interfering with the connection. If the server really stopped supporting TLS, set this site's encryption to plain FTP in the Site Manager."
        ),
        crate::config::PlainFtp::Ask => {
            let answer = be.ask(|reply| crate::backend::Prompt::PlainFtp { host: host_key.to_string(), reply }).await.unwrap_or(TrustDecision::Reject);
            if answer == TrustDecision::Reject {
                bail!("Not connected: {host_key} doesn't offer encryption (TLS), and connecting without it wasn't allowed");
            }
            let mut trust = be.trust.lock();
            if trust.allow_plain_ftp(host_key, answer == TrustDecision::AcceptAlways) {
                let _ = trust.save();
            }
            Ok(())
        }
    }
}

fn connector(p: &ConnectParams, be: &Backend, host_key: &str) -> Result<AsyncRustlsConnector> {
    let cfg = tls::client_config(host_key, p.site.accept_invalid_certs, be)?;
    Ok(AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(cfg)))
}

/// Turn TLS failures into readable messages.
fn tls_error(e: FtpError) -> anyhow::Error {
    match e {
        FtpError::UnexpectedResponse(r) => anyhow!("Server refused TLS (AUTH TLS): {} {}", r.status.code(), String::from_utf8_lossy(&r.body).trim()),
        FtpError::SecureError(msg) if msg.contains("UnsupportedCertVersion") => anyhow!(
            "TLS failed: the server uses an obsolete X.509 v1 certificate, which cannot be verified securely.              Ask the server administrator to install a v3 certificate."
        ),
        FtpError::SecureError(msg) => anyhow!("TLS failed: {msg}"),
        other => anyhow!("TLS failed: {other}"),
    }
}

/// All of `host`'s addresses, in the order the system prefers them.
async fn resolve_all(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await.with_context(|| format!("Could not resolve host {host}"))?.collect();
    if addrs.is_empty() {
        bail!("Host {host} has no addresses");
    }
    Ok(addrs)
}

/// Connects to the first of `addrs` that answers, each with its own `timeout`, so a name with
/// several addresses (`localhost` is ::1 and 127.0.0.1) still works when one isn't listening.
/// Returns the stream and the address that worked.
async fn connect_any(addrs: &[SocketAddr], timeout: Duration) -> Result<(tokio::net::TcpStream, SocketAddr)> {
    let mut failures = Vec::new();
    for &a in addrs {
        match proxy::connect(None, &a.ip().to_string(), a.port(), timeout).await {
            Ok(s) => return Ok((s, a)),
            Err(e) => failures.push(format!("{e:#}")),
        }
    }
    match failures.len() {
        1 => Err(anyhow!("{}", failures.remove(0))),
        _ => Err(anyhow!("No address answered:\n{}", failures.join("\n"))),
    }
}

impl FtpFs {
    pub async fn connect(p: &ConnectParams, be: &Backend) -> Result<Self> {
        let site = &p.site;
        let label = p.label();
        let port = site.effective_port();
        let host = site.host.trim().to_string();
        if host.is_empty() {
            bail!("No host given");
        }
        let host_key = format!("{host}:{port}");
        let timeout = be.timeout();
        let charset = match site.charset.trim() {
            "" => None,
            name => Some(encoding_rs::Encoding::for_label(name.as_bytes()).ok_or_else(|| anyhow!("Unknown character set \"{name}\""))?),
        }
        .filter(|e| *e != encoding_rs::UTF_8);
        let proxy = be.proxy_for(site);
        // Direct connections resolve once up front and keep the first address that answers;
        // through a proxy the proxy resolves the name.
        let mut first_tcp = None;
        let addr = match &proxy {
            None => {
                let addrs = resolve_all(&host, port).await?;
                let (tcp, a) = connect_any(&addrs, timeout).await?;
                if a == addrs[0] {
                    be.log(LogLevel::Status, &label, format!("Resolved {host} to {a}"));
                } else {
                    be.log(LogLevel::Status, &label, format!("Resolved {host}; {} did not answer, using {a}", addrs[0]));
                }
                first_tcp = Some(tcp);
                Some(a)
            }
            Some(px) => {
                be.log(LogLevel::Status, &label, format!("Connecting to {} through {}", proxy::host_port(&host, port), px.describe()));
                None
            }
        };
        // The proxy's address as seen on the control connection (EPSV replies get it substituted).
        let mut proxy_peer = None;
        // The connection made while picking the address is used first; reconnects (such as the
        // fallback to plain FTP) dial that address again.
        let first_tcp = parking_lot::Mutex::new(first_tcp);
        let open_tcp = async |proxy_peer: &mut Option<std::net::IpAddr>| -> Result<tokio::net::TcpStream> {
            let reuse = first_tcp.lock().take();
            let s = match (reuse, addr) {
                (Some(s), _) => s,
                (None, Some(a)) => proxy::connect(None, &a.ip().to_string(), a.port(), timeout).await?,
                (None, None) => proxy::connect(proxy.as_ref(), &host, port, timeout).await?,
            };
            if proxy.is_some() {
                *proxy_peer = s.peer_addr().ok().map(|a| a.ip());
            }
            Ok(s)
        };
        let open_plain = async |proxy_peer: &mut Option<std::net::IpAddr>| -> Result<Stream> {
            let tcp = open_tcp(proxy_peer).await?;
            tokio::time::timeout(timeout, Stream::connect_with_stream(tcp))
                .await
                .map_err(|_| anyhow!("Timed out waiting for the server's welcome message"))?
                .map_err(Into::into)
        };

        let mut tls = site.encryption != FtpEncryption::Plain;
        let mut s: Stream = match site.encryption {
            FtpEncryption::Implicit => {
                let c = connector(p, be, &host_key)?;
                // The library dials the address itself; through a proxy, hand it a loopback relay.
                let target = match addr {
                    Some(a) => {
                        drop(first_tcp.lock().take());
                        a
                    }
                    None => proxy::loopback_relay(open_tcp(&mut proxy_peer).await?).await?,
                };
                tokio::time::timeout(timeout, Stream::connect_secure_implicit(target, c, &host))
                    .await
                    .map_err(|_| anyhow!("Connection timed out"))?
                    .map_err(tls_error)?
            }
            enc => {
                let plain = open_plain(&mut proxy_peer).await?;
                if let Some(w) = plain.get_welcome_msg() {
                    be.log(LogLevel::Response, &label, w.to_string());
                }
                match enc {
                    FtpEncryption::Plain => plain,
                    FtpEncryption::RequireExplicit => {
                        be.log(LogLevel::Command, &label, "AUTH TLS");
                        plain.into_secure(connector(p, be, &host_key)?, &host).await.map_err(tls_error)?
                    }
                    _ => {
                        be.log(LogLevel::Command, &label, "AUTH TLS");
                        match plain.into_secure(connector(p, be, &host_key)?, &host).await {
                            Ok(s) => s,
                            // Only fall back when the server says it does not do TLS. A failed
                            // handshake or rejected certificate must never silently downgrade.
                            Err(FtpError::UnexpectedResponse(r)) => {
                                be.log(
                                    LogLevel::Status,
                                    &label,
                                    format!("Server does not support TLS ({} {})", r.status.code(), String::from_utf8_lossy(&r.body).trim()),
                                );
                                // That reply came unencrypted, so anyone on the network could
                                // have sent it: plain FTP only with the user's say-so, and never
                                // for a server that has used TLS before.
                                allow_plain_ftp(be, &host_key).await?;
                                be.log(LogLevel::Status, &label, "Continuing with plain FTP (no encryption)");
                                tls = false;
                                open_plain(&mut proxy_peer).await?
                            }
                            Err(e) => return Err(tls_error(e)),
                        }
                    }
                }
            }
        };
        if tls {
            be.log(LogLevel::Status, &label, "TLS connection established");
            if site.encryption == FtpEncryption::ExplicitIfAvailable {
                let mut trust = be.trust.lock();
                if trust.saw_tls(&host_key) {
                    let _ = trust.save();
                }
            }
        }

        match (&proxy, site.ftp_mode) {
            (Some(px), mode) => {
                if mode == FtpMode::Active {
                    be.log(LogLevel::Status, &label, "Active mode can't be used through a proxy; using passive mode");
                }
                s.set_mode(if mode == FtpMode::ExtendedPassive { Mode::ExtendedPassive } else { Mode::Passive });
                // Data connections go through the proxy too; the NAT workaround is done in
                // `ftp_data_target` (the library's would substitute the proxy's address).
                s.set_passive_nat_workaround(false);
                let (px, host, peer) = (px.clone(), host.clone(), proxy_peer);
                s = s.passive_stream_builder(move |pasv| {
                    let px = px.clone();
                    let (h, port) = proxy::ftp_data_target(pasv, peer, &host);
                    // Run on its own task so the returned future is Send + Sync.
                    let task = tokio::spawn(async move { proxy::connect(Some(&px), &h, port, timeout).await });
                    Box::pin(async move {
                        match task.await {
                            Ok(Ok(s)) => Ok(s),
                            Ok(Err(e)) => Err(FtpError::ConnectionError(std::io::Error::other(format!("{e:#}")))),
                            Err(e) => Err(FtpError::ConnectionError(std::io::Error::other(e.to_string()))),
                        }
                    })
                });
            }
            (None, FtpMode::Passive) => {
                s.set_mode(Mode::Passive);
                s.set_passive_nat_workaround(true);
            }
            (None, FtpMode::ExtendedPassive) => s.set_mode(Mode::ExtendedPassive),
            (None, FtpMode::Active) => s = s.active_mode(Duration::from_secs(30)),
        }

        if let Some(cs) = charset {
            be.log(LogLevel::Status, &label, format!("Using character set {} for file names", cs.name()));
            s.set_encoding(Charset(cs)).await;
        }

        let (user, pass) = match site.logon {
            LogonType::Anonymous => ("anonymous".to_string(), "anonymous@example.com".to_string()),
            _ => (site.user.clone(), p.password.clone()),
        };
        be.log(LogLevel::Command, &label, format!("USER {user}"));
        be.log(LogLevel::Command, &label, "PASS ****");
        s.login(user.as_str(), pass.as_str()).await.context("Login failed")?;
        be.log(LogLevel::Response, &label, "230 Logged on");

        // UTF-8 file names where supported (not when a legacy character set was chosen)
        if charset.is_none() {
            let _ = s.custom_command("OPTS UTF8 ON", &[Status::CommandOk, Status::CommandNotImplemented]).await;
        }
        s.transfer_type(suppaftp::types::FileType::Binary).await?;

        let mlsd = match s.feat().await {
            Ok(f) => {
                let has = f.contains_key("MLSD") || f.contains_key("MLST");
                be.log(LogLevel::Response, &label, format!("Server features: {}", f.keys().cloned().collect::<Vec<_>>().join(", ")));
                has
            }
            Err(_) => false,
        };

        Ok(Self { s, mlsd, list_a: None, list_one: true, ascii: false, be: be.clone(), label, timeout: be.timeout(), dead: false })
    }

    /// The limit for a whole listing (a huge folder on a slow line) and for the replies that
    /// start and end a transfer (a server may take long to open a file, or to store one
    /// before it answers 226).
    fn long(&self) -> Duration {
        (self.timeout * 10).max(Duration::from_secs(300))
    }

    /// Switch between ASCII (TYPE A) and binary (TYPE I) when needed.
    async fn set_ascii(&mut self, ascii: bool) -> Result<()> {
        if self.ascii != ascii {
            self.be.log(LogLevel::Command, &self.label, if ascii { "TYPE A" } else { "TYPE I" });
            if ascii {
                // Plain "TYPE A" like FileZilla: the library's "TYPE A N" is rejected by some
                // servers (e.g. pyftpdlib). Line endings are converted by `pump_eol`.
                ftp!(self, self.s.custom_command("TYPE A", &[Status::CommandOk]))?;
            } else {
                ftp!(self, self.s.transfer_type(FileType::Binary))?;
            }
            self.ascii = ascii;
        }
        Ok(())
    }

    fn convert(f: &FtpFile) -> Entry {
        let kind = if f.is_directory() {
            EntryKind::Dir
        } else if f.is_symlink() {
            // Most servers list links to directories as links; we treat them as
            // directories when the target looks like one (no extension) and let
            // navigation fail gracefully otherwise.
            let to_dir = f.symlink().map(|t| t.extension().is_none()).unwrap_or(false);
            EntryKind::Link { to_dir }
        } else {
            EntryKind::File
        };
        let mut perms = String::with_capacity(10);
        perms.push(match kind {
            EntryKind::Dir => 'd',
            EntryKind::Link { .. } => 'l',
            EntryKind::File => '-',
        });
        for who in [PosixPexQuery::Owner, PosixPexQuery::Group, PosixPexQuery::Others] {
            perms.push(if f.can_read(who) { 'r' } else { '-' });
            perms.push(if f.can_write(who) { 'w' } else { '-' });
            perms.push(if f.can_execute(who) { 'x' } else { '-' });
        }
        let modified: DateTime<Local> = f.modified().into();
        let owner = match (f.uid(), f.gid()) {
            (Some(u), Some(g)) => Some(format!("{u} {g}")),
            (Some(u), None) => Some(u.to_string()),
            _ => None,
        };
        Entry {
            name: f.name().to_string(),
            kind,
            size: if f.is_directory() { 0 } else { f.size() as u64 },
            modified: if modified.timestamp() > 0 { Some(modified) } else { None },
            perms: Some(perms),
            owner,
        }
    }

    /// Abort a running data transfer. Over TLS the data channel is shut down cleanly first
    /// (close_notify); many servers otherwise keep the file open and the channel half-closed.
    /// Both steps are bounded so a misbehaving server can't hang the transfer slot.
    async fn abort_transfer(&mut self, mut stream: suppaftp::tokio::TransferStream<suppaftp::tokio::AsyncRustlsStream>) {
        let _ = tokio::time::timeout(Duration::from_secs(3), stream.shutdown()).await;
        if tokio::time::timeout(Duration::from_secs(5), self.s.abort(stream)).await.is_err() {
            // No answer to ABOR: the reply may still come, so the connection is done.
            self.dead = true;
        }
    }

    async fn list_lines(&mut self, path: &str) -> Result<(Vec<String>, bool)> {
        ftp!(self, self.s.cwd(path)).with_context(|| format!("Could not change directory to {path}"))?;
        if self.mlsd {
            match ftp!(self, self.s.mlsd(None), self.long()) {
                Ok(lines) => return Ok((lines, true)),
                // No answer at all is not a reason to give up MLSD: report it as it is.
                Err(e) if self.dead => return Err(e.into()),
                Err(e) => {
                    self.be.log(LogLevel::Status, &self.label, format!("MLSD failed ({e}), using LIST"));
                    self.mlsd = false;
                }
            }
        }
        // Plain LIST hides dot files on many servers (vsftpd): a folder download or delete
        // would silently leave out `.htaccess`. Use `LIST -a` when the server handles it.
        match self.list_with_hidden().await? {
            Some(lines) => Ok((lines, false)),
            None => Ok((ftp!(self, self.s.list(None), self.long())?, false)),
        }
    }

    /// The current folder's `LIST -a` lines, or `None` if this server's `LIST -a` can't be
    /// trusted (checked against plain LIST the first time, then remembered).
    async fn list_with_hidden(&mut self) -> Result<Option<Vec<String>>> {
        match self.list_a {
            Some(true) => Ok(Some(ftp!(self, self.s.list(Some("-a")), self.long())?)),
            Some(false) => Ok(None),
            None => {
                let plain = ftp!(self, self.s.list(None), self.long())?;
                let (verdict, with_a) = judge_list_a(&plain, ftp!(self, self.s.list(Some("-a")), self.long()))?;
                match verdict {
                    ListA::Untrusted => {
                        self.list_a = Some(false);
                        // Once per server: every new connection finds the same.
                        if first_time(&self.label) {
                            self.be.log(
                                LogLevel::Error,
                                &self.label,
                                "This server has no MLSD and doesn't handle LIST -a: files whose names start with a dot may be missing from listings",
                            );
                        }
                        return Ok(None);
                    }
                    ListA::Trusted => {
                        self.list_a = Some(true);
                        self.be.log(LogLevel::Status, &self.label, "No MLSD: using LIST -a to include hidden files");
                    }
                    // An empty folder proves nothing: check again at the next folder.
                    ListA::Unproven => {}
                }
                Ok(Some(with_a))
            }
        }
    }

    /// Like [`Self::list_lines`], but a plain LIST (which hides dot files) is never used: without
    /// MLSD it is `LIST -a`, checked against plain LIST the first time (at the scan's root).
    async fn list_lines_for_sync(&mut self, path: &str) -> Result<(Vec<String>, bool)> {
        ftp!(self, self.s.cwd(path)).with_context(|| format!("Could not change directory to {path}"))?;
        if self.mlsd {
            match ftp!(self, self.s.mlsd(None), self.long()) {
                Ok(lines) => return Ok((lines, true)),
                // No answer at all is not a reason to give up MLSD: report it as it is.
                Err(e) if self.dead => return Err(e.into()),
                Err(e) => {
                    self.be.log(LogLevel::Status, &self.label, format!("MLSD failed ({e}), using LIST"));
                    self.mlsd = false;
                }
            }
        }
        match self.list_with_hidden().await? {
            Some(lines) => Ok((lines, false)),
            None => bail!(NO_HIDDEN_LISTING),
        }
    }

    /// Entries from listing lines, and whether every line was understood. `strict` (sync scans)
    /// reads LIST lines only as Unix or DOS listings: the lenient parser takes any line it
    /// doesn't understand as a file named after the whole line, hiding the real name.
    fn parse_lines(lines: Vec<String>, mlsd: bool, strict: bool) -> (Vec<Entry>, bool) {
        let mut out = Vec::with_capacity(lines.len());
        let mut complete = true;
        for line in lines {
            let parsed = if mlsd {
                suppaftp::list::ListParser::parse_mlsd(&line)
            } else if strict {
                strict_list_line(&line)
            } else {
                FtpFile::from_str(&line)
            };
            match parsed {
                Ok(f) => {
                    if f.name() == "." || f.name() == ".." {
                        continue;
                    }
                    out.push(Self::convert(&f));
                }
                Err(_) => {
                    if !line.starts_with("total ") && !line.trim().is_empty() {
                        log::debug!("Unparsed listing line: {line}");
                        complete = false;
                    }
                }
            }
        }
        (out, complete)
    }
}

/// Whether `LIST name` would list just this file on any server: no leading dash (an
/// option), no spaces (split into several arguments) and no wildcards.
fn listable_alone(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.contains(|c: char| c.is_whitespace() || matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '~'))
}

/// Whether `LIST name` not showing the file means the server can't list single files. A dot
/// file may just be hidden from LIST (vsftpd's default), which says nothing about others.
fn miss_means_unsupported(name: &str) -> bool {
    !name.starts_with('.')
}

fn jiff_to_local(dt: impl std::fmt::Display) -> Option<DateTime<Local>> {
    // jiff civil DateTime displays as 2024-01-02T03:04:05[.fff]
    let s = dt.to_string();
    let naive =
        chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f").or_else(|_| chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S")).ok()?;
    Some(Utc.from_utc_datetime(&naive).with_timezone(&Local))
}

#[async_trait]
impl RemoteFs for FtpFs {
    fn capabilities(&self) -> Capabilities {
        Capabilities { chmod: true, raw_commands: true, resume_upload: true, needs_mkdir: true }
    }

    async fn home(&mut self) -> Result<String> {
        Ok(ftp!(self, self.s.pwd())?)
    }

    async fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        self.be.log(LogLevel::Command, &self.label, format!("Listing {path}"));
        let (lines, mlsd) = self.list_lines(path).await?;
        let (out, _) = Self::parse_lines(lines, mlsd, false);
        self.be.log(LogLevel::Status, &self.label, format!("Directory listing of {path} successful ({} entries)", out.len()));
        Ok(out)
    }

    async fn list_for_sync(&mut self, path: &str) -> Result<(Vec<Entry>, bool)> {
        self.be.log(LogLevel::Command, &self.label, format!("Listing {path}"));
        let (lines, mlsd) = self.list_lines_for_sync(path).await?;
        let (out, complete) = Self::parse_lines(lines, mlsd, true);
        if !complete {
            self.be.log(LogLevel::Error, &self.label, format!("Some lines of the listing of {path} couldn't be read; it won't be synced"));
        }
        self.be.log(LogLevel::Status, &self.label, format!("Directory listing of {path} successful ({} entries)", out.len()));
        Ok((out, complete))
    }

    async fn list_one(&mut self, path: &str) -> Result<Option<Entry>> {
        // With MLSD, times are exact and stat answers; LIST arguments that a server could
        // take as options or wildcards are not risked.
        let name = crate::model::rname(path);
        if self.mlsd || !self.list_one || !listable_alone(name) {
            return Ok(None);
        }
        let listed = match ftp!(self, self.s.cwd(&crate::model::rparent(path))) {
            Ok(()) => ftp!(self, self.s.list(Some(name)), self.long()),
            Err(e) => Err(e),
        };
        let found = match listed {
            Ok(lines) => lines.iter().filter_map(|l| strict_list_line(l).ok()).find(|f| f.name() == name && !f.is_directory()),
            Err(e) if self.dead => return Err(e.into()),
            Err(_) => None,
        };
        if found.is_none() && miss_means_unsupported(name) {
            self.list_one = false;
            self.be.log(LogLevel::Status, &self.label, "The server can't list a single file; listing its folder instead");
        }
        Ok(found.map(|f| Self::convert(&f)))
    }

    async fn stat(&mut self, path: &str) -> Result<Option<Entry>> {
        // Many servers (ProFTPD, vsftpd) refuse SIZE in ASCII mode, which would make an
        // existing file look absent (and get overwritten without asking) after a text transfer.
        self.set_ascii(false).await?;
        match ftp!(self, self.s.size(path)) {
            Ok(size) => {
                let modified = ftp!(self, self.s.mdtm(path)).ok().and_then(jiff_to_local);
                if self.dead {
                    bail!("The server stopped answering while checking {path}");
                }
                Ok(Some(Entry { name: crate::model::rname(path).to_string(), kind: EntryKind::File, size: size as u64, modified, perms: None, owner: None }))
            }
            // No answer means nothing is known.
            Err(e) if self.dead => Err(anyhow!("The server stopped answering while checking {path}: {e}")),
            Err(e) => match size_says_absent(&e) {
                Some(true) => Ok(None),
                // SIZE not supported (or refused for another reason): the folder listing answers.
                _ => {
                    let (parent, name) = (crate::model::rparent(path), crate::model::rname(path));
                    match self.list(&parent).await {
                        Ok(found) => Ok(found.into_iter().find(|e| e.name == name)),
                        // A folder that doesn't exist yet (an upload into a new folder) holds
                        // nothing: only a definite "no such folder" says so.
                        Err(e) => match ftp!(self, self.s.cwd(&parent)) {
                            Err(c) if !self.dead && size_says_absent(&c) == Some(true) => Ok(None),
                            _ => Err(e.context(format!("Cannot check whether {path} exists"))),
                        },
                    }
                }
            },
        }
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("MKD {path}"));
        Ok(ftp!(self, self.s.mkdir(path))?)
    }

    async fn delete_file(&mut self, path: &str) -> Result<()> {
        Ok(ftp!(self, self.s.rm(path))?)
    }

    async fn delete_dir(&mut self, path: &str) -> Result<()> {
        Ok(ftp!(self, self.s.rmdir(path))?)
    }

    async fn rename(&mut self, from: &str, to: &str, _is_dir: bool) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("RNFR {from} / RNTO {to}"));
        Ok(ftp!(self, self.s.rename(from, to))?)
    }

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("SITE CHMOD {mode:o} {path}"));
        ftp!(self, self.s.site(format!("CHMOD {mode:o} {path}")))?;
        Ok(())
    }

    async fn raw_command(&mut self, cmd: &str) -> Result<String> {
        // Accept any reply code: build the list of every known status.
        let all: Vec<Status> = (100u32..600).map(Status::from).filter(|s| *s != Status::Unknown).collect();
        let r = ftp!(self, self.s.custom_command(cmd, &all))?;
        Ok(format!("{} {}", r.status.code(), String::from_utf8_lossy(&r.body).trim()))
    }

    async fn download(&mut self, remote: &str, local: &Path, offset: u64, ctl: &TransferCtl) -> Result<()> {
        self.set_ascii(ctl.ascii).await?;
        // ASCII data arrives with CRLF line endings, which is already native on Windows.
        let eol = (ctl.ascii && !cfg!(windows)).then(Eol::to_lf);
        if offset > 0 {
            ftp!(self, self.s.resume_transfer(offset as usize))?;
        }
        self.be.log(LogLevel::Command, &self.label, format!("RETR {remote}"));
        // Opened at the first byte: a RETR the server refuses leaves the local file as it was.
        let mut file = crate::backend::LazyFile::new(local, offset);
        let mut stream = ftp!(self, self.s.retr_as_stream(remote), self.long())?;
        let r = stall_guard(pump_eol(&mut stream, &mut file, ctl, eol), ctl, Some(self.timeout * 2)).await;
        match r {
            Ok(_) => {
                ftp!(self, stream.finish(), self.long())?;
                file.finish().await?;
                Ok(())
            }
            Err(e) => {
                self.abort_transfer(stream).await;
                Err(e)
            }
        }
    }

    async fn upload(&mut self, local: &Path, remote: &str, offset: u64, ctl: &TransferCtl) -> Result<()> {
        let mut file = tokio::fs::File::open(local).await.with_context(|| format!("Cannot open {}", local.display()))?;
        self.set_ascii(ctl.ascii).await?;
        // The ASCII wire format is CRLF; bare LFs (Unix-style files) get a CR added.
        let eol = ctl.ascii.then(Eol::to_crlf);
        let mut stream = if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            self.be.log(LogLevel::Command, &self.label, format!("APPE {remote}"));
            ftp!(self, self.s.append_with_stream(remote), self.long())?
        } else {
            self.be.log(LogLevel::Command, &self.label, format!("STOR {remote}"));
            ftp!(self, self.s.put_with_stream(remote), self.long())?
        };
        let r = stall_guard(pump_eol(&mut file, &mut stream, ctl, eol), ctl, Some(self.timeout * 2)).await;
        match r {
            Ok(_) => {
                ftp!(self, stream.finish(), self.long())?;
                Ok(())
            }
            Err(e) => {
                self.abort_transfer(stream).await;
                Err(e)
            }
        }
    }

    async fn set_mtime(&mut self, path: &str, mtime: std::time::SystemTime) -> Result<()> {
        let t: DateTime<Utc> = mtime.into();
        // MFMT is widely supported (FileZilla Server, ProFTPD, vsftpd w/ patch, Pure-FTPd)
        let _ = ftp!(self, self.s.custom_command(format!("MFMT {} {}", t.format("%Y%m%d%H%M%S"), path), &[Status::File, Status::RequestedFileActionOk]));
        Ok(())
    }

    fn mtime_precision(&self) -> crate::sync::TimePrecision {
        if self.mlsd { crate::sync::TimePrecision::Seconds } else { crate::sync::TimePrecision::Minutes }
    }

    async fn keepalive(&mut self) -> Result<()> {
        Ok(ftp!(self, self.s.noop())?)
    }

    fn usable(&self) -> bool {
        !self.dead
    }

    async fn close(&mut self) {
        // Skipped on a dead connection (`ftp!` returns at once); otherwise bounded.
        let _ = ftp!(self, self.s.quit());
    }
}
/// A LIST line as a Unix or DOS listing entry.
fn strict_list_line(line: &str) -> Result<FtpFile, suppaftp::list::ParseError> {
    suppaftp::list::ListParser::parse_posix(line).or_else(|_| suppaftp::list::ListParser::parse_dos(line))
}

/// The names in LIST lines, leaving out "." and ".." and lines that don't parse.
fn listed_names(lines: &[String]) -> std::collections::BTreeSet<String> {
    lines.iter().filter_map(|l| strict_list_line(l).ok()).map(|f| f.name().to_string()).filter(|n| n != "." && n != "..").collect()
}

/// Whether `LIST -a` can be trusted to show hidden entries: it worked, and it lists at least
/// everything plain `LIST` does. A server that takes "-a" as a file name lists nothing (or
/// fails), which is caught here unless the folder is empty either way.
fn list_a_trusted(plain: &[String], with_a: Option<&[String]>) -> bool {
    let Some(with_a) = with_a else { return false };
    listed_names(plain).is_subset(&listed_names(with_a))
}

/// What a first `LIST -a` showed about the server.
#[derive(Debug, PartialEq)]
enum ListA {
    Trusted,
    Untrusted,
    /// The folder was empty either way: ask again at the next one.
    Unproven,
}

/// Judges `LIST -a` against plain `LIST` of the same folder, returning the `-a` lines.
fn judge_list_a(plain: &[String], with_a: std::result::Result<Vec<String>, FtpError>) -> Result<(ListA, Vec<String>)> {
    let with_a = match with_a {
        Ok(v) => Some(v),
        // The server answered "-a" with a refusal: final for this connection. A data
        // connection failure (425/426) or a network error says nothing about "-a".
        Err(FtpError::UnexpectedResponse(r)) if !matches!(r.status.code(), 425 | 426) => None,
        Err(e) => return Err(anyhow!(e).context("Could not list the folder")),
    };
    let verdict = if !list_a_trusted(plain, with_a.as_deref()) {
        ListA::Untrusted
    } else if listed_names(plain).is_empty() {
        ListA::Unproven
    } else {
        ListA::Trusted
    };
    Ok((verdict, with_a.unwrap_or_default()))
}
/// Why a sync scan refuses a server without MLSD whose `LIST -a` can't be trusted.
const NO_HIDDEN_LISTING: &str = "This FTP server can't list hidden files (no MLSD or LIST -a), so it can't be synced safely.";

/// What a refused SIZE says about the file: `Some(true)` for "550 no such file"; `None` when
/// it says nothing (not implemented, not logged in, a temporary failure).
fn size_says_absent(e: &FtpError) -> Option<bool> {
    match e {
        FtpError::UnexpectedResponse(r) if r.status.code() == 550 => Some(true),
        _ => None,
    }
}

/// Whether `server` is seen here for the first time while SWftp runs.
fn first_time(server: &str) -> bool {
    static SEEN: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);
    SEEN.lock().insert(server.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The "no LIST -a" warning is shown once per server, not on every connection.
    #[test]
    fn a_server_warning_is_shown_once() {
        let server = format!("host-{}", uuid::Uuid::new_v4().simple());
        assert!(first_time(&server));
        assert!(!first_time(&server));
        assert!(first_time(&format!("{server}-other")));
    }

    /// An address on this machine that refuses connections: a port that was just freed.
    async fn refused_addr() -> SocketAddr {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        drop(l);
        a
    }

    #[tokio::test]
    async fn connect_any_skips_an_address_that_refuses() {
        // "localhost" resolves to ::1 first; a server listening only on 127.0.0.1 refuses there.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = listener.local_addr().unwrap();
        let bad = refused_addr().await;
        let (stream, used) = connect_any(&[bad, good], Duration::from_secs(5)).await.unwrap();
        assert_eq!(used, good);
        assert_eq!(stream.peer_addr().unwrap(), good);
    }

    #[tokio::test]
    async fn connect_any_names_every_address_when_none_answer() {
        let (a, b) = (refused_addr().await, refused_addr().await);
        let err = format!("{:#}", connect_any(&[a, b], Duration::from_secs(5)).await.unwrap_err());
        assert!(err.contains(&a.to_string()) && err.contains(&b.to_string()), "{err}");
    }

    #[test]
    fn a_hidden_file_missing_from_its_own_listing_proves_nothing() {
        // Many servers leave dot files out of LIST: that says nothing about other names.
        assert!(!miss_means_unsupported(".htaccess"));
        assert!(miss_means_unsupported("report.txt"));
    }

    #[test]
    fn only_plain_names_are_listed_alone() {
        assert!(listable_alone("report.txt"));
        assert!(listable_alone(".hidden"));
        for name in ["-rf", "my file.txt", "a*b", "what?", "[x]", "~home", ""] {
            assert!(!listable_alone(name), "{name}");
        }
    }

    /// The fields `ftp!` uses, without a server.
    struct Limits {
        timeout: Duration,
        dead: bool,
    }

    #[test]
    fn a_command_with_no_answer_times_out_and_the_connection_is_not_used_again() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let mut c = Limits { timeout: Duration::from_millis(50), dead: false };
        let r: Result<(), FtpError> = rt.block_on(async { ftp!(c, std::future::pending::<Result<(), FtpError>>()) });
        assert!(r.unwrap_err().to_string().contains("didn't answer"));
        assert!(c.dead);
        // A late reply would be read as the next command's answer: nothing else is sent.
        let r: Result<u8, FtpError> = rt.block_on(async { ftp!(c, async { Ok(1) }) });
        assert!(r.is_err());

        // A listing or a transfer's start and end get a longer limit than plain commands.
        let mut slow = Limits { timeout: Duration::from_millis(30), dead: false };
        let late = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<u8, FtpError>(2)
        };
        let r: Result<u8, FtpError> = rt.block_on(async { ftp!(slow, late, Duration::from_millis(500)) });
        assert_eq!(r.unwrap(), 2);
        assert!(!slow.dead);

        let mut ok = Limits { timeout: Duration::from_millis(50), dead: false };
        let r: Result<u8, FtpError> = rt.block_on(async { ftp!(ok, async { Ok(1) }) });
        assert_eq!(r.unwrap(), 1);
        assert!(!ok.dead);
    }

    fn lines(names: &[&str]) -> Vec<String> {
        let mut v = vec!["total 12".to_string()];
        v.extend(names.iter().map(|n| format!("-rw-r--r--    1 user     group         5 May  6 12:30 {n}")));
        v
    }

    #[test]
    fn list_a_trusted_needs_a_superset() {
        let plain = lines(&["a.txt", "b.txt"]);
        // `ls -a` style: adds "." / ".." and hidden files.
        assert!(list_a_trusted(&plain, Some(&lines(&[".", "..", ".htaccess", "a.txt", "b.txt"]))));
        // A server that ignores the flag lists the same names.
        assert!(list_a_trusted(&plain, Some(&plain)));
        // "-a" taken as a (missing) file name: nothing, an error, or something else.
        assert!(!list_a_trusted(&plain, Some(&[])));
        assert!(!list_a_trusted(&plain, None));
        assert!(!list_a_trusted(&plain, Some(&lines(&["a.txt"]))));
        assert!(!list_a_trusted(&plain, Some(&["ls: -a: No such file or directory".to_string()])));
        // An empty folder can't tell either way, but there is nothing to miss in it.
        assert!(list_a_trusted(&lines(&[]), Some(&[])));
    }

    #[test]
    fn list_a_failure_is_only_final_when_the_server_answered() {
        let plain = lines(&["a.txt"]);
        let reply = |code: u32| Err(FtpError::UnexpectedResponse(suppaftp::types::Response { status: Status::from(code), body: vec![] }));
        // SIZE: 550 is "no such file"; "not implemented" and other refusals say nothing, so
        // the folder listing has to answer instead.
        let size = |code: u32| FtpError::UnexpectedResponse(suppaftp::types::Response { status: Status::from(code), body: vec![] });
        assert_eq!(size_says_absent(&size(550)), Some(true));
        for code in [500, 501, 502, 504, 421, 530] {
            assert_eq!(size_says_absent(&size(code)), None, "{code}");
        }
        // The server refused "-a": remembered for the connection.
        assert_eq!(judge_list_a(&plain, reply(550)).unwrap().0, ListA::Untrusted);
        assert_eq!(judge_list_a(&plain, reply(501)).unwrap().0, ListA::Untrusted);
        // A data connection or network hiccup proves nothing: the scan fails, the next one asks again.
        assert!(judge_list_a(&plain, reply(425)).is_err());
        assert!(judge_list_a(&plain, reply(426)).is_err());
        assert!(judge_list_a(&plain, Err(FtpError::ConnectionError(std::io::Error::other("reset")))).is_err());
        // Listings as before.
        let a = lines(&[".", "..", ".htaccess", "a.txt"]);
        assert_eq!(judge_list_a(&plain, Ok(a.clone())).unwrap(), (ListA::Trusted, a));
        assert_eq!(judge_list_a(&plain, Ok(lines(&[]))).unwrap().0, ListA::Untrusted);
        assert_eq!(judge_list_a(&lines(&[]), Ok(lines(&[]))).unwrap().0, ListA::Unproven);
    }
    #[test]
    fn sync_listing_with_an_unparsable_line_is_incomplete() {
        let mut l = lines(&["a.txt"]);
        l.push("some line no parser understands".into());
        let (entries, complete) = FtpFs::parse_lines(l, false, true);
        assert!(!complete);
        assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["a.txt"]);
        let (_, complete) = FtpFs::parse_lines(lines(&["a.txt", ".htaccess"]), false, true);
        assert!(complete);
    }
}
