"""The ground grid of the VibeCAD window, in FreeCAD's 3D views.

A square on z = 0 around the origin, sized to what the document shows: steps of 1, 2, 2.5 or
5 times a power of ten (25 mm for a part a few hundred millimetres across, as Fusion shows),
ten to twenty major cells with five minor ones in each, finer as the view zooms in. The X
axis is red across it, the Y axis green, and the distance from the origin is written at the
major lines along the two edges farthest from the camera.

The grid takes no part in picking or in fitting the view. It is drawn just below z = 0, so a
face lying on z = 0 covers it from above. View -> VibeCAD ground grid turns it off and on;
the choice is kept in the VibeCAD preferences (ShowGrid). It is hidden while a sketch is
edited, which draws its own grid, and while the view looks up at it from below, where it
would lie over the model.
"""
import math

import FreeCAD
import FreeCADGui as Gui

PARAMS = "User parameter:BaseApp/Preferences/Mod/VibeCAD"
MAX_LINES = 4000
MINOR, MAJOR, OUTLINE = 0.16, 0.34, 0.62        # strength of each over the background
LINE_RGB = (0.32, 0.33, 0.35)
X_RGB, Y_RGB = (0.90, 0.25, 0.22), (0.25, 0.68, 0.30)
LABEL_RGB = (105 / 255.0,) * 3


def nice_step(raw):
    """The step of 1, 2, 2.5 or 5 times a power of ten nearest to `raw`."""
    raw = max(raw, 1e-6)
    base = 10.0 ** math.floor(math.log10(raw))
    return min((m * base for m in (1.0, 2.0, 2.5, 5.0, 10.0)), key=lambda s: abs(math.log(s) - math.log(raw)))


def around(lo, hi):
    """(half, major, minor) of the square for a scene with these bounds (x, y, z tuples)."""
    reach = max(max(abs(v) for v in (lo[0], hi[0], lo[1], hi[1])), 1.0) * 1.15
    major = nice_step(2.0 * reach / 14.0)
    return max(math.ceil(reach / major), 2.0) * major, major, major / 5.0


def for_scale(grid, px_per_mm):
    """The same square with finer lines as the view zooms in: a major cell of about 90 pixels,
    never coarser than the scene's own step."""
    half, major, _ = grid
    if not px_per_mm > 0:
        return grid
    m = min(max(nice_step(90.0 / px_per_mm), major * 1e-4), major)
    return half, m, m / 5.0


def lines(grid, region=None):
    """The grid's lines as (minor, major) lists of ((x0, y0), (x1, y1)) inside the square, only
    over `region` (x0, y0, x1, y1) when given. Minor lines are dropped when there would be more
    than MAX_LINES of them; the outline and the axes are drawn on their own."""
    half, major, minor = grid
    x0, y0, x1, y1 = region or (-half, -half, half, half)
    x0, y0, x1, y1 = max(x0, -half), max(y0, -half), min(x1, half), min(y1, half)
    if x0 >= x1 or y0 >= y1:
        return [], []

    def ticks(lo, hi, step):
        i0, i1 = math.ceil(lo / step - 1e-9), math.floor(hi / step + 1e-9)
        return [i * step for i in range(i0, i1 + 1)]

    def segments(step, skip):
        out = []
        for x in ticks(x0, x1, step):
            if not skip(x) and abs(x) < half - 1e-9 and abs(x) > 1e-9:
                out.append(((x, y0), (x, y1)))
        for y in ticks(y0, y1, step):
            if not skip(y) and abs(y) < half - 1e-9 and abs(y) > 1e-9:
                out.append(((x0, y), (x1, y)))
        return out

    on_major = lambda v: abs(v / major - round(v / major)) < 1e-6
    majors = segments(major, lambda v: False)
    count = ((x1 - x0) + (y1 - y0)) / minor
    minors = [] if count > MAX_LINES else segments(minor, on_major)
    return minors, majors


def label_places(grid, forward):
    """Where the distances go: per edge farthest from the camera (two of them), its outward
    normal and its direction, as unit (x, y) tuples. `forward` is the view direction."""
    half = grid[0]
    edges = [((0, 1), (1, 0)), ((0, -1), (1, 0)), ((1, 0), (0, 1)), ((-1, 0), (0, 1))]
    edges.sort(key=lambda e: -(e[0][0] * half * forward[0] + e[0][1] * half * forward[1]))
    return edges[:2]


