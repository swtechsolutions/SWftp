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

#[cfg(test)]
mod tests {
    use super::*;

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
