"""The marking menu in a running FreeCAD GUI: its choices, the sessions behind its size box
(previews leave nothing, Enter makes one undo step), the wheel as drawn, and the key path
(Alt pressed and let go over the 3D view, a pointer move, typing in the size box).

Run inside FreeCAD's GUI with the addon loaded and a copy of `examples/plate.FCStd` active
(never the repository's own file: the test adds features to it), for instance through the
addon's bridge with `run_script`:

    import sys; sys.path.insert(0, r"<repo>/addon/tests"); import test_marking
    test_marking.run(r"<out>/report.json", r"<out>")

`run` returns at once and the steps follow from Qt's event loop, outside the script's own
undo step; the report (every check, passed or not) is written when they are done. Pictures of
the view go to the folder given. The real pointer is never moved: the wheel's pointer comes
from synthesized mouse events and a stand-in for the cursor's place.
"""
import json
import math
import traceback

import FreeCAD
import FreeCADGui as Gui
import Part
from PySide6 import QtCore, QtGui, QtWidgets
from PySide6.QtTest import QTest

from vibecad_addon import core, marking

Qt = QtCore.Qt


class Run:
    def __init__(self, report, shots):
        self.report, self.shots = report, shots
        self.checks = []
        self.notes = {}
        self.doc = FreeCAD.ActiveDocument
        self.gui_doc = Gui.getDocument(self.doc.Name)
        self.view = self.gui_doc.ActiveView
        self.gv = self.view.graphicsView()
        self.mk = marking.start()
        self.steps = []
        self.view.viewIsometric()
        self.view.fitAll()

    # -- helpers

    def check(self, name, ok, detail=None):
        self.checks.append({"check": name, "ok": bool(ok), "detail": detail})

    def undo(self):
        return self.doc.UndoCount

    def names(self):
        return sorted(o.Name for o in self.doc.Objects)

    def volume(self, name):
        o = self.doc.getObject(name)
        return o.Shape.Volume

    def shot(self, name):
        if not self.shots:
            return None
        QtWidgets.QApplication.processEvents()
        path = "%s/%s.png" % (self.shots, name)
        self.gv.grab().save(path)
        self.notes.setdefault("pictures", []).append(path)
        return path

    def select(self, obj=None, sub=""):
        Gui.Selection.clearSelection()
        if obj is not None:
            Gui.Selection.addSelection(self.doc.Name, obj, sub)

    def edge_of(self, name, test):
        for i, e in enumerate(self.doc.getObject(name).Shape.Edges):
            if test(e):
                return "Edge%d" % (i + 1)
        raise RuntimeError("no such edge on %s" % name)

    def transaction(self, title, fn):
        self.doc.openTransaction(title)
        try:
            out = fn()
            self.doc.recompute()
        except Exception:
            core.W.abort_transaction(self.doc)
            raise
        core.W.commit_transaction(self.doc)
        return out

    def later(self, fn, ms=250):
        self.steps.append((fn, ms))

    def go(self):
        if not self.steps:
            self.finish()
            return
        fn, ms = self.steps.pop(0)

        def step():
            try:
                fn()
            except Exception:
                self.check("step %s" % fn.__name__, False, traceback.format_exc())
            self.go()

        QtCore.QTimer.singleShot(ms, step)

    def finish(self):
        self.notes["passed"] = sum(c["ok"] for c in self.checks)
        self.notes["failed"] = [c for c in self.checks if not c["ok"]]
        with open(self.report, "w", encoding="utf-8") as f:
            json.dump({"notes": self.notes, "checks": self.checks}, f, indent=1)

    # -- pure parts

    def pure(self):
        c = marking.choices_for
        self.check("nothing picked: primitives", c(None, "") == ["box", "cylinder", "sphere", "torus"])
        self.check("sketch: extrude, revolve, sweep, loft", c(self.doc.PlateSketch, "") == ["extrude", "revolve", "sweep", "loft"])
        self.check("line of a sketch: the sketch's", c(self.doc.PlateSketch, "Edge2") == ["extrude", "revolve", "sweep", "loft"])
        self.check("edge: fillet, chamfer", c(self.doc.Pocket, "Edge3") == ["fillet", "chamfer"])
        self.check("face: nothing", c(self.doc.Pocket, "Face3") == [])
        self.check("whole part: nothing", c(self.doc.Body, "") == [])
        self.check("origin plane: primitives", c(self.doc.XY_Plane, "") == ["box", "cylinder", "sphere", "torus"])
        w = marking.wheel_choice
        self.check("wheel: middle is nothing", w(5, 5, 4) is None)
        self.check("wheel: 4 left up right down", [w(-50, 0, 4), w(0, -50, 4), w(50, 0, 4), w(0, 50, 4)] == [0, 1, 2, 3])
        self.check("wheel: 2 left right", [w(-50, 10, 2), w(50, -10, 2)] == [0, 1])
        self.check("size text", [marking.size_of(t) for t in ("2", "2,5", " 3 mm", "-4", "x")] == [2.0, 2.5, 3.0, -4.0, None])

    # -- sessions

    def fillet(self):
        edge = self.edge_of("Pocket", lambda e: isinstance(e.Curve, Part.Line) and abs(e.Length - 80) < 1e-6
                            and abs(e.BoundBox.ZMin - 6) < 1e-6 and abs(e.BoundBox.YMin) < 1e-6)
        self.select("Pocket", edge)
        u0, names0, v0 = self.undo(), self.names(), self.volume("Pocket")
        s = marking.Session(self.doc)
        self.check("fillet session takes a size", s.start("fillet") is True and s.size == 1.0, s.error)
        self.check("fillet preview shows", s.preview_present(), s.error)
        s.set_text("3")
        self.check("fillet 3: preview, no undo step, no object", s.preview_present() and self.undo() == u0 and self.names() == names0,
                   {"undo": self.undo(), "error": s.error})
        self.shot("fillet_preview_3mm")
        err = s.set_text("40")
        self.check("fillet 40: FreeCAD's refusal shown, no preview", err is not None and not s.preview_present(), err)
        s.set_text("2")
        reply = s.commit()
        v1 = self.volume(self.doc.Body.Tip.Name)
        expected = (1 - math.pi / 4) * 4 * 80
        self.check("fillet commit: one undo step named Fillet", self.undo() == u0 + 1 and self.doc.UndoNames[0] == "Fillet",
                   {"undo": self.undo(), "names": self.doc.UndoNames[:3], "created": reply.get("created")})
        self.check("fillet commit: volume falls by (1 - pi/4) r^2 L", abs((v0 - v1) - expected) < 0.5, {"removed": v0 - v1, "expected": expected})
        self.check("fillet commit: preview gone", not s.preview_present())

    def chamfer_cancel(self):
        tip = self.doc.Body.Tip.Name
        edge = self.edge_of(tip, lambda e: isinstance(e.Curve, Part.Line) and abs(e.Length - 80) < 1e-6
                            and abs(e.BoundBox.ZMin - 6) < 1e-6 and abs(e.BoundBox.YMin - 50) < 1e-6)
        self.select(tip, edge)
        u0, names0 = self.undo(), self.names()
        s = marking.Session(self.doc)
        s.start("chamfer")
        s.set_size(1.5)
        self.check("chamfer preview shows", s.preview_present(), s.error)
        s.cancel()
        self.check("chamfer cancel: nothing left", not s.preview_present() and self.undo() == u0 and self.names() == names0)
        self.notes["chamfer_edge"] = (tip, edge)

    def make_sketches(self):
        """A rectangle on the plate's top to cut, and a second body with a profile to revolve."""
        def build():
            sk = self.doc.Body.newObject("Sketcher::SketchObject", "CutSketch")
            sk.AttachmentSupport = [(self.doc.XY_Plane, "")]
            sk.MapMode = "FlatFace"
            sk.AttachmentOffset = FreeCAD.Placement(FreeCAD.Vector(0, 0, 6), FreeCAD.Rotation())
            _rect(sk, 5, 5, 15, 15)
            body = self.doc.addObject("PartDesign::Body", "Body2")
            body.Placement = FreeCAD.Placement(FreeCAD.Vector(150, 0, 0), FreeCAD.Rotation())
            rs = body.newObject("Sketcher::SketchObject", "RevSketch")
            xz = [f for f in body.Origin.OriginFeatures if f.Role == "XZ_Plane"][0]
            rs.AttachmentSupport = [(xz, "")]
            rs.MapMode = "FlatFace"
            _rect(rs, 10, 0, 15, 10)
            return sk
        self.transaction("test sketches", build)
        self.check("test sketches made", self.doc.getObject("CutSketch") is not None and self.doc.getObject("RevSketch") is not None)

    def extrude_cut(self):
        self.select("CutSketch")
        u0, names0 = self.undo(), self.names()
        tip0 = self.doc.Body.Tip.Name
        v0 = self.volume(tip0)
        s = marking.Session(self.doc)
        s.start("extrude")
        self.check("extrude: 10 by default, preview blue", s.size == 10.0 and s.preview_present() and not s.cuts())
        s.set_text("-2")
        self.check("extrude -2: preview red (a cut), no undo step", s.preview_present() and s.cuts() and self.undo() == u0 and self.names() == names0)
        self.shot("extrude_cut_preview")
        s.commit()
        v1 = self.volume(self.doc.Body.Tip.Name)
        self.check("extrude -2 commit: one step, a Pocket, volume -200", self.undo() == u0 + 1 and abs((v0 - v1) - 200) < 1e-3
                   and self.doc.Body.Tip.isDerivedFrom("PartDesign::Pocket"),
                   {"undo": self.undo(), "names": self.doc.UndoNames[:2], "removed": v0 - v1, "tip": self.doc.Body.Tip.TypeId})

    def extrude_pad(self):
        self.select("HoleSketch", "Edge1")  # a line of the sketch stands for the sketch
        u0 = self.undo()
        v0 = self.volume(self.doc.Body.Tip.Name)
        s = marking.Session(self.doc)
        s.start("extrude")
        s.set_size(6)
        shape = marking.preview.extrude_shape(self.doc.HoleSketch, 6)
        s.commit()
        v1 = self.volume(self.doc.Body.Tip.Name)
        self.check("extrude 6 on the hole's sketch fills the hole: one step, volume + its preview's",
                   self.undo() == u0 + 1 and abs((v1 - v0) - shape.Volume) < 1e-3,
                   {"added": v1 - v0, "preview_volume": shape.Volume})

    def revolve(self):
        self.select("RevSketch")
        u0 = self.undo()
        s = marking.Session(self.doc)
        s.start("revolve")
        self.check("revolve: 360 about the sketch's V axis by default", s.size == 360.0 and s.axis == "V" and s.preview_present(), s.error)
        s.set_text("90")
        pv = marking.preview.revolve_shape(self.doc.RevSketch, "V", 90)
        self.view.fitAll()
        self.shot("revolve_preview_90")
        s.set_axis("H")
        self.check("revolve about H: preview", s.preview_present(), s.error)
        s.set_axis("V")
        s.commit()
        made = self.doc.Body2  # the body's shape is placed; its features' are not
        bb, pb = made.Shape.BoundBox, pv.BoundBox
        same = all(abs(a - b) < 1e-3 for a, b in zip((bb.XMin, bb.YMin, bb.ZMin, bb.XMax, bb.YMax, bb.ZMax),
                                                    (pb.XMin, pb.YMin, pb.ZMin, pb.XMax, pb.YMax, pb.ZMax)))
        self.check("revolve 90 commit: one step, a quarter ring (pi/4 (15^2-10^2) 10), where the preview was",
                   self.undo() == u0 + 1 and abs(made.Shape.Volume - math.pi / 4 * 125 * 10) < 1e-2 and same,
                   {"volume": made.Shape.Volume, "made": str(bb), "preview": str(pb), "names": self.doc.UndoNames[:2]})

    def primitives(self):
        self.select()
        u0, names0 = self.undo(), set(self.names())
        s = marking.Session(self.doc)
        s.start("box")
        s.set_text("30")
        self.check("box preview, no step", s.preview_present() and self.undo() == u0)
        self.shot("box_preview_30")
        s.commit()
        new = sorted(set(self.names()) - names0)
        box = self.doc.getObject(new[0]) if new else None
        self.check("box 30 commit: one step, 30 x 20 x 20 at the origin",
                   self.undo() == u0 + 1 and box is not None and abs(box.Shape.Volume - 12000) < 1e-6
                   and box.Shape.BoundBox.XMin == 0 and abs(box.Shape.BoundBox.XMax - 30) < 1e-9, {"new": new})
        s = marking.Session(self.doc, picks=[])
        s.start("torus")
        err = s.set_text("4")
        self.check("torus ring 4 under the tube's 5: error, no preview", err and not s.preview_present(), err)
        s.cancel()

    def on_plane(self):
        core.run("datum_plane", {"ref": {"base": "XY"}, "offset": 7, "angle": 30, "context": "Body2"})
        plane = [o for o in self.doc.Body2.Group if o.isDerivedFrom("PartDesign::Plane")][0]
        self.select(plane.Name)
        u0, names0 = self.undo(), set(self.names())
        s = marking.Session(self.doc)
        self.check("plane: primitives", marking.choices_for(s.obj, s.sub) == ["box", "cylinder", "sphere", "torus"])
        s.start("cylinder")
        s.set_size(4)
        pv = marking.preview.primitive_shape("cylinder", s._sizes(), marking.preview.plane_placement(self.doc, s.plane_ref()))
        self.view.fitAll()
        self.shot("cylinder_on_plane_preview")
        s.commit()
        new = sorted(set(self.names()) - names0)
        made = self.doc.getObject(new[0])
        bb, pb = made.Shape.BoundBox, pv.BoundBox
        same = all(abs(a - b) < 1e-3 for a, b in zip((bb.XMin, bb.YMin, bb.ZMin, bb.XMax, bb.YMax, bb.ZMax),
                                                    (pb.XMin, pb.YMin, pb.ZMin, pb.XMax, pb.YMax, pb.ZMax)))
        self.check("cylinder on a tilted plane in a moved body: one step, where the preview was",
                   self.undo() == u0 + 1 and same, {"made": str(bb), "preview": str(pb)})

    def sweep_dialog(self):
        self.select("CutSketch")
        u0 = self.undo()
        s = marking.Session(self.doc)
        takes = s.start("sweep")
        opened = bool(Gui.Control.activeDialog())
        self.check("sweep opens FreeCAD's pipe dialog", takes is False and opened)
        self.shot("sweep_dialog")
        self.sweep_undo = u0
        _cancel_task_dialog()

    def sweep_closed(self):
        """FreeCAD's Cancel takes its pipe back out."""
        names = [o.Name for o in self.doc.Objects if "Pipe" in o.TypeId]
        self.check("sweep's dialog cancelled: no pipe, no step, nothing in edit",
                   not names and self.undo() == self.sweep_undo and not Gui.Control.activeDialog()
                   and self.gui_doc.getInEdit() is None, {"pipes": names, "undo": (self.sweep_undo, self.undo())})

    # -- the wheel and the keys

    def wheel_picture(self):
        self.select("RevSketch")
        at = self.gv.rect().center()
        ok = self.mk.open_wheel(self.view, at)
        self.check("wheel opens for a sketch", ok, self.mk.last_error)
        self.mk.point_at(self.gv.mapToGlobal(at + QtCore.QPoint(0, -60)))
        self.check("pointer up lights Revolve", self.mk.wheel["widget"].chosen() == "revolve")
        self.shot("wheel_sketch_revolve_lit")
        self.mk.point_at(self.gv.mapToGlobal(at + QtCore.QPoint(3, 4)))
        self.check("pointer in the middle lights nothing", self.mk.wheel["widget"].chosen() is None)
        chosen = self.mk.choose()
        self.check("let go in the middle: nothing", chosen is None and self.mk.wheel is None and self.mk.box is None)

    def keys_open(self):
        tip, edge = self.doc.Body.Tip.Name, None
        edge = self.edge_of(tip, lambda e: isinstance(e.Curve, Part.Line) and abs(e.BoundBox.ZMin - 6) < 1e-6
                            and abs(e.BoundBox.ZMax - 6) < 1e-6 and abs(e.BoundBox.XMin - 80) < 1e-6
                            and abs(e.BoundBox.XMax - 80) < 1e-6)
        self.select(tip, edge)
        self.key_edge = (tip, edge)
        vp = self.gv.viewport()
        self.at = vp.rect().center() + QtCore.QPoint(-150, 0)
        self.mk.pointer = lambda: vp.mapToGlobal(self.at)
        self.u0 = self.undo()
        QTest.keyPress(vp, Qt.Key.Key_Alt, Qt.KeyboardModifier.AltModifier)
        self.check("Alt over the view opens the wheel (an edge: fillet, chamfer)",
                   self.mk.wheel is not None and self.mk.wheel["widget"].choices == ["fillet", "chamfer"], self.mk.last_error)
        move = QtGui.QMouseEvent(QtCore.QEvent.Type.MouseMove, QtCore.QPointF(self.at + QtCore.QPoint(70, 5)),
                                 QtCore.QPointF(vp.mapToGlobal(self.at + QtCore.QPoint(70, 5))), Qt.MouseButton.NoButton,
                                 Qt.MouseButton.NoButton, Qt.KeyboardModifier.AltModifier)
        QtWidgets.QApplication.sendEvent(vp, move)
        self.check("a move to the right lights Chamfer", self.mk.wheel is not None and self.mk.wheel["widget"].chosen() == "chamfer")
        self.shot("wheel_edge_chamfer_lit")
        QTest.keyRelease(vp, Qt.Key.Key_Alt, Qt.KeyboardModifier.NoModifier)
        self.check("Alt let go closes the wheel", self.mk.wheel is None)

    def keys_box(self):
        mb = Gui.getMainWindow().menuBar()
        self.check("the menu bar did not take Alt", mb.activeAction() is None and not mb.hasFocus(),
                   str(QtWidgets.QApplication.focusWidget()))
        box = self.mk.box
        self.check("the chamfer's size box is open, focused, 1 selected",
                   box is not None and box.session.op == "chamfer" and box.line.hasFocus() and box.line.selectedText() == "1",
                   None if box is None else {"focus": str(QtWidgets.QApplication.focusWidget()), "text": box.line.text()})
        if box is None:
            return
        QTest.keyClicks(box.line, "1.5")
        QTest.qWait(150)
        self.check("typing 1.5 updates the preview, no step", box.session.size == 1.5 and box.session.preview_present()
                   and self.undo() == self.u0)
        self.shot("size_box_chamfer_1_5")
        self.box_session = box.session
        QTest.keyClick(box.line, Qt.Key.Key_Return)

    def keys_done(self):
        s = self.box_session
        self.check("Enter makes the chamfer: one step, box closed, preview gone",
                   self.undo() == self.u0 + 1 and self.doc.UndoNames[0] == "Chamfer" and self.mk.box is None and not s.preview_present(),
                   {"undo": self.undo(), "names": self.doc.UndoNames[:2], "error": s.error})
        self.shot("after_chamfer")

    def keys_escape(self):
        self.select("RevSketch")
        vp = self.gv.viewport()
        u0 = self.undo()
        QTest.keyPress(vp, Qt.Key.Key_Alt, Qt.KeyboardModifier.AltModifier)
        opened = self.mk.wheel is not None
        QTest.keyPress(vp, Qt.Key.Key_Escape, Qt.KeyboardModifier.AltModifier)
        closed = self.mk.wheel is None
        QTest.keyRelease(vp, Qt.Key.Key_Alt, Qt.KeyboardModifier.NoModifier)
        self.check("Esc closes the wheel with nothing done", opened and closed and self.mk.box is None and self.undo() == u0)

    def keys_tree_focus(self):
        """Alt with the tree focused (the sketch clicked there), the pointer over the view; the
        size box's Esc closes it."""
        self.select("RevSketch")
        tree = [t for t in Gui.getMainWindow().findChildren(QtWidgets.QTreeWidget)
                if t.metaObject().className() == "Gui::TreeWidget" and t.isVisible()][0]
        tree.setFocus()
        QtWidgets.QApplication.processEvents()
        vp = self.gv.viewport()
        focused = QtWidgets.QApplication.focusWidget()
        QTest.keyPress(tree, Qt.Key.Key_Alt, Qt.KeyboardModifier.AltModifier)
        opened = self.mk.wheel is not None
        self.mk.point_at(vp.mapToGlobal(self.at + QtCore.QPoint(-60, 0)))
        QTest.keyRelease(tree, Qt.Key.Key_Alt, Qt.KeyboardModifier.NoModifier)
        self.check("with the tree focused Alt opens it too; left lights Extrude", opened and focused is tree, str(focused))

    def keys_tree_box(self):
        box = self.mk.box
        self.check("Extrude's box is open", box is not None and box.session.op == "extrude")
        if box is None:
            return
        u0 = self.undo()
        QTest.keyClick(box.line, Qt.Key.Key_Escape)
        self.check("Esc in the box: closed, nothing made", self.mk.box is None and self.undo() == u0 and not box.session.preview_present())

    def revolve_box(self):
        """Revolve's size box, with its axis; the wheel in a dark theme."""
        self.select("RevSketch")
        s = self.mk.start("revolve", self.doc, self.view, marking.picks_of(self.doc), self.gv.rect().center())
        box = self.mk.box
        self.check("revolve's box offers the sketch's axes and the origin's, V first",
                   box is not None and box.axis is not None and [box.axis.itemData(i) for i in range(box.axis.count())]
                   == ["V", "H", "X", "Y", "Z"] and box.axis.currentData() == "V")
        if box is not None:
            box.axis.setCurrentIndex(box.axis.findData("Z"))
            self.check("choosing Z in the box turns the preview about Z", s.axis == "Z" and s.preview_present(), s.error)
            self.view.fitAll()
            self.shot("size_box_revolve_axis_z")
            box.cancel()
        self.check("revolve's box cancelled", self.mk.box is None and not s.preview_present())
        self.select("Pocket", "Edge1")
        at = self.gv.rect().center()
        if self.mk.open_wheel(self.view, at):
            w = self.mk.wheel["widget"]
            pal = w.palette()
            pal.setColor(QtGui.QPalette.ColorRole.Window, QtGui.QColor(40, 40, 44))
            w.setPalette(pal)
            self.mk.point_at(self.gv.mapToGlobal(at + QtCore.QPoint(-60, 8)))
            self.check("dark theme: the wheel lights Fillet to the left", w.chosen() == "fillet")
            self.shot("wheel_edge_dark_fillet_lit")
            self.mk.close_wheel()

    def blocked(self):
        self.select("RevSketch")
        line = QtWidgets.QLineEdit(Gui.getMainWindow())
        line.show()
        line.setFocus()
        QtWidgets.QApplication.processEvents()
        ok = self.mk.open_wheel(self.view)
        self.check("not while a text field has the keyboard", not ok and self.mk.wheel is None, self.mk.last_error)
        line.deleteLater()
        self.select("Pocket", "Face1")
        self.gv.setFocus()
        QtWidgets.QApplication.processEvents()
        ok = self.mk.open_wheel(self.view)
        self.check("a face offers nothing yet", not ok and self.mk.wheel is None, self.mk.last_error)
        self.select()
        root = self.view.getSceneGraph()
        left = [i for i in range(root.getNumChildren()) if root.getChild(i).getName().getString() == "VibeCADPreview"]
        self.check("no preview left in the scene graph", not left, left)


