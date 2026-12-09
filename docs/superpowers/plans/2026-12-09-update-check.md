# Update Check Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** SWftp notices a newer release on the Gogs releases page and offers a one-click link to it.

**Architecture:** A new `src/update.rs` holds the pure logic (version parsing, picking the newest release, deciding what to show) and one async fetch of the public releases API through `reqwest`. `src/app.rs` runs the fetch on the existing tokio runtime (`self.be.rt`) and receives the result through a channel. It shows a bar under the toolbar and adds Help → Check for updates. Settings gain three fields and one checkbox.

**Tech Stack:** Rust 2024, egui 0.36, reqwest 0.12 (rustls, socks), serde_json, tokio, chrono.

**Spec:** `docs/superpowers/specs/2026-12-09-update-check-design.md`

## Global Constraints

- Releases API: `https://git.swtechsolutions.xyz/api/v1/repos/swtech/SWftp/releases` (no sign-in). Releases page opened by the button: `https://git.swtechsolutions.xyz/swtech/SWftp/releases`.
- Only releases with `draft == false` and `prerelease == false` count. The version is `tag_name` with one leading `v` removed. It is compared numerically part by part (`0.10.0` > `0.9.2`). Tags that don't parse are ignored.
- The running version is `env!("CARGO_PKG_VERSION")`.
- The automatic check runs a few seconds after startup, only when `check_updates` is on and the last automatic check was more than 24 hours ago.
- The request uses the generic proxy from Settings (`ProxyConfig::from_settings(..).reqwest()`) and a timeout of about 10 s.
- A failed automatic check is silent (log only). The manual check always answers.
- Bar text, exactly: `SWftp {latest} is available (you have {current}).` Buttons: `Download page`, `Skip this version`, and a ✕ that hides the bar until the next start.
- Manual-check messages, exactly: `You're up to date ({current})` (status notice) and `Couldn't check for updates: {reason}` (error notice).
- Settings checkbox label: `Check for updates at startup`. It is on by default.
- Line endings: keep each file's own (the repo has both CRLF and LF files; `core.autocrlf=true`).

## Review Focus

1. **The newest-by-date release isn't the highest version, or tags like `v0.5.0-beta` and `latest` appear.** The highest parseable version wins and odd tags are skipped. Pinned by `newest_version_picks_highest_parseable` in Task 1.
2. **The clock moved backwards, so `last_update_check` is in the future.** The check still runs rather than never running again. Pinned by `check_due_rules` in Task 1.
3. **Offline at startup.** No error notice appears and nothing nags. A manual check shows the reason. Pinned by `outcome_rules` in Task 1.
4. **The skipped version is older than a new release** (skipped 0.5.0, released 0.6.0). The bar shows again. Pinned by `outcome_rules` in Task 1.
5. **The running build is newer than the newest release** (local 0.4.1, released 0.4.0). No bar; the manual check says up to date. Pinned by `outcome_rules` in Task 1.

---

### Task 1: Update logic and fetch (`src/update.rs`) plus settings fields

**Files:**
- Create: `src/update.rs`
- Modify: `src/lib.rs` (add `pub mod update;`)
- Modify: `src/config.rs` (the `Settings` struct and `impl Default for Settings`)

**Interfaces:**
- Produces:
  - `pub const RELEASES_API: &str` and `pub const RELEASES_PAGE: &str` (the URLs above).
  - `pub fn current_version() -> &'static str`, which returns `env!("CARGO_PKG_VERSION")`.
  - `pub fn parse_version(s: &str) -> Option<Vec<u64>>`. One leading `v` is stripped. The rest must be dot-separated unsigned integers (at least one part), otherwise `None`. Comparison is by `Vec<u64>` ordering, with trailing zeros ignored, so `0.4` == `0.4.0`.
  - `#[derive(Deserialize)] pub struct Release { pub tag_name: String, #[serde(default)] pub draft: bool, #[serde(default)] pub prerelease: bool }`. Unknown fields are ignored.
  - `pub fn newest_version(releases: &[Release]) -> Option<String>`: the highest parseable non-draft, non-prerelease version, returned without the `v`.
  - `pub fn is_newer(candidate: &str, current: &str) -> bool`: `false` if either doesn't parse.
  - `pub fn check_due(last: i64, now: i64) -> bool`: true when `last == 0`, `now - last > 86_400`, or `last > now`.
  - `#[derive(Debug, PartialEq)] pub enum Outcome { Show(String), UpToDate, Failed(String), Nothing }`.
  - `pub fn outcome(result: Result<Option<String>, String>, current: &str, skipped: &str, manual: bool) -> Outcome`. `result` is the fetched newest version (`Ok(None)` when no release parses) or an error text. Rules:
    - A newer version is `Show(v)`, unless `!manual && v == skipped`, which is `Nothing`.
    - Not newer (or `Ok(None)`) is `UpToDate` if `manual`, else `Nothing`.
    - `Err(e)` is `Failed(e)` if `manual`, else `Nothing`.
  - `pub async fn fetch_newest(proxy: Option<crate::remote::proxy::ProxyConfig>) -> anyhow::Result<Option<String>>`. It builds a `reqwest::Client` with a 10 s timeout, a `User-Agent` of `SWftp/{current_version()}`, and the proxy if given. It GETs `RELEASES_API`, fails on non-success status, parses `Vec<Release>` and returns `newest_version`.
  - Settings fields (all under `#[serde(default)]`, which the struct already has): `pub check_updates: bool` (default `true`), `pub last_update_check: i64` (Unix seconds, default `0`), `pub skipped_version: String` (default empty).

