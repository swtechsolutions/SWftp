//! Core data types shared by the protocol layer, the transfer engine and the UI.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
pub enum Protocol {
    #[default]
    Ftp,
    Sftp,
    S3,
}

impl Protocol {
    pub const ALL: [Protocol; 3] = [Protocol::Ftp, Protocol::Sftp, Protocol::S3];

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP / FTPS",
            Protocol::Sftp => "SFTP (SSH)",
            Protocol::S3 => "Amazon S3 / compatible",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Protocol::Ftp => "ftp",
            Protocol::Sftp => "sftp",
            Protocol::S3 => "s3",
        }
    }

    pub fn default_port(self, enc: FtpEncryption) -> u16 {
        match self {
            Protocol::Ftp => {
                if enc == FtpEncryption::Implicit {
                    990
                } else {
                    21
                }
            }
            Protocol::Sftp => 22,
            Protocol::S3 => 443,
        }
    }
}

/// Mirrors FileZilla's "Encryption" choice for FTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
pub enum FtpEncryption {
    /// Use explicit FTP over TLS if the server supports it, otherwise plain FTP.
    #[default]
    ExplicitIfAvailable,
    /// Require explicit FTP over TLS (AUTH TLS).
    RequireExplicit,
    /// Implicit FTP over TLS (usually port 990).
    Implicit,
    /// Plain, unencrypted FTP.
    Plain,
}

impl FtpEncryption {
    pub const ALL: [FtpEncryption; 4] = [
        FtpEncryption::ExplicitIfAvailable,
        FtpEncryption::RequireExplicit,
        FtpEncryption::Implicit,
        FtpEncryption::Plain,
    ];
    pub fn label(self) -> &'static str {
        match self {
            FtpEncryption::ExplicitIfAvailable => "Use explicit FTP over TLS if available",
            FtpEncryption::RequireExplicit => "Require explicit FTP over TLS",
            FtpEncryption::Implicit => "Require implicit FTP over TLS",
            FtpEncryption::Plain => "Only use plain FTP (insecure)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
pub enum FtpMode {
    #[default]
    Passive,
    ExtendedPassive,
    Active,
}

impl FtpMode {
    pub const ALL: [FtpMode; 3] = [FtpMode::Passive, FtpMode::ExtendedPassive, FtpMode::Active];
    pub fn label(self) -> &'static str {
        match self {
            FtpMode::Passive => "Passive (PASV)",
            FtpMode::ExtendedPassive => "Extended passive (EPSV)",
            FtpMode::Active => "Active (PORT)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
pub enum LogonType {
    Anonymous,
    #[default]
    Normal,
    /// Ask for the password on every connect; never stored.
    AskPassword,
    /// SFTP: authenticate with a private key file.
    KeyFile,
    /// SFTP: authenticate through a running SSH agent (Pageant / OpenSSH agent).
    Agent,
}

impl LogonType {
    pub fn label(self) -> &'static str {
        match self {
            LogonType::Anonymous => "Anonymous",
            LogonType::Normal => "Normal",
            LogonType::AskPassword => "Ask for password",
            LogonType::KeyFile => "Key file",
            LogonType::Agent => "SSH agent (Pageant / ssh-agent)",
        }
    }

    pub fn available(proto: Protocol) -> &'static [LogonType] {
        match proto {
            Protocol::Ftp => &[LogonType::Anonymous, LogonType::Normal, LogonType::AskPassword],
            Protocol::Sftp => &[
                LogonType::Normal,
                LogonType::AskPassword,
                LogonType::KeyFile,
                LogonType::Agent,
            ],
            Protocol::S3 => &[LogonType::Normal, LogonType::AskPassword, LogonType::Anonymous],
        }
    }

    pub fn uses_password(self) -> bool {
        matches!(self, LogonType::Normal | LogonType::KeyFile)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A symbolic link; `to_dir` tells whether it resolves to a directory.
    Link { to_dir: bool },
}

/// One row of a directory listing (local or remote).
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<DateTime<Local>>,
    pub perms: Option<String>,
    pub owner: Option<String>,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Dir | EntryKind::Link { to_dir: true })
    }
    pub fn is_link(&self) -> bool {
        matches!(self.kind, EntryKind::Link { .. })
    }
    pub fn type_label(&self) -> String {
        if self.is_dir() {
            return if self.is_link() { "Folder link".into() } else { "Folder".into() };
        }
        match self.name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{} file", ext.to_uppercase()),
            _ => "File".into(),
        }
    }
}

