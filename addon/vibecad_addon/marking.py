"""VibeCAD's marking menu in FreeCAD's 3D view, with its size box and live previews.

Hold Alt over a 3D view with no command open: a wheel opens around the pointer with the
commands for what is picked. Move toward one to light it and let Alt go (or click) to start it;
let go in the middle, or press Esc, and nothing happens. An edge: Fillet (left), Chamfer
(right). A sketch, or a line of one: Extrude (left), Revolve (up), Sweep (right), Loft (down).
Nothing picked, or a construction plane: Box (left), Cylinder (up), Sphere (right), Torus
(down), at the origin or on the plane. A face, a corner or a whole part: nothing yet.

After a choice a box by the pointer takes the first size: the fillet's radius or the chamfer's
size, the extrude's distance (negative cuts), the revolve's angle in degrees (with its axis), a
primitive's first size (a box's length, a radius). What Enter would make shows as it is typed
(see preview.py); Enter makes it as one undoable step, through the worker's own command, the
one the VibeCAD window sends; Esc closes the box with nothing done. Sweep and Loft open
FreeCAD's own task dialog with the sketch picked.

The logic a test drives without key events: `choices_for`, `wheel_choice` and `Session`. The
keys come through event filters on the main window and on each 3D view's widgets (attached as
views appear), and on the whole application only while the wheel is open.
"""
import math

import FreeCAD
import FreeCADGui as Gui
from PySide6 import QtCore, QtGui, QtWidgets

from . import core, preview

Qt = QtCore.Qt
QEvent = QtCore.QEvent

# ---- what the wheel offers ---------------------------------------------------------------

# op: (title, what the size box sets, its unit, its first value, icons to try)
OPS = {
    "fillet": ("Fillet", "Radius", "mm", 1.0, ("PartDesign_Fillet",)),
    "chamfer": ("Chamfer", "Size", "mm", 1.0, ("PartDesign_Chamfer",)),
    "extrude": ("Extrude", "Distance", "mm", 10.0, ("PartDesign_Pad",)),
    "revolve": ("Revolve", "Angle", "°", 360.0, ("PartDesign_Revolution",)),
    "sweep": ("Sweep", None, None, None, ("PartDesign_AdditivePipe",)),
    "loft": ("Loft", None, None, None, ("PartDesign_AdditiveLoft",)),
    "box": ("Box", "Length", "mm", 20.0, ("Part_Box_Parametric", "PartDesign_AdditiveBox", "Part_Box")),
    "cylinder": ("Cylinder", "Radius", "mm", 10.0, ("Part_Cylinder_Parametric", "PartDesign_AdditiveCylinder", "Part_Cylinder")),
    "sphere": ("Sphere", "Radius", "mm", 10.0, ("Part_Sphere_Parametric", "PartDesign_AdditiveSphere", "Part_Sphere")),
    "torus": ("Torus", "Radius", "mm", 20.0, ("Part_Torus_Parametric", "PartDesign_AdditiveTorus", "Part_Torus")),
}
EDGE_OPS = ("fillet", "chamfer")
SKETCH_OPS = ("extrude", "revolve", "sweep", "loft")
PRIMITIVE_OPS = ("box", "cylinder", "sphere", "torus")

# The revolve's axes as the size box names them, and as the worker takes them.
AXES = {"V": "Sketch V axis", "H": "Sketch H axis", "X": "X axis", "Y": "Y axis", "Z": "Z axis"}


def is_sketch(o):
    return o is not None and o.isDerivedFrom("Sketcher::SketchObject")


def is_plane(o):
    """A construction plane (PartDesign datum plane) or an origin plane (XY, XZ, YZ)."""
    return o is not None and (o.isDerivedFrom("PartDesign::Plane") or o.isDerivedFrom("App::Plane"))


def choices_for(obj, sub):
    """The commands the wheel offers for what is picked (`obj` and its element `sub`, "" for
    the whole object, obj None for nothing), the first to the left and the rest clockwise:
    a sketch (or a line of it) Extrude, Revolve, Sweep, Loft; nothing, or a plane, the
    primitives; an edge of a part Fillet, Chamfer; anything else nothing yet."""
    if obj is None:
        return list(PRIMITIVE_OPS)
    if is_sketch(obj):
        return list(SKETCH_OPS)
    if is_plane(obj) and not sub:
        return list(PRIMITIVE_OPS)
    if sub and sub.startswith("Edge"):
        return list(EDGE_OPS)
    return []


