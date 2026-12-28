# Files and folders

SWftp keeps its settings in one configuration folder. **Help → Open configuration folder** opens it.

| System | Folder |
|---|---|
| Windows | `%APPDATA%\Southwest Tech Solutions\SWftp\config` |
| Linux | `~/.config/swftp` |
| macOS | `~/Library/Application Support/ca.Southwest-Tech-Solutions.SWftp` |

To use another folder, for example to run SWftp from a USB stick, set the environment variable `SWFTP_CONFIG_DIR` to it.

## What's in it

| File | What it holds |
|---|---|
| `sites.json` | Your Site Manager sites and folders (without passwords) |
| `settings.json` | Your settings and recent connections |
| `trust.json` | The SSH keys and TLS certificates you chose to trust |
| `queue.json` | Queued and failed transfers from the last session (without passwords) |
| `graphics.log` | The graphics hardware found at the last start, and which renderer was chosen |
| `crash.log` | Details of crashes and unexpected errors. Older entries move to `crash.old.log`. |
| `logs/` | One log file per [command-line](command-line.md#logs) run, kept for 30 days |

**Passwords aren't in this folder.** They're in Windows Credential Manager, GNOME Keyring / KWallet on Linux, or the Keychain on macOS, under *SWftp*. If the password store isn't available, SWftp stores the password in its configuration folder instead and tells you. On Linux and macOS that folder and its files are readable only by your user account.

## Moving to another computer

Close SWftp on both computers, then copy the configuration folder to the same place on the new one. Enter your passwords again there, since they stay in the old computer's password store.

To move just your sites, use **File → Export sites…**. The file it saves has the same layout as `sites.json`: on the new computer, close SWftp and save it as `sites.json` in the configuration folder. This replaces any sites already there.

!!! note "Coming from SkyFTP"
    SWftp was first called *SkyFTP*. Settings and saved passwords from SkyFTP are carried over automatically the first time SWftp starts.
