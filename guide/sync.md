# Folder sync

Folder sync makes a local folder and a server folder match. You see every change in a preview first, and nothing happens until you press **Start**.

## Starting a sync

Open the local folder on the left and the server folder on the right, then:

- click the **sync** button on the toolbar (two circular arrows), or
- choose **Sync → Synchronize these folders…**, or
- run a [saved job](#saved-jobs) from the **Sync** menu.

## Modes

| Mode | What it does |
|---|---|
| **Upload** | Makes the server folder a copy of the local one. |
| **Download** | Makes the local folder a copy of the server one. |
| **Two-way** | Copies changes in both directions, including deletions. |

In *Upload* and *Download*, **Delete files that don't exist on the source side** is **off** by default, so a sync only adds and updates files. Tick it to make an exact copy.

## The preview

SWftp looks through both folders first, then lists what it would do, in groups:

- **Upload** and **Download**
- **Delete on server** and **Delete locally**
- **Conflicts** (two-way only, see below)
- **Can't sync**: things SWftp can't handle safely, such as a file on one side and a folder with the same name on the other, names that differ only in upper and lower case (unless both sides are known to tell them apart: this computer's folder, and an S3 server or one that already holds such names), or folders it couldn't read or whose names aren't valid text

Every item has a checkbox, so you can leave things out. Press **Start** to go ahead. If the folders already match, the preview says *Already in sync*.

## Two-way sync

Two-way sync remembers what each folder pair looked like after the last sync. That's how it tells a deleted file from a new one: it only deletes something on one side when it was deleted on the other.

**Conflicts:** when a file changed on both sides since the last sync, SWftp can't know which one to keep, so it asks. For each conflict, choose **Keep local**, **Keep server** or **Skip** (the default), or use **Keep all local**, **Keep all server** or **Skip all**.

**The first two-way sync** of a folder pair has nothing to compare with, so it never deletes anything. Many servers can't keep file times exactly, so files that are the same size but have different times are listed under *Assumed identical (same size)*. If you know some of them differ, select them and choose **Make conflict**.

## Protection against mass deletion

A sync is blocked if it would delete more than half of a side's files (and more than 10), or if the source folder is empty (in two-way sync, either folder). This catches mistakes like syncing against the wrong folder, or against a drive that isn't connected. To go ahead anyway, tick **I understand this deletes N files**.

## While it runs

The sync's work goes through the normal [transfer queue](transfers.md). Just before each item, SWftp checks it again, and skips anything that changed since the preview, marked *changed since preview*.

- Folders are only removed when they're empty, so excluded files and files added in the meantime keep their folder.
- Local files are deleted to the recycle bin when that setting is on (it is by default).
- Hidden files are always synced, whatever the hidden-files button says. To leave files out, add them to the site's [exclusions](transfers.md#exclusions), such as `.env`. Exclusions apply on both sides.

## Saved jobs

**Save as job** in the preview saves the two folders, the mode and the delete setting for this site. Saved jobs are listed in the **Sync** menu, so the next sync is one click. To rename, change or delete a job, use the *Sync jobs* tab in the Site Manager.

Saved jobs can also run without opening SWftp, on a schedule: see [Command line](command-line.md).
