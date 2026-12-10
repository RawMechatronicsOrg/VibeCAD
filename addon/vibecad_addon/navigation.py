"""The VibeCAD window's mouse navigation in FreeCAD's 3D views.

Drag with the left button to orbit about the point the view looks at, Z up, as a turntable; with
the middle button to look around (the eye stays, the view turns); with the right button, or
Shift and the left, to pan. A double click, or F, fits the view to the scene. A click without a
drag reaches FreeCAD as it was: the left button picks, the right opens the context menu. The
wheel stays FreeCAD's own (it zooms at the pointer when FreeCAD is set so). V, in a 3D view or the
model tree, hides what is selected, or shows it again, as in Fusion (FreeCAD's own Space does the
same); it takes V from FreeCAD's "V, ..." view shortcuts there.

FreeCAD's navigation style runs below it and still has the wheel, the keys and whatever this
leaves alone: the left button while a sketch is open for editing, where it draws and drags, and
a left press on one of FreeCAD's own handles (a Coin dragger: the arrows and rings of Transform,
of a placement or a datum), which then drags the handle.
The same turn rates as the window's camera (src/camera.rs), so a hand moves both alike.

On by default; the "VibeCAD navigation" command in the View menu turns it off and on, kept in
the parameter BaseApp/Preferences/Mod/VibeCAD/Navigation.
"""
import math

import FreeCAD
import FreeCADGui as Gui
from PySide6 import QtCore, QtGui, QtWidgets

from . import core

Qt = QtCore.Qt
QEvent = QtCore.QEvent
PARAMS = "User parameter:BaseApp/Preferences/Mod/VibeCAD"
# A press that moves less than this many pixels is a click.
CLICK_SLOP = 4
# Radians per pixel dragged (src/camera.rs).
ORBIT_RATE = 0.008
LOOK_RATE = 0.004
# Just short of straight up or down, where the view's up direction is lost.
MAX_PITCH = math.pi / 2 - 1e-4
# The window's field of view: an orthographic view as high as FreeCAD's is seen from as far.
FOV_Y = math.radians(35.0)

_BUTTONS = (Qt.MouseButton.LeftButton, Qt.MouseButton.MiddleButton, Qt.MouseButton.RightButton)


def enabled():
    return FreeCAD.ParamGet(PARAMS).GetBool("Navigation", True)


def _ptr(o):
    import shiboken6
    return shiboken6.getCppPointer(o)[0]


def _vec(v):
    return FreeCAD.Vector(v[0], v[1], v[2])


def _forward(yaw, pitch):
    cp = math.cos(pitch)
    return -FreeCAD.Vector(cp * math.cos(yaw), cp * math.sin(yaw), math.sin(pitch))


class Camera:
    """A view's Coin camera, read and written as the window's camera keeps its own: the point
    looked at, the distance to it, and the direction of the eye from it as yaw and pitch."""

    def __init__(self, view):
        self.view = view
        self.cam = view.getCameraNode()

    def _rotation(self):
        return self.cam.orientation.getValue()

    def axis(self, local):
        from pivy import coin
        return _vec(self._rotation().multVec(coin.SbVec3f(*local)).getValue())

    def eye(self):
        return _vec(self.cam.position.getValue().getValue())

    def focal(self):
        return self.cam.focalDistance.getValue()

    def target(self):
        return self.eye() + self.axis((0, 0, -1)) * self.focal()

    def angles(self):
        f = self.axis((0, 0, -1))
        pitch = math.asin(max(-1.0, min(1.0, -f.z)))
        if abs(f.z) > 0.999:
            # Straight down (or up) the yaw is where the screen's up points on the ground.
            u = self.axis((0, 1, 0))
            yaw = math.atan2(-u.y, -u.x) if f.z < 0 else math.atan2(u.y, u.x)
        else:
            yaw = math.atan2(-f.y, -f.x)
        return yaw, max(-MAX_PITCH, min(MAX_PITCH, pitch))

    def aim(self, yaw, pitch, eye):
        """Look from `eye` in the direction of `yaw` and `pitch`, Z up."""
        from pivy import coin
        f = _forward(yaw, pitch)
        right = f.cross(FreeCAD.Vector(0, 0, 1))
        right = right.normalize() if right.Length > 1e-9 else FreeCAD.Vector(1, 0, 0)
        up = right.cross(f)
        q = FreeCAD.Rotation(right, up, -f, "ZYX").Q
        self.cam.orientation.setValue(coin.SbRotation(q[0], q[1], q[2], q[3]))
        self.cam.position.setValue(eye.x, eye.y, eye.z)

    def orbit(self, dx, dy):
        target, focal = self.target(), self.focal()
        yaw, pitch = self.angles()
        yaw -= dx * ORBIT_RATE
        pitch = max(-MAX_PITCH, min(MAX_PITCH, pitch + dy * ORBIT_RATE))
        self.aim(yaw, pitch, target - _forward(yaw, pitch) * focal)

    def distance(self):
        """How far the eye is from the point looked at. An orthographic camera keeps its
        position anywhere along the view (FreeCAD's sits by the scene's centre): its eye is
        where the window's would be for a view that high."""
        from pivy import coin
        if isinstance(self.cam, coin.SoOrthographicCamera):
            return self.cam.height.getValue() * 0.5 / math.tan(FOV_Y * 0.5)
        return self.focal()

    def look(self, dx, dy):
        target, focal, d = self.target(), self.focal(), self.distance()
        eye = target - self.axis((0, 0, -1)) * d
        yaw, pitch = self.angles()
        yaw -= dx * LOOK_RATE
        pitch = max(-MAX_PITCH, min(MAX_PITCH, pitch + dy * LOOK_RATE))
        f = _forward(yaw, pitch)
        self.aim(yaw, pitch, eye + f * (d - focal))

    def pan(self, dx, dy, height_px):
        from pivy import coin
        if isinstance(self.cam, coin.SoOrthographicCamera):
            span = self.cam.height.getValue()
        else:
            span = 2.0 * self.focal() * math.tan(self.cam.heightAngle.getValue() * 0.5)
        per_px = span / max(height_px, 1)
        move = (self.axis((1, 0, 0)) * -dx + self.axis((0, 1, 0)) * dy) * per_px
        e = self.eye() + move
        self.cam.position.setValue(e.x, e.y, e.z)


