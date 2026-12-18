//! SFTP over SSH via `russh` + `russh-sftp` (pure Rust, no OpenSSL/libssh2).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Local};
use russh::client::{self, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::{Capabilities, ConnectParams, RemoteFs};
use crate::backend::{Backend, LogLevel, Prompt, TransferCtl, pump};
use crate::config::{HostKeyStatus, TrustDecision};
use crate::model::{Entry, EntryKind, LogonType, mode_to_string, rjoin, rname};

struct SshHandler {
    host_key: String,
    be: Backend,
    label: String,
}

impl client::Handler for SshHandler {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let pk = key.public_key();
        let fp = pk.fingerprint(HashAlg::Sha256).to_string();
        let algo = pk.algorithm().to_string();
        let status = self.be.trust.lock().ssh_status(&self.host_key, &fp);
        let changed_from = match status {
            HostKeyStatus::Trusted => return Ok(true),
            HostKeyStatus::Unknown => None,
            HostKeyStatus::Changed { old } => Some(old),
        };
        self.be.log(LogLevel::Status, &self.label, format!("Server host key: {algo} {fp}"));
        let decision = self
            .be
            .ask(|reply| Prompt::HostKey { host: self.host_key.clone(), algorithm: algo.clone(), fingerprint: fp.clone(), changed_from, reply })
            .await
            .unwrap_or(TrustDecision::Reject);
        match decision {
            TrustDecision::Reject => {
                self.be.log(LogLevel::Error, &self.label, "Host key rejected by user");
                Ok(false)
            }
            d => {
                self.be.trust.lock().trust_ssh(&self.host_key, &fp, d == TrustDecision::AcceptAlways);
                Ok(true)
            }
        }
    }
}

pub struct SftpFs {
    handle: Handle<SshHandler>,
    sftp: SftpSession,
    be: Backend,
    label: String,
}

fn attrs_to_entry(name: String, a: &FileAttributes, link_to_dir: Option<bool>) -> Entry {
    let mode = a.permissions.unwrap_or(0);
    let ftype = mode & 0o170000;
    let is_dir = ftype == 0o040000;
    let is_link = ftype == 0o120000;
    let kind = if is_link {
        EntryKind::Link { to_dir: link_to_dir.unwrap_or(false) }
    } else if is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    let modified = a.mtime.map(|t| DateTime::<Local>::from(UNIX_EPOCH + Duration::from_secs(t as u64)));
    let owner = match (&a.user, a.uid, &a.group, a.gid) {
        (Some(u), _, Some(g), _) => Some(format!("{u} {g}")),
        (_, Some(u), _, Some(g)) => Some(format!("{u} {g}")),
        _ => None,
    };
    Entry {
        name,
        kind,
        size: if is_dir { 0 } else { a.size.unwrap_or(0) },
        modified,
        perms: a.permissions.map(|_| mode_to_string(mode, is_dir, is_link)),
        owner,
    }
}