# The wheel's ring, in pixels from its centre; inside DEAD the pointer lights nothing.
WHEEL_IN = 28.0
WHEEL_OUT = 96.0
WHEEL_DEAD = 16.0


def wheel_angle(k, n):
    """The angle on screen (y down, so growing clockwise) at which choice `k` of `n` sits:
    the first to the left."""
    return math.pi + k * 2 * math.pi / n


def wheel_choice(dx, dy, n):
    """The choice (index) the pointer points at, (dx, dy) from the wheel's centre in screen
    pixels (y down); None in the middle or with no choices."""
    if n <= 0 or math.hypot(dx, dy) < WHEEL_DEAD:
        return None
    turns = ((math.atan2(dy, dx) - math.pi) % (2 * math.pi)) / (2 * math.pi / n)
    return int(round(turns)) % n


def what_of(obj, sub):
    """What the wheel acts on, as its caption says it."""
    if obj is None:
        return "New solid at the origin"
    if is_sketch(obj) or not sub:
        return obj.Label
    return "%s.%s" % (obj.Label, sub)


def picks_of(doc):
    """What is picked in `doc`: [(object, element or "")], in the order picked."""
    out = []
    for s in Gui.Selection.getSelectionEx(doc.Name):
        subs = s.SubElementNames or ("",)
        for sub in subs:
            out.append((s.Object, sub))
    return out


def size_of(text):
    """The number typed in the size box ("12.5", "12,5", "12 mm"), or None."""
    t = (text or "").strip()
    for unit in ("mm", "°", "deg"):
        if t.endswith(unit):
            t = t[: -len(unit)].strip()
    try:
        v = float(t.replace(",", "."))
    except ValueError:
        return None
    return v if math.isfinite(v) else None


def trim(v):
    """A number without trailing zeros: 12.5, 3, 0.05."""
    s = ("%.4f" % v).rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


# ---- one command started from the wheel --------------------------------------------------