class _Drag:
    def __init__(self, view, widget, button, pos, shift):
        self.view, self.widget, self.button = view, widget, button
        self.start = self.last = pos
        self.shift = shift
        self.moving = False

    def gesture(self):
        if self.button == Qt.MouseButton.MiddleButton:
            return "look"
        if self.button == Qt.MouseButton.RightButton or self.shift:
            return "pan"
        return "orbit"


class Navigation(QtCore.QObject):
    """Event filters on every 3D view's drawing widget (attached as views appear)."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self._watched = {}  # widget pointer -> the view it draws
        self._trees = set()  # pointers of the model trees, for V
        self._drag = None
        self._replaying = False
        self._swallow_release = False
        self._pick_failed = False
        mdi = Gui.getMainWindow().findChild(QtWidgets.QMdiArea)
        if mdi is not None:
            mdi.subWindowActivated.connect(lambda _w: self.attach())
        self.attach()

    def attach(self):
        for name in FreeCAD.listDocuments():
            gui_doc = core.gui_document(name)
            if gui_doc is None:
                continue
            for v in gui_doc.mdiViewsOfType("Gui::View3DInventor"):
                try:
                    gv = v.graphicsView()
                except Exception:
                    continue
                if gv is None:
                    continue
                for w in (gv, gv.viewport()):
                    key = _ptr(w)
                    if key in self._watched:
                        continue
                    w.installEventFilter(self)
                    self._watched[key] = (v, name)
                    w.destroyed.connect(lambda _o=None, k=key: self._watched.pop(k, None))
        for tree in Gui.getMainWindow().findChildren(QtWidgets.QTreeWidget):
            key = _ptr(tree)
            if key in self._trees or tree.metaObject().className() != "Gui::TreeWidget":
                continue
            tree.installEventFilter(self)
            self._trees.add(key)
            tree.destroyed.connect(lambda _o=None, k=key: self._trees.discard(k))

    # -- what is left to FreeCAD

    def _sketching(self, doc_name):
        """A sketch is open for editing in the document: the left button draws and drags."""
        gui_doc = core.gui_document(doc_name)
        vp = gui_doc.getInEdit() if gui_doc is not None else None
        obj = getattr(vp, "Object", None)
        return obj is not None and obj.isDerivedFrom("Sketcher::SketchObject")

    def _on_handle(self, view, widget, pos):
        """One of FreeCAD's handles is the nearest thing under the pointer, as FreeCAD itself
        picks it: a node of the picked path is a Coin dragger. A pick that fails counts as no
        handle, said once in the report view, so the left button still orbits."""
        try:
            return self._pick_handle(view, widget, pos)
        except Exception as e:
            if not self._pick_failed:
                self._pick_failed = True
                FreeCAD.Console.PrintWarning("VibeCAD navigation: cannot pick handles: %s\n" % core.error_text(e))
            return False

    def _pick_handle(self, view, widget, pos):
        from pivy import coin
        viewer = view.getViewer()
        rm = viewer.getSoRenderManager()
        ratio = widget.devicePixelRatioF()
        pick = coin.SoRayPickAction(rm.getViewportRegion())
        pick.setPoint(coin.SbVec2s(int(pos.x() * ratio), int((widget.height() - pos.y()) * ratio)))
        try:
            pick.setRadius(float(viewer.getPickRadius()))
        except Exception:
            pass
        pick.apply(rm.getSceneGraph())
        point = pick.getPickedPoint()
        if point is None:
            return False
        path = point.getPath()
        dragger = coin.SoDragger.getClassTypeId()
        return any(path.getNode(i).isOfType(dragger) for i in range(path.getLength()))

    def _replay(self, widget, drag):
        """The click the drag did not become, given to FreeCAD as it came."""
        pos = QtCore.QPointF(drag.start)
        glob = widget.mapToGlobal(pos)
        mods = QtWidgets.QApplication.keyboardModifiers()
        self._replaying = True
        try:
            for t, buttons in ((QEvent.Type.MouseButtonPress, drag.button), (QEvent.Type.MouseButtonRelease, Qt.MouseButton.NoButton)):
                ev = QtGui.QMouseEvent(t, pos, glob, drag.button, buttons, mods)
                QtWidgets.QApplication.sendEvent(widget, ev)
        finally:
            self._replaying = False

    # -- the filter

    def eventFilter(self, obj, ev):
        if self._replaying:
            return False
        t = ev.type()
        if t not in (QEvent.Type.MouseButtonPress, QEvent.Type.MouseMove, QEvent.Type.MouseButtonRelease,
                     QEvent.Type.MouseButtonDblClick, QEvent.Type.ShortcutOverride, QEvent.Type.KeyPress):
            return False
        try:
            return self._filter(obj, ev, t)
        except Exception as e:
            self._drag = None
            FreeCAD.Console.PrintWarning("VibeCAD navigation: %s\n" % core.error_text(e))
            return False

    def _filter(self, obj, ev, t):
        if t in (QEvent.Type.ShortcutOverride, QEvent.Type.KeyPress):
            return self._key(obj, ev, t)
        entry = self._watched.get(_ptr(obj))
        if entry is None or not isinstance(obj, QtWidgets.QWidget) or obj.metaObject().className() == "Gui::View3DInventorViewer":
            return False  # mouse events reach the viewport; the view itself gets them second
        view, doc_name = entry
        drag = self._drag
        if t == QEvent.Type.MouseMove:
            if drag is None or drag.widget is not obj:
                return False  # hovering: FreeCAD highlights what is under the pointer
            pos = ev.position()
            if not drag.moving and (pos - drag.start).manhattanLength() < CLICK_SLOP:
                return True
            drag.moving = True
            d = pos - drag.last
            drag.last = pos
            cam = Camera(view)
            g = drag.gesture()
            if g == "orbit":
                cam.orbit(d.x(), d.y())
            elif g == "look":
                cam.look(d.x(), d.y())
            else:
                cam.pan(d.x(), d.y(), obj.height())
            return True
        if t == QEvent.Type.MouseButtonRelease:
            if self._swallow_release and drag is None:
                self._swallow_release = False
                return True
            if drag is None or ev.button() != drag.button:
                return drag is not None  # another button let go during a drag
            self._drag = None
            if not drag.moving:
                self._replay(obj, drag)
            return True
        if t == QEvent.Type.MouseButtonDblClick:
            if ev.button() != Qt.MouseButton.LeftButton or not enabled() or self._sketching(doc_name):
                return False
            view.fitAll()
            self._swallow_release = True
            return True
        # A press.
        if drag is not None:
            return True  # a second button during a drag changes nothing
        if not enabled() or ev.button() not in _BUTTONS:
            return False
        shift = bool(ev.modifiers() & Qt.KeyboardModifier.ShiftModifier)
        if ev.button() == Qt.MouseButton.LeftButton and (
                self._sketching(doc_name) or (not shift and self._on_handle(view, obj, ev.position()))):
            return False
        self._drag = _Drag(view, obj, ev.button(), ev.position(), shift)
        return True

    def _key(self, obj, ev, t):
        key = ev.key()
        if key not in (Qt.Key.Key_F, Qt.Key.Key_V) or ev.modifiers() != Qt.KeyboardModifier.NoModifier or not enabled():
            return False
        entry = self._watched.get(_ptr(obj))
        if entry is None:
            if key != Qt.Key.Key_V or _ptr(obj) not in self._trees:
                return False
        elif self._sketching(entry[1]):
            return False
        if t == QEvent.Type.ShortcutOverride:
            ev.accept()  # the key is the view's here, not a shortcut's
            return True
        if ev.isAutoRepeat():
            return True
        if key == Qt.Key.Key_F:
            entry[0].fitAll()
        else:
            Gui.runCommand("Std_ToggleVisibility", 0)  # selection in any document; none: does nothing
        return True


_navigation = None


class _ToggleNavigation:
    def GetResources(self):
        return {"MenuText": "VibeCAD navigation", "Checkable": enabled(),
                "ToolTip": "The VibeCAD window's mouse in the 3D view: drag to orbit, middle-drag to look around, "
                           "right or Shift-drag to pan, double-click or F to fit, V to hide or show the selection"}

    def Activated(self, checked=None):
        on = (not enabled()) if checked is None else bool(checked)
        FreeCAD.ParamGet(PARAMS).SetBool("Navigation", on)

    def IsActive(self):
        return _navigation is not None


def start():
    global _navigation
    if _navigation is None:
        _navigation = Navigation(Gui.getMainWindow())
    Gui.addCommand("VibeCAD_Navigation", _ToggleNavigation())