impl SftpFs {
    pub async fn connect(p: &ConnectParams, be: &Backend) -> Result<Self> {
        let site = &p.site;
        let label = p.label();
        let host = site.host.trim().to_string();
        if host.is_empty() {
            bail!("No host given");
        }
        let port = site.effective_port();
        let config = client::Config { inactivity_timeout: None, keepalive_interval: Some(Duration::from_secs(30)), keepalive_max: 3, ..Default::default() };
        let handler = SshHandler { host_key: format!("{host}:{port}"), be: be.clone(), label: label.clone() };
        // Only the TCP connect + handshake is bounded here; the host-key prompt may wait on the user.
        let mut handle = match be.proxy_for(site) {
            None => client::connect(Arc::new(config), (host.as_str(), port), handler).await.context("SSH connection failed")?,
            Some(px) => {
                be.log(LogLevel::Status, &label, format!("Connecting to {} through {}", super::proxy::host_port(&host, port), px.describe()));
                let tcp = super::proxy::connect(Some(&px), &host, port, be.timeout()).await?;
                client::connect_stream(Arc::new(config), tcp, handler).await.context("SSH connection failed")?
            }
        };
        be.log(LogLevel::Status, &label, "SSH session established, authenticating");

        let user = site.user.clone();
        let ok = match site.logon {
            LogonType::KeyFile => {
                let path = site.key_file.trim();
                if path.is_empty() {
                    bail!("No key file configured for this site");
                }
                let key = match load_secret_key(path, None) {
                    Ok(k) => k,
                    Err(_) if !p.password.is_empty() => {
                        load_secret_key(path, Some(&p.password)).with_context(|| format!("Could not decrypt key file {path}"))?
                    }
                    Err(e) => return Err(anyhow!("Could not load key file {path}: {e}")),
                };
                let hash = handle.best_supported_rsa_hash().await?.flatten();
                be.log(LogLevel::Command, &label, format!("Authenticating with public key ({path})"));
                handle.authenticate_publickey(user.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success()
            }
            LogonType::Agent => Self::auth_agent(&mut handle, &user, be, &label).await?,
            _ => {
                be.log(LogLevel::Command, &label, "Authenticating with password");
                let ok = handle.authenticate_password(user.clone(), p.password.clone()).await?.success();
                if ok { true } else { Self::auth_keyboard(&mut handle, &user, &p.password, be, &label).await? }
            }
        };
        if !ok {
            bail!("Authentication failed");
        }
        be.log(LogLevel::Response, &label, "Authentication successful");

        let channel = handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        let sftp = SftpSession::new(channel.into_stream()).await.context("Starting SFTP subsystem failed")?;
        sftp.set_timeout(be.timeout().as_secs());
        Ok(Self { handle, sftp, be: be.clone(), label })
    }

    async fn auth_keyboard(handle: &mut Handle<SshHandler>, user: &str, password: &str, be: &Backend, label: &str) -> Result<bool> {
        be.log(LogLevel::Command, label, "Trying keyboard-interactive authentication");
        let mut resp = handle.authenticate_keyboard_interactive_start(user.to_string(), None::<String>).await?;
        for _ in 0..8 {
            match resp {
                KeyboardInteractiveAuthResponse::Success => return Ok(true),
                KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    let mut answers = Vec::new();
                    for pr in &prompts {
                        if !pr.echo && pr.prompt.to_lowercase().contains("pass") {
                            answers.push(password.to_string());
                        } else {
                            // e.g. OTP / verification code: ask the user
                            let a = be
                                .ask(|reply| Prompt::Password { site_name: label.to_string(), message: pr.prompt.clone(), reply })
                                .await
                                .flatten()
                                .unwrap_or_default();
                            answers.push(a);
                        }
                    }
                    resp = handle.authenticate_keyboard_interactive_respond(answers).await?;
                }
            }
        }
        Ok(false)
    }

