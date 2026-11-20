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
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::{Capabilities, ConnectParams, RemoteFs, tls};
use crate::backend::{Backend, LogLevel, TransferCtl, pump};
use crate::model::{Entry, EntryKind, FtpEncryption, FtpMode, LogonType};

type Stream = AsyncRustlsFtpStream;

pub struct FtpFs {
    s: Stream,
    mlsd: bool,
    be: Backend,
    label: String,
}

fn connector(p: &ConnectParams, be: &Backend, host_key: &str) -> Result<AsyncRustlsConnector> {
    let cfg = tls::client_config(host_key, p.site.accept_invalid_certs, be)?;
    Ok(AsyncRustlsConnector::from(tokio_rustls::TlsConnector::from(cfg)))
}

/// Turn TLS failures into readable messages.
fn tls_error(e: FtpError) -> anyhow::Error {
    match e {
        FtpError::UnexpectedResponse(r) => anyhow!(
            "Server refused TLS (AUTH TLS): {} {}",
            r.status.code(),
            String::from_utf8_lossy(&r.body).trim()
        ),
        FtpError::SecureError(msg) if msg.contains("UnsupportedCertVersion") => anyhow!(
            "TLS failed: the server uses an obsolete X.509 v1 certificate, which cannot be verified securely.              Ask the server administrator to install a v3 certificate."
        ),
        FtpError::SecureError(msg) => anyhow!("TLS failed: {msg}"),
        other => anyhow!("TLS failed: {other}"),
    }
}

async fn resolve(host: &str, port: u16) -> Result<SocketAddr> {
    tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("Could not resolve host {host}"))?
        .next()
        .ok_or_else(|| anyhow!("Host {host} has no addresses"))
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
        let addr = resolve(&host, port).await?;
        be.log(LogLevel::Status, &label, format!("Resolved {host} to {addr}"));

        let mut s: Stream = match site.encryption {
            FtpEncryption::Implicit => {
                let c = connector(p, be, &host_key)?;
                tokio::time::timeout(timeout, Stream::connect_secure_implicit(addr, c, &host))
                    .await
                    .map_err(|_| anyhow!("Connection timed out"))?
                    .map_err(tls_error)?
            }
            enc => {
                let plain = Stream::connect_timeout(addr, timeout).await?;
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
                                    format!(
                                        "Server does not support TLS ({} {}); continuing with plain FTP",
                                        r.status.code(),
                                        String::from_utf8_lossy(&r.body).trim()
                                    ),
                                );
                                Stream::connect_timeout(addr, timeout).await?
                            }
                            Err(e) => return Err(tls_error(e)),
                        }
                    }
                }
            }
        };
        if !matches!(site.encryption, FtpEncryption::Plain) {
            be.log(LogLevel::Status, &label, "TLS connection established");
        }

        match site.ftp_mode {
            FtpMode::Passive => {
                s.set_mode(Mode::Passive);
                s.set_passive_nat_workaround(true);
            }
            FtpMode::ExtendedPassive => s.set_mode(Mode::ExtendedPassive),
            FtpMode::Active => s = s.active_mode(Duration::from_secs(30)),
        }

        let (user, pass) = match site.logon {
            LogonType::Anonymous => ("anonymous".to_string(), "anonymous@example.com".to_string()),
            _ => (site.user.clone(), p.password.clone()),
        };
        be.log(LogLevel::Command, &label, format!("USER {user}"));
        be.log(LogLevel::Command, &label, "PASS ****");
        s.login(user.as_str(), pass.as_str()).await.context("Login failed")?;
        be.log(LogLevel::Response, &label, "230 Logged on");

        // UTF-8 file names where supported
        let _ = s.custom_command("OPTS UTF8 ON", &[Status::CommandOk, Status::CommandNotImplemented]).await;
        s.transfer_type(suppaftp::types::FileType::Binary).await?;

        let mlsd = match s.feat().await {
            Ok(f) => {
                let has = f.contains_key("MLSD") || f.contains_key("MLST");
                be.log(LogLevel::Response, &label, format!("Server features: {}", f.keys().cloned().collect::<Vec<_>>().join(", ")));
                has
            }
            Err(_) => false,
        };

        Ok(Self { s, mlsd, be: be.clone(), label })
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
        let _ = tokio::time::timeout(Duration::from_secs(5), self.s.abort(stream)).await;
    }

    async fn list_lines(&mut self, path: &str) -> Result<(Vec<String>, bool)> {
        self.s.cwd(path).await.with_context(|| format!("Could not change directory to {path}"))?;
        if self.mlsd {
            match self.s.mlsd(None).await {
                Ok(lines) => return Ok((lines, true)),
                Err(e) => {
                    self.be.log(LogLevel::Status, &self.label, format!("MLSD failed ({e}), using LIST"));
                    self.mlsd = false;
                }
            }
        }
        Ok((self.s.list(None).await?, false))
    }
}