class Session:
    """One command the wheel started, on what was picked: `start(op)`, then `set_size` (or
    `set_text`, as typed) and `set_axis` keep its preview up to date, `commit()` makes the
    step, `cancel()` closes it with nothing done. A test drives it as the size box does.

    `error` is what is wrong with the size typed (or what FreeCAD said), None when the preview
    shows; `preview_present()` says whether the preview is in the view's scene graph."""

    def __init__(self, doc=None, picks=None, view=None):
        self.doc = doc or FreeCAD.ActiveDocument
        if self.doc is None:
            raise RuntimeError("no document is open")
        self.picks = list(picks) if picks is not None else picks_of(self.doc)
        gui_doc = Gui.getDocument(self.doc.Name)
        self.view = view or gui_doc.ActiveView
        self.drawn = preview.Drawn(self.view)
        self.op = None
        self.size = None
        self.axis = None
        self.error = None
        self.closed = False
        self.reply = None

    # -- what it acts on

    @property
    def obj(self):
        return self.picks[0][0] if self.picks else None

    @property
    def sub(self):
        return self.picks[0][1] if self.picks else ""

    def edges(self):
        """The edges a fillet or chamfer rounds: every edge picked on the first edge's object."""
        o = self.obj
        return [s for (p, s) in self.picks if p is o and s.startswith("Edge")]

    def body_of(self, o):
        return core.worker(self.doc)._body_of(o)

    def axes(self):
        """The axes a revolve can turn about: the sketch's own two and the origin's three.
        The worker takes a sketch's own axes only inside a body."""
        if self.obj is not None and self.body_of(self.obj) is None:
            return ["X", "Y", "Z"]
        return list(AXES)

    def plane_ref(self):
        """Where a primitive stands, as the worker takes it: None (the origin), an origin plane
        {"base": "XY"}, or a construction plane {"obj"}."""
        o = self.obj
        if o is None:
            return None
        if o.isDerivedFrom("App::Plane"):
            role = getattr(o, "Role", "") or o.Name
            return {"base": role.split("_")[0]}
        return {"obj": o.Name}

    # -- the steps

    def start(self, op):
        """Start `op` on what is picked. True when it takes a size (its preview shows, or its
        error is set); False for Sweep and Loft, which open FreeCAD's own dialog."""
        if op not in choices_for(self.obj, self.sub):
            raise ValueError("%s is not offered for %s" % (op, what_of(self.obj, self.sub)))
        self.op = op
        if op in ("sweep", "loft"):
            self._open_dialog(op)
            self.closed = True
            return False
        self.size = OPS[op][3]
        if op == "revolve":
            self.axis = self._first_axis()
        self.update()
        return True

    def _first_axis(self):
        axes = self.axes()
        if "V" in axes:
            return "V"
        # Outside a body: the origin axis along the sketch's V axis, else Z.
        v = self.obj.Placement.Rotation.multVec(FreeCAD.Vector(0, 1, 0))
        for name, d in (("X", (1, 0, 0)), ("Y", (0, 1, 0)), ("Z", (0, 0, 1))):
            if abs(abs(v.dot(FreeCAD.Vector(*d))) - 1) < 1e-9:
                return name
        return "Z"

    def set_size(self, v):
        """A new size: the preview follows. Returns the error, or None."""
        self.size = float(v)
        return self.update()

    def set_text(self, text):
        """The size as typed: a number the preview follows, else an error and no preview."""
        v = size_of(text)
        if v is None:
            self.drawn.clear()
            self.error = "%s: not a number" % (text.strip() or "nothing")
            return self.error
        return self.set_size(v)

    def set_axis(self, axis):
        if axis not in self.axes():
            raise ValueError("no axis %s here: %s" % (axis, ", ".join(self.axes())))
        self.axis = axis
        return self.update()

    def cuts(self):
        """Whether what it makes is cut away: its preview is red."""
        return self.op == "extrude" and self.size is not None and self.size < 0

    def _check_size(self):
        v, op = self.size, self.op
        if v is None or not math.isfinite(v):
            raise ValueError("type a size")
        if op == "extrude":
            if abs(v) < 1e-7:
                raise ValueError("the distance must not be zero")
        elif op == "revolve":
            if not 1e-7 < abs(v) <= 360.0 + 1e-9:
                raise ValueError("the angle must be above 0 and at most 360 degrees")
        elif v <= 0:
            raise ValueError("the %s must be above zero" % OPS[op][1].lower())

    def request(self):
        """(worker command, its request) for the step, as the VibeCAD window sends it."""
        self._check_size()
        op, o, v = self.op, self.obj, self.size
        if op in EDGE_OPS:
            return "fillet", {"obj": o.Name, "subs": self.edges(), "size": v, "chamfer": op == "chamfer"}
        if op == "extrude":
            return "extrude", {"obj": o.Name, "sub": None, "distance": v, "symmetric": False}
        if op == "revolve":
            if self.axis in ("V", "H"):
                axis = {"obj": o.Name, "sub": self.axis + "_Axis"}
            else:
                axis = {"base": self.axis}
            return "revolve", {"obj": o.Name, "sub": None, "axis": axis, "angle": v, "cut": False}
        if op in PRIMITIVE_OPS:
            req = {"kind": op, "plane": self.plane_ref(), "mode": "new", "context": None}
            req.update(self._sizes())
            return "primitive", req
        raise ValueError("%s takes no size" % op)

    def _sizes(self):
        sizes = dict(preview.PRIMITIVE_SIZES[self.op])
        sizes[preview.PRIMITIVE_SIZES[self.op][0][0]] = self.size
        return sizes

    def _node(self):
        """The preview's scene node for the size now; raises when FreeCAD cannot make it."""
        self._check_size()
        op, o = self.op, self.obj
        if op in EDGE_OPS:
            reply = core.worker(self.doc).cmd_fillet_preview(
                {"obj": o.Name, "subs": self.edges(), "size": self.size, "chamfer": op == "chamfer"})
            return preview.node_for_faces(reply.get("faces"))
        if op == "extrude":
            core.worker(self.doc)._closed_outlines(o, "an extrude", "extrude")
            return preview.node_for_shape(preview.extrude_shape(o, self.size), cut=self.size < 0)
        if op == "revolve":
            core.worker(self.doc)._closed_outlines(o, "a revolve", "revolve")
            return preview.node_for_shape(preview.revolve_shape(o, self.axis, self.size))
        if op in PRIMITIVE_OPS:
            placement = preview.plane_placement(self.doc, self.plane_ref())
            return preview.node_for_shape(preview.primitive_shape(op, self._sizes(), placement))
        return None

    def update(self):
        """Draw the preview for the size now. Returns the error, or None."""
        if self.closed or self.op is None:
            return None
        try:
            node = self._node()
        except Exception as e:
            self.drawn.clear()
            self.error = core.error_text(e) if not isinstance(e, ValueError) else str(e)
            return self.error
        self.drawn.show(node)
        self.error = None
        return None

    def preview_present(self):
        return self.drawn.present()

    def commit(self):
        """Make the step (one undo step) and close; its reply. On FreeCAD's refusal `error`
        says why, the preview stays and the session stays open for another size."""
        if self.closed:
            raise RuntimeError("the command is closed")
        cmd, req = self.request()
        try:
            reply = core.run(cmd, req, self.doc)
        except Exception as e:
            self.error = core.error_text(e)
            raise
        self.reply = reply
        self.drawn.clear()
        self.closed = True
        self.error = None
        Gui.Selection.clearSelection()
        return reply

    def cancel(self):
        self.drawn.clear()
        self.closed = True

    def _open_dialog(self, op):
        """Sweep and Loft: FreeCAD's own task dialog, with the sketch picked (PartDesign's in a
        body, the Part workbench's for a sketch outside bodies)."""
        o = self.obj
        body = self.body_of(o)
        if body is not None:
            import PartDesignGui  # noqa: F401 (registers its commands)
            name = "PartDesign_AdditivePipe" if op == "sweep" else "PartDesign_AdditiveLoft"
            try:
                self.view.setActiveObject("pdbody", body)
            except Exception:
                pass
        else:
            import PartGui  # noqa: F401
            name = "Part_Sweep" if op == "sweep" else "Part_Loft"
        Gui.Selection.clearSelection()
        Gui.Selection.addSelection(self.doc.Name, o.Name)
        Gui.runCommand(name)


