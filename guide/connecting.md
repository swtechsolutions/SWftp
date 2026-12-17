# Connecting to servers

## The Site Manager

The Site Manager keeps the servers you use, with their settings. Open it with the **Sites** button or <kbd>Ctrl</kbd>+<kbd>S</kbd>.

- **Folders:** create folders to group sites, and drag sites between them.
- **Search** the list to find a site quickly.
- **Duplicate** copies a site, which is handy for servers that are almost the same.
- **Connect** opens the site in the current tab, and **Connect in new tab** opens it alongside your other connections.

Each site has these tabs:

| Tab | What's on it |
|---|---|
| **General** | Protocol, server address, encryption, how to log in, comments |
| **Advanced** | Starting folders, synchronized browsing, colour tag |
| **Transfer** | FTP transfer mode, maximum connections, file name encoding, proxy bypass |
| **Bookmarks** | Local and server folder pairs you can jump to |
| **Exclusions** | Files and folders left out of folder transfers for this site |
| **Sync jobs** | Saved [folder sync](sync.md) jobs for this site |

### General

**Protocol** is one of:

- **FTP / FTPS:** classic FTP, with or without encryption (see [FTP and FTPS](#ftp-and-ftps)).
- **SFTP (SSH):** file transfer over SSH (see [SFTP](#sftp)).
- **Amazon S3 / compatible:** Amazon S3 and services that work like it (see [Amazon S3](#amazon-s3-and-compatible-storage)).

**Logon type** says how to log in:

| Logon type | Use it when |
|---|---|
| **Normal** | You log in with a user name and password. The password is saved in your system's password store. |
| **Ask for password** | You'd rather not save the password. SWftp asks for it each time you connect. |
| **Anonymous** | The FTP server allows anonymous logins. |
| **Key file** | SFTP with a private key file. |
| **SSH agent (Pageant / ssh-agent)** | SFTP with keys held by an SSH agent. |

### Advanced

- **Default local directory** and **Default remote directory:** the folders each side opens in when you connect.
- **Use synchronized browsing:** when you open a folder on one side, SWftp opens the matching folder on the other side. It works when both sides have the same folder layout, for example a website and its local copy.
- **Colour tag:** a colour for the site's tab, so you can tell servers apart, such as red for a live server.

### Transfer

- **Transfer mode** (FTP): see [Passive and active mode](#passive-and-active-mode).
- **Maximum connections:** the most transfers SWftp runs at once to this server. Some servers limit how many connections one user can have.
- **File name encoding** (FTP): for older servers that don't use UTF-8 for file names (see below).
- **Bypass the proxy (connect directly):** this site ignores the proxy set in [Settings](settings.md#connection).

### Bookmarks

A bookmark is a pair of folders, one local and one on the server. Pick one from the **Bookmarks** menu to open both at once.

## FTP and FTPS

### Encryption

| Encryption | What it does |
|---|---|
| **Use explicit FTP over TLS if available** (default) | Encrypts the connection if the server supports it. If the server says it doesn't, SWftp asks before using plain FTP. |
| **Require explicit FTP over TLS** | Encrypts the connection, or doesn't connect at all. |
| **Require implicit FTP over TLS** | Older style of encrypted FTP, usually on port 990. |
| **Only use plain FTP (insecure)** | No encryption. Passwords and files travel as readable text. |

With *if available*, SWftp only offers plain FTP when the server **refuses** encryption. If encryption starts but fails, or the certificate is rejected, SWftp stops instead of quietly continuing without encryption.

When a server refuses encryption, SWftp asks whether to connect without it, because that refusal could also come from someone on the network trying to read your password. Tick *Always allow plain FTP for this server* to stop being asked. Two cases never ask:

- **A server that has used encryption before** is never connected to without it: SWftp stops with an error instead. If the server really stopped supporting encryption, set its *Encryption* to *Only use plain FTP*.
- **The [command line](command-line.md)** can't ask, so it doesn't connect. Connect once in the app and allow plain FTP for the server, or set its *Encryption* to *Only use plain FTP*.

**Accept any TLS certificate without asking (insecure)** skips the certificate check for this site. Only use it for a server you control, on a network you trust.

### Passive and active mode

FTP opens a second connection for each file and folder listing. The **transfer mode** decides who opens it:

- **Passive (PASV)**, the default, works almost everywhere. SWftp also fixes a common server mistake where the server gives out its private network address.
- **Extended passive (EPSV)** is passive mode for newer servers and IPv6.
- **Active (PORT)** has the server connect back to you. It rarely works through home routers or firewalls, and never through a proxy.

If folder listings hang or fail while logging in works, try another mode.

### File name encoding

Most servers use UTF-8 for file names. If names with accents or other languages' letters look wrong, the server probably uses an older encoding. Pick it under **File name encoding** on the site's *Transfer* tab: Western European (Windows-1252 and ISO-8859 variants), Cyrillic, Greek, Japanese (Shift_JIS), Chinese (GBK, Big5), Korean (EUC-KR) and more.

### ASCII and binary transfers

FTP can convert line endings in text files while transferring them, which matters for some older servers. [Settings → Transfers](settings.md#ftp-transfer-type) has the choice:

- **Auto** (default): files with text extensions (`txt`, `html`, `php` and many more, which you can edit) go in ASCII mode, and everything else in binary.
- **ASCII** or **Binary** for everything.

ASCII transfers can't be resumed partway. If one is interrupted, it starts again from the beginning.

### Other FTP features

SWftp uses the server's best listing command (MLSD) when it has one, and reads classic Unix and Windows-style listings otherwise. It keeps file times when the server supports it, changes permissions with *SITE CHMOD*, and can send your own commands with **Server → Enter custom command…**.

## SFTP

SFTP needs only an SSH login on the server. SWftp can log in with:

- **a password** (logon type *Normal* or *Ask for password*). Servers that ask extra questions, such as a one-time code, show them in a prompt.
- **a key file** (logon type *Key file*): an OpenSSH or PEM private key. If the key has a passphrase, enter it under **Key passphrase**.
- **an SSH agent** (logon type *SSH agent*): on Windows, Pageant or the Windows OpenSSH agent; on Linux, the agent in `$SSH_AUTH_SOCK`.

## Amazon S3 and compatible storage

For S3, the site has:

- **Provider preset:** fills in the endpoint for Amazon S3, Cloudflare R2, Backblaze B2, Wasabi, DigitalOcean Spaces, MinIO or Google Cloud Storage (with HMAC keys). Other S3-compatible services, such as Ceph, work with their endpoint typed in.
- **Endpoint** and **Region:** where the storage is.
- **Bucket:** leave it empty to see all your buckets, or name one to open just that bucket.
- **Use path-style addressing:** needed by MinIO, Ceph, R2 and some others. The presets set it for you.
- **Access key ID** and **Secret access key:** your S3 keys. The secret key is kept in your system's password store.

S3 has no real folders, but SWftp shows and creates them the way other S3 tools do. You can create and delete buckets, and rename files and whole folders (S3 does this by copying and then deleting). Large files are uploaded in parts.

## Proxy

If your network requires a proxy, set it in [Settings → Connection](settings.md#connection): **HTTP** (CONNECT), **SOCKS 4/4a** or **SOCKS 5**, with an optional user name and password. It's used for every kind of connection: FTP (including file transfers), SFTP and S3.

FTP through a proxy always uses passive mode, because active mode can't work through one. To connect to a particular site directly, tick **Bypass the proxy** on the site's *Transfer* tab.

## Server identity

SWftp remembers which servers you've trusted, so it can tell you if one changes:

- **A new SFTP server** shows its key and SHA-256 fingerprint before connecting.
- **An FTPS certificate your computer doesn't trust** (self-signed, expired or for another name) shows the reason and its details.
- **A changed SFTP key** shows a prominent *Host key mismatch!* warning. This can mean someone is intercepting the connection, or that the server was reinstalled. Don't continue until you know which.

**Edit → Clear private data (trusted keys)** forgets every server you've trusted.

## Passwords

Passwords are kept in your system's password store: **Windows Credential Manager**, or **GNOME Keyring / KWallet** on Linux. They're only written to SWftp's settings files when the password store isn't available: SWftp then tells you, and on Linux those files are readable only by your user account.

## Importing from FileZilla

**File → Import FileZilla sites…** reads FileZilla's site list (`sitemanager.xml`), including folders and saved passwords. SWftp looks for it where FileZilla keeps it, and asks you to choose the file if it isn't there. The imported sites go in a *FileZilla* folder in the Site Manager.

**File → Export sites…** saves your sites to a file without passwords, for example to [move them to another computer](configuration.md#moving-to-another-computer).

## Tabs

Each connection opens in its own tab, so you can work with several servers at once. <kbd>Ctrl</kbd>+<kbd>T</kbd> opens a new tab, and <kbd>Ctrl</kbd>+<kbd>W</kbd> closes the current one. If a connection drops, SWftp reconnects by itself the next time it's needed.
