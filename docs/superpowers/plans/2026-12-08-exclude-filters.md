# Exclude Filters Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Per-site lists of name patterns to leave out of folder transfers. Each site's list starts as a copy of a global list. The file lists get a show/hide toggle for excluded items.

**Architecture:** A new `src/exclude.rs` holds the matching rules and the list-diff helpers. Settings holds the global list and each `Site` holds its own copy. The local walk, local copy and remote `walk_each` prune excluded entries while scanning (never the roots the user picked). Panes filter only for display. Editing the global list opens a dialog that applies the add/remove diff to the chosen sites.

**Tech Stack:** Rust 2024, egui/eframe, serde JSON config, tokio. Tests: `cargo test` unit tests and the SFTP live test (`tests/live_queue.rs`, run against `python tests/servers.py <dir>`).

**Spec:** `docs/superpowers/specs/2026-12-08-exclude-filters-design.md`

## Global Constraints

- Patterns match a single file or folder **name**, ignoring case. `*` and `?` use `model::wildcard_match`. A pattern with no wildcard must equal the whole name, so `tmp` does not match `attempt.txt`.
- A matching folder excludes everything under it, and the scan never enters it.
- Blank lines and surrounding spaces are ignored. Duplicates (ignoring case) are kept once, first spelling wins.
- Default global list: `Thumbs.db`, `desktop.ini`, `.DS_Store`.
- Roots the user selects or drags always transfer, and their contents are filtered.
- Exclusions never affect delete, chmod, rename, move or remote search.
- View toggle label: **Show excluded files** (View menu), off by default. The status line says `N excluded` when items are hidden. Shown excluded rows are dimmed with a ⊘ mark (`ic::PROHIBIT` if the icon font has it, otherwise the text `⊘`).
- Global-change dialog choices: *All existing sites*, *Selected sites*, *New sites only*. Cancel leaves the global list as it was before the edit.
- Source files use CRLF line endings. Keep them CRLF. Git Bash `sed -i` converts files to LF, so don't use it.

## Review Focus

1. An explicitly selected root that matches a pattern (downloading `node_modules` itself) must still transfer, with its contents filtered. Tests in Task 3.
2. Editing a site's exclusions in the Site Manager while its tab is connected takes effect without reconnecting. Covered by Task 4's per-frame lookup; checked manually in Task 6.
3. Whole-name matching and case: `TMP` matches the pattern `tmp`, while `attempt.txt` and `tmp.txt` do not. Tests in Task 1.
4. A site whose list was deliberately emptied stays empty through migration and through a global change applied to *New sites only*. Tests in Task 2.
5. Cancelling the global-change dialog leaves both the global list and every site unchanged. Test in Task 5 (`SiteStore::apply_exclusion_change` is not called; the settings revert is asserted on the pure helper).

---

### Task 1: Matching rules and list helpers

**Files:**
- Create: `src/exclude.rs`
- Modify: `src/lib.rs` (add `pub mod exclude;`)

**Interfaces:**
- Produces:
  - `pub const DEFAULT_GLOBAL: [&str; 3] = ["Thumbs.db", "desktop.ini", ".DS_Store"];`
  - `#[derive(Debug, Clone, Default, PartialEq)] pub struct Exclusions { patterns: Vec<String> }`
  - `impl Exclusions { pub fn new(patterns: &[String]) -> Self; pub fn is_excluded(&self, name: &str) -> bool; pub fn is_empty(&self) -> bool }`
  - `pub fn normalize(patterns: &[String]) -> Vec<String>` (trim, drop blanks, case-insensitive dedupe keeping the first spelling)
  - `pub fn parse_lines(text: &str) -> Vec<String>` (split lines, then `normalize`)
  - `pub fn diff(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>)`: `(added, removed)` after normalizing, compared ignoring case
  - `pub fn apply_diff(list: &mut Vec<String>, added: &[String], removed: &[String])`: removes `removed` (ignoring case), appends missing `added`, keeps the list's other entries in order

