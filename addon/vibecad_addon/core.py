"""The worker's commands, run on the documents open in FreeCAD's own window.

`worker/vibecad_worker.py` is what the VibeCAD window runs in a headless FreeCAD. Here the same
module is imported into FreeCAD's GUI, and a `GuiWorker` per document runs its commands on
that document: the agent's edits are steps of FreeCAD's own undo, its states and trials keep
the same timeline, and what it changes shows in FreeCAD's 3D view as it happens.

Every command runs on Qt's main thread, the only one allowed to touch a document in the GUI.
"""
import importlib.util
import os
import sys

import FreeCAD
import FreeCADGui as Gui

HERE = os.path.dirname(os.path.realpath(__file__))


def _worker_path():
    """The worker beside this package (a copied install), else the repository's (a linked one)."""
    for p in (os.path.join(HERE, "vibecad_worker.py"),
              os.path.join(os.path.dirname(os.path.dirname(HERE)), "worker", "vibecad_worker.py")):
        if os.path.isfile(p):
            return p
    raise ImportError("vibecad_worker.py is neither beside %s nor in the repository's worker folder" % HERE)


def _load_worker():
    if "vibecad_worker" in sys.modules:
        return sys.modules["vibecad_worker"]
    spec = importlib.util.spec_from_file_location("vibecad_worker", _worker_path())
    module = importlib.util.module_from_spec(spec)
    sys.modules["vibecad_worker"] = module
    # The worker serves the window's socket when these are set (a FreeCAD started from the
    # window's worker inherits them); imported here it must only be a library.
    saved = {k: os.environ.pop(k) for k in ("VIBECAD_ADDR", "VIBECAD_ROLE") if k in os.environ}
    try:
        spec.loader.exec_module(module)
    finally:
        os.environ.update(saved)
    return module


W = _load_worker()
# A script past its time limit is stopped by sys.monitoring at its own lines only. The worker
# also raises into its thread from outside, which in the GUI is FreeCAD's main thread, running
# observers, view providers and Qt slots of other code while the script recomputes.
W.ASYNC_STOP = False

# The worker that is running a command, by document: its visibility goes into the command's
# own transaction (see `_commit`).
_running = {}
_commit_transaction = W.commit_transaction


def _commit(doc):
    """The worker's commit_transaction, which in the GUI first shows and hides what the step
    decides (a new tip, the sketch under it), so FreeCAD's own undo puts that back too."""
    w = _running.get(doc.Name)
    if w is not None:
        w._sync_visibility(w._before)
        w._before = w._decided()
    _commit_transaction(doc)


W.commit_transaction = _commit