def from_below(direction_z, eye_z, ortho):
    """True when the camera sees the ground from below: an orthographic view looking up,
    a perspective eye under z = 0."""
    return direction_z > 1e-6 if ortho else eye_z < 0.0


def label_text(t):
    return "%g" % (round(abs(t) * 1000.0) / 1000.0)


def over(rgb, a, bg):
    """`rgb` drawn with strength `a` over the background `bg`."""
    return tuple(b * (1.0 - a) + c * a for c, b in zip(rgb, bg))


def _unpack(u):
    return ((u >> 24) & 255) / 255.0, ((u >> 16) & 255) / 255.0, ((u >> 8) & 255) / 255.0


def background():
    """The 3D views' background colour, or the middle of their gradient."""
    p = FreeCAD.ParamGet("User parameter:BaseApp/Preferences/View")
    if p.GetBool("Simple", True) or not (p.GetBool("Gradient", False) or p.GetBool("RadialGradient", False)):
        return _unpack(p.GetUnsigned("BackgroundColor", 0xF7F7F7FF))
    a, b = _unpack(p.GetUnsigned("BackgroundColor2", 0x333399FF)), _unpack(p.GetUnsigned("BackgroundColor3", 0x9999CCFF))
    return tuple((x + y) / 2.0 for x, y in zip(a, b))


_GEOMETRY = (("Part::Feature", "Shape"), ("Mesh::Feature", "Mesh"), ("Points::Feature", "Points"))


def scene_bounds(doc):
    """The box of what the document shows: shown shapes, meshes and points. Datum planes and
    axes (endless) and anything that is not geometry are left out."""
    box = FreeCAD.BoundBox()
    gd = Gui.getDocument(doc.Name)
    for o in doc.Objects:
        attr = next((a for t, a in _GEOMETRY if o.isDerivedFrom(t)), None)
        vo = gd.getObject(o.Name) if gd and attr else None
        if vo is None or not vo.Visibility:
            continue
        bb = getattr(getattr(o, attr, None), "BoundBox", None)
        if bb is not None and bb.isValid() and bb.DiagonalLength < 1e7:
            box.add(bb)
    return box if box.isValid() else None


def _shown():
    return FreeCAD.ParamGet(PARAMS).GetBool("ShowGrid", True)


