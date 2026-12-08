"""VibeCAD's 3D view in a tab of FreeCAD's window, showing the document open here, live.

`vibecad --attach` is the VibeCAD window with nothing but its 3D view, and no FreeCAD of its
own. FreeCAD starts it with a random token in VIBECAD_TOKEN and reads the first line it
prints: the address it listens on and its window, {"addr", "window"}. FreeCAD connects, greets
with the token as the headless worker does, and serves the view's requests with the document's
GuiWorker (see core.py), on Qt's main thread: the tree, the scene and what picking reads. The
view only reads; the document is edited in FreeCAD, and after each edit FreeCAD tells the view
{"event": "changed"}, and it asks for the scene again (shapes it already has come from the
worker's mesh cache). The window is taken into an MDI tab with createWindowContainer.
"""
import collections
import json
import os
import queue
import secrets
import shutil
import socket
import subprocess
import sys
import threading

import FreeCAD
import FreeCADGui as Gui
from PySide6 import QtCore, QtGui, QtWidgets

from . import core

W = core.W
HERE = os.path.dirname(os.path.realpath(__file__))
PARAMS = "User parameter:BaseApp/Preferences/Mod/VibeCAD"
# What the view may ask: it shows the document; FreeCAD edits it.
READS = frozenset({"attach", "tree", "scene", "props", "sketch", "edges", "face"})
# Edits come in bursts (a recompute changes every feature); the view hears of them once.
SETTLE_MS = 250
ANNOUNCE_SECONDS = 60
LOG_LINES = 40

_views = {}  # document name -> View


def executable():
    """vibecad.exe: the "Executable" setting, VIBECAD_EXE, the build in the repository the
    addon is linked from, else one on PATH; None when there is none."""
    exe = "vibecad.exe" if sys.platform == "win32" else "vibecad"
    for p in (FreeCAD.ParamGet(PARAMS).GetString("Executable", ""),
              os.environ.get("VIBECAD_EXE", ""),
              os.path.join(os.path.dirname(os.path.dirname(HERE)), "target", "release", exe)):
        if p and os.path.isfile(p):
            return p
    return shutil.which("vibecad")


class _Conn:
    """The worker's Conn (see vibecad_worker.py) for a socket a reader thread reads: requests
    come through `inbox`, None once the view is gone."""

    def __init__(self, sock):
        self.sock = sock
        self.pending = collections.deque()
        self.inbox = queue.SimpleQueue()
        self.gone = False

    def send(self, header, payload=b""):
        W.send_frame(self.sock, header, payload)

    def poll(self):
        """Move what arrived into `pending`; False once the view is gone."""
        while True:
            try:
                item = self.inbox.get_nowait()
            except queue.Empty:
                return not self.gone
            if item is None:
                self.gone = True
            else:
                self.pending.append(item)


class _AppObserver:
    def __init__(self, view):
        self.view = view

    def _mine(self, doc):
        return doc is self.view.doc

    def slotRecomputedDocument(self, doc):
        if self._mine(doc):
            self.view.changed()

    def slotChangedObject(self, obj, prop):
        if self._mine(obj.Document):
            self.view.changed()

    def slotDeletedObject(self, obj):
        if self._mine(obj.Document):
            self.view.changed()

    def slotUndoDocument(self, doc):
        if self._mine(doc):
            self.view.changed()

    def slotRedoDocument(self, doc):
        if self._mine(doc):
            self.view.changed()

    def slotRelabelDocument(self, doc):
        if self._mine(doc):
            self.view.relabel()

    def slotDeletedDocument(self, doc):
        if self._mine(doc):
            # The document is going; the view goes before it.
            QtCore.QTimer.singleShot(0, self.view.close)


class _GuiObserver:
    """Colours, visibility and the like are properties of the view providers."""

    def __init__(self, view):
        self.view = view

    def slotChangedObject(self, vp, prop):
        obj = getattr(vp, "Object", None)
        if obj is not None and obj.Document is self.view.doc:
            self.view.changed()