- [ ] **Step 1: Write the failing tests in `src/update.rs` (`#[cfg(test)] mod tests`)**

```rust
#[test]
fn parse_version_rules() {
    assert_eq!(parse_version("v0.4.0"), Some(vec![0, 4, 0]));
    assert_eq!(parse_version("0.10.2"), Some(vec![0, 10, 2]));
    assert_eq!(parse_version("v0.5.0-beta"), None);
    assert_eq!(parse_version("latest"), None);
    assert_eq!(parse_version(""), None);
    assert_eq!(parse_version("v"), None);
    assert!(is_newer("0.10.0", "0.9.2"));
    assert!(!is_newer("0.4", "0.4.0"));
    assert!(!is_newer("0.4.0", "0.4.0"));
    assert!(!is_newer("junk", "0.4.0"));
}

#[test]
fn newest_version_picks_highest_parseable() {
    let json = r#"[
        {"id":1,"tag_name":"v0.9.2","draft":false,"prerelease":false,"body":"x"},
        {"id":2,"tag_name":"v0.10.0","draft":false,"prerelease":false},
        {"id":3,"tag_name":"v0.11.0","draft":true,"prerelease":false},
        {"id":4,"tag_name":"v0.12.0","draft":false,"prerelease":true},
        {"id":5,"tag_name":"latest","draft":false,"prerelease":false},
        {"id":6,"tag_name":"v0.5.0-beta","draft":false,"prerelease":false}
    ]"#;
    let r: Vec<Release> = serde_json::from_str(json).unwrap();
    assert_eq!(newest_version(&r).as_deref(), Some("0.10.0"));
    assert_eq!(newest_version(&[]), None);
}

#[test]
fn check_due_rules() {
    let day = 86_400;
    assert!(check_due(0, 1_000_000));
    assert!(!check_due(1_000_000, 1_000_000 + day));
    assert!(check_due(1_000_000, 1_000_000 + day + 1));
    // Clock moved backwards: check rather than never again.
    assert!(check_due(1_000_000 + day * 10, 1_000_000));
}

#[test]
fn outcome_rules() {
    let ok = |v: &str| Ok(Some(v.to_string()));
    assert_eq!(outcome(ok("0.5.0"), "0.4.0", "", false), Outcome::Show("0.5.0".into()));
    assert_eq!(outcome(ok("0.5.0"), "0.4.0", "0.5.0", false), Outcome::Nothing);
    assert_eq!(outcome(ok("0.5.0"), "0.4.0", "0.5.0", true), Outcome::Show("0.5.0".into()));
    assert_eq!(outcome(ok("0.6.0"), "0.4.0", "0.5.0", false), Outcome::Show("0.6.0".into()));
    // A local build newer than any release.
    assert_eq!(outcome(ok("0.4.0"), "0.4.1", "", false), Outcome::Nothing);
    assert_eq!(outcome(ok("0.4.0"), "0.4.1", "", true), Outcome::UpToDate);
    assert_eq!(outcome(Ok(None), "0.4.0", "", true), Outcome::UpToDate);
    // Offline: silent unless asked.
    assert_eq!(outcome(Err("offline".into()), "0.4.0", "", false), Outcome::Nothing);
    assert_eq!(outcome(Err("offline".into()), "0.4.0", "", true), Outcome::Failed("offline".into()));
}
```

Also add to `src/config.rs`'s tests (or `update.rs`'s): `serde_json::from_str::<Settings>("{}")` gives `check_updates == true`, `last_update_check == 0` and `skipped_version == ""`.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test --lib update::`
Expected: compile errors (functions not defined).

- [ ] **Step 3: Implement the Interfaces above in `src/update.rs`, add the module to `src/lib.rs`, and add the settings fields and defaults**

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test --lib` and `cargo clippy --all-targets`
Expected: all pass; no warnings.

