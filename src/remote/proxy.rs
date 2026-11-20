//! Generic proxy support (HTTP CONNECT, SOCKS 4/4a, SOCKS 5) for every outgoing
//! connection: FTP control and passive data connections, SFTP and S3.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::config::{ProxyKind, Settings};

#[derive(Debug, Clone, PartialEq)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

impl ProxyConfig {
    /// The configured proxy, or `None` when connections go direct.
    pub fn from_settings(s: &Settings) -> Option<Self> {
        let host = s.proxy_host.trim();
        if s.proxy_kind == ProxyKind::None || host.is_empty() {
            return None;
        }
        Some(Self {
            kind: s.proxy_kind,
            host: host.trim_matches(|c| c == '[' || c == ']').to_string(),
            port: if s.proxy_port == 0 { s.proxy_kind.default_port() } else { s.proxy_port },
            user: s.proxy_user.trim().to_string(),
            password: s.proxy_password.clone(),
        })
    }

    pub fn describe(&self) -> String {
        let kind = match self.kind {
            ProxyKind::Http => "HTTP",
            ProxyKind::Socks4 => "SOCKS4",
            ProxyKind::Socks5 => "SOCKS5",
            ProxyKind::None => "no",
        };
        format!("{kind} proxy {}", host_port(&self.host, self.port))
    }

    /// The same proxy for HTTP clients (S3). Host names are resolved by the proxy.
    pub fn reqwest(&self) -> Result<reqwest::Proxy> {
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Socks4 => "socks4a",
            ProxyKind::Socks5 => "socks5h",
            ProxyKind::None => bail!("no proxy configured"),
        };
        let mut p = reqwest::Proxy::all(format!("{scheme}://{}", host_port(&self.host, self.port))).context("Invalid proxy address")?;
        if !self.user.is_empty() {
            p = p.basic_auth(&self.user, &self.password);
        }
        Ok(p)
    }
}

/// "host:port", bracketing IPv6 literals.
pub fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Open a TCP connection to `host:port`, through `proxy` if given.
pub async fn connect(proxy: Option<&ProxyConfig>, host: &str, port: u16, timeout: Duration) -> Result<TcpStream> {
    let host = host.trim_matches(|c| c == '[' || c == ']');
    let fut = async {
        match proxy {
            None => TcpStream::connect((host, port)).await.with_context(|| format!("Could not connect to {}", host_port(host, port))),
            Some(p) => match p.kind {
                ProxyKind::None => TcpStream::connect((host, port)).await.with_context(|| format!("Could not connect to {}", host_port(host, port))),
                ProxyKind::Http => http_connect(p, host, port).await,
                ProxyKind::Socks4 => {
                    let proxy_addr = (p.host.as_str(), p.port);
                    let s = if p.user.is_empty() {
                        tokio_socks::tcp::Socks4Stream::connect(proxy_addr, (host, port)).await
                    } else {
                        tokio_socks::tcp::Socks4Stream::connect_with_userid(proxy_addr, (host, port), &p.user).await
                    };
                    Ok(s.map_err(|e| anyhow!("SOCKS4 {}: {e}", p.describe()))?.into_inner())
                }
                ProxyKind::Socks5 => {
                    let proxy_addr = (p.host.as_str(), p.port);
                    let s = if p.user.is_empty() {
                        tokio_socks::tcp::Socks5Stream::connect(proxy_addr, (host, port)).await
                    } else {
                        tokio_socks::tcp::Socks5Stream::connect_with_password(proxy_addr, (host, port), &p.user, &p.password).await
                    };
                    Ok(s.map_err(|e| anyhow!("SOCKS5 {}: {e}", p.describe()))?.into_inner())
                }
            },
        }
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| anyhow!("Connection timed out"))?
}