- [ ] **Step 1: Write failing tests** in `src/exclude.rs` `#[cfg(test)] mod tests`:

```rust
#[test] fn exact_name_ignoring_case() {
    let ex = Exclusions::new(&["tmp".into(), "Thumbs.db".into()]);
    assert!(ex.is_excluded("tmp") && ex.is_excluded("TMP") && ex.is_excluded("thumbs.DB"));
    assert!(!ex.is_excluded("attempt.txt") && !ex.is_excluded("tmp.txt"));
}
#[test] fn wildcards() {
    let ex = Exclusions::new(&["*.tmp".into(), "~$*".into(), "file?.log".into()]);
    assert!(ex.is_excluded("a.TMP") && ex.is_excluded("~$Report.docx") && ex.is_excluded("file1.log"));
    assert!(!ex.is_excluded("a.tmp.txt") && !ex.is_excluded("file10.log"));
}
#[test] fn empty_excludes_nothing() { assert!(!Exclusions::default().is_excluded("x")); }
#[test] fn parse_trims_dedupes() {
    assert_eq!(parse_lines(" .git \n\n.GIT\r\nnode_modules\n"), vec![".git".to_string(), "node_modules".into()]);
}
#[test] fn diff_and_apply_keep_site_extras() {
    let old = vec!["Thumbs.db".to_string(), "*.tmp".into()];
    let new = vec!["Thumbs.db".to_string(), "*.bak".into()];
    let (added, removed) = diff(&old, &new);
    assert_eq!((added.clone(), removed.clone()), (vec!["*.bak".to_string()], vec!["*.tmp".to_string()]));
    let mut site = vec!["Thumbs.db".to_string(), "*.TMP".into(), "uploads".into()];
    apply_diff(&mut site, &added, &removed);
    assert_eq!(site, vec!["Thumbs.db".to_string(), "uploads".into(), "*.bak".into()]);
    apply_diff(&mut site, &added, &removed); // idempotent
    assert_eq!(site.len(), 3);
}
```

- [ ] **Step 2: Run** `cargo test --lib exclude`. Expected: it fails to compile because the module doesn't exist yet.
- [ ] **Step 3: Implement** the interface above. `is_excluded`: a pattern containing `*` or `?` goes through `crate::model::wildcard_match(p, name)`. Any other pattern is compared with `eq_ignore_ascii_case`, plus a lowercase-compare fallback for non-ASCII. `wildcard_match` already ignores case.
- [ ] **Step 4: Run** `cargo test --lib exclude`. Expected: 5 passed.
- [ ] **Step 5: Commit** with the message `Exclusions: matching rules and list diff helpers`.

### Task 2: Config, sites and migration

**Files:**
- Modify: `src/config.rs` (`Settings`, `Site`, `SiteStore`)

**Interfaces:**
- Consumes: Task 1 `DEFAULT_GLOBAL`, `normalize`, `apply_diff`, `Exclusions`.
- Produces:
  - `Settings.exclusions: Vec<String>`, which defaults to `DEFAULT_GLOBAL` (as Strings) for a new settings file *and* for an existing `settings.json` missing the field. Use a `#[serde(default = "...")]` fn.
  - `Settings.show_excluded: bool`, default `false`.
  - `Site.exclusions: Option<Vec<String>>` with `#[serde(default)]`. `None` means "never set" and resolves to the global list. `Some(vec![])` means explicitly empty.
  - `impl Site { pub fn exclusions_or(&self, global: &[String]) -> Exclusions }`
  - `impl SiteStore { pub fn adopt_global_exclusions(&mut self, global: &[String]) -> bool }`: sets every `None` to `Some(global.to_vec())` and returns whether anything changed.
  - `impl SiteStore { pub fn apply_exclusion_change(&mut self, only: Option<&HashSet<Uuid>>, added: &[String], removed: &[String]) }`: `None` means all sites. A site still `None` is adopted from `added` alone. That can't happen after migration, but the function stays correct anyway.

