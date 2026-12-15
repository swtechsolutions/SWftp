# Troubleshooting

## Connection problems

**Logging in works, but folder listings hang or fail (FTP).**
:   The second connection FTP uses for listings and files is being blocked. Change the site's **Transfer mode** in the Site Manager, on the *Transfer* tab: try *Passive*, then *Extended passive*. *Active* rarely works through a router or firewall. See [Passive and active mode](connecting.md#passive-and-active-mode).

**"Unknown certificate" every time I connect (FTPS).**
:   The server's certificate isn't one your computer trusts, for example a self-signed one. If you're sure it's the right server, tick **Always trust this certificate in future sessions** and click **Trust**.

**"Host key mismatch!" (SFTP).**
:   The server's key has changed since you trusted it. That happens when a server is reinstalled or moved, but it can also mean someone is intercepting the connection. Ask whoever runs the server whether the key changed before you continue. See [Server identity](connecting.md#server-identity).

**The connection stops after a while.**
:   Make sure **Send keep-alive commands** is on in [Settings → Connection](settings.md#connection). On slow servers, a longer **Timeout** helps.

**File names with accents or other alphabets look wrong.**
:   The server uses an older file name encoding. Set it under **File name encoding** on the site's *Transfer* tab. See [File name encoding](connecting.md#file-name-encoding).

## Passwords

**SWftp doesn't remember my password.**
:   Check the site's **Logon type** in the Site Manager: *Ask for password* never saves it, so use *Normal*.

**"OS keyring unavailable: password stored in the config file".**
:   SWftp couldn't reach your system's password store, so it saved the password in its configuration folder instead. On Linux, install and start a password store such as `gnome-keyring`. Most desktops include one, but minimal installs and WSL may not.

## Graphics problems

SWftp shows which renderer it's using on the second line of the message log, in **Help → About** and in `graphics.log` (in the [configuration folder](configuration.md)). The log also says why it chose it, and the message log warns when the window is being drawn without the graphics card.

**The window is black or broken.**
:   Close SWftp. In the configuration folder, open `settings.json` in a text editor, set `"renderer"` to `"Software"`, save it and start SWftp again. Software drawing always works. Then try the other choices in [Settings → Interface](settings.md#graphics-renderer) to find a faster one that works.

**SWftp is slow in a virtual machine.**
:   Without a graphics card it can use, SWftp draws on the CPU, which feels sluggish. In **VirtualBox**:

    - use the **VBoxSVGA** graphics controller (VirtualBox doesn't allow VMSVGA for Windows guests);
    - turn on **3D acceleration**, and give it **128–256 MB** of video memory;
    - install the **Guest Additions**.

    *Automatic* then uses *OpenGL (glow)*, which works with VirtualBox's driver. If Hyper-V, WSL 2 or memory integrity is on in the host's Windows, VirtualBox runs in a slower mode, shown by a green turtle in the VM's status bar. Everything in the VM is slower then, not just SWftp.

**Messages like `MESA-EGL: warning` or `TU: error` in a Linux terminal.**
:   These come from Linux's graphics libraries, which try each kind of graphics device as SWftp starts. They're harmless, and common in WSL. To hide them, start SWftp with `swftp 2>/dev/null &`.

## Linux

**Open and Save dialogs don't appear.**
:   They need the desktop portal (`xdg-desktop-portal`), which every common desktop includes. Install it if yours doesn't have it. Under WSL, these dialogs may not work at all.

## When SWftp closes unexpectedly

SWftp writes what happened to `crash.log` in the [configuration folder](configuration.md). Please include it when you report the problem.

## Reporting a problem

[Open an issue on GitHub](https://github.com/swtechsolutions/SWftp/issues), or use **Help → Report a problem (GitHub)**. Please include:

- your SWftp version (**Help → About**) and your system (Windows 11, Ubuntu 24.04, and so on);
- the kind of server: FTP, FTPS, SFTP or S3;
- what you did, what you expected, and what happened instead;
- the relevant lines from the **Message log**, or `crash.log` after a crash, **with passwords and server names removed**.

For security problems, please don't open a public issue. Use the *Security* tab on GitHub to report it privately.
