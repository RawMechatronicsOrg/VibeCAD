"""The modelling commands (planes, extrude, fillet, mirror, patterns, copy, delete) against a
real FreeCAD, on the example plate (a PartDesign body: a pad and a pocket).

    python worker/test_modelling.py [examples/plate.FCStd]

Each step is undone at the end of its test, so every test starts from the file as it is.
"""
import array
import os
import sys

from test_worker import Client

HERE = os.path.dirname(os.path.abspath(__file__))
PLATE = os.path.join(HERE, "..", "examples", "plate.FCStd")


class Session:
    def __init__(self, path):
        self.cl = Client()
        self.cl.call("open", path=path)
        self.base_undo = self.tree()["undo"]

    def call(self, cmd, **kw):
        return self.cl.call(cmd, **kw)[0]

    def fails(self, cmd, **kw):
        try:
            self.cl.call(cmd, **kw)
        except RuntimeError as e:
            return str(e).splitlines()[0]
        raise AssertionError("%s %r did not fail" % (cmd, kw))

    def tree(self):
        t = self.call("tree")
        t["by_name"] = {n["name"]: n for n in t["nodes"]}
        return t

    def scene(self):
        s = self.cl.scene()
        assert not s["cancelled"]
        return s

    def drawn(self):
        """Objects drawn, and the box of everything."""
        s = self.scene()
        return sorted(i["obj"] for i in s["instances"]), s["bbox"]

    def top_face(self, obj):
        """The name of `obj`'s face that lies flat at the top of its mesh, from the scene."""
        final, _ = self.cl.call("scene")
        boxes = self.cl.partials[0][0]
        k = next(i["mesh"] for i in boxes["instances"] if i["obj"] == obj)
        for rep, payload in self.cl.partials[1:]:
            for m in rep.get("meshes", []) if rep["stream"] == "meshes" else []:
                if m["index"] != k:
                    continue
                blob = payload[m["offset"]:m["offset"] + m["size"]]
                n, t = m["points"], m["triangles"]
                pos = array.array("f", blob[:12 * n])
                tri = array.array("I", blob[12 * n:12 * n + 12 * t])
                face_of = array.array("I", blob[24 * n // 2 + 12 * t:12 * n + 16 * t])
                top = max(pos[2::3])
                flat = {}
                for i in range(t):
                    z = [pos[3 * tri[3 * i + j] + 2] for j in range(3)]
                    flat[face_of[i]] = flat.get(face_of[i], True) and all(abs(v - top) < 1e-4 for v in z)
                return "Face%d" % (next(f for f, ok in flat.items() if ok) + 1)
        raise AssertionError("no mesh for " + obj)

    def undo_all(self):
        while self.tree()["undo"] > self.base_undo:
            self.call("undo")


def close(a, b, tol=1e-3):
    return all(abs(x - y) <= tol for x, y in zip(a, b))


def test_plane(s):
    drawn, bbox = s.drawn()
    assert drawn == ["Pocket"], drawn
    # On the top face (Face5 faces +Z at z = 6), 4 mm up.
    r = s.call("datum_plane", ref={"obj": "Pocket", "sub": "Face5"}, offset=4.0)
    name = r["created"]
    t = s.tree()
    node = t["by_name"][name]
    assert name in t["by_name"]["Body"]["children"], "the plane goes into the body"
    assert all(abs(c[2] - 10.0) < 1e-6 for c in node["plane"]), node["plane"]
    # A square over the part, centred where the part's centre falls on it.
    xs, ys = [c[0] for c in node["plane"]], [c[1] for c in node["plane"]]
    assert abs(sum(xs) / 4 - 40.0) < 1e-6 and abs(sum(ys) / 4 - 25.0) < 1e-6, node["plane"]
    assert 50.0 < max(xs) - min(xs) < 200.0, node["plane"]
    # Drawn by the window from its corners, not tessellated: the scene's box stays the part's.
    drawn2, bbox2 = s.drawn()
    assert drawn2 == drawn and close(bbox2, bbox), (drawn2, bbox2)
    # Its offset is a number in the property panel and moves it.
    props = {p["name"]: p for p in s.call("props", obj=name)["props"]}
    assert props["AttachmentOffset.z"]["value"] == 4.0, props.get("AttachmentOffset.z")
    s.call("set_prop", obj=name, prop="AttachmentOffset.z", value=-1.0)
    assert all(abs(c[2] - 5.0) < 1e-6 for c in s.tree()["by_name"][name]["plane"])
    # On an origin plane: in the selection's body; with no selection, free in the document.
    r = s.call("datum_plane", ref={"base": "XZ"}, offset=10.0, context="Pocket")
    assert r["created"] in s.tree()["by_name"]["Body"]["children"]
    r = s.call("datum_plane", ref={"base": "YZ"}, offset=25.0, angle=0.0)
    assert r["created"] in s.tree()["roots"]
    assert all(abs(c[0] - 25.0) < 1e-6 for c in s.tree()["by_name"][r["created"]]["plane"])
    # A curved face is not a plane.
    err = s.fails("datum_plane", ref={"obj": "Pocket", "sub": "Face7"})
    assert "not flat" in err, err
    s.undo_all()
    # A face as the window draws its push-pull handle: centre, outward normal, triangles.
    f = s.call("face", obj="Pocket", sub="Face5")
    assert f["planar"] and close(f["normal"], [0, 0, 1]) and abs(f["center"][2] - 6.0) < 1e-6, f
    # The plate's middle is in its hole (radius 8 about 40, 25): the handle stands on the face.
    assert (f["center"][0] - 40) ** 2 + (f["center"][1] - 25) ** 2 > 8 ** 2, f["center"]
    assert f["triangles"] and all(abs(p[2] - 6.0) < 1e-6 for p in f["points"])
    f = s.call("face", obj="Pocket", sub="Face4")
    assert close(f["normal"], [0, 0, -1]), f
    print("plane: on a face, offset edited, on origin planes, curved face refused")
    return name


def test_extrude(s):
    r = s.call("extrude", obj="Pocket", sub="Face5", distance=3.0)
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]], ("only the new tip is drawn", drawn)
    assert abs(bbox[5] - 9.0) < 1e-6, bbox
    s.undo_all()
    r = s.call("extrude", obj="Pocket", sub="Face5", distance=-2.0)
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and abs(bbox[5] - 4.0) < 1e-6, (drawn, bbox)
    s.undo_all()
    # A sketch from the tree: its circle becomes a boss in the hole; the sketch stays hidden.
    r = s.call("extrude", obj="HoleSketch", distance=2.0)
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and not s.tree()["by_name"]["HoleSketch"]["visible"], drawn
    err = s.fails("extrude", obj="Pocket", sub="Face7", distance=1.0)
    assert "not flat" in err, err
    err = s.fails("extrude", obj="Pocket", sub="Face5", distance=0.0)
    assert "zero" in err, err
    s.undo_all()
    drawn, bbox = s.drawn()
    assert drawn == ["Pocket"] and abs(bbox[5] - 6.0) < 1e-6, ("undo shows the old tip again", drawn, bbox)
    # A cut through everything undoes itself: nothing is left behind.
    before = s.tree()
    err = s.fails("extrude", obj="Pocket", sub="Face5", distance=-50.0)
    after = s.tree()
    assert sorted(after["by_name"]) == sorted(before["by_name"]) and after["undo"] == before["undo"], err
    assert "no solid" in err, err
    err = s.fails("fillet", obj="Pocket", subs=["Face5"], size=50.0)
    assert s.tree()["undo"] == before["undo"], err
    print("extrude: pull up, cut down, refusals, undo; failed steps leave nothing (%s)" % err)


