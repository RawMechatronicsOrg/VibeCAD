"""Scans in FreeCAD's 3D view: point clouds and scanned meshes, drawn from VibeCAD's scan cache.

A scan in a document is the worker's `App::FeaturePython` with a `ScanFile` and a Placement
(see `cmd_add_scan`); FreeCAD alone draws nothing for it. Here every scan gets a view provider
that runs `vibecad --scan-cache <file>` in the background (the VibeCAD program reads the file
with its fast readers and writes the same cache its window draws from), then maps the cache
and hands its points, colours, normals and triangles to Coin in a few array copies. The GUI
stays responsive while a file is read; a cached scan of millions of points shows in under a
second.

The cache (`src/cloud/mod.rs`): b"VIBESCAN", the length of a JSON header (u64 LE), the header,
then 20 bytes a point (position f32[3] around the header's `origin`, colour RGBA8, normal as two
octahedral snorm16), then the triangles of a mesh as u32[3]. A scan's `ScanMask` (see
`src/cloud/marks.rs`) names its deleted points, one bit each in that same order; they are left
out, and a mesh loses the triangles that touch one.

Also here: the command `VibeCAD_ImportScan`, which adds a scan as one undo step, as the window
does.
"""
import json
import mmap
import os
import re
import shutil
import time
import traceback

import numpy as np

import FreeCAD
import FreeCADGui as Gui

from . import core

W = core.W
DISPLAY_MODE = "Scan"
FILTER = "Scans (*.ply *.stl *.obj *.e57 *.xyz *.pts *.asc *.txt *.csv);;All files (*)"
# One point of the cache, as `cloud::Point`.
POINT = np.dtype([("pos", "<f4", 3), ("color", "<u4"), ("normal", "<u4")])
MASK_MAGIC = b"VIBEMASK"
# Points or triangles handed to Coin at a time (about 50 ms each); the GUI answers in between.
SLICE = 1 << 19
# Points of a cloud without colour are shaded as if lit from here, once, so their surface
# reads without lighting that would darken the half whose fitted normals face away.
SHADE_FROM = np.array([0.35, -0.45, 0.82], dtype=np.float32)

# (document, object, file) already reported missing: said once, not at every redraw.
_said_missing = set()
# (document, object) to fit the view to once drawn: scans just imported.
_fit_when_drawn = set()
_state = {}


def _log(text):
    FreeCAD.Console.PrintMessage("VibeCAD: %s\n" % text)


def _warn(text):
    FreeCAD.Console.PrintWarning("VibeCAD: %s\n" % text)


