# Folder sync: design

Status: approved for planning pending user review (2026-12-08). Second of five planned features (exclusions ✓ → folder sync → checksum verification → update check → command line).

## Intent

Make a local folder and a remote folder match without hand-picking files: publishing a website or app (local → server), backing up a server folder (server → local), or keeping a folder that is edited in both places in step (two-way). Today SWftp can highlight differences between two open folders (Directory comparison, current folder only), but the user still has to find and transfer each difference by hand, in every subfolder.

Sync must be **safe** above all. A sync that deletes or overwrites the wrong thing destroys work, so nothing happens without a preview, deletions are opt-in, and two-way never guesses on a conflict. It must also be **repeatable**: saved sync jobs let the same folder pair be synced again in one click, and later from the command line (`swftp-cli`, feature 5) and Task Scheduler.

## Goals

### Starting a sync

- **Synchronize** (a toolbar button plus a menu item, enabled while connected) syncs the **currently open** local folder with the **currently open** remote folder.
- **Saved sync jobs** run the same thing for a stored pair. Each site has a list of named jobs, and each job stores:
  - the local folder
  - the remote folder
  - the mode
  - the "delete" setting
- A **Sync** menu, while connected, lists the connected site's jobs, and choosing one starts it. If the tab isn't showing the job's folders, the sync still runs on the job's paths.
- The preview has a **Save as job** button that saves the current pair and options as a new named job.
- Jobs can be renamed, edited and deleted on a **Sync jobs** page in the Site Manager.

### Options, chosen before scanning

- **Mode**:
  - **Upload (mirror local → server)**
  - **Download (mirror server → local)**
  - **Two-way**
- **Delete files that don't exist on the source side** (one-way modes only): a checkbox, **off by default**.

### Scan

- Both sides are scanned recursively, local and remote, applying the tab's exclusions. This reuses the existing scans: `local::walk` and the remote `walk_each`.
- The remote scan shows progress, using the existing streaming walk. It can be cancelled.

### Preview

- After scanning, a preview window lists everything the sync would do, grouped as:
  - **Upload**
  - **Download**
  - **Delete on server**
  - **Delete locally**
  - **Conflicts**
- Each group shows its item count and total size.
- Every item has a checkbox, and the user can untick items.
- Deletions are shown in the error colour.
- Each **conflict** shows both versions' size and modified time and lets the user pick **Keep local**, **Keep server** or **Skip**, defaulting to **Skip**. Buttons set every conflict at once: **Keep all local**, **Keep all server**, **Skip all**.
- When there is nothing to do, it says so ("Already in sync") instead of showing empty groups.

### Running

- **Start** adds the chosen work to the normal transfer queue: uploads, downloads, folder creation, and the new **delete** items. Progress, pause, cancel, retry and the failed/finished lists all work as for any transfer.
- Sync transfers never ask the overwrite question. The plan already decided what to replace, so they use a forced **Overwrite** and never resume a stale target. The only exception is the queue's existing retry-resume of a transfer interrupted partway, which resumes its own partial file.
- **Re-check before acting** *(builder-check call)*:
  - Each sync item records the target state it expects: size and time, or "absent".
  - Just before it acts, it checks that the target still matches.
  - If the target changed since the preview, the item is **skipped** as "Changed since preview" rather than overwriting or deleting.
  - A folder delete re-lists the folder and deletes only non-excluded items. If anything is left (excluded items, or files that appeared since the preview), the folder itself is kept.

### Exclusions

Excluded items are never copied, deleted or reported as conflicts on either side.

### Hidden files and unreadable folders *(builder-check call)*

- **Hidden files always take part in a sync, on both sides**, whatever the "show hidden files" view settings say.
  - With the defaults, the local scan skips dot files and Windows-hidden files.
  - If sync followed that setting, an Upload with deletions on would delete `.htaccess` or `.env` from the server.
  - Users who want them left out add them to the exclusions.
- **A local folder that can't be read is "unknown", not empty.** Nothing under it is deleted, on either side, and the preview lists it under **Can't sync**.
- **The same applies remotely:** a remote folder that fails to list (permission denied) is **unknown** and blocks deletions under it.

### Can't sync *(builder-check call)*

The preview has a **Can't sync** group. Its items are always skipped and only reported:

- **Type clash:** a name that is a file on one side and a folder on the other. Resolving it would mean deleting a folder.
- **Case clash:** remote names that differ only by case (`a.txt` / `A.txt`) when the local side ignores case (Windows), for a download or two-way sync.
- **Unreadable folders** (above).

### Matching names *(builder-check call)*

- **On Windows, names are matched ignoring case.** Local `Index.html` pairs with remote `index.html`, and an upload replaces the remote file under its existing name.
- **On case-sensitive local systems, matching is exact.**

## Comparison rules

### Equality

- A file **matches** when the sizes are equal and the modified times are within the **margin**.
- The margin is 2 seconds, or 1 minute when the remote listing only gives times to the minute (FTP LIST without MLSD).
- When a side has no time at all, only the size is compared. This happens with FTP LIST dates older than about six months, which show only the day.

### One-way modes

Upload is described here; Download is the mirror image.

- **Local only**: upload. A folder that exists only locally is created, including empty folders.
- **On both sides**:
  - Upload when the sizes differ, or when the local file is **newer** than the remote one by more than the margin.
  - A remote file that is newer, with the same size, is left alone.
  - *Why:* many servers can't set a file's modified time. After an upload the server copy is newer than the local one, so the file must not be sent again on the next sync.
- **Remote only**:
  - Delete it from the server, but only when the delete option is on. Otherwise it is ignored.
  - A remote folder that is missing locally is deleted as **one item, with everything in it**. Excluded items inside it are kept, which means the folder is kept as well.

### Two-way

Two-way compares each side with a **record** of both sides as they were after the last successful sync of this pair. A side "changed" means it differs from its own state in the record, using the equality rule above against that side's recorded size and time. The other side's clock never matters.

| Local | Server | In record | Result |
|---|---|---|---|
| unchanged | unchanged | yes | nothing |
| changed | unchanged | yes | upload |
| unchanged | changed | yes | download |
| changed | changed | yes | **conflict** |
| present | missing | yes, local unchanged | delete locally (deleted on the server) |
| present | missing | yes, local changed | **conflict** (changed here, deleted there) |
| missing | present | yes, server unchanged | delete on server |
| missing | present | yes, server changed | **conflict** |
| present | missing | no | upload (new here) |
| missing | present | no | download (new there) |
| present | present | no | equal → nothing; otherwise **conflict** |
| missing | missing | yes | drop from the record |

Rules for the record:

- **The first two-way sync of a pair has no record.** It therefore never deletes anything. It only copies new items and reports differing items as conflicts.
- **First-sync size rule** *(decided by the user)*:
  - Many servers (S3, FTP without MFMT) give an uploaded file a new modified time, so without a record, identical files would all look different.
  - On the **first** two-way sync of a pair, a file present on both sides with **equal size** but different times counts as identical.
  - It is listed in a collapsed **Assumed identical (same size)** group in the preview, and is recorded on Start like any matching item.
  - Expanding the group lets the user turn chosen items into conflicts.
  - Once the record exists, it decides, and clocks no longer matter.
  - The accepted risk: a file edited without changing its size, before the first sync, is taken as identical.
- **Folders:** missing folders are created. A folder deleted on one side is deleted on the other only when every item under it is itself a "delete" result.
- **When the record is updated:**
  - Items that matched when the preview was built are recorded when Start is pressed.
  - Each item that finishes in the queue updates its own entry with both sides' resulting size and time.
  - Skipped or failed items, and unchecked or skipped conflicts, keep their old entry.
  - A sync cut short therefore still records what it did. Anything it missed shows up as changed on one side next time, or as a conflict, which defaults to skip. It is never treated as a deletion.
  - Items that finish **after an app restart** (restored from the saved queue) or from a **manual retry** don't update the record *(builder-check call)*. They show up next time as changed on one side, or as a conflict defaulting to skip. That is safe, if a little noisy, and avoids keeping sync ids in the saved queue.
- **Where it is stored:**
  - The record is kept per folder pair: site id + local path + remote path. An ad-hoc sync and a saved job on the same pair share it.
  - It lives in a file under the config folder (`sync/…json`).
  - Only two-way uses or writes it.

## Safety