- [ ] **Step 1: Write failing tests** in `config.rs` tests:
  - `settings_without_exclusions_get_defaults`: `serde_json::from_str::<Settings>("{}")` gives `exclusions == ["Thumbs.db","desktop.ini",".DS_Store"]` and `show_excluded == false`.
  - `old_site_json_has_no_exclusions`: a site JSON without the field deserializes to `exclusions == None`.
  - `adopt_fills_only_missing`: given three sites with `None`, `Some(vec![])` and `Some(vec!["a"])`, after `adopt_global_exclusions(&["g"])` they are `Some(["g"])`, `Some([])` and `Some(["a"])`, and the call returns `true`. A second call returns `false`.
  - `apply_change_to_selected_only`: given two sites, applying (added `["*.bak"]`, removed `["g"]`) to only the first changes the first to `["a","*.bak"]` from `["g","a"]`, and leaves the second untouched.
  - `new_sites_only_leaves_empty_list_empty`: a site with `Some(vec![])` is unchanged when `apply_exclusion_change` gets an empty `only` set.
- [ ] **Step 2: Run** `cargo test --lib config`. Expected: the new tests fail to compile.
- [ ] **Step 3: Implement** the fields and methods. Don't touch `Settings::default()` callers' behaviour beyond the two new fields.
- [ ] **Step 4: Run** `cargo test --lib`. Expected: all pass.
- [ ] **Step 5: Commit** with the message `Exclusions: global list in settings, per-site copies, migration helpers`.

### Task 3: Prune excluded items while scanning

**Files:**
- Modify: `src/local.rs` (`walk`, `copy_into`)
- Modify: `src/remote/mod.rs` (`walk_each`; `walk` passes `&Exclusions::default()`, so recursive chmod is unchanged)
- Modify: `src/session.rs` (`SessionCmd::Tree` gains `exclusions: Exclusions`, passed to `walk_each`)
- Modify: `src/app.rs` (`queue_download`, `upload_transfers` + its two callers, the `local::copy_into` call at the drop handler)
- Test: `src/local.rs` tests, `tests/live_queue.rs`

**Interfaces:**
- Consumes: Task 1 `Exclusions`. Task 2 `Site::exclusions_or`, `Settings.exclusions`.
- Produces:
  - `pub fn walk(root: &Path, show_hidden: bool, ex: &Exclusions) -> Vec<LocalItem>`
  - `pub fn copy_into(paths: &[PathBuf], dir: &Path, ex: &Exclusions) -> (usize, Vec<String>)`
  - `pub async fn walk_each(conn, root, root_rel, out, follow_links, ex: &Exclusions, after_dir) -> Result<()>` (`ex` goes before the callback)
  - `App::tab_exclusions(&self, idx: usize) -> Exclusions`. With a site: the store's copy of that site (`self.sites.get(params.site.id)`) if present, otherwise `params.site`, through `exclusions_or(&self.settings.exclusions)`. With no site: the global list. Looking it up in the store means Site Manager edits apply without reconnecting.
- In every walk, check entry names against `ex` *before* recursing or pushing. Never check the root itself.

- [ ] **Step 1: Write failing tests.**
  - `local.rs`, test `walk_prunes_excluded_but_not_root`: in a temp dir, make `node_modules/a/b.js`, `node_modules/x.txt`, `src/Thumbs.db`, `src/main.rs`. Calling `walk(&tmp.join("node_modules"), true, &Exclusions::new(&["node_modules".into(), "a".into()]))` yields exactly `node_modules` and `node_modules/x.txt` (the root survives and `a/` is pruned). `walk(&tmp, true, &Exclusions::new(&["node_modules".into(), "thumbs.db".into()]))` contains no rel with `node_modules` or `Thumbs.db` in it, and does contain `src/main.rs`.
  - `local.rs`, test `copy_into_skips_excluded`: copying a folder holding `keep.txt` and `skip.tmp` with `*.tmp` gives 1 file copied, and `skip.tmp` is absent at the destination.
  - `tests/live_queue.rs`, after the existing `walk_each` checks: `walk_each(..., &Exclusions::new(&[<name of one uploaded subfolder>, "*.bin".into()]), |_| true)` returns no item under that subfolder and no `.bin` file, and still contains the remaining items. Use names that `write_tree` actually creates; read it first.