def test_fillet(s):
    r = s.call("fillet", obj="Pocket", subs=["Face5"], size=1.0)
    drawn, _ = s.drawn()
    assert drawn == [r["created"]], drawn
    r = s.call("fillet", obj="Pocket", subs=["Face4"], size=0.5, chamfer=True)
    assert s.tree()["by_name"][r["created"]]["type"] == "PartDesign::Chamfer"
    s.undo_all()
    # Edges, as the window picks them: the four vertical ones of the plate.
    got = s.call("edges", obj="Pocket")
    edges = got["edges"]
    assert len(edges) > 12, len(edges)
    # Corners, as the window picks them: the plate's eight, each where three edges end.
    corners = [v for v in got["vertices"] if v["at"][0] in (0.0, 80.0) and v["at"][1] in (0.0, 50.0)]
    assert len(corners) == 8, got["vertices"]
    by_index = {e["i"] - 1: e for e in edges}
    for v in corners:
        assert len(v["edges"]) == 3, v
        for k in v["edges"]:
            ends = [by_index[k]["points"][0], by_index[k]["points"][-1]]
            assert any(close(p, v["at"]) for p in ends), (v, by_index[k]["points"])
    vertical = [e for e in edges if len(e["points"]) == 2 and abs(e["points"][0][2] - e["points"][1][2]) > 5.9
                and e["mid"][0] in (0.0, 80.0)]  # not the hole's seam
    assert len(vertical) == 4, [e["points"] for e in edges]
    for e in vertical:
        assert len(e["faces"]) == 2, e
        x, y = e["mid"][0], e["mid"][1]
        # Out of the corner: away from the plate's middle, flat.
        assert e["out"][0] * (x - 40) > 0 and e["out"][1] * (y - 25) > 0 and abs(e["out"][2]) < 1e-6, e
        assert e["convex"], e
    # An L: its inside corner goes in, the others stick out.
    s.call("script", code='show(Part.makeBox(20, 20, 10).fuse(Part.makeBox(10, 40, 10)).removeSplitter(), "L")')
    upright = [e for e in s.call("edges", obj="L")["edges"] if abs(e["points"][0][2] - e["points"][-1][2]) > 9.9]
    inside = [e["convex"] for e in upright if close(e["mid"][:2], [10, 20])]
    assert inside == [False] and sum(e["convex"] for e in upright) == len(upright) - 1, upright
    s.undo_all()
    # The preview the handle shows while dragged: the four rounds, or the four bevels, only.
    undo_before = s.tree()["undo"]
    subs = ["Edge%d" % e["i"] for e in vertical]
    for chamfer in (False, True):
        p = s.call("fillet_preview", obj="Pocket", subs=subs, size=5.0, chamfer=chamfer)
        assert len(p["faces"]) == 4, [len(f["points"]) for f in p["faces"]]
        for f in p["faces"]:
            # Each lies in a corner, within 5 mm of it, over the plate's height.
            xs, ys, zs = zip(*f["points"])
            assert min(min(xs), 80 - max(xs)) < 1e-6 and max(xs) - min(xs) <= 5 + 1e-6, xs
            assert max(ys) - min(ys) <= 5 + 1e-6 and min(zs) > -1e-6 and max(zs) < 6 + 1e-6, (ys, zs)
    assert s.tree()["undo"] == undo_before, "a preview is no step"
    err = s.fails("fillet_preview", obj="Pocket", subs=subs, size=40.0)
    print("fillet preview: four rounds, four bevels; too large refused (%s)" % err)
    r = s.call("fillet", obj="Pocket", subs=subs, size=5.0)
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and close(bbox, [0, 0, 0, 80, 50, 6]), (drawn, bbox)
    s.undo_all()
    err = s.fails("fillet", obj="Pocket", subs=[], size=1.0)
    assert "pick the edges" in err, err
    print("fillet and chamfer of a face's edges, fillet of four picked edges")


