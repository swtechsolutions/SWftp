# SWftp

SWftp is a fast, modern file-transfer client for **FTP, FTPS, SFTP and Amazon S3** (and S3-compatible storage such as MinIO, Cloudflare R2, Backblaze B2 and Wasabi). It runs on Windows and Linux, and it's free and open source.

Its home page, with the downloads, is [www.swtechsolutions.ca/swftp](https://www.swtechsolutions.ca/swftp/).

![The SWftp window: local files on the left, the server on the right, the transfer queue below](images/main-window.png)

## What it does

- **One window for every kind of server.** Local files on one side, the server on the other, and a transfer queue below. Drag files between them, or double-click to transfer.
- **Site Manager.** Save your servers in folders, with their settings and bookmarks. Passwords are kept in your system's password store, never in a plain file. You can import your sites from FileZilla.
- **A queue that keeps going.** Several transfers at once, resume after interruptions, automatic retries, speed limits, and the queue is still there after a restart.
- **Folder sync.** Make a local folder and a server folder match, one way or both ways, with a preview of every change before anything happens.
- **Runs unattended.** `swftp-cli` runs saved sync jobs from Task Scheduler, cron or a script.
- **Careful with security.** It shows you new server keys and certificates before trusting them, warns loudly if one changes, and never falls back to an unencrypted connection without telling you.

## Get started

1. [Install SWftp](install.md) on Windows, Debian/Ubuntu, Fedora/RHEL/openSUSE or Arch.
2. [Make your first connection](first-connection.md).
3. Read about [folder sync](sync.md) or the [command line](command-line.md) when you need them.

In SWftp, **Help → User guide** opens this site.

## Help and feedback

- **Something isn't working?** See [Troubleshooting](troubleshooting.md) first.
- **Found a bug or have an idea?** [Open an issue on GitHub](https://github.com/swtechsolutions/SWftp/issues), or use **Help → Report a problem** in SWftp.
- **Want to help build it?** See [CONTRIBUTING.md](https://github.com/swtechsolutions/SWftp/blob/main/CONTRIBUTING.md).

SWftp is made by [Southwest Tech Solutions](https://swtechsolutions.ca) in Yarmouth, Nova Scotia.
