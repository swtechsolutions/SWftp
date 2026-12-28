# Command line

`swftp-cli` runs the [sync jobs](sync.md#saved-jobs) you've saved in SWftp, without opening the app. Use it to run them on a schedule, for example with Task Scheduler on Windows or cron on Linux.

- **Windows:** `swftp-cli.exe` is installed next to `swftp.exe`, in `C:\Program Files\SWftp` (or `%LOCALAPPDATA%\Programs\SWftp` for an install just for you). It isn't on your PATH, so use its full path.
- **Linux:** the packages put `swftp-cli` on the path, so you can just type `swftp-cli`.
- **macOS:** `swftp-cli` is inside the app, at `/Applications/SWftp.app/Contents/MacOS/swftp-cli`. To type just `swftp-cli` in Terminal, link it onto your path once:

    ```bash
    sudo mkdir -p /usr/local/bin
    sudo ln -sf /Applications/SWftp.app/Contents/MacOS/swftp-cli /usr/local/bin/swftp-cli
    ```

    Open SWftp itself once before using `swftp-cli` (see [Installing](install.md#macos-preview)).

    **Before scheduling a job on a Mac, run it once in Terminal.** The first time `swftp-cli` reads a saved password, macOS asks whether it can use your keychain. Click **Always Allow**. A scheduled job has no one to answer that question, so it fails instead. Because SWftp isn't signed by Apple, macOS may ask again after you update SWftp. Run each job once in Terminal after an update, too.

## Commands

```
swftp-cli list                      List the saved sync jobs
swftp-cli sync <job> [options]      Run a sync job
swftp-cli --help                    Show help
```

- `<job>` is the job's name, in any mix of upper and lower case. If more than one site has a job with that name, write `"<site>/<job>"`.
- `--dry-run` shows what would happen and changes nothing.
- `--allow-mass-delete` lets the sync run even when the [mass-deletion check](sync.md#protection-against-mass-deletion) would stop it.

## Running without anyone there

Nobody is there to answer questions, so `swftp-cli` plays it safe:

- **Conflicts are skipped**, and listed at the end.
- **The mass-deletion check stops the run**, unless you add `--allow-mass-delete`.
- **Sites set to *Ask for password* can't run**, because nobody is there to type it. Save the password in the Site Manager instead.
- **New servers are refused.** Connect to the server once in SWftp and trust its key or certificate first.
- **Only one sync runs per folder pair at a time,** whether it was started in the app or by `swftp-cli`.

## Exit codes

Scripts and schedulers can check how the run went:

| Code | Meaning |
|---|---|
| `0` | Everything is done, or there was nothing to do. |
| `1` | The sync finished, but something needs a look: an item failed, a conflict was skipped, an item can't be synced, or the sync record couldn't be read or saved. |
| `2` | The run didn't start, or was stopped: bad arguments, an unknown job, the mass-deletion check, the folder pair already syncing, a password or server-trust problem, a connection or folder-reading failure, or <kbd>Ctrl</kbd>+<kbd>C</kbd>. A dry run also exits with 2 when the mass-deletion check would stop the real run. |

## Logs

Each run writes a log file to the `logs` folder inside the [configuration folder](configuration.md). Logs older than 30 days are deleted automatically.

## Scheduling

=== "Windows Task Scheduler"

    Create a task with:

    - **Program:** `"C:\Program Files\SWftp\swftp-cli.exe"` (for an install just for you: `"%LOCALAPPDATA%\Programs\SWftp\swftp-cli.exe"`)
    - **Arguments:** `sync "Nightly backup"`

    Then:

    - **Run the task as the Windows user who saved the site's password** in SWftp. Saved passwords belong to that user.
    - Choose **Run whether user is logged on or not**, so the job runs out of sight, and leave **Do not store password** unticked. With *Run only when user is logged on*, a console window appears while the job runs.

=== "Linux (cron)"

    Run `crontab -e` and add a line such as this, which runs the job every night at 2:00:

    ```
    0 2 * * * swftp-cli sync "Nightly backup"
    ```

    Saved passwords are in your desktop's password store (GNOME Keyring or KWallet), which cron jobs often can't reach, especially while you're logged out. Try the job with a schedule a few minutes ahead and check its [log](#logs) before relying on it.