- [ ] **Step 2: Run** `cargo test --lib local`. Expected: it fails to compile (signature).
- [ ] **Step 3: Implement** the signatures and update every caller. Thread `self.tab_exclusions(idx)` into `queue_download` (sent with `SessionCmd::Tree`), `queue_upload_paths` (into `upload_transfers`, including the background-thread path) and the drop-to-local `copy_into`. Recursive chmod and delete keep `Exclusions::default()` or don't use exclusions.
- [ ] **Step 4: Run** `cargo test`, then the live test: `python tests/servers.py <scratch dir>` in the background, then `SWFTP_SFTP=127.0.0.1:2222 cargo test --test live_queue -- --ignored`. Expected: all pass.
- [ ] **Step 5: Commit** with the message `Exclusions: skip excluded items when scanning folders to transfer`.

### Task 4: Show or hide excluded items in the file lists

**Files:**
- Modify: `src/ui/pane.rs` (`Pane`, `ensure_view`, row drawing, `total_summary`)
- Modify: `src/app.rs` (View menu, toolbar button, per-frame sync of pane exclusions)

**Interfaces:**
- Consumes: Task 1 `Exclusions`. Task 2 `Settings.show_excluded`. Task 3 `App::tab_exclusions`.
- Produces:
  - `Pane` fields `exclusions: Exclusions` and `show_excluded: bool` (private).
  - `pub fn set_exclusions(&mut self, ex: Exclusions, show: bool)`: marks the view dirty only when either value changes.
  - `pub fn excluded_count(&self) -> usize`: excluded entries in the current listing.
- `ensure_view`: when `!show_excluded`, drop entries where `exclusions.is_excluded(&e.name)`. That covers folders too, which the name filter otherwise always keeps.
- Row drawing: excluded rows (when shown) use `weak_text_color()` for the name and a trailing `⊘ excluded`.
- `total_summary`: when `!show_excluded && excluded_count() > 0`, append `" (N excluded)"`.
- App: each frame, before drawing panes, call `set_exclusions(self.tab_exclusions(idx), self.settings.show_excluded)` on both panes of the active tab. Add a **View → Show excluded files** checkbox, and a toolbar toggle next to the directory-comparison button with the hover text "Show excluded files". Both flip `settings.show_excluded` and save settings.

- [ ] **Step 1: Write failing tests** in `pane.rs` tests (add a `#[cfg(test)]` module if none exists). Build a `Pane::new(Side::Remote, "/".into(), true)` with entries `node_modules` (dir), `a.txt`, `Thumbs.db`.
  - `hidden_excluded_not_in_view`: after `set_exclusions(Exclusions::new(&["node_modules".into(), "thumbs.db".into()]), false)`, the visible names are exactly `["a.txt"]`, `excluded_count() == 2`, and `total_summary()` ends with `"(2 excluded)"`.
  - `shown_excluded_in_view`: with `show == true`, all 3 are visible and the summary has no "excluded".
  - Use whatever accessor already exists for visible rows (`view_entries` is private, so test from inside the module), and set entries the way `Pane::set_listing` (or the existing loader) does. Read `pane.rs` first.
- [ ] **Step 2: Run** `cargo test --lib pane`. Expected: fails.
- [ ] **Step 3: Implement** as specified.
- [ ] **Step 4: Run** `cargo test --lib`, then `cargo clippy --all-targets`. Expected: pass with no warnings.
- [ ] **Step 5: Commit** with the message `Exclusions: show or hide excluded items in the file lists`.

### Task 5: Site Manager page, global editor and change dialog