class GuiWorker(W.Worker):
    """The worker's commands on one document of the GUI.

    Visibility is FreeCAD's own (the objects'), not the window's copy of it: what the commands
    decide to show or hide (a new tip shown, the sketch under a feature hidden) is set inside
    the command's transaction, as FreeCAD's own commands do, so undo shows them again."""

    def __init__(self, doc):
        super().__init__()
        self.doc = doc
        self.path = doc.FileName or None
        self._before = {}
        self._record("open")

    def _visible(self, o):
        if o.Name in self.vis_changes:
            return self.vis_changes[o.Name]
        return bool(getattr(o, "Visibility", True))

    def _decided(self):
        """{name: visibility the document's structure decides} for the objects it decides."""
        out = {}
        for o in self.doc.Objects:
            try:
                d = W._model_visible(self, o)
            except Exception:
                d = None
            out[o.Name] = d
        return out

    def run(self, cmd, req):
        """Run one command (`cmd_<cmd>`) and return its reply, a dict. Visibility follows the
        document's structure where the command changed it, then what the command set."""
        handler = getattr(self, "cmd_" + cmd, None)
        if handler is None:
            raise ValueError("unknown command: %s" % cmd)
        # The name is kept: a script may close the document, and a closed document's object
        # answers nothing, its name included.
        name = self.doc.Name
        if name in _running:
            # A script or a dialog of the running command let Qt's events in, and with them
            # another command (the marking menu's, or the agent's).
            raise RuntimeError("busy with another command on %s; try again when it is done" % self.doc.Label)
        if self.doc.FileName:
            self.path = self.doc.FileName
        # Edits made in FreeCAD since the last command are a state of their own.
        self._record("edit in FreeCAD")
        self._before = self._decided()
        _running[name] = self
        try:
            result = handler(req)
        except ReferenceError:
            if self.closed():
                raise RuntimeError("the command closed %s; open it again with open_document" % name) from None
            raise
        finally:
            _running.pop(name, None)
        if self.closed():
            return result[0] if isinstance(result, tuple) else result
        if isinstance(result, tuple):
            result = result[0]
        # What a command shows or hides after its step (a few do), and undo or redo.
        self._sync_visibility(self._before)
        return result

    def closed(self):
        """Whether this worker's document is no longer open (closed, or closed and opened again
        as another document of the same name)."""
        return all(d is not self.doc for d in FreeCAD.listDocuments().values())

    def _sync_visibility(self, before):
        """Show or hide what the document's structure decides differently from `before`, then
        what the command set itself."""
        doc = self.doc
        for name, d in self._decided().items():
            if d is not None and (name not in before or before[name] != d):
                o = doc.getObject(name)
                if o is not None and bool(o.Visibility) != d:
                    o.Visibility = d
        for name, shown in self.vis_changes.items():
            o = doc.getObject(name)
            if o is not None and bool(o.Visibility) != shown:
                o.Visibility = shown
        self.vis_changes.clear()
        self.gui.clear()

    def cmd_save_as(self, req):
        # In the GUI the document saves its own GuiDocument.xml. Saved from Python it stays
        # marked modified in the GUI, which then asks to save it again on close.
        self.doc.saveAs(req["path"])
        gui_doc = Gui.getDocument(self.doc.Name)
        if gui_doc is not None:
            gui_doc.Modified = False
        self.path = req["path"]
        self.edited = False
        return {"path": req["path"]}

    def cmd_attach(self, req):
        """The document, for a VibeCAD view in a tab of this FreeCAD (see viewer.py)."""
        return {"name": self.doc.Name, "label": self.doc.Label, "path": self.doc.FileName or None}

    # Colours and finishes are the view's own, as FreeCAD draws them now: the headless worker
    # reads them from GuiDocument.xml, which here is only what was last saved.

    def _appearance(self, o):
        """The materials FreeCAD's view draws `o` with: one per face, or one for all; a link
        that does not override its object's shows the object's."""
        vo = getattr(o, "ViewObject", None)
        if vo is None:
            return []
        if o.TypeId in W.LINK_TYPES:
            if getattr(vo, "OverrideMaterial", False) and getattr(vo, "ShapeMaterial", None) is not None:
                return [vo.ShapeMaterial]
            linked = o.getLinkedObject(True)
            return self._appearance(linked) if linked is not None and linked is not o else []
        try:
            return list(getattr(vo, "ShapeAppearance", None) or [])
        except Exception:
            return []

    def _face_colors(self, o, n):
        materials = [] if o.isDerivedFrom("Sketcher::SketchObject") else self._appearance(o)
        if not materials:
            return super()._face_colors(o, n)
        colors = [tuple(round(c, 4) for c in m.DiffuseColor[:3]) + (round(1.0 - m.Transparency, 4),) for m in materials]
        if len(colors) == n and n <= W.MAX_FACE_COLORS:
            return colors
        return [colors[0]] * max(n, 1)

    def _finish(self, o):
        materials = self._appearance(o)
        if not materials:
            return None
        m = materials[0]
        return W.material_finish(tuple(m.SpecularColor[:3]), m.Shininess)

    def cmd_open(self, req):
        raise ValueError("open documents through FreeCAD (see `open_document`)")

    def cmd_new(self, req):
        raise ValueError("make documents through FreeCAD")


_workers = {}


def gui_document(name):
    """The GUI side of the open document `name`, or None while it has none: a document opened
    from Python gets it a moment after FreeCAD lists the document, and Gui.getDocument raises
    until then."""
    try:
        return Gui.getDocument(name)
    except Exception:
        return None


def worker(doc=None):
    """The GuiWorker of `doc`, the active document by default; one per document, kept while it
    is open (its states are the document's timeline)."""
    doc = doc or FreeCAD.ActiveDocument
    if doc is None:
        raise RuntimeError("no document is open")
    w = _workers.get(doc.Name)
    if w is None or w.doc is not doc:
        w = _workers[doc.Name] = GuiWorker(doc)
    return w


def run(cmd, req=None, doc=None):
    """One worker command on `doc` (the active document by default): its reply, a dict."""
    return worker(doc).run(cmd, dict(req or {}))


def error_text(e):
    return W.error_text(e)


class _Documents:
    """Gives a document its worker once it is open, so its first state ("s0") is the document
    as opened, and drops a closed document's worker, and with it its states."""

    def slotCreatedDocument(self, doc):
        self._later(doc.Name)

    def slotFinishRestoreDocument(self, doc):
        self._later(doc.Name)

    def slotDeletedDocument(self, doc):
        _workers.pop(doc.Name, None)

    @staticmethod
    def _later(name):
        from PySide6 import QtCore

        def make():
            doc = FreeCAD.listDocuments().get(name)
            if doc is not None and not doc.Restoring:
                try:
                    worker(doc)
                except Exception as e:
                    FreeCAD.Console.PrintWarning("VibeCAD: no timeline for %s: %s\n" % (name, error_text(e)))

        QtCore.QTimer.singleShot(0, make)


_observer = None


def start():
    global _observer
    if _observer is None:
        _observer = _Documents()
        FreeCAD.addDocumentObserver(_observer)
        for name in FreeCAD.listDocuments():
            _Documents._later(name)


def selection():
    """The first thing picked in the 3D view or the tree: (object, sub-element name or "")."""
    for s in Gui.Selection.getSelectionEx():
        subs = s.SubElementNames
        return s.Object, (subs[0] if subs else "")
    return None, ""