fn jiff_to_local(dt: impl std::fmt::Display) -> Option<DateTime<Local>> {
    // jiff civil DateTime displays as 2024-01-02T03:04:05[.fff]
    let s = dt.to_string();
    let naive = chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S"))
        .ok()?;
    Some(Utc.from_utc_datetime(&naive).with_timezone(&Local))
}

#[async_trait]
impl RemoteFs for FtpFs {
    fn capabilities(&self) -> Capabilities {
        Capabilities { chmod: true, raw_commands: true, resume_upload: true, needs_mkdir: true }
    }

    async fn home(&mut self) -> Result<String> {
        Ok(self.s.pwd().await?)
    }

    async fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        self.be.log(LogLevel::Command, &self.label, format!("Listing {path}"));
        let (lines, mlsd) = self.list_lines(path).await?;
        let mut out = Vec::with_capacity(lines.len());
        for line in lines {
            let parsed = if mlsd { suppaftp::list::ListParser::parse_mlsd(&line) } else { FtpFile::from_str(&line) };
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
                    }
                }
            }
        }
        self.be.log(LogLevel::Status, &self.label, format!("Directory listing of {path} successful ({} entries)", out.len()));
        Ok(out)
    }

    async fn stat(&mut self, path: &str) -> Result<Option<Entry>> {
        match self.s.size(path).await {
            Ok(size) => {
                let modified = self.s.mdtm(path).await.ok().and_then(jiff_to_local);
                Ok(Some(Entry {
                    name: crate::model::rname(path).to_string(),
                    kind: EntryKind::File,
                    size: size as u64,
                    modified,
                    perms: None,
                    owner: None,
                }))
            }
            Err(_) => Ok(None),
        }
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("MKD {path}"));
        Ok(self.s.mkdir(path).await?)
    }

    async fn delete_file(&mut self, path: &str) -> Result<()> {
        Ok(self.s.rm(path).await?)
    }

    async fn delete_dir(&mut self, path: &str) -> Result<()> {
        Ok(self.s.rmdir(path).await?)
    }

    async fn rename(&mut self, from: &str, to: &str, _is_dir: bool) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("RNFR {from} / RNTO {to}"));
        Ok(self.s.rename(from, to).await?)
    }

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("SITE CHMOD {mode:o} {path}"));
        self.s.site(format!("CHMOD {mode:o} {path}")).await?;
        Ok(())
    }

    async fn raw_command(&mut self, cmd: &str) -> Result<String> {
        // Accept any reply code: build the list of every known status.
        let all: Vec<Status> = (100u32..600).map(Status::from).filter(|s| *s != Status::Unknown).collect();
        let r = self.s.custom_command(cmd, &all).await?;
        Ok(format!("{} {}", r.status.code(), String::from_utf8_lossy(&r.body).trim()))
    }

    async fn download(&mut self, remote: &str, local: &Path, offset: u64, ctl: &TransferCtl) -> Result<()> {
        if offset > 0 {
            self.s.resume_transfer(offset as usize).await?;
        }
        self.be.log(LogLevel::Command, &self.label, format!("RETR {remote}"));
        let mut file = if offset > 0 {
            let mut f = tokio::fs::OpenOptions::new().write(true).open(local).await?;
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            f.set_len(offset).await?;
            f
        } else {
            tokio::fs::File::create(local).await.with_context(|| format!("Cannot create {}", local.display()))?
        };
        let mut stream = self.s.retr_as_stream(remote).await?;
        let r = pump(&mut stream, &mut file, ctl).await;
        match r {
            Ok(_) => {
                stream.finish().await?;
                file.flush().await?;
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
        let mut stream = if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            self.be.log(LogLevel::Command, &self.label, format!("APPE {remote}"));
            self.s.append_with_stream(remote).await?
        } else {
            self.be.log(LogLevel::Command, &self.label, format!("STOR {remote}"));
            self.s.put_with_stream(remote).await?
        };
        let r = pump(&mut file, &mut stream, ctl).await;
        match r {
            Ok(_) => {
                stream.finish().await?;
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
        let _ = self
            .s
            .custom_command(format!("MFMT {} {}", t.format("%Y%m%d%H%M%S"), path), &[Status::File, Status::RequestedFileActionOk])
            .await;
        Ok(())
    }

    async fn keepalive(&mut self) -> Result<()> {
        Ok(self.s.noop().await?)
    }

    async fn close(&mut self) {
        let _ = self.s.quit().await;
    }
}