# ---- the wheel ---------------------------------------------------------------------------

def _dark(widget):
    return widget.palette().color(QtGui.QPalette.ColorRole.Window).lightness() < 128


def _icon(op):
    for name in OPS[op][4]:
        icon = QtGui.QIcon(":/icons/%s.svg" % name)
        if not icon.isNull():
            return icon
    return None


class Wheel(QtWidgets.QWidget):
    """The wheel drawn over a 3D view (a child of its viewer, covering it, letting the mouse
    through): a ring sector per choice with its icon and name, the one pointed at lit."""

    def __init__(self, viewer, center, choices, what):
        super().__init__(viewer)
        self.setAttribute(Qt.WidgetAttribute.WA_TransparentForMouseEvents)
        self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground)
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground)
        self.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.setGeometry(viewer.rect())
        self.center = QtCore.QPointF(center)
        self.choices = list(choices)
        self.what = what
        self.hot = None
        self.pointer = None
        try:
            import PartDesignGui  # noqa: F401 (its icons)
            import PartGui  # noqa: F401
        except ImportError:
            pass
        self.icons = {op: _icon(op) for op in self.choices}
        self.show()
        self.raise_()

    def point_at(self, p):
        """The pointer at `p` (in the viewer's coordinates): lights the choice it points to."""
        self.pointer = QtCore.QPointF(p)
        d = self.pointer - self.center
        self.hot = wheel_choice(d.x(), d.y(), len(self.choices))
        self.update()

    def chosen(self):
        return self.choices[self.hot] if self.hot is not None else None

    def paintEvent(self, event):
        p = QtGui.QPainter(self)
        p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing)
        if _dark(self):
            fill, ink, rim = QtGui.QColor(34, 38, 46, 235), QtGui.QColor(225, 225, 225), QtGui.QColor(90, 90, 90)
        else:
            fill, ink, rim = QtGui.QColor(250, 250, 252, 240), QtGui.QColor(30, 30, 30), QtGui.QColor(170, 170, 170)
        lit = QtGui.QColor(0x1E, 0x78, 0xE6)
        c = self.center

        def at(angle, r):
            return QtCore.QPointF(c.x() + math.cos(angle) * r, c.y() + math.sin(angle) * r)

        n = len(self.choices)
        font = QtGui.QFont(p.font())
        font.setPixelSize(13)
        p.setPen(Qt.PenStyle.NoPen)
        for k, op in enumerate(self.choices):
            mid, half = wheel_angle(k, n), math.pi / n
            a0, a1 = mid - half + 0.03, mid + half - 0.03
            steps = max(2, int(math.ceil((a1 - a0) / 0.08)))
            outer = [at(a0 + (a1 - a0) * i / steps, WHEEL_OUT) for i in range(steps + 1)]
            inner = [at(a1 - (a1 - a0) * i / steps, WHEEL_IN) for i in range(steps + 1)]
            on = self.hot == k
            p.setBrush(lit if on else fill)
            p.setPen(Qt.PenStyle.NoPen)
            p.drawPolygon(QtGui.QPolygonF(outer + inner))
            color = QtGui.QColor(255, 255, 255) if on else ink
            m = at(mid, (WHEEL_IN + WHEEL_OUT) * 0.5)
            icon = self.icons.get(op)
            if icon is not None:
                icon.paint(p, QtCore.QRect(int(m.x() - 10), int(m.y() - 20), 20, 20))
                text_top = m.y() + 2
            else:
                text_top = m.y() - 8
            p.setFont(font)
            p.setPen(color)
            p.drawText(QtCore.QRectF(m.x() - 50, text_top, 100, 18),
                       int(Qt.AlignmentFlag.AlignHCenter | Qt.AlignmentFlag.AlignTop), OPS[op][0])
        p.setBrush(Qt.BrushStyle.NoBrush)
        p.setPen(QtGui.QPen(rim, 1.0))
        p.drawEllipse(c, WHEEL_OUT, WHEEL_OUT)
        p.drawEllipse(c, WHEEL_IN, WHEEL_IN)
        small = QtGui.QFont(p.font())
        small.setPixelSize(12)
        p.setFont(small)
        p.setPen(ink)
        p.drawText(QtCore.QRectF(c.x() - 200, c.y() - WHEEL_OUT - 26, 400, 20),
                   int(Qt.AlignmentFlag.AlignHCenter | Qt.AlignmentFlag.AlignBottom), self.what)
        # Which way the pointer points, from the middle.
        if self.pointer is not None:
            d = self.pointer - c
            length = math.hypot(d.x(), d.y())
            if length > WHEEL_DEAD:
                u = QtCore.QPointF(d.x() / length, d.y() / length)
                p.setPen(QtGui.QPen(lit, 2.0))
                p.drawLine(c + u * 6.0, c + u * (WHEEL_IN - 4.0))
        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(lit)
        p.drawEllipse(c, 3.0, 3.0)
        p.end()