/// Format a POSIX mode as `rwxr-xr-x`.
pub fn mode_to_string(mode: u32, is_dir: bool, is_link: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_link {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// Parse `rwxr-xr-x` (with or without the leading type char) back to a mode.
pub fn string_to_mode(s: &str) -> Option<u32> {
    let chars: Vec<char> = s.chars().collect();
    let chars = match chars.len() {
        10 => &chars[1..],
        9 => &chars[..],
        _ => return None,
    };
    let mut mode = 0u32;
    for (i, c) in chars.iter().enumerate() {
        if *c != '-' {
            mode |= 1 << (8 - i);
        }
    }
    Some(mode)
}

// ---------- remote path helpers (always '/'-separated) ----------

pub fn rjoin(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "/" {
        format!("/{}", name.trim_start_matches('/'))
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name.trim_start_matches('/'))
    }
}

pub fn rparent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => trimmed[..i].to_string(),
    }
}

pub fn rname(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{:.1} {}", v, UNITS[u])
}

pub fn human_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".into();
    }
    let s = secs as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// Simple case-insensitive wildcard match supporting `*` and `?`.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Filename filter used by the pane filter box: wildcard if it contains `*`/`?`,
/// otherwise a case-insensitive substring match.
pub fn filter_match(filter: &str, name: &str) -> bool {
    let f = filter.trim();
    if f.is_empty() {
        return true;
    }
    if f.contains('*') || f.contains('?') {
        wildcard_match(f, name)
    } else {
        name.to_lowercase().contains(&f.to_lowercase())
    }
}

/// What the Quickconnect host field (a bare host or a URL) asks for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QuickTarget {
    /// Set when the text starts with a scheme (`ftp://`, `ftps://`, `sftp://`, `s3://`).
    pub protocol: Option<Protocol>,
    /// `ftps://` means implicit TLS (as in FileZilla).
    pub implicit_tls: bool,
    pub user: Option<String>,
    pub password: Option<String>,
    /// Host name or IP address, without IPv6 brackets.
    pub host: String,
    pub port: Option<u16>,
    /// Remote directory, starting with '/'; empty if none was given.
    pub path: String,
}

/// Decode `%XX` escapes (so user names and passwords can contain `@`, `:` or `/`).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `h` reads as "host", "host:port", "[IPv6]..." or a bare IPv6 address, rather than
/// the start of a password that contains a '/'.
fn looks_like_host(h: &str) -> bool {
    h.starts_with('[')
        || h.parse::<std::net::Ipv6Addr>().is_ok()
        || h.split_once(':').is_none_or(|(_, p)| p.parse::<u16>().is_ok())
}