def _cancel_task_dialog():
    """Press the Cancel of the task dialog open in FreeCAD's combo view."""
    for bb in Gui.getMainWindow().findChildren(QtWidgets.QDialogButtonBox):
        b = bb.button(QtWidgets.QDialogButtonBox.StandardButton.Cancel)
        if b is not None and b.isVisible():
            b.click()
            return True
    Gui.Control.closeDialog()
    return False


def _rect(sk, x0, y0, x1, y1):
    v = FreeCAD.Vector
    pts = [v(x0, y0, 0), v(x1, y0, 0), v(x1, y1, 0), v(x0, y1, 0)]
    for i in range(4):
        sk.addGeometry(Part.LineSegment(pts[i], pts[(i + 1) % 4]), False)
    import Sketcher
    for i in range(4):
        sk.addConstraint(Sketcher.Constraint("Coincident", i, 2, (i + 1) % 4, 1))


def run(report, shots=None):
    """Schedule the steps; the report is written to `report` when they are done."""
    r = Run(report, shots)
    for fn in (r.pure, r.fillet, r.chamfer_cancel, r.make_sketches, r.extrude_cut, r.extrude_pad, r.revolve,
               r.primitives, r.on_plane, r.sweep_dialog, r.sweep_closed, r.wheel_picture, r.keys_open, r.keys_box,
               r.keys_done, r.keys_escape, r.keys_tree_focus, r.keys_tree_box, r.revolve_box, r.blocked):
        r.later(fn, 400)
    r.go()
    return r