# ---- the size box ------------------------------------------------------------------------

class SizeBox(QtWidgets.QFrame):
    """The box by the pointer for a session's size: typing updates the preview, Enter (or OK)
    makes the step, Esc closes it. A revolve also chooses its axis here."""

    def __init__(self, session, viewer, at, on_close=None):
        super().__init__(viewer)
        self.session = session
        self.on_close = on_close
        self.setObjectName("VibeCADSizeBox")
        # A small popup over the view, in the colours of FreeCAD's theme.
        self.setStyleSheet("#VibeCADSizeBox { background: palette(window); border: 1px solid palette(mid); "
                           "border-radius: 4px; }")
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground)
        title, amount, unit = OPS[session.op][:3]
        row = QtWidgets.QHBoxLayout()
        row.setContentsMargins(0, 0, 0, 0)
        row.setSpacing(6)
        name = QtWidgets.QLabel("%s %s" % (title, amount.lower()))
        name.setEnabled(False)  # drawn faint, as a caption
        row.addWidget(name)
        self.line = QtWidgets.QLineEdit(trim(session.size))
        self.line.setFixedWidth(80)
        row.addWidget(self.line)
        row.addWidget(QtWidgets.QLabel(unit))
        self.axis = None
        if session.op == "revolve":
            self.axis = QtWidgets.QComboBox()
            for a in session.axes():
                self.axis.addItem(AXES[a], a)
            self.axis.setCurrentIndex(max(0, self.axis.findData(session.axis)))
            self.axis.setToolTip("The axis to turn about")
            self.axis.currentIndexChanged.connect(self._axis_changed)
            row.addWidget(self.axis)
        self.ok = QtWidgets.QPushButton("OK")
        self.ok.setToolTip("Make it, as Enter does (Esc closes)")
        self.ok.setAutoDefault(False)
        self.ok.clicked.connect(self.commit)
        row.addWidget(self.ok)
        self.message = QtWidgets.QLabel()
        self.message.setStyleSheet("color: #d03030;")
        self.message.setWordWrap(True)
        self.message.hide()
        box = QtWidgets.QVBoxLayout(self)
        box.setContentsMargins(8, 6, 8, 6)
        box.setSpacing(4)
        box.addLayout(row)
        box.addWidget(self.message)
        # Typing redraws the preview once the keys stop for a moment.
        self.timer = QtCore.QTimer(self)
        self.timer.setSingleShot(True)
        self.timer.setInterval(60)
        self.timer.timeout.connect(self._apply_text)
        self.line.textEdited.connect(lambda _t: self.timer.start())
        self.line.returnPressed.connect(self.commit)
        self.line.installEventFilter(self)
        self._place(at)
        self.show()
        self.raise_()
        self.line.setFocus(Qt.FocusReason.OtherFocusReason)
        self.line.selectAll()
        self._show_error()

    def _place(self, at):
        self.adjustSize()
        parent = self.parentWidget().rect()
        x = min(max(0, at.x() + 14), max(0, parent.width() - self.width()))
        y = min(max(0, at.y() + 10), max(0, parent.height() - self.height()))
        self.move(int(x), int(y))

    def _show_error(self):
        e = self.session.error
        self.message.setText(e or "")
        self.message.setVisible(bool(e))
        self.adjustSize()

    def _apply_text(self):
        self.session.set_text(self.line.text())
        self._show_error()

    def _axis_changed(self, _i):
        self.session.set_axis(self.axis.currentData())
        self._show_error()

    def commit(self):
        self.timer.stop()
        if self.session.set_text(self.line.text()) is None:
            try:
                self.session.commit()
            except Exception:
                pass
        if self.session.closed:
            self.close_box()
        else:
            self._show_error()
            self.line.setFocus()
            self.line.selectAll()

    def cancel(self):
        self.timer.stop()
        self.session.cancel()
        self.close_box()

    def close_box(self):
        self.hide()
        self.deleteLater()
        if self.on_close is not None:
            cb, self.on_close = self.on_close, None
            cb(self)

    def eventFilter(self, obj, ev):
        t = ev.type()
        if t == QEvent.Type.ShortcutOverride and ev.key() in (Qt.Key.Key_Escape, Qt.Key.Key_Return, Qt.Key.Key_Enter):
            ev.accept()  # the box's, not a shortcut's
            return True
        if t == QEvent.Type.KeyPress and ev.key() == Qt.Key.Key_Escape:
            self.cancel()
            return True
        return False


