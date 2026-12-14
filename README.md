# SWftp

*by [Southwest Tech Solutions](https://swtechsolutions.ca), Yarmouth, Nova Scotia*

A modern, fast file-transfer client written in Rust: **FTP, FTPS (explicit & implicit), SFTP and Amazon S3 / S3-compatible storage** in one dual-pane app, with a FileZilla-style feature set and a clean dark/light UI.

Built for Windows first; everything is pure Rust (rustls + ring, russh, egui), so there is **no OpenSSL, libssh2 or other C library to ship**, and the same code builds for Linux (and should build for macOS, though that is untested).

**Download:** installers are on the [GitHub releases page](https://github.com/swtechsolutions/SWftp/releases).

**Problems or ideas:** please [open an issue on GitHub](https://github.com/swtechsolutions/SWftp/issues). Say which SWftp version you use (*Help → About*), which kind of server (FTP, FTPS, SFTP or S3), and what happened. Copy the relevant lines from the log panel if you can, with passwords and server names left out. In the program, *Help → Report a problem* opens the same page. To send changes, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Features

**Protocols**
- FTP with *Use explicit TLS if available* (default, like FileZilla), *Require explicit TLS*, *Implicit TLS (990)* or *Plain*.
  Passive (PASV + NAT workaround), extended passive (EPSV) and active (PORT) modes. MLSD with LIST fallback (Unix and DOS listings), UTF-8, MFMT timestamps, `SITE CHMOD`, custom raw commands.
  Per-site **file name encoding** for older servers (Windows-1252/ISO-8859-x, Cyrillic, Greek, Shift_JIS, GBK, Big5, EUC-KR, ...).
  **ASCII / binary transfer type**: *Auto* (FileZilla's list of text file types, editable), *ASCII* or *Binary*. ASCII transfers convert line endings and restart instead of resuming.
- SFTP with password, keyboard-interactive (incl. OTP prompts), private key file (OpenSSH/PEM, passphrase supported) or SSH agent (Pageant / Windows OpenSSH agent / `$SSH_AUTH_SOCK`).
- Amazon S3 and compatible services (MinIO, Cloudflare R2, Backblaze B2, Wasabi, DigitalOcean Spaces, GCS HMAC, Ceph...). Provider presets, path-style addressing, browse all buckets or pin one, create/delete buckets and folders, rename (copy + delete, including whole folders), multipart uploads for large files.
- **Proxy** (Settings → Connection): HTTP CONNECT, SOCKS 4/4a or SOCKS 5, with optional user/password (kept in the OS keyring). Used for FTP control *and* data connections, SFTP and S3; individual sites can bypass it. FTP through a proxy uses passive mode (active mode can't work through one).

**Security**
- Unknown SSH host keys are shown (algorithm + SHA-256 fingerprint) for *trust once / always*; changed keys raise a prominent man-in-the-middle warning.
- TLS certificates that fail validation are shown with fingerprint and reason for *trust once / always*. Trusts are stored in `trust.json`.
- *TLS if available* only falls back to plain FTP when the server **refuses** `AUTH TLS`. A failed handshake or rejected certificate never silently downgrades.
- Passwords are stored in the OS credential store (Windows Credential Manager, macOS Keychain, Secret Service on Linux), never in the config file (unless the keyring is unavailable, which is logged).

**Site Manager**
- Folders (drag sites between them), search, duplicate, per-site protocol options, default local/remote directories, synchronized browsing, max connections, colour tag, comments and bookmarks.
- **Import from FileZilla** (`sitemanager.xml`, including folders and stored passwords) and export (without passwords).
- Quickconnect bar that accepts URLs like `sftp://user@host:2222/path`, plus a recent-connections history.

**File browsing**
- Dual local/remote panes with sortable, resizable columns (name, size, type, modified, permissions, owner), natural sort, folders-first, filename filter (`*.log` wildcards or substring), hidden-file toggle, back/forward/up/home, editable path bar, Windows drive list.
- **Folder trees** above both file lists (resizable, toggle with *View → Directory trees*). They load lazily, follow the current folder, and accept drops: drag files onto a folder to transfer them there, onto another folder on the same side to move them, or from Explorer to upload or copy them into it.
- Multiple connections in **tabs**.
- Drag and drop between panes; double-click to transfer or open.
- **Drag and drop from Explorer / the desktop** (files and whole folders): drop on the remote list (or a remote folder in the tree) to upload, or on the local list (or a local folder in the tree) to copy. While you drag, the target is outlined with a hint such as *Upload to /public_html*. Local copies run in the background with a status-bar spinner, never overwrite (a clash becomes `name (1).ext`), and are written under a temporary name until complete. A drop on the Site Manager or an open dialog is ignored, never passed to the list underneath.
- Context menus: upload/download, View/Edit, open, show in file manager, create directory/file, rename/move, delete (local deletes go to the recycle bin), chmod (with recursion and files/dirs filter), copy path/URL.
- **Folder sync**: synchronizes the open local and remote folders, from the toolbar button (circular arrows), *Sync → Synchronize these folders…* or a saved job under *Sync → job name*.
  - Modes: *Upload* (mirror local to server), *Download* (mirror server to local) or *Two-way*. In the one-way modes, *Delete files that don't exist on the source side* is **off by default**.
  - Both sides are scanned first, then a **preview** lists what would happen, in groups: Upload, Download, Delete on server, Delete locally, Conflicts and Can't sync (type or case clashes, unreadable folders). Every item has a checkbox. Nothing changes until you press Start, and a second run on unchanged folders says *Already in sync*.
  - Two-way keeps a record of the last sync per folder pair and only deletes what was deleted on the other side. When both sides changed, the item is a **conflict**: *Keep local*, *Keep server* or *Skip* (the default), with *Keep all local / Keep all server / Skip all* buttons.
  - The first two-way sync of a pair has no record, so it never deletes. Same-size files with different times are listed collapsed under *Assumed identical (same size)* (servers often can't keep modification times); *Make conflict* turns chosen ones into conflicts.
  - **Mass-deletion guard**: when a sync would delete more than half of a side's files (and more than 10), or the source side is empty (in two-way, either side), Start stays disabled until you tick *I understand this deletes N files*.
  - Work goes through the normal transfer queue. Before each item runs, its target is re-checked; anything changed since the preview is skipped as *changed since preview*. Folders are removed only when empty, so excluded or newly added files keep their folder. Local deletes use the recycle bin when that setting is on.
  - **Saved jobs**: *Save as job* in the preview stores the folders, mode and delete setting for the site. Rename, edit or delete jobs in Site Manager → *Sync jobs*.
  - Hidden files always take part, whatever the hidden-file toggle says; exclusions are respected on both sides, so add patterns such as `.env` there to leave files out.
- **Directory comparison** (highlights files that are only on one side, differ in size, or are newer).
- **Synchronized browsing**.
- **Remote file search** (recursive, wildcard) with download / go-to-folder.
- **View/Edit**: remote files open in your default (or configured) editor; saving prompts to upload the changes back.
- Keyboard: arrows/PgUp/PgDn/Home/End, type-ahead, Enter, Backspace (up), Delete, F2 (rename), F5 (refresh), Ctrl+A, Ctrl+S (Site Manager), Ctrl+T / Ctrl+W (tabs).

**Transfer queue**
- Concurrent transfers over pooled connections (separate from the browsing connection, so browsing stays responsive), with global and per-site connection limits.
- Recursive folder upload/download (including empty folders), progress, speed, ETA. Big remote folders fill the queue while they are still being scanned.
- **Exclusions**: name patterns (`Thumbs.db`, `node_modules`, `*.tmp`, `~$*`) left out of folder transfers. Excluded folders are skipped while scanning, so their contents are never listed; files you select yourself always transfer. A global list (Settings → Transfers) is the starting point for new sites, and each site keeps its own copy (Site Manager → Exclusions). Changing the global list asks whether to apply the change to all sites, selected sites or new sites only, and keeps each site's own extra patterns. *View → Show excluded files* shows them dimmed with a ⊘ mark instead of hiding them; while hidden, the list's status line says how many were excluded.
- Overwrite handling: ask (with *apply to all*), overwrite, overwrite if newer, overwrite if size differs, resume, rename (automatic or custom name), skip. Separate defaults for uploads and downloads.
- Resume for FTP (REST/APPE), SFTP (offset) and S3 downloads (ranged GET). Automatic retries resume where they stopped.
- Speed limits (download/upload, KiB/s), pause/resume the queue, cancel, move to top/bottom, retry failed, failed/successful lists.
- Timestamps preserved in both directions (where the server allows).
- The queue survives restarts: queued and failed transfers are saved and come back paused at the next start (interrupted transfers resume). Passwords are never written to the queue file; if one isn't stored, it is asked for when the queue resumes.
- Message log with command/response/error colouring.
- **Command line**: `swftp-cli.exe` runs saved sync jobs without the app, for example from Task Scheduler. See [Command line](#command-line).

**Interface**
- Dark, Light, System and Southwest themes, plus an interface scale setting.
- **Right-click menu in every text field**: Cut, Copy, Paste, Delete and Select all, keeping the selection you right-clicked. It behaves like Ctrl+X / C / V / A, including undo; password fields offer no Cut or Copy.
- **Update check**: tells you when a newer version is on the releases page, with a button that opens it. It checks at startup at most once a day (*Settings → Interface → Check for updates at startup*), or any time with *Help → Check for updates*. *Skip this version* hides the notice until the next release.
- **Graphics renderer** (Settings → Interface, applies after a restart): *Automatic*, *Direct3D 12*, *Vulkan*, *OpenGL*, *OpenGL (glow)* or *Software (CPU)*. Automatic uses a hardware GPU through Direct3D 12 or Vulkan. Where OpenGL is the only hardware option, as in VirtualBox, it uses OpenGL (glow). Otherwise it uses Windows' software renderer. See [Graphics in virtual machines](#graphics-in-virtual-machines).

## Command line

`swftp-cli.exe` runs the sync jobs you saved in the app without opening the app, so a scheduled task can run them unattended. The installer puts it next to `swftp.exe`. It is not added to your PATH, so use its full path (or `cd` to the install folder).

```
swftp-cli list                      List the saved sync jobs
swftp-cli sync <job> [options]      Run a sync job
swftp-cli --help                    Show help
```

- `<job>` is the job's name. If more than one site has a job with that name, write `"<site>/<job>"`. Names ignore case.
- `--dry-run` shows what would happen and changes nothing.
- `--allow-mass-delete` lets a sync run even when the mass-deletion check would stop it.

**Exit codes**
- `0`: everything is done, or there was nothing to do.
- `1`: the sync finished, but something needs a look: an item failed, a conflict was skipped, an item can't be synced, the sync record could not be read, or the record could not be saved.
- `2`: the run did not start, or was stopped. This covers bad arguments, an unknown job, the mass-deletion check, a folder pair that is already syncing, a password or server-trust problem, a connection or scan failure, and Ctrl+C. A dry run also exits 2 when the mass-deletion check would stop the real run.

**Logs**: each run writes one file to the `logs` folder inside the configuration folder (see Configuration below). Logs older than 30 days are deleted.

**Unattended rules**
- Conflicts are skipped and listed in the summary.
- The mass-deletion check stops the run unless you pass `--allow-mass-delete`.
- Sites set to *Ask for password* can't run, because nobody is there to type it.
- A server whose identity (host key or certificate) hasn't been accepted yet is refused. Connect to it once in the app first.
- Only one sync runs per folder pair at a time, whether it was started by the app or by the tool.

**Task Scheduler example**
- Program: `"C:\Program Files\SWftp\swftp-cli.exe"` (for a per-user install: `"%LOCALAPPDATA%\Programs\SWftp\swftp-cli.exe"`)
- Arguments: `sync "Nightly backup"`
- Run the task as the Windows user who saved the site's password in the app, because stored passwords belong to that user.
- Choose *Run whether user is logged on or not* so the job runs out of sight, and leave *Do not store password* unticked. With *Run only when user is logged on*, a console window is shown while the job runs.

## Building

### Windows

1. Install Rust: `winget install Rustlang.Rustup`
2. Install the MSVC build tools (C++ workload): `winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --quiet --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"`
3. Build:
   ```
   cargo build --release
   ```
   The self-contained executable is `target\release\swftp.exe`. No DLLs or runtime are needed beyond what Windows ships with.

### Windows installer

```
winget install JRSoftware.InnoSetup        # once
powershell -ExecutionPolicy Bypass -File installer\build.ps1
```

This builds the release exes (`swftp.exe` and `swftp-cli.exe`), the debug exe (`target\debug\swftp.exe`, which runs with a console window that shows panic messages) and `dist\SWftp-<version>-setup.exe` (the version comes from `Cargo.toml`). The installer adds a Start menu entry, an optional desktop shortcut and an uninstaller in *Apps & features*, and closes and restarts a running SWftp when upgrading. It installs for all users by default, or just for the current user without admin rights.

Unattended installs for deployment:

```
SWftp-0.5.2-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /ALLUSERS        (or /CURRENTUSER)
"C:\Program Files\SWftp\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES               (uninstall)
```

Uninstalling keeps settings, saved sites and stored passwords, as FileZilla does. The installer is not code-signed, so Windows SmartScreen will warn on first run until it is signed with a code-signing certificate.

### Linux

**Debian / Ubuntu:** download `swftp_<version>-1_amd64.deb` from the [releases page](https://github.com/swtechsolutions/SWftp/releases) and install it with apt, which also installs what it needs:

```bash
sudo apt install ./swftp_*.deb
```

It works on Ubuntu 22.04 and later, Debian 12 and later, and distributions based on them. It adds SWftp to the applications menu and puts `swftp` and `swftp-cli` on the path. To remove it: `sudo apt remove swftp`. To build the package yourself, run `bash packaging/linux/build-deb.sh` after installing the build dependencies below.

**Fedora / RHEL / openSUSE:** download `swftp-<version>-1.x86_64.rpm` from the [releases page](https://github.com/swtechsolutions/SWftp/releases) and install it, which also installs what it needs:

```bash
sudo dnf install ./swftp-*.rpm                                   # Fedora, RHEL, Rocky, AlmaLinux
sudo zypper install --allow-unsigned-rpm ./swftp-*.rpm           # openSUSE Tumbleweed
```

It works on Fedora, RHEL 9 and later (and Rocky, AlmaLinux), and openSUSE Tumbleweed. To remove it: `sudo dnf remove swftp` or `sudo zypper remove swftp`. To build it yourself: `bash packaging/linux/build-rpm.sh`.

**Building from source:**

```bash
# Debian/Ubuntu build dependencies (windowing, keyboard, Wayland/X11, D-Bus for the keyring)
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libxcursor-dev libxrandr-dev libxi-dev libx11-dev libdbus-1-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
cargo build --release
```

File dialogs use the XDG desktop portal (`xdg-desktop-portal`, installed on all mainstream desktops), so GTK isn't needed.

Platform specifics are already handled in code: config lives in `~/.config/swftp`, passwords in the Secret Service (GNOME Keyring / KWallet), the SSH agent is found through `$SSH_AUTH_SOCK`, local permissions are shown as `rwx` bits, and FileZilla import reads `~/.config/filezilla/sitemanager.xml`.

## Configuration

| File | Contents |
|---|---|
| `sites.json` | Site Manager entries and folders (no passwords) |
| `settings.json` | Preferences, recent connections |
| `trust.json` | Trusted SSH host keys and TLS certificate fingerprints |
| `queue.json` | Pending and failed transfers from the last session (no passwords) |
| `graphics.log` | The graphics adapters found at the last start and the one chosen |
| `crash.log` | Details of crashes and unexpected errors (`crash.old.log` holds older entries) |

Location: `%APPDATA%\Southwest Tech Solutions\SWftp\config` on Windows, `~/.config/swftp` on Linux. Override it with `SWFTP_CONFIG_DIR`. Settings and saved passwords from the earlier *SkyFTP* name are carried over automatically on first start. *Help → Open configuration folder* opens it.

The update check reads the public releases list on GitHub (`github.com/swtechsolutions/SWftp`) (no account, nothing sent but the request, through the proxy set in Settings). It stays silent when the server can't be reached.

### Graphics in virtual machines

In a virtual machine with no Direct3D 12 GPU, SWftp could only draw the window with Windows' software renderer (*Microsoft Basic Render Driver*), so the interface felt sluggish. VirtualBox is one example. VirtualBox's OpenGL driver (Mesa SVGA3D) is a hardware path, but the default OpenGL renderer draws only a black window with it. Since 0.1.12, *Automatic* detects this and uses egui's own OpenGL renderer (*OpenGL (glow)*), which works with that driver ([#1](https://git.swtechsolutions.xyz/swtech/SWftp-old/issues/1)).

- **VirtualBox settings:** use the *VBoxSVGA* graphics controller (VirtualBox rejects VMSVGA for Windows guests), enable 3D acceleration, give it 128–256 MB of video memory, and install the Guest Additions. Without 3D acceleration there is no hardware path and SWftp uses the software renderer.
- **Which renderer is in use:** the second line of the message log, the About box and `graphics.log` all show it. The log also records why that renderer was picked, and the message log warns when every frame is drawn on the CPU.
- **Black or broken window:** close SWftp, set `"renderer"` to `"Software"` in `settings.json`, and start it again. Software rendering always draws correctly. If OpenGL (glow) can't start at all, SWftp falls back to the other renderers by itself and notes it in `graphics.log`. An unknown `"renderer"` value counts as `"Auto"`. The `WGPU_BACKEND` environment variable (`dx12`, `vulkan` or `gl`) also limits which APIs the non-glow renderers try.
- **Host slowdowns:** if Hyper-V, WSL2 or memory integrity is turned on in the host's Windows, VirtualBox runs in a slower mode and shows a green turtle icon in the VM's status bar. Everything in the VM is slower then, not just SWftp.

## Testing

```bash
cargo test                       # unit tests (paths, permissions, wildcards, FileZilla import, queue
                                 # persistence, line-ending conversion, HTTP CONNECT tunnel)
```

End-to-end tests run the real protocol code against live servers. They are `#[ignore]`d by default and pick up their targets from environment variables:

`tests/servers.py` starts suitable local servers (needs `pip install pyftpdlib paramiko moto[server]`):

```bash
python tests/servers.py /tmp/swftp-srv        # FTP :2121, Latin-1 FTP :2122, SFTP :2222 (user test/test)
python -m moto.server -H 127.0.0.1 -p 9000     # S3
```

```bash
# e.g. pyftpdlib on 2121 (user test/test), any SFTP server on 2222 (test/test), MinIO or moto on 9000
SWFTP_FTP=127.0.0.1:2121 SWFTP_SFTP=127.0.0.1:2222 SWFTP_S3=http://127.0.0.1:9000 \
  cargo test -- --ignored --test-threads=1
# optional, for the file name encoding test: the Latin-1 server and its root folder
SWFTP_FTP_LATIN1=127.0.0.1:2122 SWFTP_FTP_LATIN1_DIR=/tmp/swftp-srv/ftp-latin1 ...
```

They cover: plain FTP in passive, EPSV and active mode; explicit FTPS (with the certificate prompt); TLS-if-available; SFTP (host-key prompt); and S3 (bucket create/delete). Each run does mkdir, upload, list, stat, resumed upload, download, resumed download, a speed-limited mid-transfer cancel, file and directory rename, chmod and recursive delete. The same round trip also runs through a built-in test proxy (HTTP CONNECT and SOCKS5, which counts its tunnels to prove traffic went through it) for FTP passive/EPSV/active-fallback, SFTP and S3, plus checks for *bypass proxy*, ASCII mode (and switching back to binary) and Latin-1 file names. `tests/live_queue.rs` drives the transfer queue itself: parallel recursive upload/download, overwrite prompt with *apply to all*, and the *overwrite if size differs* policy.

Automation aids (also handy for docs/CI):

| Variable | Effect |
|---|---|
| `SWFTP_AUTOCONNECT=sftp://user:pass@host:port/path` | Quickconnect at startup |
| `SWFTP_AUTODOWNLOAD=name1,name2` | Download these entries from the first remote listing |
| `SWFTP_SCREENSHOT=out.png` (`SWFTP_SCREENSHOT_DELAY=2`) | Save a PNG of the window and exit |

## Architecture

```
src/
  main.rs            window setup and icon
  app.rs             tabs, actions, dialogs, prompts, menus, toolbar, status bar
  ui/                file pane, site manager, settings, queue/log views, theme, screenshot,
                     text-field edit menu
  remote/            RemoteFs trait + ftp.rs, sftp.rs, s3.rs, tls.rs (certificate prompts)
  session.rs         per-tab browsing connection (actor; reconnects automatically)
  transfer.rs        queue, connection pool, overwrite/resume logic, retries
  sync_run.rs        sync runs shared by the app and swftp-cli: planning, record, folder-pair lock
  cli.rs             swftp-cli logic: arguments, job lookup, password rules, exit codes, logs
  bin/swftp-cli.rs   swftp-cli.exe: runs saved sync jobs unattended
  backend.rs         log, UI prompts, rate limiter, cancellable progress copy
  graphics.rs        renderer choice: adapter ranking, glow fallback, graphics.log
  config.rs          sites, settings, trust store, keyring, FileZilla import
  local.rs           local filesystem helpers
  os_drop.rs         files dragged in from Explorer (cursor position during an OS drag)
```

All network I/O runs on a Tokio runtime. The UI thread never blocks: it sends commands to sessions and the queue, and receives events and progress through channels and atomics.

## License

Copyright © 2026 Southwest Tech Solutions.

SWftp is free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version**. See [LICENSE](LICENSE) for the full text.

SWftp is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.

SWftp includes open-source components under their own licenses (mostly MIT and Apache-2.0). They are listed with their license texts in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt). The installer installs both files, and both can be read in the program under *Help → About*. After changing dependencies, regenerate the notices with:

```
cargo run --release --example third_party_notices -- THIRD-PARTY-NOTICES.txt
```

(`installer\build.ps1` does this automatically.)

The license covers the code, not the names: "SWftp", "Southwest Tech Solutions" and their logos may not be used to brand or endorse modified versions without permission.