class _ViewGrid:
    """The grid's nodes in one 3D view."""

    def __init__(self, view):
        from pivy import coin

        self.coin = coin
        self.view = view
        self.camera = None
        self.sensor = None
        self.key = None
        self.label_key = None
        kind = coin.SoType.fromName(coin.SbName("SoSkipBoundingGroup"))
        self.root = kind.createInstance() if not kind.isBad() else coin.SoSeparator()
        sep = coin.SoSeparator()
        self.root.addChild(sep)
        pick = coin.SoPickStyle()
        pick.style = coin.SoPickStyle.UNPICKABLE
        light = coin.SoLightModel()
        light.model = coin.SoLightModel.BASE_COLOR
        self.lift = coin.SoTranslation()
        self.switch = coin.SoSwitch()
        self.switch.whichChild = coin.SO_SWITCH_ALL
        for n in (pick, light, self.lift, self.switch):
            sep.addChild(n)
        self.parts = {}
        for name, width in (("minor", 1.0), ("major", 1.0), ("outline", 1.5), ("x", 2.0), ("y", 2.0)):
            s = coin.SoSeparator()
            color = coin.SoBaseColor()
            style = coin.SoDrawStyle()
            style.lineWidth = width
            coords = coin.SoCoordinate3()
            ls = coin.SoLineSet()
            for n in (color, style, coords, ls):
                s.addChild(n)
            self.switch.addChild(s)
            self.parts[name] = (color, coords, ls)
        self.labels = coin.SoSeparator()
        label_color = coin.SoBaseColor()
        label_color.rgb = LABEL_RGB
        font = coin.SoFont()
        font.size = 11
        self.label_nodes = coin.SoSeparator()
        for n in (label_color, font, self.label_nodes):
            self.labels.addChild(n)
        self.switch.addChild(self.labels)
        view.getSceneGraph().addChild(self.root)

    def remove(self):
        self.watch(None)
        try:
            self.view.getSceneGraph().removeChild(self.root)
        except Exception:
            pass

    def watch(self, camera):
        if self.sensor is not None:
            self.sensor.detach()
            self.sensor = None
        self.camera = camera
        if camera is not None:
            self.sensor = self.coin.SoNodeSensor(lambda *_: controller().later(), None)
            self.sensor.attach(camera)

    def _set(self, name, segments, rgb):
        color, coords, ls = self.parts[name]
        color.rgb = rgb
        pts = [(x, y, 0.0) for a, b in segments for x, y in (a, b)]
        coords.point.setNum(0)
        if pts:
            coords.point.setValues(0, len(pts), pts)
        ls.numVertices.setNum(0)
        if segments:
            ls.numVertices.setValues(0, len(segments), [2] * len(segments))

    def _px_per_mm(self):
        cam = self.view.getCameraNode()
        h = self.view.getSize()[1]
        if cam.getTypeId().getName().getString() == "OrthographicCamera":
            return h / max(cam.height.getValue(), 1e-9)
        return h / max(2.0 * cam.focalDistance.getValue() * math.tan(cam.heightAngle.getValue() / 2.0), 1e-9)

    def _region(self, half, major):
        """The part of the square the view shows, a margin around it, on whole major steps;
        None when a corner of the view does not reach the ground."""
        w, h = self.view.getSize()
        d = self.view.getViewDirection()
        cam = self.view.getCameraNode()
        ortho = cam.getTypeId().getName().getString() == "OrthographicCamera"
        eye = FreeCAD.Vector(*cam.position.getValue().getValue())
        xs, ys = [], []
        for px, py in ((0, 0), (w, 0), (0, h), (w, h)):
            p = self.view.getPoint(px, py)
            ray = d if ortho else (p - eye)
            if abs(ray.z) < 1e-9:
                return None
            t = -p.z / ray.z
            if not ortho and t < 0:
                return None
            q = p + ray * t
            xs.append(q.x)
            ys.append(q.y)
        mx, my = (max(xs) - min(xs)) * 0.5, (max(ys) - min(ys)) * 0.5
        snap = lambda v, f: f(v / major) * major
        return (snap(min(xs) - mx, math.floor), snap(min(ys) - my, math.floor),
                snap(max(xs) + mx, math.ceil), snap(max(ys) + my, math.ceil))

    def update(self, base, bg, gd):
        cam = self.view.getCameraNode()
        if cam is not self.camera:
            self.watch(cam)
        editing = False
        try:
            vp = gd.getInEdit() if gd else None
            editing = vp is not None and vp.Object.TypeId.startswith("Sketcher::")
        except Exception:
            pass
        ortho = cam.getTypeId().getName().getString() == "OrthographicCamera"
        below = from_below(self.view.getViewDirection().z, cam.position.getValue()[2], ortho)
        if base is None or not _shown() or editing or below:
            self.switch.whichChild = self.coin.SO_SWITCH_NONE
            return
        self.switch.whichChild = self.coin.SO_SWITCH_ALL
        grid = for_scale(base, self._px_per_mm())
        half, major, minor = grid
        region = self._region(half, major)
        key = (grid, region, bg)
        if key != self.key:
            self.key = key
            self.lift.translation = (0.0, 0.0, -half * 1e-5)
            minors, majors = lines(grid, region)
            self._set("minor", minors, over(LINE_RGB, MINOR, bg))
            self._set("major", majors, over(LINE_RGB, MAJOR, bg))
            h = half
            self._set("outline", [((-h, -h), (h, -h)), ((h, -h), (h, h)), ((h, h), (-h, h)), ((-h, h), (-h, -h))], over(LINE_RGB, OUTLINE, bg))
            self._set("x", [((-h, 0.0), (h, 0.0))], over(X_RGB, 0.85, bg))
            self._set("y", [((0.0, -h), (0.0, h))], over(Y_RGB, 0.85, bg))
        self._labels(grid)

    def _labels(self, grid):
        half, major, _ = grid
        d = self.view.getViewDirection()
        places = label_places(grid, (d.x, d.y, d.z))
        ticks = int(round(half / major))
        out = []
        ppm = self._px_per_mm()
        for n, ((ox, oy), (ax, ay)) in enumerate(places):
            try:
                a = self.view.getPointOnScreen(FreeCAD.Vector(ox * half, oy * half, 0))
                b = self.view.getPointOnScreen(FreeCAD.Vector(ox * half + ax * major, oy * half + ay * major, 0))
            except Exception:
                continue
            px_step = math.hypot(b[0] - a[0], b[1] - a[1])
            if px_step <= 0:
                continue
            widest = max(len(label_text(ticks * major)), 1) * 7.0 + 6.0
            # Seen edge on, the labels run into each other: every second, fourth ... one.
            every = next((n for n in (1, 2, 4, 8, 16) if px_step * n >= widest), 32)
            gap = (10.0 + widest / 2.0) / max(ppm, 1e-9)
            for i in range(-ticks, ticks + 1):
                # The second edge leaves out the corners, which the first one labels.
                if i % every or (n and abs(i) == ticks):
                    continue
                t = i * major
                out.append(((ox * (half + gap) + ax * t, oy * (half + gap) + ay * t), label_text(t)))
        key = (tuple(out), half)
        if key == self.label_key:
            return
        self.label_key = key
        coin = self.coin
        self.label_nodes.removeAllChildren()
        for (x, y), text in out:
            s = coin.SoSeparator()
            tr = coin.SoTranslation()
            tr.translation = (x, y, 0.0)
            t = coin.SoText2()
            t.string = text
            t.justification = coin.SoText2.CENTER
            s.addChild(tr)
            s.addChild(t)
            self.label_nodes.addChild(s)