def test_mirror(s):
    _, bbox = s.drawn()
    r = s.call("mirror", obj="Pocket", plane={"base": "YZ"})
    drawn, bbox2 = s.drawn()
    assert sorted(drawn) == sorted(["Pocket", r["created"]]), drawn
    assert close(bbox2, [-80, 0, 0, 80, 50, 6]), bbox2
    s.undo_all()
    # Joined into the body, across its right face (Face3, x = 80).
    r = s.call("mirror", obj="Pocket", plane={"obj": "Pocket", "sub": "Face3"}, join=True)
    drawn, bbox3 = s.drawn()
    assert drawn == [r["created"]] and close(bbox3, [0, 0, 0, 160, 50, 6]), (drawn, bbox3)
    s.undo_all()
    # Across a construction plane.
    plane = s.call("datum_plane", ref={"base": "XZ"}, offset=0.0)["created"]
    r = s.call("mirror", obj="Body", plane={"obj": plane})
    _, bbox4 = s.drawn()
    assert close(bbox4, [0, -50, 0, 80, 50, 6]), bbox4
    s.undo_all()
    print("mirror: new solid across an origin plane, joined across a face, across a construction plane")


def test_patterns(s):
    r = s.call("pattern", obj="Pocket", kind="circular", axis={"base": "Z"}, count=4, angle=360.0)
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and close(bbox, [-80, -80, 0, 80, 80, 6]), (drawn, bbox)
    s.undo_all()
    # About the hole: its round face stands for its axis.
    r = s.call("pattern", obj="Pocket", kind="circular", axis={"obj": "Pocket", "sub": "Face7"}, count=3)
    assert s.drawn()[0] == [r["created"]]
    s.undo_all()
    err = s.fails("pattern", obj="Pocket", kind="circular", axis={"obj": "Pocket", "sub": "Face5"}, count=3)
    assert "no axis" in err, err
    # Three copies 100 apart along X: separate solids, all kept.
    r = s.call("pattern", obj="Pocket", kind="linear", axis={"base": "X"}, count=3, spacing=100.0)
    _, bbox = s.drawn()
    assert close(bbox, [0, 0, 0, 280, 50, 6]), bbox
    s.undo_all()
    # Along the normal of the top face.
    s.call("pattern", obj="Pocket", kind="linear", axis={"obj": "Pocket", "sub": "Face5"}, count=2, spacing=10.0)
    _, bbox = s.drawn()
    assert close(bbox, [0, 0, 0, 80, 50, 16]), bbox
    s.undo_all()
    print("patterns: circular about Z and about a hole, linear along X and a face normal")