# ---- the keys ----------------------------------------------------------------------------

_KEYS = {QEvent.Type.ShortcutOverride, QEvent.Type.KeyPress, QEvent.Type.KeyRelease}
_OPEN_TYPES = _KEYS | {QEvent.Type.MouseMove, QEvent.Type.MouseButtonPress, QEvent.Type.MouseButtonRelease,
                       QEvent.Type.MouseButtonDblClick, QEvent.Type.WindowDeactivate,
                       QEvent.Type.ApplicationDeactivate, QEvent.Type.Wheel}
_TEXT_FIELDS = (QtWidgets.QLineEdit, QtWidgets.QTextEdit, QtWidgets.QPlainTextEdit, QtWidgets.QAbstractSpinBox)


def _ptr(o):
    import shiboken6
    return shiboken6.getCppPointer(o)[0]


def _viewer_of(widget):
    """The 3D viewer (Gui::View3DInventorViewer, a QGraphicsView) a widget is, or is inside."""
    w = widget
    while w is not None:
        if w.metaObject().className() == "Gui::View3DInventorViewer":
            return w
        w = w.parentWidget()
    return None


def _views():
    """[(document, its 3D view, the view's viewer widget)] of every open document."""
    out = []
    for name in FreeCAD.listDocuments():
        gui_doc = Gui.getDocument(name)
        if gui_doc is None:
            continue
        for v in gui_doc.mdiViewsOfType("Gui::View3DInventor"):
            try:
                gv = v.graphicsView()
            except Exception:
                continue
            if gv is not None:
                out.append((FreeCAD.getDocument(name), v, gv))
    return out


def _alone(ev):
    """Whether Alt is the only modifier held (no Ctrl, Shift or Meta with it)."""
    return ev.modifiers().value & ~Qt.KeyboardModifier.AltModifier.value == 0


