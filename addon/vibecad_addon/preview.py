"""Previews of a feature that is not made yet, drawn straight into a 3D view's scene graph.

The marking menu's size box shows what Enter would make while the size is typed: the solid a
feature adds as a faint blue tint with a blue outline, or the one it cuts away in red, so the
part shows through. The shapes are built here from the document's shapes with the Part API
(an extrude is the sketch's face swept along its normal, a revolve that face turned about the
axis, a primitive the solid at its place), never as objects of the document: a preview leaves
no undo step and changes nothing, and a size FreeCAD cannot take is only an error to show.
"""
import numpy as np

import FreeCAD
import Part
from pivy import coin

BLUE = (0.118, 0.471, 0.902)  # #1e78e6, the marking menu's lit colour
RED = (0.86, 0.16, 0.16)
# How much of the part shows through the tint.
TRANSPARENCY = 0.72


def _worker_module():
    from . import core
    return core.W


def tolerance(shape):
    """Deflection for tessellating `shape`: a thousandth of its size, as the worker's outlines."""
    bb = shape.BoundBox
    if bb.isValid() and 0 < bb.DiagonalLength < 1e30:
        return max(bb.DiagonalLength * 0.001, 1e-4)
    return 0.01


def mesh_of_shape(shape):
    """(points (n, 3), triangles (m, 3)) of every face of `shape`, in the shape's coordinates."""
    tol = tolerance(shape)
    points, tris, base = [], [], 0
    for f in shape.Faces:
        try:
            pts, idx = f.tessellate(tol)
        except Exception:
            continue
        if not idx:
            continue
        points.append(np.array([(p.x, p.y, p.z) for p in pts], dtype=np.float32))
        tris.append(np.asarray(idx, dtype=np.int32) + base)
        base += len(pts)
    if not points:
        return np.zeros((0, 3), np.float32), np.zeros((0, 3), np.int32)
    return np.concatenate(points), np.concatenate(tris)


def mesh_of_faces(faces):
    """The same from the worker's [{"points", "triangles"}] (what `fillet_preview` answers)."""
    points, tris, base = [], [], 0
    for f in faces or []:
        pts = np.asarray(f.get("points") or [], dtype=np.float32).reshape(-1, 3)
        idx = np.asarray(f.get("triangles") or [], dtype=np.int32).reshape(-1, 3)
        if not len(pts) or not len(idx):
            continue
        points.append(pts)
        tris.append(idx + base)
        base += len(pts)
    if not points:
        return np.zeros((0, 3), np.float32), np.zeros((0, 3), np.int32)
    return np.concatenate(points), np.concatenate(tris)


def outline_of_shape(shape):
    """The edges of `shape` as polylines [(k, 3) arrays], for the preview's outline."""
    tol = tolerance(shape)
    lines = []
    for e in shape.Edges:
        try:
            pts = e.discretize(Deflection=tol)
        except Exception:
            continue
        if len(pts) >= 2:
            lines.append(np.array([(p.x, p.y, p.z) for p in pts], dtype=np.float32))
    return lines


def outline_of_mesh(points, tris):
    """The boundary of a triangle mesh (edges used by one triangle), for faces without a shape."""
    if not len(tris):
        return []
    e = np.concatenate([tris[:, [0, 1]], tris[:, [1, 2]], tris[:, [2, 0]]])
    e.sort(axis=1)
    uniq, counts = np.unique(e, axis=0, return_counts=True)
    return [points[pair] for pair in uniq[counts == 1]]


