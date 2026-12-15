# Your first connection

There are two ways to connect: **Quickconnect** for a one-off connection, and the **Site Manager** for servers you use often.

## Quickconnect

The bar at the top of the window has boxes for the protocol, host, user name, password and port.

1. Pick the protocol: **FTP**, **SFTP** or **S3**.
2. Type the server's address in **Host**, plus your user name and password.
3. Leave **Port** empty to use the usual one (21 for FTP, 22 for SFTP).
4. Click **Quickconnect**.

You can also type a full address into **Host**, such as `sftp://user@example.com:2222/var/www`. SWftp takes the protocol, user name, port and starting folder from it.

The clock button next to Quickconnect lists your recent connections.

## The first time you connect to a server

Before SWftp trusts a server, it shows you how to recognize it:

- **SFTP:** *Unknown host key* shows the server's key and its SHA-256 fingerprint. To remember it, tick **Always trust this host, add this key to the cache**, then click **OK**.
- **FTPS:** *Unknown certificate* appears when the server's certificate isn't one your computer already trusts, for example a self-signed one. It shows why, and the certificate's details. To remember it, tick **Always trust this certificate in future sessions**, then click **Trust**.

Without the tick, SWftp trusts the server for this session only and asks again next time. If you're not sure the fingerprint is right, ask whoever runs the server, or click **Cancel**. See [Server identity](connecting.md#server-identity) for what happens if a server's key or certificate changes later.

## Once you're connected

Your computer's files are on the **left**, and the server's files are on the **right**.

- **Double-click** a file to transfer it to the other side, or a folder to open it.
- **Drag** files or folders from one side to the other.
- **Right-click** for everything else: rename, delete, create a folder, view or edit, permissions and more.

Transfers go into the queue at the bottom of the window. See [Transfers and the queue](transfers.md).

## Saving the server

To keep the server for next time, open the **Site Manager** (the **Sites** button, or <kbd>Ctrl</kbd>+<kbd>S</kbd>) and add it there. See [Connecting to servers](connecting.md) for all of the Site Manager's options. If you used FileZilla before, you can [import your sites](connecting.md#importing-from-filezilla) from it.