def _typing():
    w = QtWidgets.QApplication.focusWidget()
    if isinstance(w, _TEXT_FIELDS):
        return True
    return isinstance(w, QtWidgets.QComboBox) and w.isEditable()


class Marking(QtCore.QObject):
    """The marking menu of the running FreeCAD: Alt alone over a 3D view opens the wheel."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.wheel = None  # the open wheel: a dict (widget, doc, view, viewer, picks)
        self.box = None  # the open size box
        self.pointer = QtGui.QCursor.pos  # where the pointer is (global); a test sets its own
        self._watched = set()
        self._app_filter = False
        self._swallow_release = False
        self.last_error = None
        mw = Gui.getMainWindow()
        mw.installEventFilter(self)
        mdi = mw.findChild(QtWidgets.QMdiArea)
        if mdi is not None:
            mdi.subWindowActivated.connect(lambda _w: self.attach())
        self.attach()

    # -- watching the views

    def attach(self):
        """Watch the widgets of every 3D view not watched yet (new views come with documents)."""
        for _doc, _view, gv in _views():
            for w in (gv, gv.viewport()):
                key = _ptr(w)
                if key in self._watched:
                    continue
                w.installEventFilter(self)
                self._watched.add(key)
                w.destroyed.connect(lambda _o=None, k=key: self._watched.discard(k))

    def _set_app_filter(self, on):
        app = QtWidgets.QApplication.instance()
        if on and not self._app_filter:
            app.installEventFilter(self)
        elif not on and self._app_filter:
            app.removeEventFilter(self)
        self._app_filter = on

    # -- the wheel

    def blocked(self, gui_doc):
        """Why the wheel may not open now, or None."""
        if self.open_box() is not None:
            return "a size box is open"
        if _typing():
            return "a text field has the keyboard"
        if Gui.Control.activeDialog():
            return "a task dialog is open"
        if gui_doc is not None and gui_doc.getInEdit() is not None:
            return "something is being edited"
        if FreeCAD.getActiveTransaction() is not None:
            return "a command of FreeCAD's holds the document"
        if QtWidgets.QApplication.mouseButtons() != Qt.MouseButton.NoButton:
            return "a mouse button is down"
        if QtWidgets.QApplication.activeModalWidget() is not None:
            return "a dialog is open"
        return None

    def open_at_pointer(self):
        """Open the wheel where the pointer is, when it is over a 3D view and what is picked
        has commands. True when it opened."""
        pos = self.pointer()
        viewer = _viewer_of(QtWidgets.QApplication.widgetAt(pos))
        if viewer is None:
            return False
        self.attach()
        for doc, view, gv in _views():
            if _ptr(gv) == _ptr(viewer):
                return self.open_wheel(view, gv.mapFromGlobal(pos), doc=doc)
        return False

    def open_wheel(self, view=None, at=None, picks=None, doc=None):
        """Open the wheel on `view` (the active one by default) at `at` (a point in its viewer,
        its middle by default) for `picks` (the document's selection by default). True when it
        opened: something it can act on is picked and no command is open."""
        if self.wheel is not None:
            return False
        if view is None:
            doc = FreeCAD.ActiveDocument
            if doc is None:
                return False
            view = Gui.getDocument(doc.Name).ActiveView
        if doc is None:
            gv = view.graphicsView()
            doc = next((d for d, _v, g in _views() if _ptr(g) == _ptr(gv)), FreeCAD.ActiveDocument)
        gui_doc = Gui.getDocument(doc.Name)
        why = self.blocked(gui_doc)
        if why:
            self.last_error = why
            return False
        picks = picks_of(doc) if picks is None else list(picks)
        obj, sub = picks[0] if picks else (None, "")
        choices = choices_for(obj, sub)
        if not choices:
            self.last_error = "nothing to offer for %s" % what_of(obj, sub)
            return False
        gv = view.graphicsView()
        if at is None:
            at = gv.rect().center()
        widget = Wheel(gv, at, choices, what_of(obj, sub))
        widget.point_at(at)
        self.wheel = {"widget": widget, "doc": doc, "view": view, "viewer": gv, "picks": picks, "at": QtCore.QPoint(at)}
        self._set_app_filter(True)
        return True

    def point_at(self, global_pos):
        """The pointer moved to `global_pos` while the wheel is open."""
        if self.wheel is not None:
            w = self.wheel["widget"]
            w.point_at(QtCore.QPointF(self.wheel["viewer"].mapFromGlobal(global_pos)))

    def close_wheel(self):
        if self.wheel is None:
            return None
        w = self.wheel
        self.wheel = None
        w["widget"].hide()
        w["widget"].deleteLater()
        if not self._swallow_release:
            self._set_app_filter(False)
        return w

    def choose(self):
        """Close the wheel and start the choice it lights, if any (from the event loop, outside
        the key's handling). The chosen op, or None."""
        w = self.close_wheel()
        if w is None:
            return None
        op = w["widget"].chosen()
        if op is not None:
            QtCore.QTimer.singleShot(0, lambda: self.start(op, w["doc"], w["view"], w["picks"], w["at"]))
        return op

    # -- the command started

    def start(self, op, doc, view, picks, at=None):
        """Start `op` as the wheel does: its session, and its size box at `at` in the view's
        viewer. The session (closed already for Sweep and Loft)."""
        if self.open_box() is not None:
            self.box.cancel()
        session = Session(doc, picks, view)
        try:
            takes_size = session.start(op)
        except Exception as e:
            self.last_error = core.error_text(e)
            FreeCAD.Console.PrintWarning("VibeCAD: %s: %s\n" % (OPS[op][0], self.last_error))
            return session
        if takes_size:
            gv = view.graphicsView()
            self.box = SizeBox(session, gv, at if at is not None else gv.rect().center(), on_close=self._box_closed)
        return session

    def _box_closed(self, box):
        if self.box is box:
            self.box = None

    def open_box(self):
        """The open size box, or None; one whose view was closed with its document is gone."""
        import shiboken6
        if self.box is not None and not shiboken6.isValid(self.box):
            self.box.session.cancel()
            self.box = None
        return self.box

    # -- events

    def eventFilter(self, obj, ev):
        t = ev.type()
        if self._swallow_release and t == QEvent.Type.MouseButtonRelease:
            self._swallow_release = False
            if self.wheel is None:
                self._set_app_filter(False)
            return True
        if self.wheel is None:
            if t not in _KEYS:
                return False
            key = ev.key()
            if key == Qt.Key.Key_Alt and t != QEvent.Type.KeyRelease and not ev.isAutoRepeat() and _alone(ev):
                try:
                    opened = self.open_at_pointer()
                except Exception as e:
                    self.last_error = str(e)
                    opened = False
                if opened:
                    ev.accept()  # taken: the menu bar does not get Alt, so it does not open
                    return True
            elif (key == Qt.Key.Key_Escape and t == QEvent.Type.KeyPress and _ptr(obj) in self._watched
                  and self.open_box() is not None):
                self.box.cancel()  # Esc in the view closes the size box too
                return True
            return False
        if t not in _OPEN_TYPES:
            return False
        if t == QEvent.Type.MouseMove:
            self.point_at(ev.globalPosition().toPoint())
            return True
        if t in _KEYS:
            key = ev.key()
            if key == Qt.Key.Key_Alt:
                if t == QEvent.Type.KeyRelease and not ev.isAutoRepeat():
                    self.choose()
                ev.accept()
                return True
            if key == Qt.Key.Key_Escape:
                if t == QEvent.Type.KeyPress:
                    self.close_wheel()
                ev.accept()
                return True
            return False
        if t in (QEvent.Type.MouseButtonPress, QEvent.Type.MouseButtonDblClick):
            self._swallow_release = True
            if ev.button() == Qt.MouseButton.LeftButton:
                self.point_at(ev.globalPosition().toPoint())
                self.choose()
            else:
                self.close_wheel()
            return True
        if t in (QEvent.Type.WindowDeactivate, QEvent.Type.ApplicationDeactivate):
            self.close_wheel()
            return False
        if t == QEvent.Type.Wheel:
            return True
        return False


_marking = None


def start():
    """Start the marking menu (from the addon's start, once the main window is up)."""
    global _marking
    if _marking is None:
        _marking = Marking(Gui.getMainWindow())
        FreeCAD.Console.PrintLog("VibeCAD: marking menu on Alt over the 3D view\n")
    return _marking


def controller():
    """The running marking menu, or None."""
    return _marking
