# Transfers and the queue

Every transfer goes through the queue at the bottom of the window. Its tabs show **Queued files**, **Failed transfers** and **Successful transfers**, plus the **Message log**.

## How transfers run

- Several transfers run at once, each over its own connection, so browsing stays quick while files move. Set how many in [Settings → Transfers](settings.md#transfers), and per server in the Site Manager.
- Folders are transferred with everything inside them, including empty folders. Large server folders start transferring while SWftp is still looking through them.
- Each transfer shows its progress, speed and time left.
- A transfer that fails is retried automatically, picking up where it stopped. Set how many retries in [Settings](settings.md#transfers).
- File times are kept in both directions, where the server allows it.

## Controlling the queue

- **Pause** and resume the whole queue with the button above it, or **Transfer → Pause queue**.
- **Cancel** single transfers, or all of them with **Transfer → Cancel all transfers**.
- **Move to top** or **bottom** to change the order.
- **Transfer → Retry failed transfers** puts every failed transfer back in the queue.

## When the file already exists

When a file with the same name is already there, SWftp can:

| Choice | What happens |
|---|---|
| **Ask** | Asks you each time. Tick *apply to all* to use your answer for the rest of the queue. |
| **Overwrite** | Replaces it. |
| **Overwrite if source newer** | Replaces it only if the file being transferred is newer. |
| **Overwrite if size differs** | Replaces it only if the sizes differ. |
| **Resume** | Continues a partial transfer from where it stopped. |
| **Rename (keep both)** | Keeps both, giving the new one another name. When SWftp asks, you can type the name yourself. |
| **Skip** | Leaves it alone. |

Uploads and downloads each have their own default, set in [Settings → Transfers](settings.md#transfers) or under the **Transfer** menu.

## Resuming

Interrupted transfers can continue where they stopped instead of starting over: uploads and downloads over FTP and SFTP, and downloads from S3. (FTP [ASCII transfers](connecting.md#ascii-and-binary-transfers) always start over.)

- **A download is written to a `.swftp-part` file** beside its target, and only replaces the real file once it's complete. A cancelled, failed or interrupted download never leaves a cut-short file under the real name, and an existing file stays as it was until then. (Very long file names get a short partial name starting with a dot instead.)
- **The finished file takes the old one's place as if it had been written into it:** a link keeps pointing at the updated file, and the file keeps its permissions on Linux (so a script stays executable) and its hidden attribute on Windows. If another program has the file open, SWftp tries again for a moment, and a retry moves the finished download into place without downloading it again.
- **A transfer only resumes onto the same file.** If the file being transferred has changed since the partial copy was made, it starts again from the beginning.
- **Removing a failed or cancelled download** from the queue also removes its `.swftp-part` file. Scheduled syncs (`swftp-cli`) remove theirs at the end of each run, since the next run starts those files over.

## Names that differ only in case

`Report.txt` and `report.txt` are two files on most Linux servers, but one file on Windows and on many drives and servers. SWftp never transfers two such files at the same time, and when you download a folder to a place that can't keep both, the second one is left out and named in the message log.

## Speed limits

Limit download and upload speed, in KiB/s, in [Settings → Transfers](settings.md#speed-limits). **Transfer → Speed limits enabled** turns them on and off quickly.

## Exclusions

Exclusions leave files out when you transfer a whole folder, such as `Thumbs.db`, `node_modules`, `*.tmp` or `~$*` (Office's temporary files).

- **Patterns:** an exact name (`Thumbs.db`) or a wildcard pattern (`*.tmp`). They match files and folders by name.
- **Excluded folders aren't even opened,** so a big `node_modules` folder costs no time.
- **Files you pick yourself always transfer,** even if they match. Exclusions only apply to what's inside folders.
- **The global list** in [Settings → Transfers](settings.md#exclusions) is the starting point for new sites. **Each site has its own copy**, on the *Exclusions* tab in the Site Manager. When you change the global list, SWftp asks whether to apply the change to all sites, to sites you choose, or only to new ones. Patterns you added to a site yourself are kept.
- **View → Show excluded files** shows excluded files dimmed, with a ⊘ mark. When they're hidden, the line below the list says how many were left out.

## After a restart

The queue is saved. When you start SWftp again, queued and failed transfers come back **paused**, and interrupted ones resume where they stopped. Click **Process queue** (in the **Transfer** menu) to continue.

Passwords are never saved with the queue. If a server's password isn't stored, SWftp asks for it when the queue continues.

!!! note "Going back to an older version"
    Versions before 0.5.1 can't read the queue saved by 0.5.1 and later. If you go back to one, it sets the saved queue aside and starts with an empty one.

## The message log

The **Message log** tab shows everything SWftp says to servers and what they answer, coloured by kind: commands, server replies and errors. It's the first place to look when something goes wrong. When [reporting a problem](troubleshooting.md#reporting-a-problem), copy the relevant lines from it.