**Files:**
- Modify: `src/ui/site_manager.rs` (new **Exclusions** editor tab; a new site gets a copy of the global list)
- Modify: `src/ui/settings_view.rs` (an **Exclusions** section on the Transfers page: multiline editor plus one help line)
- Modify: `src/app.rs` (startup migration, import adoption, global-change dialog)

**Interfaces:**
- Consumes: Task 1 `parse_lines`, `diff`. Task 2 `adopt_global_exclusions`, `apply_exclusion_change`, `Settings.exclusions`.
- Produces:
  - `SiteManager::show(&mut self, ctx, store, global_exclusions: &[String])`: the new parameter is used to seed "New site" (`exclusions: Some(global.to_vec())`) and to display a `None` site's effective list. Editor tab index 4 is "Exclusions". Update the `set_tab` doc comment.
  - The Site Manager editor and the settings editor both edit a `String` buffer, one pattern per line, saved through `parse_lines`. Help line: "One name per line. * and ? are wildcards. A matching folder is skipped with everything in it. Files you select yourself always transfer."
  - `Dialog::ExclusionChange { added: Vec<String>, removed: Vec<String>, old: Vec<String>, choice: ExclusionScope, selected: HashSet<Uuid> }` with `enum ExclusionScope { AllSites, Selected, NewOnly }`.
  - `fn global_change_outcome(scope: ExclusionScope, selected: &HashSet<Uuid>) -> Option<Option<HashSet<Uuid>>>`: a pure helper that maps the dialog choice to the `only` argument. `AllSites` gives `Some(None)`, `Selected` gives `Some(Some(sel))`, `NewOnly` gives `None` (no site change).
- Startup (`App::new`, after loading sites and settings): if `self.sites.adopt_global_exclusions(&self.settings.exclusions)`, save sites. Do the same after a FileZilla import.
- Settings save (`settings_window`, `Outcome::Save`): compute `diff(old_global, new_global)`. If either side is non-empty and the store has sites, save everything else as usual and open `Dialog::ExclusionChange` with `old` set to the previous list.
  - **Apply:** call `apply_exclusion_change` per `global_change_outcome`, then save sites.
  - **Cancel:** set `self.settings.exclusions = old`, then save settings.
- Dialog layout: a heading "Global exclusions changed", then "Added: …" and "Removed: …" lines, three radio buttons, and (for *Selected sites*) a scrollable checkbox list of site names. Buttons are **Apply** and **Cancel**, and Esc cancels.

- [ ] **Step 1: Write failing tests** in `app.rs` (pure helper): `global_change_outcome(AllSites, _) == Some(None)`; `Selected` with `{id}` gives `Some(Some({id}))`; `NewOnly` gives `None`.
- [ ] **Step 2: Run** `cargo test --lib app`. Expected: fails.
- [ ] **Step 3: Implement** the Site Manager tab, settings section, startup and import adoption, and the dialog.
- [ ] **Step 4: Run** `cargo test`, `cargo clippy --all-targets`. Expected: pass with no warnings.
- [ ] **Step 5: Commit** with the message `Exclusions: Site Manager page, global list editor and change dialog`.

### Task 6: Docs and manual check

**Files:**
- Modify: `README.md` (a Features bullet under **Transfer queue** or **File browsing** that describes exclusions, the global list, per-site copies, the change dialog and the show/hide toggle)

- [ ] **Step 1: Update README** in the existing feature-list style.
- [ ] **Step 2: Manual check** with `target\debug\swftp.exe` against the local SFTP test server:
  - Uploading a folder that contains `node_modules` skips it.
  - Downloading a selected `node_modules` folder transfers it.
  - Toggling **Show excluded files** dims and hides rows, and the status shows "N excluded".
  - Editing the connected site's list in the Site Manager changes the list immediately.
  - Editing the global list opens the dialog, and Cancel restores it.
  Report anything that differs.
- [ ] **Step 3: Commit** with the message `README: exclusions`.