/// Parse the Quickconnect host field, e.g. `sftp://user:pa/ss@[2001:db8::1]:2222/srv/www`,
/// `user@example.com@host`, `::1` or `host:21`. An '@' in a password that also contains a
/// '/' after it must be written as `%40`: `u:p@ss/word@host` reads as host `ss`.
pub fn parse_quick(input: &str) -> QuickTarget {
    let mut t = QuickTarget::default();
    let mut rest = input.trim();
    for (pfx, p) in [("sftp://", Protocol::Sftp), ("ftps://", Protocol::Ftp), ("ftp://", Protocol::Ftp), ("s3://", Protocol::S3)] {
        if rest.len() >= pfx.len() && rest[..pfx.len()].eq_ignore_ascii_case(pfx) {
            t.protocol = Some(p);
            t.implicit_tls = pfx == "ftps://";
            rest = &rest[pfx.len()..];
            break;
        }
    }
    // User info ends at the last '@' before the path. A user name may contain '@' (an e-mail),
    // a password may contain '/', and the path may contain '@' too.
    let at = match rest.find('/') {
        None => rest.rfind('@'),
        Some(s) => {
            let head = &rest[..s];
            let host = head.rsplit_once('@').map_or(head, |(_, h)| h);
            if looks_like_host(host) {
                // "user:p@host/mail@archive", "host:21/mail@archive", "[::1]/path"
                head.rfind('@')
            } else {
                // "user:pa/ss@host/path": the first '/' is in the password. The user info ends
                // at the last '@' before the '/' that follows the first '@' after it.
                rest[s..].find('@').map(|i| {
                    let first = s + i;
                    let end = rest[first..].find('/').map_or(rest.len(), |j| first + j);
                    rest[..end].rfind('@').unwrap_or(first)
                })
            }
        }
    };
    if let Some(at) = at {
        let info = &rest[..at];
        match info.split_once(':') {
            Some((u, p)) => {
                t.user = Some(percent_decode(u));
                t.password = Some(percent_decode(p));
            }
            None => t.user = Some(percent_decode(info)),
        }
        rest = &rest[at + 1..];
    }
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    t.path = if path == "/" { String::new() } else { path.to_string() };
    if let Some(inner) = hostport.strip_prefix('[') {
        // [IPv6]:port
        match inner.split_once(']') {
            Some((h, after)) => {
                t.host = h.to_string();
                t.port = after.strip_prefix(':').and_then(|p| p.parse().ok());
            }
            None => t.host = inner.to_string(),
        }
    } else if hostport.matches(':').count() > 1 {
        t.host = hostport.to_string(); // bare IPv6 address: no port possible
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => {
                t.host = h.to_string();
                t.port = p.parse().ok();
            }
            _ => t.host = hostport.to_string(),
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_targets() {
        let t = parse_quick("sftp://bob:pa/ss@host.example:2222/srv/www");
        assert_eq!(t.protocol, Some(Protocol::Sftp));
        assert_eq!((t.user.as_deref(), t.password.as_deref()), (Some("bob"), Some("pa/ss")));
        assert_eq!((t.host.as_str(), t.port, t.path.as_str()), ("host.example", Some(2222), "/srv/www"));

        let t = parse_quick("ftp://me@example.com:p@ss@ftp.example.com/dir");
        assert_eq!((t.user.as_deref(), t.password.as_deref()), (Some("me@example.com"), Some("p@ss")));
        assert_eq!((t.host.as_str(), t.path.as_str()), ("ftp.example.com", "/dir"));

        let t = parse_quick("ftp://u:a%2Fb%40c@h");
        assert_eq!((t.password.as_deref(), t.host.as_str()), (Some("a/b@c"), "h"));

        let t = parse_quick("ftps://[2001:db8::1]:990/pub");
        assert!(t.implicit_tls);
        assert_eq!((t.host.as_str(), t.port, t.path.as_str()), ("2001:db8::1", Some(990), "/pub"));

        let t = parse_quick("user@[::1]");
        assert_eq!((t.user.as_deref(), t.host.as_str(), t.port), (Some("user"), "::1", None));

        let t = parse_quick("fe80::1");
        assert_eq!((t.host.as_str(), t.port), ("fe80::1", None));

        let t = parse_quick("host:21");
        assert_eq!((t.protocol, t.host.as_str(), t.port, t.user), (None, "host", Some(21), None));

        // a path containing '@' without user info
        let t = parse_quick("ftp://host/mail@archive");
        assert_eq!((t.user, t.host.as_str(), t.path.as_str()), (None, "host", "/mail@archive"));
        let t = parse_quick("host:21/mail@archive");
        assert_eq!((t.user, t.host.as_str(), t.port, t.path.as_str()), (None, "host", Some(21), "/mail@archive"));

        // user info and a path containing '@': the password must not go to "archive"
        let t = parse_quick("ftp://u:p@host/mail@archive");
        assert_eq!((t.user.as_deref(), t.password.as_deref()), (Some("u"), Some("p")));
        assert_eq!((t.host.as_str(), t.path.as_str()), ("host", "/mail@archive"));
        let t = parse_quick("ftp://u:pa/ss@host/mail@archive");
        assert_eq!((t.password.as_deref(), t.host.as_str(), t.path.as_str()), (Some("pa/ss"), "host", "/mail@archive"));
        let t = parse_quick("ftp://me@x.com:pa/ss@host/dir");
        assert_eq!((t.user.as_deref(), t.password.as_deref()), (Some("me@x.com"), Some("pa/ss")));
        assert_eq!((t.host.as_str(), t.path.as_str()), ("host", "/dir"));
        // '@' before a '/' in the password reads as the end of the user info (as in a URL),
        // so that part goes to host "ss"; written as %40 it reaches the real host.
        let t = parse_quick("u:p@ss/word@host");
        assert_eq!((t.password.as_deref(), t.host.as_str(), t.path.as_str()), (Some("p"), "ss", "/word@host"));
        let t = parse_quick("u:p%40ss/word@host");
        assert_eq!((t.password.as_deref(), t.host.as_str(), t.path.as_str()), (Some("p@ss/word"), "host", ""));
        let t = parse_quick("u:pa/s@s@host/dir");
        assert_eq!((t.password.as_deref(), t.host.as_str(), t.path.as_str()), (Some("pa/s@s"), "host", "/dir"));
        let t = parse_quick("u:pa:ss/x@host");
        assert_eq!((t.password.as_deref(), t.host.as_str()), (Some("pa:ss/x"), "host"));
        let t = parse_quick("fe80::1/mail@archive");
        assert_eq!((t.user, t.host.as_str(), t.path.as_str()), (None, "fe80::1", "/mail@archive"));
    }

    #[test]
    fn paths() {
        assert_eq!(rjoin("/", "a"), "/a");
        assert_eq!(rjoin("/a/", "b"), "/a/b");
        assert_eq!(rparent("/a/b"), "/a");
        assert_eq!(rparent("/a"), "/");
        assert_eq!(rparent("/"), "/");
        assert_eq!(rname("/a/b/"), "b");
    }

    #[test]
    fn modes() {
        assert_eq!(mode_to_string(0o755, true, false), "drwxr-xr-x");
        assert_eq!(string_to_mode("-rw-r--r--"), Some(0o644));
        assert_eq!(string_to_mode("rwxrwxrwx"), Some(0o777));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*.txt", "Readme.TXT"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("*.txt", "file.rs"));
        assert!(filter_match("read", "README.md"));
    }
}