def _exe():
    """The vibecad program to read scans with (VIBECAD_EXE, else the repository's build), and
    the reason it cannot, or None. A build older than `--scan-cache` would open a window with
    the argument as a document, so the program is looked through for the option first (once per
    build)."""
    exe = os.environ.get("VIBECAD_EXE")
    if not exe:
        from . import panel
        exe = panel.vibecad_exe()
    if not os.path.isfile(exe):
        exe = shutil.which(exe) or exe
    if not os.path.isfile(exe):
        return exe, "no vibecad program at %s: build VibeCAD or set VIBECAD_EXE" % exe
    st = os.stat(exe)
    key = (exe, st.st_size, st.st_mtime_ns)
    known = _state.setdefault("exe_ok", {})
    if key not in known:
        with open(exe, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
            known[key] = m.find(b"--scan-cache") >= 0
    if not known[key]:
        return exe, "%s is a VibeCAD build without --scan-cache: build it again" % exe
    return exe, None


def _remote(path):
    return path.startswith(("\\\\", "//"))


def scan_file(o):
    """The scan's file: the path stored, else a file of that name beside the document (the path
    may have been stored on another computer). None when neither exists."""
    stored = getattr(o, W.SCAN_FILE, "") or ""
    # A path on another computer (\\host\share\...) is not opened: looking at it already makes
    # Windows log on to that computer with the person's credentials, for a file someone sent.
    if stored and not _remote(stored) and os.path.isfile(stored):
        return stored
    name = re.split(r"[\\/]", stored)[-1]
    docfile = o.Document.FileName
    if name and docfile:
        beside = os.path.join(os.path.dirname(os.path.abspath(docfile)), name)
        if os.path.isfile(beside):
            return beside
    return None


def _mask_file(o):
    if W.SCAN_MASK not in o.PropertiesList:
        return None
    p = getattr(o, W.SCAN_MASK, "") or ""
    # An empty file stands for no mask (see `cmd_scan_mask`).
    return p if p and os.path.isfile(p) and os.path.getsize(p) > 0 else None


def _stamp(p):
    if not p:
        return None
    st = os.stat(p)
    return (p, st.st_size, st.st_mtime_ns)


def oct_decode(e):
    """Unit normals from their octahedral encoding (two snorm16), as `cloud::oct_decode`."""
    x = (e & 0xFFFF).astype(np.uint16).view(np.int16).astype(np.float32) / 32767.0
    y = (e >> 16).astype(np.uint16).view(np.int16).astype(np.float32) / 32767.0
    z = 1.0 - np.abs(x) - np.abs(y)
    t = np.maximum(-z, 0.0)
    x = x - np.copysign(t, x)
    y = y - np.copysign(t, y)
    n = np.stack([x, y, z], 1)
    n /= np.maximum(np.linalg.norm(n, axis=1), 1e-20)[:, None]
    return n


def _deleted(o, n, version, fingerprint):
    """The scan's deleted points as a bool per point, or None when none are deleted or its mask
    was written for another reading of the file."""
    path = _mask_file(o)
    if path is None:
        return None
    with open(path, "rb") as f:
        data = f.read()
    ok = len(data) >= 28 + 4 * ((n + 31) // 32) and data[:8] == MASK_MAGIC
    if ok:
        ok = (int.from_bytes(data[8:12], "little") == version and int.from_bytes(data[12:20], "little") == n
              and int.from_bytes(data[20:28], "little") == fingerprint)
    if not ok:
        _warn("%s: its deleted points were saved for another version of its file: all are shown" % o.Label)
        return None
    words = np.frombuffer(data, dtype="<u4", count=(n + 31) // 32, offset=28)
    deleted = np.unpackbits(words.view(np.uint8), bitorder="little")[:n].astype(bool)
    return deleted if deleted.any() else None


def build_nodes(cache, info, deleted_of=None):
    """Coin nodes drawing the scan cached in `cache`, all at once: see `build_steps`."""
    steps = build_steps(cache, info, deleted_of)
    while True:
        try:
            next(steps)
        except StopIteration as done:
            return done.value


def build_steps(cache, info, deleted_of=None):
    """Coin nodes drawing the scan cached in `cache` (`info` is what `--scan-cache` printed): a
    separator holding the shift to its origin and its points or faces. `deleted_of(n, version,
    fingerprint)` gives the deleted points.

    A generator: it yields between slices of `SLICE` points or triangles, so the GUI can answer
    between them (ten million points take Coin about a second to copy), and returns (node,
    origin, {"points", "triangles"} as drawn)."""
    from pivy import coin

    n = int(info["points"])
    t = int(info["triangles"])
    f = open(cache, "rb")
    m = pts = raw = None
    try:
        m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        if m[:8] != b"VIBESCAN":
            raise ValueError("%s is not a scan cache" % cache)
        hlen = int.from_bytes(m[8:16], "little")
        header = json.loads(m[16:16 + hlen])
        if 16 + hlen + POINT.itemsize * n + 12 * t > len(m):
            raise ValueError("%s is shorter than its header says" % cache)
        # Copied out, so the map is closed below and the program may replace or prune the cache.
        pts = np.frombuffer(m, dtype=POINT, count=n, offset=16 + hlen)
        pos = np.empty((n, 3), dtype=np.float32)
        normal = np.empty(n, dtype=np.uint32)
        color = np.empty(n, dtype=np.uint32) if header.get("has_color") else None
        for a in range(0, n, SLICE):
            pos[a:a + SLICE] = pts["pos"][a:a + SLICE]
            normal[a:a + SLICE] = pts["normal"][a:a + SLICE]
            if color is not None:
                color[a:a + SLICE] = pts["color"][a:a + SLICE]
            yield
        raw = np.frombuffer(m, dtype="<u4", count=3 * t, offset=16 + hlen + POINT.itemsize * n).reshape(-1, 3)
        tris = raw.copy()
    finally:
        # The arrays over the map go first: a map with views of it left cannot close.
        pts = raw = None
        if m is not None:
            m.close()
        f.close()
    yield
    deleted = deleted_of(n, int(header["version"]), int(info["fingerprint"], 16)) if deleted_of else None

    root = coin.SoSeparator()
    shift = coin.SoTranslation()
    origin = [float(v) for v in header["origin"]]
    shift.translation.setValue(*origin)
    root.addChild(shift)
    if t:
        if deleted is not None:
            tris = tris[~deleted[tris].any(axis=1)]
        hints = coin.SoShapeHints()
        # A vertex order with no shape type: Coin lights both sides of every face.
        hints.vertexOrdering = coin.SoShapeHints.COUNTERCLOCKWISE
        hints.shapeType = coin.SoShapeHints.UNKNOWN_SHAPE_TYPE
        root.addChild(hints)
        if color is None:
            mat = coin.SoMaterial()
            mat.diffuseColor.setValue(0.72, 0.72, 0.70)
            mat.specularColor.setValue(0.15, 0.15, 0.15)
            mat.shininess = 0.3
            root.addChild(mat)
        else:
            packed = coin.SoPackedColor()
            yield from _fill(packed.orderedRGBA, _coin_rgba(color))
            root.addChild(packed)
            binding = coin.SoMaterialBinding()
            binding.value = coin.SoMaterialBinding.PER_VERTEX_INDEXED
            root.addChild(binding)
        coords = coin.SoCoordinate3()
        yield from _fill(coords.point, pos)
        root.addChild(coords)
        normals = coin.SoNormal()
        decoded = np.empty((n, 3), dtype=np.float32)
        for a in range(0, n, SLICE):
            decoded[a:a + SLICE] = oct_decode(normal[a:a + SLICE])
            yield
        yield from _fill(normals.vector, decoded)
        root.addChild(normals)
        nb = coin.SoNormalBinding()
        nb.value = coin.SoNormalBinding.PER_VERTEX_INDEXED
        root.addChild(nb)
        faces = coin.SoIndexedFaceSet()
        # Each triangle's corners and the -1 that ends it.
        index = np.empty((len(tris), 4), dtype=np.int32)
        index[:, :3] = tris
        index[:, 3] = -1
        yield from _fill(faces.coordIndex, index.reshape(-1))
        root.addChild(faces)
        return root, origin, {"points": n, "triangles": len(tris)}
    if deleted is not None:
        keep = ~deleted
        pos = pos[keep]
        normal = normal[keep]
        color = color[keep] if color is not None else None
        yield
    if color is None:
        # Grey, darker where the surface turns from the light; either side alike.
        color = np.empty(len(pos), dtype=np.uint32)
        for a in range(0, len(pos), SLICE):
            g = (60 + 170 * np.abs(oct_decode(normal[a:a + SLICE]) @ SHADE_FROM)).astype(np.uint32)
            color[a:a + SLICE] = g | g << 8 | g << 16 | np.uint32(0xFF000000)
            yield
    light = coin.SoLightModel()
    light.model = coin.SoLightModel.BASE_COLOR
    root.addChild(light)
    style = coin.SoDrawStyle()
    style.pointSize = 2.5
    root.addChild(style)
    coords = coin.SoCoordinate3()
    yield from _fill(coords.point, pos)
    root.addChild(coords)
    packed = coin.SoPackedColor()
    yield from _fill(packed.orderedRGBA, _coin_rgba(color))
    root.addChild(packed)
    binding = coin.SoMaterialBinding()
    binding.value = coin.SoMaterialBinding.PER_VERTEX
    root.addChild(binding)
    root.addChild(coin.SoPointSet())
    return root, origin, {"points": len(pos), "triangles": 0}


def _fill(field, values):
    """Set a multiple-value field to `values` slice by slice, yielding between slices."""
    field.setNum(len(values))
    for a in range(0, len(values), SLICE):
        part = values[a:a + SLICE]
        field.setValues(a, len(part), part)
        yield


def _coin_rgba(color):
    """Colours as the cache keeps them (bytes R, G, B, A: `rgba()`) as Coin's 0xRRGGBBAA. pivy
    takes the words as int32 only: values past 2^31 given as uint32 raise."""
    return np.ascontiguousarray(color.astype("<u4").byteswap()).view(np.int32)


class ScanView:
    """The view provider of a scan: its points or faces in the 3D view, at its placement.

    Everything is made in `attach`, which FreeCAD also calls for a provider restored from a
    saved document; nothing of it is saved. The scan is read when it is first shown, and again
    when its file, its mask or the file itself changes."""

    def __init__(self, vobj):
        vobj.Proxy = self

    def attach(self, vobj):
        from pivy import coin

        self.vobj = vobj
        self.key = None
        self.proc = None
        self.gen = 0
        self.root = coin.SoSeparator()
        # Millions of points under the cursor make every preselection a long ray test: the scan
        # is picked in the tree instead.
        pick = coin.SoPickStyle()
        pick.style = coin.SoPickStyle.UNPICKABLE
        self.root.addChild(pick)
        self.place = coin.SoTransform()
        self.root.addChild(self.place)
        self.body = coin.SoSeparator()
        self.root.addChild(self.body)
        vobj.addDisplayMode(self.root, DISPLAY_MODE)
        self._place()
        if vobj.Visibility:
            self._later_load()

    def getDisplayModes(self, vobj):
        return [DISPLAY_MODE]

    def getDefaultDisplayMode(self):
        return DISPLAY_MODE

    def setDisplayMode(self, mode):
        return mode

    def updateData(self, obj, prop):
        if not hasattr(self, "root"):
            return
        if prop == "Placement":
            self._place()
        elif prop in (W.SCAN_FILE, W.SCAN_MASK):
            self._later_load()

    def onChanged(self, vobj, prop):
        if prop == "Visibility" and hasattr(self, "root") and vobj.Visibility:
            self._later_load()

    def dumps(self):
        return None

    def loads(self, state):
        return None

    __getstate__ = dumps

    def __setstate__(self, state):
        return None

    def _place(self):
        # As the window places it (`_scan_ref`): its Placement in the groups that hold it.
        try:
            o = self.vobj.Object
            p = o.Placement
            parent = W._parent_placement(o)
        except Exception:
            return
        if parent is not None:
            p = parent.multiply(p)
        self.place.translation.setValue(p.Base.x, p.Base.y, p.Base.z)
        self.place.rotation.setValue(*p.Rotation.Q)

    def _later_load(self):
        # Out of FreeCAD's notification: a property set while it runs may not be in place yet.
        from PySide6 import QtCore

        QtCore.QTimer.singleShot(0, self.load)

    def load(self):
        """Read the scan when what it shows has changed: its file (path, size, time) or mask."""
        try:
            o = self.vobj.Object
            if not self.vobj.Visibility:
                return
        except Exception:
            return  # deleted meanwhile
        self._place()  # the groups that hold the scan may have moved since
        path = scan_file(o)
        if path is None:
            self._clear()
            self.key = None
            said = (o.Document.Name, o.Name, getattr(o, W.SCAN_FILE, ""))
            if said not in _said_missing:
                _said_missing.add(said)
                _warn("%s: its scan file %s is missing: nothing is shown" % (o.Label, said[2] or "(none)"))
            return
        key = (_stamp(path), _stamp(_mask_file(o)))
        if key == self.key:
            return
        self.key = key
        exe, problem = _exe()
        if problem:
            self.key = None  # tried again when shown again
            _warn("%s: %s" % (o.Label, problem))
            return
        from PySide6 import QtCore

        if self.proc is not None:
            self.proc.kill()
            self.proc.deleteLater()
        self.gen += 1
        gen = self.gen
        import FreeCADGui as Gui

        proc = self.proc = QtCore.QProcess(Gui.getMainWindow())
        started = time.perf_counter()
        proc.finished.connect(lambda *_: self._read(proc, gen, path, started))
        proc.errorOccurred.connect(lambda err: self._failed(proc, gen, path, err))
        _log("%s: reading %s" % (o.Label, path))
        proc.start(exe, ["--scan-cache", path])

    def _failed(self, proc, gen, path, err):
        from PySide6 import QtCore

        if gen == self.gen and err == QtCore.QProcess.ProcessError.FailedToStart:
            self.key = None
            self.proc = None
            _warn("%s: could not start %s: %s" % (os.path.basename(path), proc.program(), proc.errorString()))
            proc.deleteLater()

    def _read(self, proc, gen, path, started):
        if gen != self.gen:
            return  # superseded by a later load; deleted with it
        self.proc = None
        proc.deleteLater()
        try:
            o = self.vobj.Object
            label = o.Label
        except Exception:
            return
        out = bytes(proc.readAllStandardOutput()).decode("utf-8", "replace").strip().splitlines()
        try:
            info = json.loads(out[-1]) if out else {"error": "vibecad printed nothing (exit code %d)" % proc.exitCode()}
        except ValueError:
            info = {"error": "vibecad printed %r" % out[-1][:200]}
        if "error" in info:
            self.key = None
            _warn("%s: %s" % (label, info["error"]))
            return
        steps = build_steps(info["cache"], info, lambda n, v, fp: _deleted(o, n, v, fp))
        self._step(gen, steps, info, path, started, 0.0)

    def _step(self, gen, steps, info, path, started, spent):
        """Build the scan's nodes for a while, then let the GUI answer and go on; once built,
        they replace what the scan showed."""
        from PySide6 import QtCore

        if gen != self.gen:
            steps.close()
            return  # superseded by a later load
        try:
            o = self.vobj.Object
            label = o.Label
        except Exception:
            steps.close()
            return
        t = time.perf_counter()
        try:
            while time.perf_counter() - t < 0.05:
                next(steps)
        except StopIteration as done:
            node, origin, drawn = done.value
            self._clear()
            self.body.addChild(node)
            self._drawn(o, info, drawn, started, spent + time.perf_counter() - t)
            return
        except Exception:
            self.key = None
            _warn("%s: could not draw %s: %s" % (label, path, traceback.format_exc()))
            return
        spent += time.perf_counter() - t
        QtCore.QTimer.singleShot(0, lambda: self._step(gen, steps, info, path, started, spent))

    def _drawn(self, o, info, drawn, started, built):
        if info["triangles"]:
            gone = info["triangles"] - drawn["triangles"]
            what = "%d triangles" % drawn["triangles"] + (" (%d at deleted points left out)" % gone if gone else "")
        else:
            gone = info["points"] - drawn["points"]
            what = "%d points" % drawn["points"] + (" (%d deleted)" % gone if gone else "")
        took = time.perf_counter() - started
        _log("%s: %s in %.2f s (%s %d ms, drawing %d ms)" % (
            o.Label, what, took, "cache read" if info.get("from_cache") else "file read and cached",
            info.get("ms", 0), built * 1e3))
        _state["last"] = {"object": o.Name, "seconds": took, "build_ms": built * 1e3, **info, **drawn}
        fit = (o.Document.Name, o.Name)
        if fit in _fit_when_drawn:
            _fit_when_drawn.discard(fit)
            gd = Gui.getDocument(o.Document.Name)
            view = gd.ActiveView if gd is not None else None
            if view is not None and hasattr(view, "fitAll"):
                view.fitAll()

    def _clear(self):
        self.body.removeAllChildren()


def _is_ours(vobj):
    proxy = getattr(vobj, "Proxy", None)
    return proxy is not None and type(proxy).__name__ == "ScanView"


def attach(o):
    """Give the scan `o` its view provider, unless it has one."""
    vo = getattr(o, "ViewObject", None)
    if vo is None or not W._is_scan(o):
        return
    if _is_ours(vo):
        return
    if getattr(vo, "Proxy", None) is not None:
        return  # someone else draws it
    # A view provider set on a document just opened would mark it modified, and FreeCAD
    # would ask to save a document the person did not change.
    import FreeCADGui as Gui

    gui_doc = Gui.getDocument(o.Document.Name)
    modified = gui_doc.Modified if gui_doc is not None else None
    ScanView(vo)
    if gui_doc is not None and not modified and gui_doc.Modified:
        gui_doc.Modified = False


def _attach_pending():
    pending, _state["pending"] = _state.get("pending", set()), set()
    for doc_name, name in pending:
        try:
            doc = FreeCAD.getDocument(doc_name)
        except Exception:
            continue
        o = doc.getObject(name)
        if o is not None:
            try:
                attach(o)
            except Exception:
                _warn("%s: %s" % (o.Label, traceback.format_exc()))


def _later(o):
    from PySide6 import QtCore

    pending = _state.setdefault("pending", set())
    if not pending:
        QtCore.QTimer.singleShot(0, _attach_pending)
    pending.add((o.Document.Name, o.Name))


class _Watch:
    """Finds the scans of documents as they are opened and made. An object is looked at after
    FreeCAD's notification: when it is created its scan properties are not there yet."""

    def slotCreatedObject(self, obj):
        _later(obj)

    def slotChangedObject(self, obj, prop):
        if prop == W.SCAN_FILE:
            _later(obj)

    def slotFinishRestoreDocument(self, doc):
        for o in doc.Objects:
            _later(o)


class _ImportScan:
    def GetResources(self):
        return {"MenuText": "Import scan...",
                "ToolTip": "Add a point cloud or a scanned mesh (PLY, STL, OBJ, E57, XYZ, PTS) to the document, "
                           "drawn from VibeCAD's scan cache"}

    def Activated(self):
        from PySide6 import QtWidgets

        params = FreeCAD.ParamGet("User parameter:BaseApp/Preferences/Mod/VibeCAD")
        path, _ = QtWidgets.QFileDialog.getOpenFileName(Gui.getMainWindow(), "Import scan", params.GetString("ScanDir", ""), FILTER)
        if not path:
            return
        params.SetString("ScanDir", os.path.dirname(path))
        import_scan(path)

    def IsActive(self):
        return True


def import_scan(path, doc=None):
    """Add the scan in `path` to `doc` (the active document, or a new one) as one undo step, and
    fit the view to it once drawn. Returns the worker's reply."""
    doc = doc or FreeCAD.ActiveDocument or FreeCAD.newDocument()
    try:
        reply = core.run("add_scan", {"path": path}, doc)
    except Exception as e:
        _warn("could not import %s: %s" % (path, core.error_text(e)))
        raise
    o = doc.getObject(reply.get("created") or "")
    if o is not None:
        _fit_when_drawn.add((doc.Name, o.Name))
        attach(o)
    return reply


def start():
    if "watch" in _state:
        return
    _state["watch"] = _Watch()
    FreeCAD.addDocumentObserver(_state["watch"])
    Gui.addCommand("VibeCAD_ImportScan", _ImportScan())
    for doc in FreeCAD.listDocuments().values():
        for o in doc.Objects:
            _later(o)
