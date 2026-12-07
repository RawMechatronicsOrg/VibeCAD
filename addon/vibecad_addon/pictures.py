"""The pictures an agent gets with a slice, a diff, a sketch or a validate reply, and how to
read them: the VibeCAD window's (`src/agent.rs`), drawn here with Qt."""
import json
import math

from PySide6 import QtCore, QtGui

BACKGROUND = (255, 255, 255)
FRAME = (205, 210, 218)
# Layers of a cut: a plain section, and what a comparison with an earlier state splits it into.
LAYERS = (("section", (96, 120, 156)), ("same", (168, 172, 180)), ("added", (38, 166, 84)), ("removed", (222, 64, 52)))

PROFILE = (255, 224, 178)
ELEMENT = (36, 96, 210)
CONSTRAINED = (20, 20, 20)
CONSTRUCTION = (236, 150, 60)


def _color(c):
    return QtGui.QColor(*c)


def _darker(c):
    return tuple(int(x * 0.6) for x in c)


def _image(w, h):
    img = QtGui.QImage(max(int(w), 1), max(int(h), 1), QtGui.QImage.Format.Format_RGB888)
    img.fill(_color(BACKGROUND))
    return img


def _painter(img):
    p = QtGui.QPainter(img)
    p.setRenderHint(QtGui.QPainter.RenderHint.Antialiasing, True)
    return p


def _frame(p, x0, y0, w, h):
    p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
    p.setPen(QtGui.QPen(_color(FRAME), 1))
    p.drawRect(QtCore.QRectF(x0 + 0.5, y0 + 0.5, w - 1, h - 1))


def _path(loops):
    """Closed loops (holes are loops too) as one path, filled even-odd."""
    path = QtGui.QPainterPath()
    path.setFillRule(QtCore.Qt.FillRule.OddEvenFill)
    for l in loops:
        if len(l) < 2:
            continue
        path.moveTo(*l[0])
        for q in l[1:]:
            path.lineTo(*q)
        path.closeSubpath()
    return path


def _floats(v):
    return [x for x in (v or []) if isinstance(x, (int, float))]


def _pairs(flat):
    f = _floats(flat)
    return [(f[i], f[i + 1]) for i in range(0, len(f) - 1, 2)]


def png(img):
    """The image as PNG bytes."""
    buf = QtCore.QBuffer()
    buf.open(QtCore.QIODevice.OpenModeFlag.WriteOnly)
    img.save(buf, "PNG")
    return bytes(buf.data())


def _row(images, gap):
    """Side by side, tops aligned, with a gap between them."""
    w = sum(i.width() for i in images) + gap * max(len(images) - 1, 0)
    h = max(i.height() for i in images)
    out = _image(w, h)
    p = QtGui.QPainter(out)
    x = 0
    for i in images:
        p.drawImage(x, 0, i)
        x += i.width() + gap
    p.end()
    return out


# ---- slices ---------------------------------------------------------------------------