    async fn auth_agent(handle: &mut Handle<SshHandler>, user: &str, be: &Backend, label: &str) -> Result<bool> {
        use russh::keys::agent::client::AgentClient;
        be.log(LogLevel::Command, label, "Authenticating via SSH agent");
        #[cfg(windows)]
        {
            if let Ok(mut agent) = AgentClient::connect_pageant().await
                && Self::try_agent(handle, user, &mut agent).await?
            {
                return Ok(true);
            }
            if let Ok(mut agent) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
                return Self::try_agent(handle, user, &mut agent).await;
            }
            bail!("No SSH agent found (start Pageant or the OpenSSH Authentication Agent service)")
        }
        #[cfg(not(windows))]
        {
            let mut agent = AgentClient::connect_env().await.context("No SSH agent found (SSH_AUTH_SOCK)")?;
            Self::try_agent(handle, user, &mut agent).await
        }
    }

    async fn try_agent<S>(handle: &mut Handle<SshHandler>, user: &str, agent: &mut russh::keys::agent::client::AgentClient<S>) -> Result<bool>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let ids = agent.request_identities().await.map_err(|e| anyhow!("Agent error: {e:?}"))?;
        let hash = handle.best_supported_rsa_hash().await?.flatten();
        for id in ids {
            let pk = id.public_key().into_owned();
            let r = handle.authenticate_publickey_with(user.to_string(), pk, hash, agent).await.map_err(|e| anyhow!("Agent auth error: {e:?}"))?;
            if r.success() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[async_trait]
impl RemoteFs for SftpFs {
    fn capabilities(&self) -> Capabilities {
        Capabilities { chmod: true, raw_commands: false, resume_upload: true, needs_mkdir: true }
    }

    async fn home(&mut self) -> Result<String> {
        Ok(self.sftp.canonicalize(".").await?)
    }

    async fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        self.be.log(LogLevel::Command, &self.label, format!("Listing {path}"));
        let rd = self.sftp.read_dir(path).await.with_context(|| format!("Could not list {path}"))?;
        let mut out = Vec::new();
        for e in rd {
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let meta = e.metadata();
            let mode = meta.permissions.unwrap_or(0) & 0o170000;
            let link_to_dir = if mode == 0o120000 {
                // resolve symlink target type
                Some(self.sftp.metadata(rjoin(path, &name)).await.map(|m| (m.permissions.unwrap_or(0) & 0o170000) == 0o040000).unwrap_or(false))
            } else {
                None
            };
            out.push(attrs_to_entry(name, &meta, link_to_dir));
        }
        self.be.log(LogLevel::Status, &self.label, format!("Directory listing of {path} successful ({} entries)", out.len()));
        Ok(out)
    }

    async fn stat(&mut self, path: &str) -> Result<Option<Entry>> {
        match self.sftp.metadata(path).await {
            Ok(m) => Ok(Some(attrs_to_entry(rname(path).to_string(), &m, None))),
            Err(e) if sftp_absent(&e) => Ok(None),
            // Some servers answer "failure" (or similar) for a missing file: the folder
            // listing decides. A connection problem says nothing, so it stays an error.
            Err(e @ russh_sftp::client::error::Error::Status(_)) => {
                let parent = crate::model::rparent(path);
                match self.sftp.read_dir(&parent).await {
                    Ok(rd) => match rd.into_iter().find(|x| x.file_name() == rname(path)) {
                        Some(x) => Ok(Some(attrs_to_entry(x.file_name(), &x.metadata(), None))),
                        None => Ok(None),
                    },
                    // A folder that doesn't exist yet holds nothing.
                    Err(d) if sftp_absent(&d) => Ok(None),
                    Err(_) => Err(anyhow!("Cannot check whether {path} exists: {e}")),
                }
            }
            Err(e) => Err(anyhow!("Cannot check whether {path} exists: {e}")),
        }
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("mkdir {path}"));
        Ok(self.sftp.create_dir(path).await?)
    }

    async fn delete_file(&mut self, path: &str) -> Result<()> {
        Ok(self.sftp.remove_file(path).await?)
    }

    async fn delete_dir(&mut self, path: &str) -> Result<()> {
        Ok(self.sftp.remove_dir(path).await?)
    }

    async fn rename(&mut self, from: &str, to: &str, _is_dir: bool) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("rename {from} -> {to}"));
        Ok(self.sftp.rename(from, to).await?)
    }

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("chmod {mode:o} {path}"));
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        Ok(self.sftp.set_metadata(path, attrs).await?)
    }

    async fn download(&mut self, remote: &str, local: &Path, offset: u64, ctl: &TransferCtl) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("get {remote}"));
        let mut src = self.sftp.open(remote).await.with_context(|| format!("Cannot open {remote}"))?;
        let mut dst = if offset > 0 {
            src.seek(std::io::SeekFrom::Start(offset)).await?;
            let mut f = tokio::fs::OpenOptions::new().write(true).open(local).await?;
            f.set_len(offset).await?;
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            f
        } else {
            tokio::fs::File::create(local).await.with_context(|| format!("Cannot create {}", local.display()))?
        };
        pump(&mut src, &mut dst, ctl).await?;
        dst.flush().await?;
        let _ = src.shutdown().await;
        Ok(())
    }

    async fn upload(&mut self, local: &Path, remote: &str, offset: u64, ctl: &TransferCtl) -> Result<()> {
        self.be.log(LogLevel::Command, &self.label, format!("put {remote}"));
        let mut src = tokio::fs::File::open(local).await.with_context(|| format!("Cannot open {}", local.display()))?;
        let mut dst = if offset > 0 {
            src.seek(std::io::SeekFrom::Start(offset)).await?;
            let mut f = self.sftp.open_with_flags(remote, OpenFlags::WRITE).await?;
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            f
        } else {
            self.sftp
                .open_with_flags(remote, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
                .await
                .with_context(|| format!("Cannot create {remote}"))?
        };
        pump(&mut src, &mut dst, ctl).await?;
        dst.shutdown().await?;
        Ok(())
    }

    async fn set_mtime(&mut self, path: &str, mtime: SystemTime) -> Result<()> {
        let secs = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
        let mut attrs = FileAttributes::empty();
        attrs.mtime = Some(secs);
        attrs.atime = Some(secs);
        let _ = self.sftp.set_metadata(path, attrs).await;
        Ok(())
    }

    async fn keepalive(&mut self) -> Result<()> {
        self.sftp.canonicalize(".").await?;
        Ok(())
    }

    async fn close(&mut self) {
        let _ = self.sftp.close().await;
        let _ = self.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
}

/// Whether a failed stat means the file doesn't exist: only "no such file" does.
fn sftp_absent(e: &russh_sftp::client::error::Error) -> bool {
    matches!(e, russh_sftp::client::error::Error::Status(s) if s.status_code == russh_sftp::protocol::StatusCode::NoSuchFile)
}

#[cfg(test)]
mod stat_tests {
    use super::*;
    use russh_sftp::protocol::{Status, StatusCode};

    fn status(code: StatusCode) -> russh_sftp::client::error::Error {
        russh_sftp::client::error::Error::Status(Status { id: 0, status_code: code, error_message: String::new(), language_tag: String::new() })
    }

    #[test]
    fn only_no_such_file_means_absent() {
        assert!(sftp_absent(&status(StatusCode::NoSuchFile)));
        // Anything else (permission denied, a failure, a dropped connection) says nothing about
        // whether the file is there: it must not be overwritten as if it weren't.
        assert!(!sftp_absent(&status(StatusCode::PermissionDenied)));
        assert!(!sftp_absent(&status(StatusCode::Failure)));
        assert!(!sftp_absent(&russh_sftp::client::error::Error::Timeout));
    }
}

/// The key types SWftp could load before russh 0.66 split them into optional features. Each
/// feature that's missing makes one of these fail, so turning one off by accident is caught here.
/// The keys are throwaway ones made for this test only; they open nothing.
#[cfg(test)]
mod key_file_tests {
    use russh::keys::{Algorithm, EcdsaCurve, load_secret_key};

    const ED25519: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACCE+lZcFp/pUXFinze0R+vfZ19FQAbnkOlwh5MKsfJKzAAAAIgDrFrDA6xa
wwAAAAtzc2gtZWQyNTUxOQAAACCE+lZcFp/pUXFinze0R+vfZ19FQAbnkOlwh5MKsfJKzA
AAAEAZurHTkz/1aX4S7Mi8Zw8tZ7ppkW47eh6BHvp0UI5pwYT6VlwWn+lRcWKfN7RH699n
X0VABueQ6XCHkwqx8krMAAAABHRlc3QB
-----END OPENSSH PRIVATE KEY-----\n";

    const ECDSA: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAaAAAABNlY2RzYS
1zaGEyLW5pc3RwMjU2AAAACG5pc3RwMjU2AAAAQQTdmrK13NgQ9vjfdu2upa5JnJ3EHhJH
4uTXxj5WLE3SHoNGx94Ob4gAETOF8oVANEfyVYjfnHWFOjWLVJ2hv3MqAAAAoOkkClXpJA
pVAAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBN2asrXc2BD2+N92
7a6lrkmcncQeEkfi5NfGPlYsTdIeg0bH3g5viAARM4XyhUA0R/JViN+cdYU6NYtUnaG/cy
oAAAAgeD70zoiw3gRBauJ5NsNGRUBIzdn7ZgbA3VR82WnxiIAAAAAEdGVzdAECAwQ=
-----END OPENSSH PRIVATE KEY-----\n";

    const RSA: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAABFwAAAAdzc2gtcn
NhAAAAAwEAAQAAAQEAsDgo7H1Bpiq066vHjZVVgd7Cf7igI/iIi7x6EW6WLt3JyoenEOIQ
zIL0wPkhTcpLdZtIMQdBf2i26F02/7ppAYIQqMJRDqCO6/bIlmsCM8kBC5/VCIw90lqTSa
QMArxoUe/bspGHaT9ji9ET+/2biwkCeu3mSLun5eP9J+6j2qWeLE8Wd7+t4w9kNegPVcSy
c21BLSep5qQMgrrPXQyz6vwN8ggLzxhKXUmrSV/3oaP0P4q4K+KC5muIA1mJs9HJM1EXUv
2A9b88toBrC2nAEOmFRT1citPxXONnZHmH1uEtbNho7j2h72Ct7rZ9pkuhX+yG6E/0RnIq
kuh2uOE57QAAA8Ch2zKDodsygwAAAAdzc2gtcnNhAAABAQCwOCjsfUGmKrTrq8eNlVWB3s
J/uKAj+IiLvHoRbpYu3cnKh6cQ4hDMgvTA+SFNykt1m0gxB0F/aLboXTb/umkBghCowlEO
oI7r9siWawIzyQELn9UIjD3SWpNJpAwCvGhR79uykYdpP2OL0RP7/ZuLCQJ67eZIu6fl4/
0n7qPapZ4sTxZ3v63jD2Q16A9VxLJzbUEtJ6nmpAyCus9dDLPq/A3yCAvPGEpdSatJX/eh
o/Q/irgr4oLma4gDWYmz0ckzURdS/YD1vzy2gGsLacAQ6YVFPVyK0/Fc42dkeYfW4S1s2G
juPaHvYK3utn2mS6Ff7IboT/RGciqS6Ha44TntAAAAAwEAAQAAAQAFepAufsbK/rJrzluG
B8x7XRyRIdbGxNwinhGcgk1EjUGQHK9sILSIKz0mqnLniysqmlFAXFBOwLJzydbN1MhIKK
NRyo2AcID+Y0iWwU0gT4xLBc/hiWda/NUYpHNO0CKdLjbXgoX3gXtGllGc/iRMdRNWP5hv
OU24dyIV5anuAGF6O0Z/BijoPsCxPQ13XgwUU2CTTHh+/pEiPGFgoS0pX3beF+3qxHHppV
qhq20cO6D0vvQ8mlSW72rTTpO5CPaaktWxSTCpmZEuWcTQxfLlPj5DoUDHxg0HO/UFwKEY
ao17joNr/N0sIeCuUGh5jUEyoLazKUr5latm3S8yeYghAAAAgQC5CgbDVUbKC4uw9tzmC9
emDOnUm3GNiKf1pv+Gp+ufZ51UH8hbyVuuLbduKUDihWAFzLYWGAfYdWKG3vYsTT9Onkq4
ewrdlWr5bPb1mFm29/hWKUfZBRMXezhH5p891WZaZfrRDDr+yyZI8mc0HFuPQ5TEDIn4tu
s3+mgt3Xy/ZAAAAIEA365VAS38eGzAwPC9TcFoJOLxwY5uoheq8Zzh40sru/XaR9OmUjxz
kgop6aE5gJuePhgaKGLqlA1wjIZH9rQ5W5tDHCqqcLAz9V8b2h7u0mvc59I+u1WCtgfJ+g
lU5jjN4fIQGnGQ5os/4lrtuVDEc5y7IIP79wc5WV9JHMh3fA0AAACBAMmuSOSeJBXNdarB
3UjRrqIkrdmuW+p3N31cXXUD36z0j6rZBemwVSBCNokbF51lj8vnxd9sLPW8HS0BCIZDbX
aKhlSuXVn8PyiR9RfKvorzu/beJvCRINf/+GIdzTyxNM0Cm/VuAyl46kKLOBli4+aCLOi6
CSdyFmzajfP+lN1hAAAABHRlc3QBAgMEBQY=
-----END OPENSSH PRIVATE KEY-----\n";

    const ED25519_ENC: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABAhpqfnwr
sDNTc8r0C/Yo67AAAAGAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIDrFKgCSyFfLuBAX
yUF6lDnyML+aekhbVZPuW/r37+bPAAAAkEYo4BEsygLBB1FFHdURcDnsoDavbYpHAQoiYV
HQMO6GDncX8G+HvuBPGvFzoq0XzeWi3adVZcj90SafGyD7eo1VIMYLxB30FmkShOkoRFga
VwZD5skXsUSukHDEiPzbmAOUqDWhQKpcKaPQurNWKe27YeLO6DSM5GcezZrY0suO+7SKGP
aoscmCUaLnB4ovZA==
-----END OPENSSH PRIVATE KEY-----\n";

    const RSA_PEM: &str = "-----BEGIN RSA PRIVATE KEY-----
MIIEowIBAAKCAQEAo5reZbv6x+YPB6bIYTeHONVKzMEpuc0dJrIihoBc+oDU8XhE
ZOLXJg6EtObAa0dYP4Z9GPiETrjCkPoSNsxz18JpDQXVqIOZQhMxI+1wXB5T11ej
8NSeBJkplWIsQGGANu9UxpSBSmr6OxdeqDoTUP2a3Bp8+OcqVs6AqZIFmX1qKEUO
gdcgmHKEgq0ZCQYQJNd1VCkJ2O3VhZdR2f4v455959WjUuQZBRcg+0Los+bK2LgD
Obw0+Xp/4qb4oCTTbIfni+9YjASx6vBJ135xcjUb35jAAn0yEGt+6Fdj+BBmWt7p
5WUWo3W5PhHt9F0h+mO8IJp3Qbit+n/8fL+2QQIDAQABAoIBAADBIQ2GcnCtduPH
Laoy6DhTnssepySdiVamTi6qVO+eKJWY5N0U8csnHqDxQTd8qVdPpjMlDS0id50G
B1KjrOEG51C/4Q4EsZ3g93emShsrlw8rFpAkh5v1msxB8FwJf3EC7ombvTLWkRbZ
W3DZBzubjawTm4aDxndWB++K57O6ltLs5z+ym6ONdeKsq9kGyM54m1Vlv5/pxz2V
J6ILfQ3jw/MR/JBnGYILK6/seDWwSETczsWh09CXa2jX/ZPqyy7B+t92eRC1ttDk
+LfmDYeE76YYapuYeIWFOOmACPfqPXO263q4hAU8mT7NqdPLYGnjhvU8ooJr3p2J
Enr+AbECgYEA1h5zlu3HAF9lcVEqJFnhBDUZTimW/EGEJGyicu7KjazebyykakTA
1RWtEWvTqJDqdKJwaSEUYdoCD91pba4jgNwsDRBiCmv/l7c3kwDbVPujwy97kdZq
e0p3i8K6/F5vN/JuTM0V3gldz6XoZHSZPqmhfg5HmZOw3V7E5Yq+o7kCgYEAw5sJ
dgU71x0u/evedzRFke1bBkbJ3PzGkpu2akV3vgzKDny4qFAGCO3my2DfMEVCn2ez
SIWRFpubKxxO3TlP3ktSiRO4LoQgP6fI5TeLD0WTRXrsJdy9prIUyD/yUAYqgZ1s
KdQr3Iv5jXaEMEubFy2X2FsEKwhCiYVlS7bjeskCgYEAl7/HLg1gvyvc6j2av16P
sfqr75BcOHV6YJI5Y3lHRrdggaxC7inB/IK7QKCJxmrGL1k8j9Vo65ylX3cNFDWZ
ZecktTGKOlamM3EfSukNiSI6wsdxLT+oAa8aIIwnF1saOa1wbK/gspcyzEqJ9EAK
p7VzBbK7HeXlME7M/t2hFMkCgYBjVFd5ly7MDgXO6/gMkH7Dm8Sda1UW40XzLR90
19H2sIfq02ryDbEC18xbetXbrVAnooFoUmtbD6m8OqPRs0jbmWRQN7NP68h0ir95
prr3Bl3C6qkAkRe9jrD+/3oNKRRsvYQvuY6McIhJTeXSoJIhMwXo2E9Fiuw+6X6G
9FiQAQKBgDdffuaNP3kcid+cCHmrM6e4A/BKzGG59kAyBENwQZI2WBZVWKOwxHsn
fXiWTvod25g/KqkTw12k1R31QCpPyINE2Ro4G69iF1+I867UKxzUL1ddNmnFaRBP
fBH+mHYDHBUw6CU9xFHCu9EQwOXS9ABapD5xQEWWW8m92A+e1vji
-----END RSA PRIVATE KEY-----\n";

    fn load(name: &str, text: &str, password: Option<&str>) -> Result<russh::keys::PrivateKey, russh::keys::Error> {
        let path = std::env::temp_dir().join(format!("swftp-keytest-{}-{name}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        let key = load_secret_key(&path, password);
        let _ = std::fs::remove_file(&path);
        key
    }

    #[test]
    fn loads_ed25519_ecdsa_and_rsa_keys() {
        assert_eq!(load("ed25519", ED25519, None).unwrap().algorithm(), Algorithm::Ed25519);
        assert_eq!(load("ecdsa", ECDSA, None).unwrap().algorithm(), Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 });
        assert!(matches!(load("rsa", RSA, None).unwrap().algorithm(), Algorithm::Rsa { .. }));
    }

    #[test]
    fn loads_old_pem_rsa_keys() {
        assert!(matches!(load("rsa_pem", RSA_PEM, None).unwrap().algorithm(), Algorithm::Rsa { .. }));
    }

    #[test]
    fn loads_password_protected_keys() {
        assert_eq!(load("enc", ED25519_ENC, Some("secret")).unwrap().algorithm(), Algorithm::Ed25519);
        assert!(load("enc-wrong", ED25519_ENC, Some("wrong")).is_err());
    }
}
