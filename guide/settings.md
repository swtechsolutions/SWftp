# Settings

Open the settings with **Edit → Settings…**. They're on three pages: **Transfers**, **Connection** and **Interface**. **Restore defaults** sets everything back to how it was when SWftp was installed. Your recent connections and the stored proxy password are kept.

## Transfers

| Setting | Default | What it does |
|---|---|---|
| **Maximum simultaneous transfers** | 3 | How many transfers run at once (1 to 10). Each site can have a lower limit. |
| **Retries on failure** | 2 | How many times a failed transfer is tried again (0 to 10). Retries continue where the transfer stopped. |
| **When a download target exists** | Ask | What to do when the file is already there. See [the choices](transfers.md#when-the-file-already-exists). |
| **When an upload target exists** | Ask | The same, for uploads. |
| **Preserve timestamps of transferred files** | On | Gives the copy the same modification time as the original, where the server allows it. |
| **Follow symbolic links when downloading folders** | On | Downloads what a link points to, instead of skipping the link. |

### FTP transfer type

| Setting | Default | What it does |
|---|---|---|
| **Transfer type** | Auto | *Auto (ASCII for text file types)*, *ASCII* or *Binary*. See [ASCII and binary transfers](connecting.md#ascii-and-binary-transfers). |
| **ASCII file types** | FileZilla's list | Extensions transferred in ASCII mode under *Auto*, separated by spaces. **Reset file types** restores the list. |
| **Treat files without an extension as ASCII** | Off | |
| **Treat dotfiles (e.g. .htaccess) as ASCII** | On | |

These only apply to FTP.

### Speed limits

| Setting | Default | What it does |
|---|---|---|
| **Enable speed limits** | Off | Turns the limits on. **Transfer → Speed limits enabled** does the same. |
| **Download limit** / **Upload limit** | 0 | In KiB/s. 0 means no limit. |

### Exclusions

The global list of files and folders left out of folder transfers. It starts as `Thumbs.db`, `desktop.ini` and `.DS_Store`. New sites get a copy, and each site's own list is on its *Exclusions* tab. See [Exclusions](transfers.md#exclusions).

## Connection

| Setting | Default | What it does |
|---|---|---|
| **Timeout (seconds)** | 20 | How long to wait for a server before giving up (5 to 600). |
| **Send keep-alive commands** | On | Keeps idle connections from being closed by the server. |

### Proxy

| Setting | What it does |
|---|---|
| **Proxy type** | *None (direct connection)* (the default), *HTTP/1.1 using CONNECT*, *SOCKS 4* or *SOCKS 5*. |
| **Proxy host** and **Port** | Where the proxy is. |
| **User** and **Password** | Only if the proxy needs a login. The password is kept in your system's password store. |

See [Proxy](connecting.md#proxy) for how the proxy is used.

## Interface

| Setting | Default | What it does |
|---|---|---|
| **Theme** | Dark | *Dark*, *Light*, *System* (follows Windows or your desktop) or *Southwest*. Also under **View → Theme**. |
| **Interface scale** | 1.0 | Makes everything bigger or smaller (0.75 to 2.0). |
| **Graphics renderer** | Automatic | How the window is drawn. It takes effect after a restart. See [below](#graphics-renderer). |
| **Sort directories before files** | On | |
| **Show hidden local files** | Off | Also the eye button above the local list. |
| **Show hidden remote files (dot files)** | On | Also the eye button above the server list. |
| **Ask before deleting** | On | |
| **Delete local files to the recycle bin** | On | Off deletes them permanently. |
| **Check for updates at startup** | On | At most once a day. See [Updates](install.md#updates). |

### Graphics renderer

| Choice | What it uses |
|---|---|
| **Automatic** | Picks for you: the graphics card through Direct3D 12 or Vulkan, then *OpenGL (glow)* if that's the only option that uses the graphics card (as in VirtualBox), and otherwise *Software*. |
| **Direct3D 12**, **Vulkan**, **OpenGL** | That graphics interface, on the graphics card. |
| **OpenGL (glow)** | A simpler OpenGL renderer that works with some virtual machines' graphics drivers. |
| **Software (CPU)** | Draws without the graphics card. Slower, but always works. |

Leave it on *Automatic* unless the window looks wrong or is slow. See [Graphics problems](troubleshooting.md#graphics-problems).

### File editing

**Editor for View/Edit:** the program that opens files for [View/Edit](browsing.md#editing-files-on-the-server). Leave it empty to use your system's usual program for each kind of file. Scripts and programs from a server are never opened that way: see [Editing files on the server](browsing.md#editing-files-on-the-server).