/// HTTP/1.1 CONNECT tunnel.
async fn http_connect(p: &ProxyConfig, host: &str, port: u16) -> Result<TcpStream> {
    let mut s = TcpStream::connect((p.host.as_str(), p.port))
        .await
        .with_context(|| format!("Could not connect to the {}", p.describe()))?;
    let target = host_port(host, port);
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nUser-Agent: SWftp\r\n");
    if !p.user.is_empty() {
        let cred = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", p.user, p.password));
        req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await?;
    // Read the response header one byte at a time so nothing after it is consumed.
    let mut head = Vec::with_capacity(256);
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).await? == 0 {
            bail!("The {} closed the connection", p.describe());
        }
        head.push(b[0]);
        if head.len() > 16 * 1024 {
            bail!("The {} sent an oversized response", p.describe());
        }
    }
    let text = String::from_utf8_lossy(&head);
    let status = text.lines().next().unwrap_or("").trim().to_string();
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    match code {
        200..=299 => Ok(s),
        407 => bail!("The {} requires authentication ({status}); check the proxy user name and password in Settings", p.describe()),
        _ => bail!("The {} refused the connection to {target}: {status}", p.describe()),
    }
}

/// Expose an already-connected stream on a one-shot loopback port, for library calls
/// that insist on dialling an address themselves (implicit FTPS). Only the first
/// connection is accepted; the listener is closed afterwards.
pub async fn loopback_relay(mut stream: TcpStream) -> Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        if let Ok(Ok((mut inbound, _))) = tokio::time::timeout(Duration::from_secs(30), listener.accept()).await {
            drop(listener);
            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut stream).await;
        }
    });
    Ok(addr)
}

fn is_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !(v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast()),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            !(v6.is_loopback() || v6.is_unspecified() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
        }
    }
}

/// Where to open an FTP passive data connection through a proxy. The address in the
/// PASV/EPSV reply is used when it is a real public address; otherwise (private address
/// behind NAT, or the proxy's own address that EPSV handling substitutes) the server's
/// host name is used with the given port.
pub fn ftp_data_target(pasv: SocketAddr, proxy_peer: Option<IpAddr>, server_host: &str) -> (String, u16) {
    if Some(pasv.ip()) == proxy_peer || !is_routable(pasv.ip()) {
        (server_host.to_string(), pasv.port())
    } else {
        (pasv.ip().to_string(), pasv.port())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_target() {
        let peer = Some("203.0.113.9".parse().unwrap());
        // private PASV address -> server host name
        assert_eq!(ftp_data_target("10.0.0.5:50000".parse().unwrap(), peer, "ftp.example.com"), ("ftp.example.com".into(), 50000));
        // the proxy's own address (EPSV) -> server host name
        assert_eq!(ftp_data_target("203.0.113.9:50001".parse().unwrap(), peer, "ftp.example.com"), ("ftp.example.com".into(), 50001));
        // a real public address is honoured
        assert_eq!(ftp_data_target("198.51.100.7:50002".parse().unwrap(), peer, "ftp.example.com"), ("198.51.100.7".into(), 50002));
        assert_eq!(host_port("::1", 21), "[::1]:21");
    }

    /// End-to-end through a minimal in-process HTTP CONNECT proxy.
    #[tokio::test]
    async fn http_connect_tunnel() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = target.accept().await.unwrap();
            s.write_all(b"hello through the tunnel").await.unwrap();
        });
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut c, _) = proxy.accept().await.unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                c.read_exact(&mut b).await.unwrap();
                head.push(b[0]);
            }
            let req = String::from_utf8(head).unwrap();
            assert!(req.starts_with(&format!("CONNECT {target_addr} HTTP/1.1")));
            assert!(req.contains("Proxy-Authorization: Basic dTpw")); // "u:p"
            let mut up = TcpStream::connect(target_addr).await.unwrap();
            c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut c, &mut up).await;
        });
        let cfg = ProxyConfig { kind: ProxyKind::Http, host: "127.0.0.1".into(), port: proxy_addr.port(), user: "u".into(), password: "p".into() };
        let mut s = connect(Some(&cfg), "127.0.0.1", target_addr.port(), Duration::from_secs(5)).await.unwrap();
        let mut got = String::new();
        s.read_to_string(&mut got).await.unwrap();
        assert_eq!(got, "hello through the tunnel");
    }
}
