# Exclude filters — design

Status: approved for planning (2026-12-08). First of five planned features (filters → folder sync → checksum verification → update check → command line).

## Intent

When a folder is uploaded or downloaded, some contents are almost never wanted: OS junk (`Thumbs.db`, `desktop.ini`, `.DS_Store`), editor temp files, and per project things like `.git` or `node_modules`. Which ones depend on the site: a web host and a backup target want different rules. Exclusions let each site say what to leave out, starting from a global list. Folder sync (next feature) will use the same rules, so a sync never copies or deletes excluded items.

## Goals

- **Global list** (Settings) of name patterns: the template for every new site, imported FileZilla sites, and Quickconnect connections.
- **Per-site list** (new *Exclusions* page in the Site Manager): each site holds its own full list. It can be changed freely and only changes when the user says so.
- **Changing the global list** prompts with the added and removed patterns and asks where to apply them: *All existing sites*, *Selected sites* (checkbox list), or *New sites only*. Applying adds the added patterns and removes the removed ones. A site's own extra patterns are kept. Cancel leaves the global list edit unsaved.
- **Folder transfers skip matches**: uploading or downloading a folder skips excluded files and folders inside it. Excluded folders are not entered: they are pruned during the local or remote scan, never listed and then discarded.
- **What the user selects always transfers.** Exclusions only decide what is left out of folders being transferred. An excluded file or folder that the user explicitly selects or drags is transferred, including everything inside it. Its contents are still filtered.
- **Show / hide in the file lists**: a **View → Show excluded files** toggle plus a toolbar button, off by default.
  - Hidden: excluded items are left out of both lists, and the status line under a list says how many, for example "3 excluded".
  - Shown: excluded items are dimmed with a ⊘ mark.
  - Toggling is instant: listings are filtered only for display and never reloaded.
- **Which list applies**: both panes of a tab, and all transfers queued from it, use that tab's site list. A tab with no site uses the global list.

## Non-goals

- Exclusions do **not** affect recursive delete, recursive chmod, rename or move. Deleting a folder must delete everything in it.
- Remote search (Find) is unchanged.
- No size, date or regex rules, and no include-only rules. These are name patterns only.
- No separate local and remote lists: one list applies to both sides.

## Anti-goals

- A file silently not transferring when the user picked it themselves.
- Files vanishing from view with no explanation, which is what the excluded count is for.
- A global edit wiping out a site's own customizations.

## Pattern rules

- One pattern per line, matched against a single file or folder **name** (not a path), ignoring case.
- `*` and `?` wildcards use the existing `model::wildcard_match`. A pattern with no wildcard must match the **whole** name: `tmp` excludes a file named `tmp`, not `attempt.txt`. (The list's filename box uses substring matching, which is wrong for exclusions.)
- A matching folder excludes everything under it.
- Blank lines and surrounding spaces are ignored. Duplicates are kept once.

## Defaults and migration

- Default global list: `Thumbs.db`, `desktop.ini`, `.DS_Store`. `.git` and `node_modules` are left out because some people deploy them on purpose.
- When a version with this feature first loads `sites.json`, every existing site gets a copy of the global list. A site saved by an older version, with no exclusions field, is treated the same way. An explicitly empty list stays empty.
- Site export and FileZilla import: exported sites carry their list, and imported FileZilla sites get the global list.

## Approaches considered

1. **Each site stores its full list, and a global change is applied as a diff.** Chosen. It matches the requested behaviour: the user chooses which sites a global change reaches, and a site's list never changes behind their back.
2. **Each site stores only overrides (inherit global + site adds + site removes).** Rejected. Global edits would reach every site automatically, which contradicts the requested per-change choice of sites.

Where filtering happens:

1. **Prune during the scan** (local walk, remote `walk_each`). Chosen. Excluded folders such as `node_modules` are never listed, saving the scanning time the streamed-scan work just made visible.
2. **Scan everything and filter at queue time.** Rejected because it wastes that scanning time.

## Builder's calls

- Data shape: where the global list lives (Settings), the per-site field, and how "never set" is told apart from "explicitly empty" (for example `Option<Vec<String>>`).
- How exclusion rules reach the remote scan (session `Tree` command) and the local walks: the upload scan, drag and drop, and local copy. The local copy started by a drop on the local list should apply the tab's exclusions too.
- UI details: the editor widget (a multiline text box is fine), the toolbar icon, and the exact status wording.
- Tests: pattern matching (exact vs wildcard, case, folder pruning), diff application to sites (adds, removes, site extras kept), migration of sites with no field, and the local walk skipping excluded folders.
