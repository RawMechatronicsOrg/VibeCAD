"""VibeCAD's 3D view in a tab of FreeCAD's window, showing the document open here, live.

`vibecad --attach` is the VibeCAD window with nothing but its 3D view, and no FreeCAD of its
own. FreeCAD starts it with a random token in VIBECAD_TOKEN and reads the first line it
prints: the address it listens on, {"addr"}. FreeCAD connects, greets with the token as the
headless worker does, and serves the view's requests with the document's GuiWorker (see
core.py), on Qt's main thread: the tree, the scene and what picking reads. The view only reads;
the document is edited in FreeCAD, and after each edit FreeCAD tells the view
{"event": "changed"}, and it asks for the scene again (shapes it already has come from the
worker's mesh cache).

The view's window never shows: it sends its frames, {"frame": true, "width", "height"} and RGBA
pixels, and a widget in an MDI tab draws them and sends back its mouse, keys and size,
{"event": "input", "events": [...]}. A window of the other process inside FreeCAD's
(createWindowContainer) would join the two processes' input queues, and then a moment's wait in
either could freeze both.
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

# Qt's keys by egui's names for them (egui::Key::from_name); letters and digits are added below.
_KEYS = {
    "Escape": "Escape", "Return": "Enter", "Enter": "Enter", "Tab": "Tab", "Backspace": "Backspace",
    "Insert": "Insert", "Delete": "Delete", "Home": "Home", "End": "End", "PageUp": "PageUp",
    "PageDown": "PageDown", "Space": "Space", "Left": "ArrowLeft", "Right": "ArrowRight", "Up": "ArrowUp",
    "Down": "ArrowDown", "Minus": "Minus", "Plus": "Plus", "Equal": "Equals", "Period": "Period",
    "Comma": "Comma", "Slash": "Slash", "Backslash": "Backslash", "Semicolon": "Semicolon",
}
_KEYS.update({c: c for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"})
_KEYS.update({"F%d" % i: "F%d" % i for i in range(1, 21)})
_KEYS = {getattr(QtCore.Qt.Key, "Key_" + q).value: e for q, e in _KEYS.items()}
_BUTTONS = {QtCore.Qt.MouseButton.LeftButton: 0, QtCore.Qt.MouseButton.RightButton: 1,
            QtCore.Qt.MouseButton.MiddleButton: 2}

_views = {}  # document name -> View


def executable():
    """vibecad.exe: VIBECAD_EXE (for one FreeCAD run), the "Executable" setting, the build in
    the repository the addon is linked from, else one on PATH; None when there is none."""
    exe = "vibecad.exe" if sys.platform == "win32" else "vibecad"
    for p in (os.environ.get("VIBECAD_EXE", ""),
              FreeCAD.ParamGet(PARAMS).GetString("Executable", ""),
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


def _mods(event):
    m = event.modifiers()
    return ((1 if m & QtCore.Qt.KeyboardModifier.AltModifier else 0)
            | (2 if m & QtCore.Qt.KeyboardModifier.ControlModifier else 0)
            | (4 if m & QtCore.Qt.KeyboardModifier.ShiftModifier else 0))


class _Canvas(QtWidgets.QWidget):
    """The tab: draws the view's last frame and sends it this widget's input and size."""

    def __init__(self, view):
        super().__init__()
        self.view = view
        self.image = None
        self.pixels = None  # the bytes `image` reads
        self.queued = []
        self.setFocusPolicy(QtCore.Qt.FocusPolicy.StrongFocus)
        self.setMouseTracking(True)
        self.setAttribute(QtCore.Qt.WidgetAttribute.WA_OpaquePaintEvent, True)
        self.setMinimumSize(64, 64)

    def show_frame(self, header, payload):
        w, h = int(header["width"]), int(header["height"])
        if len(payload) != w * h * 4:
            return
        self.pixels = payload
        self.image = QtGui.QImage(payload, w, h, w * 4, QtGui.QImage.Format.Format_RGBA8888)
        self.image.setDevicePixelRatio(self.devicePixelRatioF())
        self.update()

    def paintEvent(self, event):
        p = QtGui.QPainter(self)
        if self.image is None:
            p.fillRect(self.rect(), QtGui.QColor(204, 191, 168))
            return
        # While the view catches up with a new size, the rest is the colour of its bottom.
        p.fillRect(self.rect(), self.image.pixelColor(0, self.image.height() - 1))
        p.drawImage(0, 0, self.image)

    # Input goes in batches, one per turn of Qt's event loop.
    def _send(self, **e):
        if not self.queued:
            QtCore.QTimer.singleShot(0, self._flush)
        self.queued.append(e)

    def _flush(self):
        events, self.queued = self.queued, []
        if events:
            self.view.send_input(events)

    def _pointer(self, t, event, **more):
        pos = event.position()
        self._send(t=t, x=pos.x(), y=pos.y(), mods=_mods(event), **more)

    def resizeEvent(self, event):
        scale = self.devicePixelRatioF()
        self._send(t="resize", w=round(self.width() * scale), h=round(self.height() * scale), scale=scale)

    def mouseMoveEvent(self, event):
        self._pointer("move", event)

    def mousePressEvent(self, event):
        if event.button() in _BUTTONS:
            self._pointer("button", event, b=_BUTTONS[event.button()], down=True)

    def mouseReleaseEvent(self, event):
        if event.button() in _BUTTONS:
            self._pointer("button", event, b=_BUTTONS[event.button()], down=False)

    def mouseDoubleClickEvent(self, event):
        self.mousePressEvent(event)

    def wheelEvent(self, event):
        d = event.angleDelta()
        self._pointer("wheel", event, dx=d.x() / 120.0, dy=d.y() / 120.0)
        event.accept()

    def leaveEvent(self, event):
        self._send(t="leave")

    def focusInEvent(self, event):
        self._send(t="focus", on=True)

    def focusOutEvent(self, event):
        self._send(t="focus", on=False)

    def focusNextPrevChild(self, forward):
        return False  # Tab is the view's

    def _key(self, event, down):
        key = _KEYS.get(event.key())
        if key is not None:
            self._send(t="key", key=key, down=down, repeat=event.isAutoRepeat(), mods=_mods(event))
        if down and event.text() and event.text().isprintable():
            self._send(t="text", s=event.text())

    def keyPressEvent(self, event):
        self._key(event, True)

    def keyReleaseEvent(self, event):
        self._key(event, False)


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
    framed = QtCore.Signal()           # a frame is in `frame`

    def __init__(self, doc, exe):
        super().__init__()
        self.doc = doc
        self.name = doc.Name
        self.token = secrets.token_hex(16)
        self.conn = None
        self.sub = None
        self.canvas = None
        self.frame = None  # the last frame the view sent and the canvas has not drawn yet
        self.closed = False
        self.log = collections.deque(maxlen=LOG_LINES)
        self.settle = QtCore.QTimer(self)
        self.settle.setSingleShot(True)
        self.settle.setInterval(SETTLE_MS)
        self.settle.timeout.connect(self._notify)
        self.announced.connect(self._on_announced)
        self.arrived.connect(self._drain)
        self.framed.connect(self._draw)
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
            self._embed()
        except Exception as e:
            FreeCAD.Console.PrintError("VibeCAD view: %s\n" % core.error_text(e))
            self.close()
            return
        FreeCAD.addDocumentObserver(self.app_observer)
        Gui.addDocumentObserver(self.gui_observer)

    def _embed(self):
        self.canvas = _Canvas(self)
        mdi = Gui.getMainWindow().findChild(QtWidgets.QMdiArea)
        self.sub = mdi.addSubWindow(self.canvas)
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
                header, payload = W.recv_frame(conn.sock)
            except (EOFError, OSError, ValueError):
                conn.inbox.put(None)
                self.arrived.emit()
                return
            if header.get("frame"):
                # Only the newest frame matters; one the canvas had no time for is dropped.
                self.frame = (header, payload)
                self.framed.emit()
                continue
            conn.inbox.put(header)
            self.arrived.emit()

    def _draw(self):
        frame, self.frame = self.frame, None
        if frame is not None and self.canvas is not None and not self.closed:
            self.canvas.show_frame(*frame)

    def send_input(self, events):
        if self.closed or self.conn is None:
            return
        try:
            self.conn.send({"event": "input", "events": events})
        except OSError:
            self.close()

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
        self.canvas = None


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