- [ ] **Step 5: Commit**

```bash
git add src/update.rs src/lib.rs src/config.rs
git commit -m "Update check: version logic and releases fetch"
```

### Task 2: Wire it into the app (bar, Help menu, setting, README)

**Files:**
- Modify: `src/app.rs`:
  - app struct and constructor
  - `menu_bar` (Help menu, about line 2025)
  - `ui()` (about line 3391): a new top panel after `"toolbar"`
  - per-frame polling
- Modify: `src/ui/settings_view.rs` (Interface page checkbox list, about line 255)
- Modify: `README.md` (Features list, plus one line under Configuration)

**Interfaces:**
- Consumes: everything Task 1 produces.
- Produces (inside `app.rs`):
  - `update_rx: Option<(std::sync::mpsc::Receiver<Result<Option<String>, String>>, bool /* manual */)>`
  - `update_available: Option<String>`, the version the bar shows (`None` hides the bar)
  - `update_due_at: Option<Instant>`, when the automatic check should start

  Names are free if kept private to `app.rs`.

- [ ] **Step 1: Write the failing test in `app.rs`'s tests module**

Write `update_bar_text_and_actions` against a small pure helper, `fn update_bar_text(latest: &str, current: &str) -> String`. It asserts `update_bar_text("0.5.0", "0.4.0") == "SWftp 0.5.0 is available (you have 0.4.0)."`. Then run `cargo test --lib update_bar` and expect a compile error.

- [ ] **Step 2: Implement**
  - **Startup:** in the constructor, set `update_due_at = Some(Instant::now() + 5 s)` when `settings.check_updates && update::check_due(settings.last_update_check, now)`.
  - **Each frame:** when `update_due_at` has passed and no check is running, start the automatic check:
    1. Set `last_update_check = chrono::Utc::now().timestamp()` and save the settings.
    2. Spawn `update::fetch_newest(ProxyConfig::from_settings(&self.settings))` on `self.be.rt`. Send `result.map_err(|e| format!("{e:#}"))` through a channel, then call `self.be.ctx.request_repaint()`.
    3. Store the receiver with `manual = false`.

    Request a repaint at the due time (`ctx.request_repaint_after`) so an idle window still starts the check.
  - **Help → Check for updates** (icon `ic::ARROW_CIRCLE_UP` or similar) starts the same fetch with `manual = true`. It doesn't touch `last_update_check`. If a check is already running, it replaces the running one's receiver.
  - **When a result arrives**, use `update::outcome(result, current_version(), &settings.skipped_version, manual)`:
    - `Show(v)` sets `update_available = Some(v)`.
    - `UpToDate` calls `self.notify("You're up to date ({current})", false)`.
    - `Failed(e)` calls `self.notify("Couldn't check for updates: {e}", true)`.
    - `Nothing` does nothing.
    - Every failure is also logged at `LogLevel::Error` with source `"SWftp"`.
  - **The bar:** `egui::Panel::top("update")`, placed right after the toolbar panel, only while `update_available` is `Some`. It holds the `update_bar_text(...)` label (with an up-arrow icon and the theme accent/OK colour) and three buttons:
    - `Download page`: `open::that_detached(update::RELEASES_PAGE)`; the bar stays.
    - `Skip this version`: sets `skipped_version = v`, saves the settings, hides the bar.
    - `✕` (`ic::X`): hides the bar.
  - **Settings:** on the Interface page, after "Delete local files to the recycle bin", add `ui.checkbox(&mut s.check_updates, "Check for updates at startup")`.
  - **README:**
    - Add a Features bullet: "**Update check:** tells you when a newer version is on the releases page (Help → Check for updates; can be turned off in Settings → Interface)."
    - Under Configuration, note that the check reads the public releases list on `git.swtechsolutions.xyz` once a day at most.

- [ ] **Step 3: Run tests, clippy and build**

Run: `cargo test --lib`, `cargo clippy --all-targets`, then `cargo build`
Expected: all pass; no warnings.

- [ ] **Step 4: Manual check (the controller or the user)**

Start `target\debug\swftp.exe` with a test config whose `last_update_check` is `0`. Use a debug build whose `Cargo.toml` version is temporarily lowered, or a test-only override, so a newer release exists. Check that:
- the bar appears after about 5 s;
- Download page opens the releases page;
- Skip hides the bar and it stays hidden on restart;
- Help → Check for updates on the current version says up to date;
- with the network off, a manual check shows the error notice.

- [ ] **Step 5: Commit**

```bash
git add src/app.rs src/ui/settings_view.rs README.md
git commit -m "Update check: notice bar, Help menu item and setting"
```