def test_copy_delete(s):
    r = s.call("copy", obj="Pocket", offset=[0, 100, 0])
    copy = r["created"]
    drawn, bbox = s.drawn()
    assert len(drawn) == 2 and close(bbox, [0, 0, 0, 80, 150, 6]), (drawn, bbox)
    t = s.tree()
    assert t["by_name"][copy]["type"] == "PartDesign::Body" and copy in t["roots"]
    hidden = [n for n in t["by_name"][copy]["children"] if not t["by_name"][n]["visible"]]
    assert hidden, "the copy's sketches and earlier features stay hidden"
    # A copy is a body like any other: extrude it.
    tip = [i["obj"] for i in s.scene()["instances"] if i["obj"] != "Pocket"][0]
    s.call("extrude", obj=tip, sub="Face5", distance=2.0)
    s.call("delete", obj=copy)
    assert copy not in s.tree()["by_name"]
    assert s.drawn()[0] == ["Pocket"]
    link = s.call("copy", obj="Body", offset=[100, 0, 0], linked=True)["created"]
    _, bbox = s.drawn()
    assert close(bbox, [0, 0, 0, 180, 50, 6]), bbox
    # The body is in use by the link: refused, nothing changes.
    err = s.fails("delete", obj="Body")
    assert "used by" in err, err
    s.call("delete", obj=link)
    # A feature in the middle of the body: the next one then builds on what was before.
    m = s.call("mirror", obj="Pocket", plane={"base": "YZ"}, join=True)["created"]
    s.call("extrude", obj="Pocket", sub="Face5", distance=1.0)
    r = s.call("delete", obj=m)
    drawn, bbox = s.drawn()
    assert close(bbox, [0, 0, 0, 80, 50, 7]) and not r["broken"], (drawn, bbox, r)
    s.undo_all()
    # One that extrudes its face uses it.
    m = s.call("mirror", obj="Pocket", plane={"base": "YZ"}, join=True)["created"]
    s.call("extrude", obj=m, sub=s.top_face(m), distance=1.0)
    err = s.fails("delete", obj=m)
    assert "used by" in err, err
    s.undo_all()
    # A plain solid (here a mirror image) becomes the base of a new body when it gets a feature.
    solid = s.call("mirror", obj="Pocket", plane={"base": "YZ"})["created"]
    pad = s.call("extrude", obj=solid, sub=s.top_face(solid), distance=2.0)["created"]
    drawn, bbox = s.drawn()
    assert sorted(drawn) == sorted(["Pocket", pad]) and close(bbox, [-80, 0, 0, 80, 50, 8]), (drawn, bbox)
    s.undo_all()
    print("copy (independent and linked), delete (body, link, middle feature), refused while used")