class Grid:
    """Keeps a grid in every 3D view of every document."""

    def __init__(self):
        from PySide6 import QtCore

        self.views = {}       # id(view) -> (view, _ViewGrid)
        self.bounds = {}      # document name -> (half, major, minor) or None
        self.pending = False
        self.timer = QtCore.QTimer(Gui.getMainWindow())
        self.timer.setInterval(700)
        self.timer.timeout.connect(self.tick)
        self.timer.start()
        FreeCAD.addDocumentObserver(self)

    def later(self):
        from PySide6 import QtCore

        if not self.pending:
            self.pending = True
            QtCore.QTimer.singleShot(0, self.refresh)

    def slotRecomputedDocument(self, doc):
        self.bounds.pop(doc.Name, None)
        self.later()

    def slotDeletedDocument(self, doc):
        self.bounds.pop(doc.Name, None)

    def _base(self, doc):
        if doc.Name not in self.bounds:
            box = scene_bounds(doc)
            self.bounds[doc.Name] = around((box.XMin, box.YMin, box.ZMin), (box.XMax, box.YMax, box.ZMax)) if box else None
        return self.bounds[doc.Name]

    def tick(self):
        # Visibility changes recompute nothing: look at the scene again now and then.
        self.bounds.clear()
        self.refresh()

    def refresh(self):
        self.pending = False
        bg = background()
        alive = set()
        for doc in list(FreeCAD.listDocuments().values()):
            try:
                # A document being closed or rebuilt can refuse both for a moment.
                gd = Gui.getDocument(doc.Name)
                base = self._base(doc) if gd is not None else None
                views = gd.mdiViewsOfType("Gui::View3DInventor") if gd is not None else []
            except Exception:
                continue
            for view in views:
                k = id(view)
                alive.add(k)
                if k not in self.views:
                    try:
                        self.views[k] = (view, _ViewGrid(view))
                    except Exception as e:
                        FreeCAD.Console.PrintWarning("VibeCAD: no ground grid in a view: %s\n" % e)
                        continue
                try:
                    self.views[k][1].update(base, bg, gd)
                except Exception as e:
                    FreeCAD.Console.PrintWarning("VibeCAD: ground grid: %s\n" % e)
        for k in list(self.views):
            if k not in alive:
                self.views.pop(k)[1].watch(None)

    def show(self, on):
        FreeCAD.ParamGet(PARAMS).SetBool("ShowGrid", bool(on))
        self.refresh()

    def stop(self):
        self.timer.stop()
        FreeCAD.removeDocumentObserver(self)
        for view, g in self.views.values():
            g.remove()
        self.views.clear()


_controller = None


def controller():
    return _controller


class _ToggleGrid:
    def GetResources(self):
        return {"MenuText": "VibeCAD ground grid", "Checkable": _shown(),
                "ToolTip": "The ground grid on z = 0 with its scale, as in the VibeCAD window and Fusion"}

    def Activated(self, checked=None):
        on = (not _shown()) if checked is None else bool(checked)
        if _controller is not None:
            _controller.show(on)

    def IsActive(self):
        return _controller is not None


def start():
    global _controller
    if _controller is None:
        _controller = Grid()
        _controller.refresh()
    Gui.addCommand("VibeCAD_Grid", _ToggleGrid())
