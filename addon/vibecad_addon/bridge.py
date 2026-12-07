"""How `vibecad --mcp` reaches FreeCAD: the VibeCAD window's agent bridge (`src/agent.rs`),
served from FreeCAD's GUI.

FreeCAD writes `agent.json` (the port, a random token and its pid) where the window writes it,
so the MCP server finds FreeCAD as it finds the window, and takes each tool call as one line of
JSON over localhost:

    request   {"token": "...", "tool": "slice", "args": {...}}
    reply     {"ok": true, "text": "...", "images": [{"mime": "image/png", "data": base64}]}

Calls run one at a time on Qt's main thread, in the order they came.
"""
import base64
import collections
import json
import os
import secrets
import sys
import time

import FreeCAD
from PySide6 import QtCore, QtNetwork

from . import pictures, tools

MAX_REQUEST = 4 << 20
# A call waits this long for FreeCAD to be done opening, recomputing or with a modal dialog.
BUSY_SECONDS = 60
# A connection that has not sent its whole request after this long is closed.
READ_SECONDS = 30


def discovery_file():
    if os.name == "nt":
        base = os.path.join(os.environ.get("LOCALAPPDATA") or os.path.expanduser(r"~\AppData\Local"), "VibeCAD")
    elif sys.platform == "darwin":
        base = os.path.expanduser("~/Library/Application Support/VibeCAD")
    else:
        base = os.path.join(os.environ.get("XDG_RUNTIME_DIR") or os.path.expanduser("~/.cache"), "vibecad")
    return os.path.join(base, "agent.json")


def _write_private(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = "%s.%d.tmp" % (path, os.getpid())
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(data)
    os.replace(tmp, path)


class Bridge(QtCore.QObject):
    """Listens for the MCP server. `feed` (see panel.py) hears of every call: `started(entry)`
    and `finished(entry, note)`; its `take_note()` gives the person's note, sent with the next
    result. `paused` refuses calls."""

    def __init__(self, feed=None, parent=None):
        super().__init__(parent)
        self.feed = feed
        self.paused = False
        self.document = None  # the name of the document the agent works on (tools.agent_document)
        self.token = secrets.token_hex(16)
        self.file = discovery_file()
        self.server = QtNetwork.QTcpServer(self)
        self.server.newConnection.connect(self._accept)
        self.queue = collections.deque()
        self.busy = False
        self.error = None
        if not self.server.listen(QtNetwork.QHostAddress(QtNetwork.QHostAddress.SpecialAddress.LocalHost), 0):
            self.error = "cannot listen for the agent: %s" % self.server.errorString()
            return
        self.port = self.server.serverPort()
        _write_private(self.file, json.dumps({"port": self.port, "token": self.token, "pid": os.getpid()}).encode())

    def close(self):
        """Stop listening and take agent.json away, unless another window has taken it over."""
        self.server.close()
        try:
            with open(self.file, encoding="utf-8") as f:
                mine = self.token in f.read()
            if mine:
                os.remove(self.file)
        except OSError:
            pass

    def _accept(self):
        while self.server.hasPendingConnections():
            sock = self.server.nextPendingConnection()
            sock.setProperty("vibecad_buf", b"")
            sock.readyRead.connect(lambda s=sock: self._read(s))
            sock.disconnected.connect(sock.deleteLater)
            QtCore.QTimer.singleShot(READ_SECONDS * 1000, sock, lambda s=sock: self._too_slow(s))

    @staticmethod
    def _too_slow(sock):
        try:
            if not sock.property("vibecad_read"):
                sock.abort()
        except RuntimeError:  # deleted already
            pass

    def _read(self, sock):
        buf = bytes(sock.property("vibecad_buf") or b"") + bytes(sock.readAll().data())
        if b"\n" not in buf:
            if len(buf) > MAX_REQUEST:
                sock.abort()
            else:
                sock.setProperty("vibecad_buf", buf)
            return
        sock.readyRead.disconnect()
        sock.setProperty("vibecad_read", True)
        line = buf.split(b"\n", 1)[0]
        try:
            req = json.loads(line)
        except Exception:  # not JSON, or nested too deep for Python
            return self._reply(sock, tools.Result("request is not JSON", error=True))
        if not isinstance(req, dict) or not secrets.compare_digest(str(req.get("token") or ""), self.token):
            return self._reply(sock, tools.Result("wrong token: agent.json belongs to another VibeCAD window", error=True))
        self.queue.append((sock, str(req.get("tool") or ""), req.get("args"), time.time()))
        if not self.busy:
            # Later, so the feed shows the call running before FreeCAD is busy with it.
            QtCore.QTimer.singleShot(20, self._next)

    def _next(self):
        if self.busy or not self.queue:
            return
        sock, tool, args, came = self.queue[0]
        waiting = tools.busy()
        if waiting and time.time() - came < BUSY_SECONDS:
            QtCore.QTimer.singleShot(100, self._next)
            return
        self.queue.popleft()
        self.busy = True
        entry = {"tool": tool, "args": args, "started": time.time(), "status": "running"}
        try:
            if self.feed is not None:
                self.feed.started(entry)
                QtCore.QCoreApplication.processEvents(QtCore.QEventLoop.ProcessEventsFlag.ExcludeUserInputEvents
                                                      | QtCore.QEventLoop.ProcessEventsFlag.ExcludeSocketNotifiers)
            refused = self.paused  # tools.call refuses every call while paused
            if waiting:
                result = tools.Result("%s; nothing was done. Try again once it is done." % waiting, error=True)
            else:
                result = tools.call(self, tool, args)
            entry["status"] = "paused" if refused else "failed" if result.error else "done"
            note = self.take_note()
            if note:
                result.text += "\n\n[Note from the person watching in FreeCAD: %s]" % note
            entry.update(took=time.time() - entry["started"], text=result.text, images=result.images)
            if self.feed is not None:
                self.feed.finished(entry, note)
            self._reply(sock, result)
        except BaseException as e:  # the MCP server waits for a reply, whatever went wrong here
            FreeCAD.Console.PrintWarning("VibeCAD: the agent bridge failed on %s: %s\n" % (tool, e))
            self._reply(sock, tools.Result("VibeCAD's addon failed answering %s: %s" % (tool, e), error=True))
        finally:
            self.busy = False
            if self.queue:
                QtCore.QTimer.singleShot(0, self._next)

    def take_note(self):
        """The person's note for the agent, taken out of the feed's note field."""
        return self.feed.take_note().strip() if self.feed is not None else ""

    def _reply(self, sock, result):
        try:
            images = [{"mime": "image/png", "data": base64.b64encode(pictures.png(i)).decode("ascii")} for i in result.images]
            out = json.dumps({"ok": not result.error, "text": result.text, "images": images}).encode("utf-8")
        except Exception as e:  # a picture or a text that would not encode: the agent still gets an answer
            out = json.dumps({"ok": False, "text": "VibeCAD's addon could not send the reply: %s" % e, "images": []}).encode("utf-8")
        out += b"\n"
        try:
            if sock.state() == QtNetwork.QAbstractSocket.SocketState.ConnectedState:
                sock.write(out)
                sock.disconnectFromHost()
        except RuntimeError:  # the MCP server went away while the call waited or ran; Qt deleted its socket
            pass