def volume(s, name):
    """The volume of an object's shape, measured by a script that changes nothing."""
    return s.call("script", code="result = doc.getObject(%r).Shape.Volume" % name)["result"]


def box_of(s, name):
    """An object's box in document coordinates, measured by a script."""
    code = "b = doc.getObject(%r).Shape.optimalBoundingBox(); result = [b.XMin, b.YMin, b.ZMin, b.XMax, b.YMax, b.ZMax]"
    return s.call("script", code=code % name)["result"]


def sketch(s, plane, *add, context=None):
    """A sketch on `plane` with the elements `add` (sketch_edit's "add"); its name."""
    name = s.call("new_sketch", plane=plane, context=context)["created"]
    s.call("sketch_edit", obj=name, add=list(add))
    return name


def free_plane(s, base, offset=0.0):
    """A construction plane outside any body, so that sketches on it are free."""
    return {"obj": s.call("datum_plane", ref={"base": base}, offset=offset)["created"]}


def body_plane(s, base, offset=0.0):
    """A construction plane in the plate's body."""
    return {"obj": s.call("datum_plane", ref={"base": base}, offset=offset, context="Pocket")["created"]}


def rect(x0, y0, x1, y1):
    return {"type": "rectangle", "corner": [x0, y0], "opposite": [x1, y1]}


def test_revolve(s):
    pi = 3.141592653589793
    # In the body: a 30 x 10 rectangle on XZ, from the Z axis out, turned all round Z: a disc
    # joined to the plate (sketch x is X, sketch y is Z on the XZ plane).
    sk = sketch(s, {"base": "XZ"}, rect(0, 0, 30, 10), context="Pocket")
    r = s.call("revolve", obj=sk, axis={"base": "Z"})
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "PartDesign::Revolution" and r["created"] in t["by_name"]["Body"]["children"]
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and close(bbox, [-30, -30, 0, 80, 50, 10]), (drawn, bbox)
    assert not s.tree()["by_name"][sk]["visible"], "the sketch is hidden under the revolve"
    s.call("undo")
    assert sorted(s.drawn()[0]) == sorted(["Pocket", sk]), "one step: undo takes it away, the sketch shows again"
    # A quarter turn cut away (a Groove): a ring 10..20 out, 2..6 up, over 90 degrees.
    sk2 = sketch(s, {"base": "XZ"}, rect(10, 2, 20, 6), context="Pocket")
    before = volume(s, "Pocket")
    r = s.call("revolve", obj=sk2, axis={"base": "Z"}, angle=90.0, cut=True)
    assert s.tree()["by_name"][r["created"]]["type"] == "PartDesign::Groove"
    cut = before - volume(s, r["created"])
    assert abs(cut - pi * (20 ** 2 - 10 ** 2) * 4 / 4) < 1e-3, cut
    s.undo_all()
    # A free sketch: a Part Revolution. A ring about Z, then a cylinder about the sketch's own
    # line on the Z axis (the edge the window picks).
    plane = free_plane(s, "XZ")
    sk = sketch(s, plane, rect(100, 0, 110, 10))
    r = s.call("revolve", obj=sk, axis={"base": "Z"})
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "Part::Revolution" and r["created"] in t["roots"], t["by_name"][r["created"]]
    assert abs(volume(s, r["created"]) - pi * (110 ** 2 - 100 ** 2) * 10) < 1e-2
    assert not t["by_name"][sk]["visible"]
    s.call("undo")
    sk = sketch(s, plane, rect(0, 0, 10, 10))
    edge = next(e for e in s.call("edges", obj=sk)["edges"]
                if all(abs(p[0]) < 1e-6 for p in e["points"]))
    r = s.call("revolve", obj=sk, axis={"obj": sk, "sub": "Edge%d" % edge["i"]}, angle=-180.0)
    assert abs(volume(s, r["created"]) - pi * 100 * 10 / 2) < 1e-2
    s.undo_all()
    # Refused: no angle, an open curve, a cut outside a body, no axis.
    plane = free_plane(s, "XZ")
    open_sk = sketch(s, plane, {"type": "line", "start": [0, 0], "end": [5, 5]})
    assert "open curve" in s.fails("revolve", obj=open_sk, axis={"base": "Z"})
    s.call("undo")
    closed = sketch(s, plane, rect(0, 0, 10, 10))
    assert "angle" in s.fails("revolve", obj=closed, axis={"base": "Z"}, angle=0.0)
    assert "no body" in s.fails("revolve", obj=closed, axis={"base": "Z"}, cut=True)
    assert "axis" in s.fails("revolve", obj=closed, axis={})
    s.undo_all()
    print("revolve: in a body (all round, a quarter groove), free (about Z, about its own line), refusals")


