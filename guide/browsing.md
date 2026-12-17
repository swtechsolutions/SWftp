# Browsing files

The window has your computer's files on the left and the server's on the right. Above each file list is a folder tree, and the transfer queue and message log are at the bottom.

## The file lists

- **Columns:** name, size, type, last modified, permissions and owner. Click a column heading to sort by it, and drag its edge to resize it. Names sort naturally (`file2` before `file10`), with folders first unless you turn that off in [Settings](settings.md#interface).
- **Filter:** type in the filter box to show only matching names: part of a name, or a pattern such as `*.log`.
- **Hidden files:** the eye button shows or hides them (dot files on servers, hidden files on Windows).
- **Moving around:** Back, Forward, Up and Home buttons, or type a path into the path bar. On Windows, *This PC* lists your drives.

## Folder trees

The trees above the file lists show where you are. They load as you open them, follow the folder you're in, and you can drag their edge to resize them. Turn them off or on with **View → Directory trees**.

You can drop files on a folder in a tree: on the other side to transfer them there, on the same side to move them into it.

## Drag and drop

- **Between the two sides:** drag files or folders to transfer them.
- **From Explorer or the desktop:** drop files and folders on the server side to upload them, or on the local side to copy them. While you drag, the place they'll go is outlined, with a hint such as *Upload to /public_html*.

Local copies run in the background, with a spinner in the status bar. They never overwrite anything: if a name is taken, the copy is named `name (1).ext`. Each file is written under a temporary name and renamed when it's complete, so you never get a half-copied file.

## Right-click menu

Right-click a file or folder for:

- **Upload** or **Download**
- **View/Edit:** see [Editing files on the server](#editing-files-on-the-server)
- **Show in file manager** (local files)
- **Create directory** and **Create new file**
- **Rename** (<kbd>F2</kbd>). Renaming to a path in another folder moves the file.
- **Delete** (<kbd>Delete</kbd>). Local files go to the recycle bin unless you turn that off in [Settings](settings.md#interface). If the recycle bin can't take something (a USB stick or network drive without one, for example), nothing is deleted and SWftp asks whether to delete it permanently instead.
- **Uploading a folder** leaves out files whose names aren't valid text (possible on Linux, from old systems), and names them in the message log.
- **File permissions…** (servers that support it): set permissions, for folders also on everything inside them, with a choice of files only, folders only, or both.
- **Copy path to clipboard:** the full path, or for FTP and SFTP servers a URL such as `sftp://user@example.com/var/www/index.html`

## Editing files on the server

**View/Edit** downloads a server file and opens it in your usual program for that kind of file, or in the editor set in [Settings → Interface](settings.md#file-editing). When you save it, SWftp notices and asks whether to upload the changes.

Files that your system would *run* rather than open, such as scripts and programs (`.js`, `.vbs`, `.bat`, `.ps1`, `.exe` and similar), are never given to their usual program. Anyone who can put a file on the server could otherwise run code on your computer. Without an editor set, Windows opens them in Notepad; on Linux, set an editor to view them.

## Comparing folders

**View → Directory comparison** highlights files that are only on one side, that differ in size, or that are newer on one side. For a full side-by-side update, use [folder sync](sync.md).

## Synchronized browsing

**View → Synchronized browsing** keeps both sides in step: open a folder on one side, and the folder with the same path opens on the other. It suits a website and its local copy, for example. You can turn it on for a site permanently in the Site Manager.

## Searching the server

The **Search remote files** button (magnifier) searches the server's current folder and everything inside it, by name or pattern. From the results, download files or go to the folder they're in.

## Keyboard

| Keys | Action |
|---|---|
| Arrow keys, <kbd>Page Up</kbd>, <kbd>Page Down</kbd>, <kbd>Home</kbd>, <kbd>End</kbd> | Move through the list |
| Start typing | Jump to the first name that starts with what you typed |
| <kbd>Enter</kbd> | Open the folder, or transfer the file |
| <kbd>Backspace</kbd> | Go up one folder |
| <kbd>Delete</kbd> | Delete |
| <kbd>F2</kbd> | Rename |
| <kbd>F5</kbd> | Refresh |
| <kbd>Ctrl</kbd>+<kbd>A</kbd> | Select everything |
| <kbd>Ctrl</kbd>+<kbd>S</kbd> | Site Manager |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> | New tab / close tab |

The keys that act on files (<kbd>Backspace</kbd>, <kbd>Delete</kbd>, <kbd>F2</kbd> and <kbd>Ctrl</kbd>+<kbd>A</kbd>) work in the pane you last clicked. When you open the Site Manager, Settings, Sync or Search window, or click in one, they stay in that window; click a pane to use them there again.

Every text box has a right-click menu with Cut, Copy, Paste, Delete and Select all. Password boxes leave out Cut and Copy.