def render_slices(v, max_width):
    """One picture of a `slice` reply: its cuts as tiles, left to right and then down, all at
    the same scale and over the same (u, v) bounds so they compare at a glance."""
    b = _floats(v.get("bounds"))
    slices = v.get("slices") or []
    if len(b) != 4 or not slices:
        return None
    du, dv = max(b[2] - b[0], 1e-9), max(b[3] - b[1], 1e-9)
    n = len(slices)
    cols = min(n, 4)
    rows = -(-n // cols)
    gap = 6
    tile_w = min(max((max_width - gap * (cols - 1)) // cols, 96), 512)
    scale = min(tile_w * 0.9 / du, 512 * 0.9 / dv)
    tw, th = max(math.ceil(du * scale / 0.9), 32), max(math.ceil(dv * scale / 0.9), 32)
    img = _image(cols * tw + gap * (cols - 1), rows * th + gap * (rows - 1))
    p = _painter(img)
    for i, s in enumerate(slices):
        x0, y0 = (i % cols) * (tw + gap), (i // cols) * (th + gap)
        ou, ov = x0 + (tw - du * scale) / 2, y0 + (th - dv * scale) / 2
        p.save()
        p.setClipRect(QtCore.QRect(x0, y0, tw, th))
        for name, color in LAYERS:
            for region in ((s.get("layers") or {}).get(name) or {}).get("regions") or []:
                loops = [[(ou + (u - b[0]) * scale, ov + (b[3] - vv) * scale) for u, vv in _pairs(l)]
                         for l in region.get("loops") or []]
                path = _path(loops)
                p.setPen(QtCore.Qt.PenStyle.NoPen)
                p.setBrush(_color(color))
                p.drawPath(path)
                p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
                p.setPen(QtGui.QPen(_color(_darker(color)), 1))
                p.drawPath(path)
        p.restore()
        _frame(p, x0, y0, tw, th)
    p.end()
    return img


def render_sections(sections, max_width):
    """The three cuts of a `diff` reply (through the changed region, one per axis), side by side."""
    parts = [render_slices(sections.get(a) or {}, max_width // 3) for a in ("x", "y", "z")]
    parts = [x for x in parts if x is not None]
    return _row(parts, 10) if parts else None


def slice_legend(v):
    """How to read the picture of a `slice` reply."""
    slices = v.get("slices") or []
    n = len(slices)
    cols = min(max(n, 1), 4)
    offsets = ", ".join(json.dumps(s.get("offset")) for s in slices)
    if v.get("compared") is True:
        layers = "grey: in both states, green: added (only in `state`), red: removed (only in `before`)"
    else:
        layers = "blue: material"
    return ("Picture: %d cut(s), %d per row, left to right then down, at offsets %s along the normal. "
            "Each tile spans the same (u, v) bounds %s with u to the right and v up; %s."
            % (n, cols, offsets, json.dumps(v.get("bounds"), separators=(",", ":")), layers))


def without_outlines(v):
    """A `slice` or `diff` reply without the outlines, which the picture shows."""
    if isinstance(v, dict):
        return {k: without_outlines(x) for k, x in v.items() if k != "loops"}
    if isinstance(v, list):
        return [without_outlines(x) for x in v]
    return v


# ---- sketches -------------------------------------------------------------------------

def _xy(v):
    if isinstance(v, (list, tuple)) and len(v) >= 2 and all(isinstance(x, (int, float)) for x in v[:2]):
        return (float(v[0]), float(v[1]))
    return None


def _arc(c, r, a0, a1):
    n = max(math.ceil(abs(a1 - a0) / (2 * math.pi) * 96), 4)
    return [(c[0] + r * math.cos(a0 + (a1 - a0) * k / n), c[1] + r * math.sin(a0 + (a1 - a0) * k / n)) for k in range(n + 1)]


def _element(g):
    """("curve", points) or ("point", xy) of one element of a sketch reply, or None."""
    t = g.get("type")
    try:
        if t == "LineSegment":
            a, b = _xy(g["start"]), _xy(g["end"])
            return ("curve", [a, b]) if a and b else None
        if t == "Circle":
            return ("curve", _arc(_xy(g["center"]), float(g["radius"]), 0.0, 2 * math.pi))
        if t == "ArcOfCircle":
            a0, a1 = math.radians(g["start_angle"]), math.radians(g["end_angle"])
            while a1 <= a0:
                a1 += 2 * math.pi
            return ("curve", _arc(_xy(g["center"]), float(g["radius"]), a0, a1))
        if t == "Point":
            p = _xy(g["at"])
            return ("point", p) if p else None
        if t == "BSplineCurve":
            return ("curve", [q for q in map(_xy, g.get("poles") or []) if q])
    except (KeyError, TypeError, ValueError):
        return None
    a, b = _xy(g.get("start")), _xy(g.get("end"))
    return ("curve", [a, b]) if a and b else None


def render_sketch(sk, max_side):
    """A picture of a `sketch` reply (asked with outlines): its closed profiles filled, its
    elements over them (black when the sketch is fully constrained, orange for construction),
    points as dots; x to the right, y up, at one scale. None for an empty sketch."""
    elements = []
    for g in sk.get("geometry") or []:
        e = _element(g)
        if e is not None:
            elements.append((e, g.get("construction") is True))
    profiles = []
    for pr in sk.get("profiles") or []:
        loops = [_pairs(pr.get("outer"))] + [_pairs(l) for l in pr.get("inner") or []]
        profiles.append(loops)
    pts = []
    for (kind, data), _ in elements:
        pts.extend(data if kind == "curve" else [data])
    if not pts:
        return None
    lo = (min(x for x, _ in pts), min(y for _, y in pts))
    hi = (max(x for x, _ in pts), max(y for _, y in pts))
    pad = max(max(hi[0] - lo[0], hi[1] - lo[1]) * 0.06, 1.0)
    lo, hi = (lo[0] - pad, lo[1] - pad), (hi[0] + pad, hi[1] + pad)
    scale = min(max_side / (hi[0] - lo[0]), max_side / (hi[1] - lo[1]))
    w, h = max(math.ceil((hi[0] - lo[0]) * scale), 32), max(math.ceil((hi[1] - lo[1]) * scale), 32)
    img = _image(w, h)
    p = _painter(img)

    def px(q):
        return ((q[0] - lo[0]) * scale, (hi[1] - q[1]) * scale)

    p.setPen(QtCore.Qt.PenStyle.NoPen)
    p.setBrush(_color(PROFILE))
    for loops in profiles:
        p.drawPath(_path([[px(q) for q in l] for l in loops]))
    line = CONSTRAINED if sk.get("fully_constrained") is True else ELEMENT
    for (kind, data), construction in elements:
        c = _color(CONSTRUCTION if construction else line)
        if kind == "curve":
            pen = QtGui.QPen(c, 2)
            if construction:
                pen.setDashPattern([3, 3])
            p.setPen(pen)
            p.setBrush(QtCore.Qt.BrushStyle.NoBrush)
            p.drawPolyline(QtGui.QPolygonF([QtCore.QPointF(*px(q)) for q in data]))
        else:
            x, y = px(data)
            p.setPen(QtCore.Qt.PenStyle.NoPen)
            p.setBrush(c)
            p.drawRect(QtCore.QRectF(x - 2, y - 2, 5, 5))
    p.end()
    p = QtGui.QPainter(img)
    _frame(p, 0, 0, w, h)
    p.end()
    return img


def sketch_legend(sk):
    """How to read the picture of a sketch."""
    lines = "black: fully constrained" if sk.get("fully_constrained") is True else "blue: not fully constrained yet"
    return ("Picture: sketch %s in its own (x, y), x to the right and y up, all at one scale. Orange fill: the closed "
            "profiles an extrude takes; lines: its elements, %s; dashed orange: construction; dots: points."
            % (sk.get("label") or "?", lines))


def without_profile_outlines(v):
    """A sketch reply without its profiles' outlines, which the picture shows."""
    v = json.loads(json.dumps(v))
    sk = v if "profiles" in v else v.get("sketch")
    if isinstance(sk, dict):
        for pr in sk.get("profiles") or []:
            if isinstance(pr, dict):
                for k in ("outer", "inner", "mesh"):
                    pr.pop(k, None)
    return v


# ---- validate -------------------------------------------------------------------------

def render_places(v, tile):
    """The close-up cuts that come with the first places of a `validate` reply, side by side,
    and how to read them: (image, legend), or None."""
    tiles, legend = [], []
    for pl in v.get("places") or []:
        section, box = pl.get("section") or {}, pl.get("view_box")
        pic = render_slices(section, tile)
        if pic is None or not isinstance(box, list):
            continue
        n = section.get("normal") or []
        offset = ((section.get("slices") or [{}])[0]).get("offset")
        axis = next((a for a, k in zip("xyz", range(3)) if len(n) > k and isinstance(n[k], (int, float)) and n[k] > 0.999), None)
        plane = "%s = %s" % (axis, json.dumps(offset)) if axis else "normal %s . p = %s" % (json.dumps(n), json.dumps(offset))
        wide = (box[3] if len(box) > 3 else 0.0) - (box[0] if box else 0.0)
        legend.append("place %s cut by the plane %s, a box %.3f mm wide around it" % (json.dumps(pl.get("id")), plane, wide))
        tiles.append(pic)
    if not tiles:
        return None
    text = ("Picture: a close look at the first places, left to right, each at its own scale: %s. Blue: material. "
            "For another look at a place, call slice with its view_box as box." % "; ".join(legend))
    return _row(tiles, 10), text


def without_sections(v):
    """A `validate` reply without the cuts, which the picture shows."""
    v = json.loads(json.dumps(v))
    for pl in v.get("places") or []:
        if isinstance(pl, dict):
            pl.pop("section", None)
    return v