def scene_node(points, tris, lines, cut=False):
    """A separator drawing the triangles tinted and the lines solid, over the model (no depth
    test, so a cut inside the material shows too), never picked."""
    sep = coin.SoSeparator()
    sep.setName("VibeCADPreview")
    pick = coin.SoPickStyle()
    pick.style = coin.SoPickStyle.UNPICKABLE
    sep.addChild(pick)
    if hasattr(coin, "SoDepthBuffer"):
        depth = coin.SoDepthBuffer()
        depth.test = False
        depth.write = False
        sep.addChild(depth)
    color = RED if cut else BLUE
    if len(tris):
        faces = coin.SoSeparator()
        hints = coin.SoShapeHints()
        hints.vertexOrdering = coin.SoShapeHints.UNKNOWN_ORDERING
        hints.shapeType = coin.SoShapeHints.UNKNOWN_SHAPE_TYPE
        faces.addChild(hints)
        mat = coin.SoMaterial()
        mat.diffuseColor.setValue(*color)
        mat.emissiveColor.setValue(*(c * 0.35 for c in color))
        mat.transparency.setValue(TRANSPARENCY)
        faces.addChild(mat)
        coords = coin.SoCoordinate3()
        coords.point.setValues(0, len(points), points.tolist())
        faces.addChild(coords)
        fs = coin.SoIndexedFaceSet()
        idx = np.hstack([tris, np.full((len(tris), 1), -1, np.int32)]).ravel()
        fs.coordIndex.setValues(0, len(idx), idx.tolist())
        faces.addChild(fs)
        sep.addChild(faces)
    if lines:
        edges = coin.SoSeparator()
        light = coin.SoLightModel()
        light.model = coin.SoLightModel.BASE_COLOR
        edges.addChild(light)
        mat = coin.SoMaterial()
        mat.diffuseColor.setValue(*color)
        edges.addChild(mat)
        style = coin.SoDrawStyle()
        style.lineWidth = 2
        edges.addChild(style)
        coords = coin.SoCoordinate3()
        allpts = np.concatenate(lines)
        coords.point.setValues(0, len(allpts), allpts.tolist())
        edges.addChild(coords)
        ls = coin.SoLineSet()
        ls.numVertices.setValues(0, len(lines), [len(x) for x in lines])
        edges.addChild(ls)
        sep.addChild(edges)
    return sep


class Drawn:
    """One preview in a view's scene graph: `show` replaces what it draws, `clear` takes it out."""

    def __init__(self, view):
        self.view = view
        self.node = None

    def _root(self):
        try:
            return self.view.getSceneGraph()
        except Exception:
            return None

    def show(self, node):
        self.clear()
        root = self._root()
        if root is not None and node is not None:
            root.addChild(node)
            self.node = node

    def clear(self):
        if self.node is None:
            return
        root = self._root()
        if root is not None:
            i = root.findChild(self.node)
            if i >= 0:
                root.removeChild(i)
        self.node = None

    def present(self):
        """Whether the preview is in the view's scene graph now."""
        root = self._root()
        return self.node is not None and root is not None and root.findChild(self.node) >= 0


# ---- shapes ------------------------------------------------------------------------------

def _placed(o):
    """(shape with the object's own placement, matrix of the groups above it) of `o`."""
    placed = _worker_module().placed_shape(o)
    if placed is None:
        raise ValueError("%s has no shape" % o.Label)
    return placed[0], placed[1]


def sketch_face(sketch):
    """(face of the sketch's closed outlines, its normal, matrix into document coordinates);
    holes inside outlines stay holes, as PartDesign makes them."""
    shape, m = _placed(sketch)
    wires = [w for w in shape.Wires if w.isClosed()]
    if not wires:
        raise ValueError("%s has no closed outline" % sketch.Label)
    try:
        face = Part.makeFace(wires, "Part::FaceMakerBullseye")
    except Exception:
        face = Part.Face(Part.Compound(wires), "Part::FaceMakerBullseye")
    if face.isNull() or not face.Faces:
        raise ValueError("%s: its outlines make no face" % sketch.Label)
    normal = sketch.Placement.Rotation.multVec(FreeCAD.Vector(0, 0, 1))
    return face, normal, m


def _moved(shape, m):
    out = shape.copy()
    if not m.isUnity():
        out.transformShape(m)
    return out


