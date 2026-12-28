# macOS version — design

Approved by the user 2026-12-28 ("yes lets proceed with your plan").

## Intent

Mac users who find SWftp through the website (www.swtechsolutions.ca/swftp/) should be able to download and run it, like Windows and Linux users can today. No paid signing for now (the user is also skipping Windows signing).

## Goals

- One download, `SWftp-<version>-mac.dmg`, that runs on Apple Silicon and Intel Macs (a universal app).
- Opening the .dmg shows `SWftp.app` and an Applications shortcut; the user drags SWftp into Applications.
- `swftp-cli` ships inside the app (`SWftp.app/Contents/MacOS/swftp-cli`); the guide shows how to link it onto the PATH.
- Built and tested by GitHub on every release, like the other downloads; the .dmg is on the draft release and in `SHA256SUMS`. `publish-github.sh` refuses to publish without it.
- macOS 12 (Monterey) and later.
- Unsigned (ad-hoc signed only). The guide and the website explain the one-time **System Settings → Privacy & Security → Open Anyway** step.
- Labelled "preview" on the website and in the guide until someone has tried it on a real Mac.

## Non-goals

- Apple Developer Program signing and notarization (later, if the user decides to pay).
- The Mac App Store, Homebrew casks.
- Mac-specific features (menu bar integration, Finder extensions).

## Anti-goals

- A Mac build that changes or risks the Windows and Linux builds.
- Claiming the Mac version is tested on real hardware before it is.

## Constraints and findings

- Most code is already portable: `keyring` 4.2 includes the macOS Keychain store; `directories`, `open`, `rfd` and `trash` support macOS; Windows-only code (taskbar icon, Explorer drag-and-drop, Win32 APIs) already has non-Windows paths.
- Graphics: wgpu's `PRIMARY` backends include Metal, so Automatic uses Metal. The Settings renderer choices Direct3D 12, Vulkan and Software (WARP) don't exist on macOS and shouldn't be offered there.
- Settings live in `~/Library/Application Support/ca.Southwest-Tech-Solutions.SWftp` (from `directories`).
- Keychain access from an unsigned app works; macOS may ask the user to allow access the first time.
- The `trash` crate is now unmaintained (final release 5.4.2). It still supports macOS; replacing it is separate work.
- GitHub's macOS runners are free for public repositories.
- No one has confirmed access to a real Mac.

## Approach

Build on GitHub's macOS runner: compile `swftp` and `swftp-cli` for `aarch64-apple-darwin` and `x86_64-apple-darwin`, join them with `lipo`, assemble `SWftp.app` (Info.plist with the version, an `.icns` icon generated from the existing icon code), ad-hoc sign it with `codesign -s -`, and make the .dmg with `hdiutil`. A test job mounts the .dmg, checks the app's architectures, signature and Info.plist version, and runs `swftp-cli --version`. Unit tests also run on macOS in `checks.yml`.

Alternatives considered:
- Separate Apple Silicon and Intel downloads: simpler build, but users have to know which Mac they have. Rejected.
- A .zip of the app instead of a .dmg: simpler, but the .dmg with an Applications shortcut is what Mac users expect. Rejected.
- `cargo-bundle`: unmaintained and doesn't do universal builds; a short script is clearer. Rejected.

## Left to the builder

- Exact Info.plist keys beyond the essentials (bundle id `ca.swtechsolutions.swftp`, name, version, minimum system version 12.0, icon, high-resolution capable).
- Which renderer choices macOS shows (at least Automatic and OpenGL (glow)).
- How the .dmg looks beyond the app and the Applications shortcut.
