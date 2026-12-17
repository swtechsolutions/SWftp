"""Local test servers for SWftp's live tests (user test / password test).

FTP  127.0.0.1:2121  UTF-8 file names
FTP  127.0.0.1:2122  Latin-1 file names (charset test)
SFTP 127.0.0.1:2222
Usage: python servers.py <root-dir>
"""
import os
import socket
import sys
import threading

import paramiko
from pyftpdlib.authorizers import DummyAuthorizer
from pyftpdlib.handlers import FTPHandler
from pyftpdlib.servers import ThreadedFTPServer

root = os.path.abspath(sys.argv[1])
for sub in ("ftp", "ftp-latin1", "sftp"):
    os.makedirs(os.path.join(root, sub), exist_ok=True)


def ftp(port, home, encoding):
    auth = DummyAuthorizer()
    auth.add_user("test", "test", home, perm="elradfmwMT")
    handler = type(f"H{port}", (FTPHandler,), {"authorizer": auth, "encoding": encoding, "passive_ports": range(50000 + (port % 10) * 100, 50100 + (port % 10) * 100)})
    srv = ThreadedFTPServer(("127.0.0.1", port), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()


ftp(2121, os.path.join(root, "ftp"), "utf8")
ftp(2122, os.path.join(root, "ftp-latin1"), "latin-1")

# ---------------------------------------------------------------- SFTP (paramiko)
SFTP_ROOT = os.path.join(root, "sftp")
host_key = paramiko.RSAKey.generate(2048)


class Server(paramiko.ServerInterface):
    def check_auth_password(self, username, password):
        return paramiko.AUTH_SUCCESSFUL if (username, password) == ("test", "test") else paramiko.AUTH_FAILED

    def get_allowed_auths(self, username):
        return "password"

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED


class Handle(paramiko.SFTPHandle):
    def stat(self):
        try:
            return paramiko.SFTPAttributes.from_stat(os.fstat(self.readfile.fileno()))
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)

    def chattr(self, attr):
        return paramiko.SFTP_OK


class Sftp(paramiko.SFTPServerInterface):
    def _p(self, path):
        return os.path.join(SFTP_ROOT, os.path.normpath("/" + path).lstrip("/\\"))

    def canonicalize(self, path):
        return "/" + os.path.normpath("/" + path).replace("\\", "/").lstrip("/")

    def list_folder(self, path):
        out = []
        try:
            for name in os.listdir(self._p(path)):
                a = paramiko.SFTPAttributes.from_stat(os.stat(os.path.join(self._p(path), name)))
                a.filename = name
                out.append(a)
            return out
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)

    def stat(self, path):
        try:
            return paramiko.SFTPAttributes.from_stat(os.stat(self._p(path)))
        except OSError as e:
            # Some servers answer "failure" instead of "no such file" for a missing file.
            if "/quirky-" in path:
                return paramiko.SFTP_FAILURE
            return paramiko.SFTPServer.convert_errno(e.errno)

    lstat = stat

    def open(self, path, flags, attr):
        p = self._p(path)
        try:
            fd = os.open(p, flags | getattr(os, "O_BINARY", 0), 0o666)
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)
        if flags & os.O_WRONLY:
            mode = "ab" if flags & os.O_APPEND else "wb"
        elif flags & os.O_RDWR:
            mode = "a+b" if flags & os.O_APPEND else "r+b"
        else:
            mode = "rb"
        f = os.fdopen(fd, mode)
        h = Handle(flags)
        h.filename, h.readfile, h.writefile = p, f, f
        return h

    def remove(self, path):
        try:
            os.remove(self._p(path))
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)
        return paramiko.SFTP_OK

    def rename(self, old, new):
        try:
            os.rename(self._p(old), self._p(new))
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)
        return paramiko.SFTP_OK

    posix_rename = rename

    def mkdir(self, path, attr):
        try:
            os.mkdir(self._p(path))
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)
        return paramiko.SFTP_OK

    def rmdir(self, path):
        try:
            os.rmdir(self._p(path))
        except OSError as e:
            return paramiko.SFTPServer.convert_errno(e.errno)
        return paramiko.SFTP_OK

    def chattr(self, path, attr):
        return paramiko.SFTP_OK


def serve_sftp(conn):
    t = paramiko.Transport(conn)
    t.add_server_key(host_key)
    t.set_subsystem_handler("sftp", paramiko.SFTPServer, Sftp)
    t.start_server(server=Server())


sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
sock.bind(("127.0.0.1", 2222))
sock.listen(50)
print("servers ready", flush=True)
while True:
    c, _ = sock.accept()
    threading.Thread(target=serve_sftp, args=(c,), daemon=True).start()