- Nothing changes before the user presses **Start** in the preview.
- Deletions are off by default in the one-way modes, and two-way deletes only what the record shows was deleted on the other side.
- **Mass-deletion guard:**
  - It triggers when the source side of a one-way sync is empty, or when the plan would delete more than half of the files on a side (and more than 10 files).
  - The preview then shows a prominent warning naming the folder, and **Start** stays disabled until the user ticks "I understand this deletes N files".
  - *Why:* the classic sync disaster is mirroring an empty or wrong folder over a full one.
- Local deletions go to the recycle bin when the existing setting is on.

## Clocks and time zones *(builder-check call)*

- There is no per-site time offset in this feature. SFTP, S3 and FTP with MLSD/MDTM report times correctly (UTC).
- Only FTP servers limited to plain LIST can show times shifted by a time zone. For those, a one-way sync may re-send same-size files, or miss same-size edits. A changed size is always caught.
- An offset setting can be added later if a real server needs it.

## Non-goals

- Continuous or real-time sync, folder watching, and scheduling inside the app. Scheduling comes from the command line plus Task Scheduler (feature 5).
- Comparing file **contents** or checksums. That is feature 3, which may later add a "compare by checksum" option.
- Detecting renames: a rename shows as a delete plus a new file.
- Syncing two remote servers, or two local folders.
- Syncing permissions or ownership, and following symlinks in ways that differ from the existing scans.
- Keeping both copies on a conflict (the "rename the loser" option that was considered and not chosen).

## Anti-goals

- Deleting or overwriting anything the user didn't see in the preview.
- Two-way deciding a conflict by itself.
- Re-uploading unchanged files on every sync because the server can't set modified times.
- A sync that treats "I don't know" as "deleted". A missing or partial record must never produce a deletion.

## Approaches considered

1. **Scan both sides, build a plan, then hand the work to the transfer queue, including new delete items.** Chosen.
   - Everything sync does is visible, cancellable and retryable in one place.
   - The command line can reuse the same plan and queue.
   - It costs adding delete kinds to the queue.
2. **Run deletions outside the queue,** directly on the browsing connection before or after the transfers. Rejected: deletions would be invisible and not retryable, and a partial failure would be hard to report.
3. **Make sync one self-contained background job** with its own progress window. Rejected: it would duplicate the queue's connection pool, retries, speed limits and overwrite handling as a second transfer engine.

## Decided by the user

- All three modes, chosen per sync.
- On the first two-way sync of a pair, equal-size files count as identical. They are shown in a collapsed group that can be turned into conflicts.
- Conflicts are decided per file in the preview, defaulting to skip, with keep-all shortcuts.
- A sync can start from the open folders, from saved per-site jobs, or by saving the open folders as a job from the preview.
- The plan + queue approach.

## Builder's calls

- **Code structure:** the comparison (two scans + optional record + mode/options → plan) should be a UI-free library module, e.g. `src/sync.rs`, with pure functions that the tests and the later CLI can call. The preview UI and queue hand-off live in the app.
- **Queue delete items:** for example `Kind::Delete { dir: bool }` plus the existing `Direction` to say which side. A folder delete removes the whole subtree, using the existing `remote::delete_recursive` / `local::delete`. Delete items run after the transfers of the same sync.
- **Linking queue items to their sync** (for updating the record): for example a sync id on the transfer.
- **Data shapes:** the record format, and `SyncJob` on `Site` (with `#[serde(default)]` so older `sites.json` files load).
- **Local scans need modified times:** `LocalItem` gains `modified`.
- **Remote time precision:** how the precision of a remote time (seconds, minutes, or day only) is known per listing or per entry.
- **Preview size:** the list must handle 10,000+ items, so use a virtualised list like the queue view.
- **Tests:**
  - every row of the two-way table
  - one-way rules, including "newer remote, same size → nothing"
  - the margin cases, and size-only comparison when a time is missing
  - mass-deletion guard thresholds
  - first two-way sync with no record never deletes
  - the first-sync size rule, including turning an assumed-identical item into a conflict
  - type and case clashes under "Can't sync"
  - an unreadable folder blocking deletions
  - hidden files included regardless of view settings
  - a target that changed since the preview being skipped
  - a folder delete keeping excluded items
  - record update after partial completion
  - exclusions on both sides
  - the queue running delete items (live SFTP test)
