# Installing SWftp

Download SWftp from the [releases page](https://github.com/swtechsolutions/SWftp/releases). Each release has a file for each kind of system:

| Your system | File |
|---|---|
| Windows 10 or 11 (64-bit) | `SWftp-<version>-x64.exe` |
| Ubuntu, Debian, Linux Mint and others based on them | `SWftp-<version>-x64.deb` |
| Fedora, RHEL, Rocky Linux, AlmaLinux, openSUSE | `SWftp-<version>-x64.rpm` |
| Arch Linux, Manjaro, EndeavourOS | `SWftp-<version>-x64.pkg.tar.zst` (from 0.5.5) |
| macOS 12 or later, Apple Silicon or Intel (preview) | `SWftp-<version>-mac.dmg` (from 0.6.0) |

!!! note "File names in 0.5.3 and earlier"
    Releases up to 0.5.3 used the names `SWftp-<version>-setup.exe`, `swftp_<version>-1_amd64.deb` and `swftp-<version>-1.x86_64.rpm`.

## Checking a download

From 0.5.8, each release also has a `SHA256SUMS` file listing every file's checksum. To check that a download arrived intact and is the published file, compare its checksum with the one listed there:

- **Windows** (PowerShell): `Get-FileHash .\SWftp-<version>-x64.exe`
- **Linux:** put `SHA256SUMS` beside the download and run `sha256sum -c SHA256SUMS --ignore-missing`
- **macOS** (Terminal): `shasum -a 256 SWftp-<version>-mac.dmg`, then compare the result with the line for that file in `SHA256SUMS`

## Windows

Run `SWftp-<version>-x64.exe` and follow the steps. You can install SWftp:

- **for all users** (the default), in `C:\Program Files\SWftp`, which needs administrator rights, or
- **just for you**, in `%LOCALAPPDATA%\Programs\SWftp`, without administrator rights.

The installer adds SWftp to the Start menu, can add a desktop shortcut, and adds an uninstaller to *Settings → Apps*. When you install a newer version over an older one, it closes a running SWftp and starts it again afterwards.

!!! warning "Windows protected your PC"
    The installer isn't code-signed yet, so Windows SmartScreen may show *Windows protected your PC* the first time. Click **More info**, then **Run anyway**.

### Installing on many computers

For deployment tools and scripts, the installer can run without any windows:

```
SWftp-<version>-x64.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /ALLUSERS
```

Use `/CURRENTUSER` instead of `/ALLUSERS` to install for the current user only. To uninstall silently:

```
"C:\Program Files\SWftp\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES
```

### Uninstalling

Uninstall SWftp from *Settings → Apps*. Your settings, saved sites and stored passwords are kept, so they're still there if you install it again. To remove them too, delete the [configuration folder](configuration.md) and the passwords saved under *SWftp* in Windows Credential Manager.

## Ubuntu, Debian and similar

Download `SWftp-<version>-x64.deb`, then install it from a terminal in the folder you saved it to:

```bash
sudo apt install ./SWftp-*-x64.deb
```

apt also installs everything SWftp needs. This works on **Ubuntu 22.04 and later, Debian 12 and later**, and distributions based on them.

To remove it: `sudo apt remove swftp`

## Fedora, RHEL, openSUSE and similar

Download `SWftp-<version>-x64.rpm`, then install it:

=== "Fedora, RHEL, Rocky, AlmaLinux"

    ```bash
    sudo dnf install ./SWftp-*-x64.rpm
    ```

    To remove it: `sudo dnf remove swftp`

=== "openSUSE Tumbleweed"

    ```bash
    sudo zypper install --allow-unsigned-rpm ./SWftp-*-x64.rpm
    ```

    To remove it: `sudo zypper remove swftp`

This works on **current Fedora, RHEL 9 and later** (and Rocky Linux and AlmaLinux 9 and later), and **openSUSE Tumbleweed**.

## Arch Linux and similar

Download `SWftp-<version>-x64.pkg.tar.zst`, then install it:

```bash
sudo pacman -U ./SWftp-*-x64.pkg.tar.zst
```

pacman also installs everything SWftp needs. This works on **Arch Linux** and distributions based on it, such as Manjaro and EndeavourOS. The package is called `swftp-bin`.

To remove it: `sudo pacman -R swftp-bin`

## After installing on Linux

- SWftp is in your applications menu. From a terminal, run `swftp` to start it, or `swftp-cli` for the [command line](command-line.md).
- Saved passwords go in your desktop's password store (GNOME Keyring or KWallet). Most desktops have one already. If yours doesn't, install `gnome-keyring`.
- Open and Save dialogs use the desktop portal (`xdg-desktop-portal`), which all common desktops include.

## macOS (preview)

!!! note "Preview"
    The Mac version is built and tested automatically on GitHub's Macs (each release on at least one of an Apple Silicon and an Intel Mac, as GitHub has them free), but hasn't yet been tried by people on real Macs. If something doesn't work, please [open an issue](https://github.com/swtechsolutions/SWftp/issues).

1. Open `SWftp-<version>-mac.dmg`.
2. Drag **SWftp** onto the **Applications** folder beside it.
3. Eject the SWftp disk image (in Finder's sidebar), and delete the `.dmg` if you like.

**The first time you open SWftp, macOS blocks it**, because SWftp isn't signed by Apple. macOS says it can't check SWftp for malicious software. To open it:

1. Click **Done** (or **OK**) in that message.
2. Open **System Settings → Privacy & Security** and scroll down to *Security*. It says SWftp was blocked.
    - On **macOS 12 (Monterey)**, open **System Preferences → Security & Privacy** instead, and look on its **General** tab.
3. Click **Open Anyway**, confirm with your password or Touch ID, then click **Open Anyway** (or **Open**) again.

You only need to do this once. After that, SWftp opens normally.

On macOS 12 to 14 there's a shortcut: in **Applications**, Control-click (or right-click) SWftp, choose **Open**, then click **Open** in the message. macOS 15 and later no longer offer this, so use the steps above.

- **Passwords** are saved in your Mac's Keychain. When SWftp reads a saved password, macOS may ask whether SWftp can use your keychain. Click **Always Allow**. Because SWftp isn't signed by Apple, macOS may ask again after each update, and `swftp-cli` asks separately (see [the command line](command-line.md)).
- **Settings** are kept in `~/Library/Application Support/ca.Southwest-Tech-Solutions.SWftp`. *Help → Open configuration folder* opens it.
- **To remove SWftp:** drag it from Applications to the Trash. To remove your settings too, delete the folder above.

## Updates

SWftp checks for a new version when it starts, at most once a day. When there is one, a bar at the top of the window says so, with a button that opens the releases page. Download and install the new version the same way as the first time. Your settings and sites are kept.

- **Help → Check for updates** checks straight away.
- **Skip this version** hides the notice until the next release.
- To turn off the check at startup, untick *Check for updates at startup* in [Settings → Interface](settings.md#interface).

The check only asks GitHub for the list of releases. It sends nothing else, and it stays silent if GitHub can't be reached.

!!! note "Versions 0.5.1 and earlier"
    SWftp 0.5.1 and earlier look for updates in an old location and won't tell you about newer versions. Install the latest version from the releases page once; from then on, SWftp finds new versions by itself.
