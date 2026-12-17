# Contributing to SWftp

Thanks for helping make SWftp better. This page covers reporting problems, asking for features and sending changes.

SWftp is developed by [Southwest Tech Solutions](https://swtechsolutions.ca). The repository is <https://github.com/swtechsolutions/SWftp>.

## Reporting a problem

Open an issue at <https://github.com/swtechsolutions/SWftp/issues>. In the program, **Help → Report a problem (GitHub)** opens the same page. Please check first whether someone has already reported it.

A good report says:

- **Version:** shown in **Help → About**.
- **Windows version**, or your Linux distribution.
- **Kind of server:** FTP, FTPS (explicit or implicit), SFTP or S3, and the server software if you know it (for example FileZilla Server, vsftpd, ProFTPD, OpenSSH, MinIO).
- **What you did, what you expected, and what happened instead.** Steps that make it happen again help the most.
- **The log:** copy the relevant lines from the message log at the bottom of the window.
- For display problems: `graphics.log`, from the configuration folder shown in **Help → About**.
- For crashes: `target\debug\swftp.exe` runs with a console window that shows the panic message. If you can't build it, describe what you were doing when it closed.

**Leave out anything private:** passwords, keys, server names, user names, IP addresses and file names you don't want public. Replace them with something like `example.com`. The configuration files (`sites.json`, `settings.json`) don't hold passwords, but they do hold server names and user names, so look through them before attaching them.

### Security problems

Don't report a security problem in a public issue. Use **Report a vulnerability** on the repository's [Security tab](https://github.com/swtechsolutions/SWftp/security). Only the maintainers see those reports. Say what's affected and how it can be triggered. We'll reply in the report.

## Asking for a feature

Open an issue that describes what you're trying to do and why: the job, not only the feature. "I need to upload a folder every night without being at the computer" leads to a better result than "add a scheduler". Say how you do it today, if you have a workaround.

## Sending changes

For anything bigger than a small fix, open an issue first, so we can agree on the approach before you put time into it.

1. Fork the repository and create a branch from `main`.
2. Keep one topic per pull request.
3. Build and test (see [Building](README.md#building) and [Testing](README.md#testing) in the README):
   ```
   cargo fmt
   cargo test
   cargo clippy --all-targets
   ```
   Tests and clippy must pass with no warnings, and `cargo fmt --check` must report nothing.
   GitHub runs the same checks on every pull request (formatting, plus tests and clippy on Windows and tests on Linux), and shows the result on the pull request.
4. If you changed something a user sees (a feature, a setting, a menu item or a message), update its page in the [user guide](guide/). The pages are Markdown; `mkdocs serve` previews them (see [User guide](README.md#user-guide) in the README).
5. Open a pull request against `main`. Describe what changes for someone using SWftp, how you tested it, and anything you couldn't test (for example a server type you don't have).

### Tests

- **A bug fix comes with a test** that fails without the fix and passes with it.
- New behaviour comes with tests for it, including the cases that should fail or be refused.
- Code that talks to a real server has end-to-end tests that are skipped by default. The README's [Testing](README.md#testing) section explains how to start local FTP, SFTP and S3 servers and run them. Run them when you change protocol, transfer or queue code.

### How the code is written

- **Pure Rust, no C libraries.** TLS is rustls with ring, SSH is russh. Don't add OpenSSL, libssh2 or anything else that needs a C library at run time. A plain `cargo build` on Windows must produce one self-contained `swftp.exe`.
- **Windows first.** Linux must keep building. macOS should build, but nobody tests it.
- **The window never waits on the network or the disk for long.** Connections and transfers run on the Tokio runtime and report back through channels. Anything slow, like a big listing or a large file write, runs off the UI thread.
- **Never lose or damage the user's files.**
  - Check before overwriting or deleting.
  - Refuse names from a server that would leave the target folder.
  - Write settings files to a temporary file first, then rename it over the old one.
- **Passwords stay in the OS credential store** (Windows Credential Manager, Keychain, Secret Service). They never go into a configuration file, a log or the transfer queue file.
- **Messages for users are plain and specific.** Say what happened and what to do, not an error code alone.
- **Formatting:** run `cargo fmt` before committing. `rustfmt.toml` sets the project's style: lines of up to 160 characters, with short code kept on one line.

### Dependencies

- Add a new crate only when it's clearly worth it, and say why in the pull request.
- Its license must work with the GPL-3.0-or-later. MIT, Apache-2.0, BSD and ISC are fine. `deny.toml` lists every licence allowed.
- Crates come only from crates.io, at the exact versions in `Cargo.lock`: builds use `--locked`, so they fail rather than pick other versions.
- `cargo deny check` (from [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)) checks for crates with known security problems, withdrawn (yanked) versions, other licences and other sources. GitHub runs it on every pull request and every week.
- Dependabot suggests updates weekly, once a new version is a week old. When reviewing an update, look first for crates that are new to the list, and for changes to build scripts (`build.rs`) and macros: those run code while SWftp is being built.
- After changing dependencies, regenerate the license list:
  ```
  cargo run --release --example third_party_notices -- THIRD-PARTY-NOTICES.txt
  ```

## License

SWftp is licensed under the [GNU General Public License v3.0 or later](LICENSE). By sending a contribution, you agree that it's licensed under the same terms.

## Releases

Releases are made by the maintainers and published on the [releases page](https://github.com/swtechsolutions/SWftp/releases). SWftp checks there for new versions.

GitHub builds every download (the Windows installer, the `.deb`, the `.rpm` and the Arch package) when a version tag is pushed, and test-installs the Linux packages before they go on the release. To build them yourself without a release, use **Actions → Build packages → Run workflow** on your fork or branch.
