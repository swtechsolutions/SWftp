# SWftp

[![Checks](https://github.com/swtechsolutions/SWftp/actions/workflows/checks.yml/badge.svg?branch=main)](https://github.com/swtechsolutions/SWftp/actions/workflows/checks.yml)
[![Dependencies](https://github.com/swtechsolutions/SWftp/actions/workflows/dependencies.yml/badge.svg?branch=main)](https://github.com/swtechsolutions/SWftp/actions/workflows/dependencies.yml)
[![User guide](https://github.com/swtechsolutions/SWftp/actions/workflows/docs.yml/badge.svg?branch=main)](https://swftp.swtechsolutions.ca)
[![Latest release](https://img.shields.io/github/v/release/swtechsolutions/SWftp)](https://github.com/swtechsolutions/SWftp/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/swtechsolutions/SWftp/total)](https://github.com/swtechsolutions/SWftp/releases)
[![License: GPL v3](https://img.shields.io/github/license/swtechsolutions/SWftp)](LICENSE)

*by [Southwest Tech Solutions](https://swtechsolutions.ca), Yarmouth, Nova Scotia*

A modern, fast file-transfer client written in Rust: **FTP, FTPS (explicit & implicit), SFTP and Amazon S3 / S3-compatible storage** in one dual-pane app, with a FileZilla-style feature set and a clean dark/light UI.

Built for Windows first; everything is pure Rust (rustls + ring, russh, egui), so there is **no OpenSSL, libssh2 or other C library to ship**, and the same code builds for Linux and macOS (the macOS version is a preview: built and tested on GitHub, not yet tried on a real Mac).

**Home page:** [www.swtechsolutions.ca/swftp](https://www.swtechsolutions.ca/swftp/)

**Download:** the Windows installer, the Linux packages (`.deb`, `.rpm` and Arch `.pkg.tar.zst`) and the macOS disk image (`.dmg`, a preview) are on the [GitHub releases page](https://github.com/swtechsolutions/SWftp/releases).

**User guide:** [swftp.swtechsolutions.ca](https://swftp.swtechsolutions.ca) explains every feature and setting. In the program, *Help → User guide* (F1) opens it.

**Problems or ideas:** please [open an issue on GitHub](https://github.com/swtechsolutions/SWftp/issues). Say which SWftp version you use (*Help → About*), which kind of server (FTP, FTPS, SFTP or S3), and what happened. Copy the relevant lines from the log panel if you can, with passwords and server names left out. In the program, *Help → Report a problem* opens the same page. To send changes, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Features

- **Protocols:** FTP (plain, explicit or implicit TLS; passive, EPSV and active modes; file name encodings for older servers; ASCII or binary transfers), SFTP (password, keyboard-interactive, key files, SSH agent) and Amazon S3 and compatible services (MinIO, R2, B2, Wasabi, Spaces, GCS HMAC, Ceph...). HTTP and SOCKS proxies.
- **Security:** new and changed SSH host keys and untrusted TLS certificates are shown before trusting them; *TLS if available* never silently downgrades after a failed handshake; passwords live in the OS keyring.
- **Site Manager** with folders, bookmarks, per-site options, and import from FileZilla.
- **Dual-pane browsing** with folder trees, tabs, drag and drop (including from Explorer), filters, directory comparison, synchronized browsing, remote search and View/Edit.
- **Transfer queue** with parallel transfers, resume, retries, overwrite rules, speed limits, exclusions, and a queue that survives restarts.
- **Folder sync** (upload, download or two-way) with a full preview, conflict handling, a mass-deletion guard and saved jobs.
- **`swftp-cli`** runs saved sync jobs unattended, for example from Task Scheduler or cron.
- **Themes** (Dark, Light, System, Southwest), interface scaling, an update check, and a choice of graphics renderer for virtual machines.

The [user guide](https://swftp.swtechsolutions.ca) covers each of these in detail.

## Command line

`swftp-cli` runs the sync jobs saved in the app, without opening it (`swftp-cli list`, `swftp-cli sync <job> [--dry-run] [--allow-mass-delete]`). See [Command line](https://swftp.swtechsolutions.ca/command-line/) in the user guide for exit codes, logs and scheduling.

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

This builds the release exes (`swftp.exe` and `swftp-cli.exe`), the debug exe (`target\debug\swftp.exe`, which runs with a console window that shows panic messages) and `dist\SWftp-<version>-x64.exe` (the version comes from `Cargo.toml`). The installer adds a Start menu entry, an optional desktop shortcut and an uninstaller in *Apps & features*, and closes and restarts a running SWftp when upgrading. It installs for all users by default, or just for the current user without admin rights.

Unattended installs for deployment:

```
SWftp-<version>-x64.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /ALLUSERS        (or /CURRENTUSER)
"C:\Program Files\SWftp\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES               (uninstall)
```

Uninstalling keeps settings, saved sites and stored passwords, as FileZilla does. The installer is not code-signed, so Windows SmartScreen will warn on first run until it is signed with a code-signing certificate.

### Linux

To install the Linux packages from the releases page, see [Installing](https://swftp.swtechsolutions.ca/install/) in the user guide. To build them yourself, run `bash packaging/linux/build-deb.sh` or `bash packaging/linux/build-rpm.sh` after installing the build dependencies below. The Arch package is made from the `.deb` on an Arch system: `bash packaging/arch/build-arch.sh target/debian/SWftp-<version>-x64.deb`. The macOS `.dmg` is built on a Mac with `packaging/macos/build-dmg.sh` (after `rustup target add aarch64-apple-darwin x86_64-apple-darwin`).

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

Settings, sites and trusted keys are in `%APPDATA%\Southwest Tech Solutions\SWftp\config` on Windows and `~/.config/swftp` on Linux (override with `SWFTP_CONFIG_DIR`). Passwords are in the OS keyring. See [Files and folders](https://swftp.swtechsolutions.ca/configuration/) and, for virtual machines and graphics problems, [Troubleshooting](https://swftp.swtechsolutions.ca/troubleshooting/) in the user guide.

## User guide

The user guide's pages are Markdown files in `guide/`, built with [Material for MkDocs](https://squidfunk.github.io/mkdocs-material/) (`mkdocs.yml`). The *User guide* workflow publishes it to [swftp.swtechsolutions.ca](https://swftp.swtechsolutions.ca) whenever a change to it reaches `main`. To preview it while editing:

```bash
pip install -r guide/requirements.txt
mkdocs serve          # then open http://127.0.0.1:8000
```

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