def test_loft(s):
    # In the body: a 20 x 20 square on the plate's top (z = 6) to a circle 14 mm higher.
    low = sketch(s, body_plane(s, "XY", 6.0), rect(30, 15, 50, 35))
    high = sketch(s, body_plane(s, "XY", 20.0), {"type": "circle", "center": [40, 25], "radius": 5})
    r = s.call("loft", sections=[{"obj": low}, {"obj": high}])
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "PartDesign::AdditiveLoft"
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and close(bbox, [0, 0, 0, 80, 50, 20]), (drawn, bbox)
    assert not t["by_name"][low]["visible"] and not t["by_name"][high]["visible"]
    smooth = volume(s, r["created"])
    s.call("undo")
    r = s.call("loft", sections=[{"obj": low}, {"obj": high}], ruled=True)
    props = {p["name"]: p.get("value") for p in s.call("props", obj=r["created"])["props"]}
    assert props["Ruled"] is True, props.get("Ruled")
    s.undo_all()
    # Free sketches: a Part Loft through three, in order.
    a = sketch(s, free_plane(s, "XY", 100.0), rect(0, 0, 10, 10))
    b = sketch(s, free_plane(s, "XY", 110.0), {"type": "circle", "center": [5, 5], "radius": 3})
    c = sketch(s, free_plane(s, "XY", 120.0), rect(2, 2, 8, 8))
    r = s.call("loft", sections=[{"obj": a}, {"obj": b}, {"obj": c}])
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "Part::Loft" and r["created"] in t["roots"]
    _, bbox = s.drawn()
    assert abs(bbox[2] - 0.0) < 1e-6 and abs(bbox[5] - 120.0) < 1e-6, bbox
    assert volume(s, r["created"]) > 0
    # Refused: one section; sections in a body and outside.
    assert "two or more" in s.fails("loft", sections=[{"obj": a}])
    inside = sketch(s, body_plane(s, "XY", 30.0), rect(0, 0, 5, 5))
    assert "different bodies" in s.fails("loft", sections=[{"obj": a}, {"obj": inside}])
    s.undo_all()
    print("loft: in a body (smooth %.0f mm^3, ruled), free through three, refusals" % smooth)