def extrude_shape(sketch, distance):
    """The solid an extrude of `sketch` by `distance` adds (above 0) or cuts (below), in
    document coordinates: its face swept along the sketch's normal, as the Pad, Pocket or
    Extrusion the worker makes."""
    face, normal, m = sketch_face(sketch)
    return _moved(face.extrude(normal * distance), m)


def axis_line(sketch, axis):
    """(point, direction) of a revolve's axis in the sketch's coordinates: "V" and "H" the
    sketch's own axes, "X", "Y", "Z" the origin's (its body's, or the document's for a sketch
    outside a body)."""
    pl = sketch.Placement
    if axis == "V":
        return pl.Base, pl.Rotation.multVec(FreeCAD.Vector(0, 1, 0))
    if axis == "H":
        return pl.Base, pl.Rotation.multVec(FreeCAD.Vector(1, 0, 0))
    return FreeCAD.Vector(), FreeCAD.Vector(*_worker_module().BASE_AXES[axis])


def revolve_shape(sketch, axis, angle):
    """The solid a revolve of `sketch` about `axis` ("V", "H", "X", "Y", "Z") by `angle`
    degrees makes, in document coordinates."""
    face, _, m = sketch_face(sketch)
    base, d = axis_line(sketch, axis)
    if d.Length < 1e-12:
        raise ValueError("no axis")
    # A turn of 360 degrees from a face on the axis is a solid of revolution; OCC wants the
    # full turn given as such to close it.
    return _moved(face.revolve(base, d, angle), m)


PRIMITIVE_SIZES = {
    # kind: the sizes the request takes, in the order the worker names them, with the values
    # the marking menu uses for those the size box does not set (VibeCAD's dialog defaults).
    "box": (("length", 20.0), ("width", 20.0), ("height", 20.0)),
    "cylinder": (("radius", 10.0), ("height", 20.0)),
    "sphere": (("radius", 10.0),),
    "torus": (("radius", 20.0), ("radius2", 5.0)),
}


def plane_placement(doc, ref):
    """Where a primitive made "new" on `ref` stands, in document coordinates: the origin, an
    origin plane {"base": "XY"}, or a construction plane {"obj"}. The worker attaches the new
    solid to the plane (ObjectXY, no offset), and FreeCAD's attacher takes the plane's own
    Placement, without the body's above it: so does the preview, to show where Enter puts it."""
    W = _worker_module()
    if ref is None:
        return FreeCAD.Placement()
    if "base" in ref:
        return FreeCAD.Placement(FreeCAD.Vector(), FreeCAD.Rotation(*W.BASE_PLANES[ref["base"]]))
    return doc.getObject(ref["obj"]).Placement


def primitive_shape(kind, sizes, placement):
    """The solid of a primitive `kind` with `sizes` {name: value}, placed."""
    if kind == "box":
        s = Part.makeBox(sizes["length"], sizes["width"], sizes["height"])
    elif kind == "cylinder":
        s = Part.makeCylinder(sizes["radius"], sizes["height"])
    elif kind == "sphere":
        s = Part.makeSphere(sizes["radius"])
    elif kind == "torus":
        if sizes["radius2"] >= sizes["radius"]:
            raise ValueError("the tube's radius (%g) must be below the ring's (%g)" % (sizes["radius2"], sizes["radius"]))
        s = Part.makeTorus(sizes["radius"], sizes["radius2"])
    else:
        raise ValueError("no primitive %r" % kind)
    s.Placement = placement.multiply(s.Placement)
    return s


def node_for_shape(shape, cut=False):
    pts, tris = mesh_of_shape(shape)
    return scene_node(pts, tris, outline_of_shape(shape), cut)


def node_for_faces(faces, cut=False):
    pts, tris = mesh_of_faces(faces)
    return scene_node(pts, tris, outline_of_mesh(pts, tris), cut)