class _CloseWatch(QtCore.QObject):
    def __init__(self, view):
        super().__init__()
        self.view = view

    def eventFilter(self, obj, event):
        if event.type() == QtCore.QEvent.Type.Close:
            self.view.close()
        return False


class View(QtCore.QObject):
    """One VibeCAD view of one document, in its own tab."""

    announced = QtCore.Signal(object)  # the first line's dict, or the error text
    arrived = QtCore.Signal()          # a request (or the end) is in the inbox

    def __init__(self, doc, exe):
        super().__init__()
        self.doc = doc
        self.name = doc.Name
        self.token = secrets.token_hex(16)
        self.conn = None
        self.sub = None
        self.closed = False
        self.log = collections.deque(maxlen=LOG_LINES)
        self.settle = QtCore.QTimer(self)
        self.settle.setSingleShot(True)
        self.settle.setInterval(SETTLE_MS)
        self.settle.timeout.connect(self._notify)
        self.announced.connect(self._on_announced)
        self.arrived.connect(self._drain)
        self.app_observer, self.gui_observer = _AppObserver(self), _GuiObserver(self)
        env = dict(os.environ, VIBECAD_TOKEN=self.token)
        env.pop("VIBECAD_ADDR", None)
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        self.proc = subprocess.Popen([exe, "--attach"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, creationflags=flags)
        threading.Thread(target=self._read_announcement, name="vibecad-view-start", daemon=True).start()
        threading.Thread(target=self._read_log, name="vibecad-view-log", daemon=True).start()

    # ---- start ---------------------------------------------------------------------------

    def _read_announcement(self):
        timer = threading.Timer(ANNOUNCE_SECONDS, self.proc.kill)
        timer.start()
        try:
            line = self.proc.stdout.readline()
        finally:
            timer.cancel()
        try:
            info = json.loads(line)
            if not isinstance(info, dict) or "addr" not in info:
                raise ValueError(line)
        except ValueError:
            info = "VibeCAD did not start (exit code %s): %s" % (self.proc.poll(), " / ".join(self.log) or "no output")
        self.announced.emit(info)

    def _read_log(self):
        for raw in self.proc.stderr:
            line = raw.decode("utf-8", "replace").strip()
            if line:
                self.log.append(line)

    def _on_announced(self, info):
        if self.closed:
            return
        if isinstance(info, str):
            FreeCAD.Console.PrintError("VibeCAD view: %s\n" % info)
            self.close()
            return
        try:
            host, port = info["addr"].rsplit(":", 1)
            sock = socket.create_connection((host, int(port)), timeout=10)
            sock.settimeout(None)
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self.conn = _Conn(sock)
            self.conn.send({"id": 0, "ok": True, "hello": True, "token": self.token,
                            "freecad": ".".join(FreeCAD.Version()[:3]), "python": sys.version.split()[0]})
            threading.Thread(target=self._read_requests, name="vibecad-view-requests", daemon=True).start()
            self._embed(info.get("window"))
        except Exception as e:
            FreeCAD.Console.PrintError("VibeCAD view: %s\n" % core.error_text(e))
            self.close()
            return
        FreeCAD.addDocumentObserver(self.app_observer)
        Gui.addDocumentObserver(self.gui_observer)

    def _embed(self, window):
        if not window:
            raise RuntimeError("VibeCAD gave no window to put in a tab")
        foreign = QtGui.QWindow.fromWinId(int(window))
        container = QtWidgets.QWidget.createWindowContainer(foreign)
        container.setFocusPolicy(QtCore.Qt.FocusPolicy.StrongFocus)
        mdi = Gui.getMainWindow().findChild(QtWidgets.QMdiArea)
        self.sub = mdi.addSubWindow(container)
        self.sub.setAttribute(QtCore.Qt.WidgetAttribute.WA_DeleteOnClose, True)
        self.watch = _CloseWatch(self)
        self.sub.installEventFilter(self.watch)
        self.relabel()
        self.sub.showMaximized()
        mdi.setActiveSubWindow(self.sub)

    def relabel(self):
        if self.sub is not None and not self.closed:
            self.sub.setWindowTitle("VibeCAD : %s" % self.doc.Label)

    # ---- requests ------------------------------------------------------------------------

    def _read_requests(self):
        conn = self.conn
        while True:
            try:
                header, _ = W.recv_frame(conn.sock)
            except (EOFError, OSError, ValueError):
                conn.inbox.put(None)
                self.arrived.emit()
                return
            conn.inbox.put(header)
            self.arrived.emit()

    def _drain(self):
        if self.closed or self.conn is None:
            return
        if self.name in core._running:
            # A command of the agent or the marking menu let Qt's events in; answer after it.
            QtCore.QTimer.singleShot(100, self._drain)
            return
        alive = self.conn.poll()
        while self.conn.pending and not self.closed:
            self._answer(self.conn.pending.popleft())
        if not alive:
            self.close()

    def _answer(self, req):
        cmd = req.get("cmd")
        if cmd not in READS:
            self.conn.send({"id": req.get("id"), "ok": False,
                            "error": "this view only shows the document; edit it in FreeCAD"})
            return
        if all(d is not self.doc for d in FreeCAD.listDocuments().values()):
            self.close()
            return
        w = core.worker(self.doc)
        w.conn = self.conn
        core._running[self.name] = w
        try:
            self.conn.send(*w.answer(req))
        except OSError:
            self.conn.gone = True
        finally:
            core._running.pop(self.name, None)
            w.conn = None

    # ---- changes -------------------------------------------------------------------------

    def changed(self):
        if not self.closed and self.conn is not None:
            self.settle.start()

    def _notify(self):
        if self.closed:
            return
        if self.name in core._running:
            self.settle.start()  # tell when the command is done
            return
        try:
            self.conn.send({"event": "changed"})
        except OSError:
            self.close()

    # ---- end -----------------------------------------------------------------------------

    def close(self):
        if self.closed:
            return
        self.closed = True
        _views.pop(self.name, None)
        self.settle.stop()
        for remove, obs in ((FreeCAD.removeDocumentObserver, self.app_observer),
                            (Gui.removeDocumentObserver, self.gui_observer)):
            try:
                remove(obs)
            except Exception:
                pass
        # The window goes first: a foreign window left in a closing tab would come back as a
        # window of its own.
        try:
            self.proc.kill()
            self.proc.wait(5)
        except Exception:
            pass
        if self.conn is not None:
            try:
                self.conn.sock.close()
            except OSError:
                pass
        sub, self.sub = self.sub, None
        if sub is not None:
            sub.removeEventFilter(self.watch)
            sub.close()


def open_view(doc=None):
    """The VibeCAD view of `doc` (the active document by default) in its tab, started if it
    is not open yet."""
    doc = doc or FreeCAD.ActiveDocument
    if doc is None:
        raise RuntimeError("no document is open")
    view = _views.get(doc.Name)
    if view is not None and view.doc is doc and not view.closed:
        if view.sub is not None:
            view.sub.mdiArea().setActiveSubWindow(view.sub)
        return view
    exe = executable()
    if exe is None:
        raise RuntimeError("vibecad.exe not found: build VibeCAD, or set its path in the parameter "
                           "BaseApp/Preferences/Mod/VibeCAD/Executable")
    view = _views[doc.Name] = View(doc, exe)
    return view


def close_all():
    for view in list(_views.values()):
        view.close()


class _OpenView:
    def GetResources(self):
        return {"MenuText": "VibeCAD view",
                "ToolTip": "Show the active document in VibeCAD's 3D view, in a tab, following its edits"}

    def Activated(self):
        try:
            open_view()
        except Exception as e:
            FreeCAD.Console.PrintError("VibeCAD view: %s\n" % core.error_text(e))

    def IsActive(self):
        return FreeCAD.ActiveDocument is not None


def start():
    Gui.addCommand("VibeCAD_View", _OpenView())
    QtWidgets.QApplication.instance().aboutToQuit.connect(close_all)