def test_sweep(s):
    pi = 3.141592653589793
    # Free: a circle (radius 2) on XY along a line up the Z axis, drawn on XZ: a rod.
    profile = sketch(s, free_plane(s, "XY"), {"type": "circle", "center": [0, 0], "radius": 2})
    path = sketch(s, free_plane(s, "XZ"), {"type": "line", "start": [0, 0], "end": [0, 30]})
    r = s.call("sweep", obj=profile, path={"obj": path})
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "Part::Sweep" and r["created"] in t["roots"]
    assert abs(volume(s, r["created"]) - pi * 4 * 30) < 1e-2, volume(s, r["created"])
    assert not t["by_name"][profile]["visible"] and not t["by_name"][path]["visible"]
    s.call("undo")
    assert "is not a sketch" in s.fails("sweep", obj=profile, path={"obj": "Pocket"})
    s.undo_all()
    # In the body: a circle on the plate's left side (x = 0) swept along its top front edge.
    front = next(e for e in s.call("edges", obj="Pocket")["edges"]
                 if len(e["points"]) == 2 and close(sorted(p[0] for p in e["points"]), [0, 80])
                 and all(abs(p[1]) < 1e-6 and abs(p[2] - 6) < 1e-6 for p in e["points"]))
    ring = sketch(s, body_plane(s, "YZ"), {"type": "circle", "center": [0, 6], "radius": 1})
    r = s.call("sweep", obj=ring, path={"obj": "Pocket", "subs": ["Edge%d" % front["i"]]})
    assert s.tree()["by_name"][r["created"]]["type"] == "PartDesign::AdditivePipe"
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and close(bbox, [0, -1, 0, 80, 50, 7]), (drawn, bbox)
    s.undo_all()
    print("sweep: a free circle along a sketch line, a circle in the body along the plate's edge")


def test_primitives(s):
    pi = 3.141592653589793
    # A box of its own at the origin.
    r = s.call("primitive", kind="box", length=20, width=10, height=5)
    t = s.tree()
    assert t["by_name"][r["created"]]["type"] == "Part::Box" and r["created"] in t["roots"]
    _, bbox = s.drawn()
    assert close(bbox, [0, 0, 0, 80, 50, 6]) and abs(volume(s, r["created"]) - 1000) < 1e-6
    s.call("undo")
    # A cylinder of its own stood in the middle of the plate's top face, attached to it.
    r = s.call("primitive", kind="cylinder", radius=5, height=10, plane={"obj": "Pocket", "sub": "Face5"})
    drawn, bbox = s.drawn()
    assert sorted(drawn) == sorted(["Pocket", r["created"]]) and abs(bbox[5] - 16) < 1e-6, (drawn, bbox)
    props = {p["name"]: p.get("value") for p in s.call("props", obj=r["created"])["props"]}
    assert props["MapMode"] == "FlatFace", props.get("MapMode")
    box = box_of(s, r["created"])
    assert close(box, [35, 20, 6, 45, 30, 16]), box
    s.call("undo")
    # Joined to the body on the top face: a 10 x 10 x 4 box over the middle.
    r = s.call("primitive", kind="box", length=10, width=10, height=4, plane={"obj": "Pocket", "sub": "Face5"}, mode="join")
    assert s.tree()["by_name"][r["created"]]["type"] == "PartDesign::AdditiveBox"
    drawn, bbox = s.drawn()
    assert drawn == [r["created"]] and abs(bbox[5] - 10) < 1e-6, (drawn, bbox)
    s.call("undo")
    # Cut 3 mm into the top: a cylinder of radius 10 round the hole (radius 8) takes a ring.
    before = volume(s, "Pocket")
    r = s.call("primitive", kind="cylinder", radius=10, height=3, plane={"obj": "Pocket", "sub": "Face5"}, mode="cut")
    assert s.tree()["by_name"][r["created"]]["type"] == "PartDesign::SubtractiveCylinder"
    cut = before - volume(s, r["created"])
    assert abs(cut - pi * (10 ** 2 - 8 ** 2) * 3) < 1e-3, cut
    assert abs(s.drawn()[1][5] - 6) < 1e-6
    s.call("undo")
    # A sphere joined at the origin, in the selection's body: it rounds the plate's corner out.
    r = s.call("primitive", kind="sphere", radius=5, plane={"base": "XY"}, mode="join", context="Pocket")
    assert r["created"] in s.tree()["by_name"]["Body"]["children"]
    assert close(s.drawn()[1], [-5, -5, -5, 80, 50, 6]), s.drawn()[1]
    s.call("undo")
    # A torus of its own on XZ: its ring stands upright, about the Y axis.
    r = s.call("primitive", kind="torus", radius=20, radius2=3, plane={"base": "XZ"})
    box = box_of(s, r["created"])
    assert close(box, [-23, -3, -23, 23, 3, 23], 1e-2), box
    assert abs(volume(s, r["created"]) - 2 * pi ** 2 * 20 * 9) < 1e-2
    s.call("undo")
    # Refused: a tube wider than its ring, a size of zero, a cut with no body.
    assert "tube" in s.fails("primitive", kind="torus", radius=3, radius2=5)
    assert "above zero" in s.fails("primitive", kind="box", length=0)
    assert "no body" in s.fails("primitive", kind="box", plane=free_plane(s, "XY", 50.0), mode="cut")
    assert "no primitive" in s.fails("primitive", kind="cone")
    s.undo_all()
    print("primitives: box at the origin, cylinder on a face, box joined, cylinder cut, sphere, torus, refusals")


def preview_box(r):
    """The box round a preview's faces."""
    pts = [q for f in r["faces"] for q in f["points"]]
    return [min(q[i] for q in pts) for i in range(3)] + [max(q[i] for q in pts) for i in range(3)]


def test_previews(s):
    # In the body: the revolve's own solid (a cylinder of radius 30), not the whole body.
    sk = sketch(s, {"base": "XZ"}, rect(0, 0, 30, 10), context="Pocket")
    before = s.tree()
    r = s.call("revolve", obj=sk, axis={"base": "Z"}, preview=True)
    after = s.tree()
    assert after["undo"] == before["undo"] and sorted(after["by_name"]) == sorted(before["by_name"]), "a preview is no step"
    assert "state_after" not in r and "trial" not in r and len(r["faces"]) >= 3, sorted(r)
    assert close(preview_box(r), [-30, -30, 0, 30, 30, 10], 0.5), preview_box(r)
    # A groove: what it cuts, a quarter ring.
    sk2 = sketch(s, {"base": "XZ"}, rect(10, 2, 20, 6), context="Pocket")
    box = preview_box(s.call("revolve", obj=sk2, axis={"base": "Z"}, angle=90.0, cut=True, preview=True))
    assert abs(box[2] - 2) < 1e-6 and abs(box[5] - 6) < 1e-6 and max(abs(x) for x in box[:2] + box[3:5]) <= 20 + 1e-6, box
    # A box joined on the plate's top: 20 mm about the face's middle.
    r = s.call("primitive", kind="box", length=20, width=20, height=20, plane={"obj": "Pocket", "sub": "Face5"}, mode="join", preview=True)
    assert close(preview_box(r), [30, 15, 6, 50, 35, 26], 1e-3), preview_box(r)
    # Free: the Part object's shape, a loft and a sweep.
    a = sketch(s, free_plane(s, "XY", 100.0), rect(0, 0, 10, 10))
    b = sketch(s, free_plane(s, "XY", 110.0), {"type": "circle", "center": [5, 5], "radius": 3})
    box = preview_box(s.call("loft", sections=[{"obj": a}, {"obj": b}], preview=True))
    assert abs(box[2] - 100) < 1e-6 and abs(box[5] - 110) < 1e-6, box
    undo = s.tree()["undo"]
    s.call("undo")
    assert "redo" in s.fails("loft", sections=[{"obj": a}, {"obj": "Sketch"}], preview=True), "no preview over redo"
    s.call("redo")
    assert s.tree()["undo"] == undo
    s.undo_all()
    print("previews: revolve in the body (its own solid), a groove, a joined box, a free loft; none over redo")


def main(args):
    path = args[0] if args else PLATE
    s = Session(path)
    for test in (test_plane, test_extrude, test_fillet, test_mirror, test_patterns, test_copy_delete,
                 test_revolve, test_loft, test_sweep, test_primitives, test_previews):
        test(s)
        assert s.tree()["undo"] == s.base_undo
    s.cl.close()
    print("all modelling tests passed")


if __name__ == "__main__":
    main(sys.argv[1:])
