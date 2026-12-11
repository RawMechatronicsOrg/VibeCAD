"""`load_version` (older versions of the open document, read for `diff` and `slice`) and the
"steps" of `save_as`, against a real FreeCAD.

    python worker/test_versions.py

Two folders hold the same project: a part file with a box, and an assembly file with a link
to that box. The second folder's box is bigger.
"""
import os
import shutil
import subprocess
import tempfile

from test_worker import FREECAD, Client

BUILD = '''
import os, FreeCAD
root, size = os.environ["VC_ROOT"], float(os.environ["VC_SIZE"])
part = FreeCAD.newDocument("part")
box = part.addObject("Part::Box", "Box")
box.Length = box.Width = box.Height = size
part.recompute()
part.saveAs(os.path.join(root, "part.FCStd"))
asm = FreeCAD.newDocument("asm")
asm.saveAs(os.path.join(root, "asm.FCStd"))
link = asm.addObject("App::Link", "Link")
link.setLink(box)
link.Placement = FreeCAD.Placement(FreeCAD.Vector(100, 0, 0), FreeCAD.Rotation())
own = asm.addObject("Part::Box", "Own")
own.Length = own.Width = own.Height = 5
asm.recompute()
asm.saveAs(os.path.join(root, "asm.FCStd"))
'''


def make_project(root, size, script):
    os.makedirs(root)
    env = dict(os.environ, VC_ROOT=root, VC_SIZE=str(size))
    subprocess.run([FREECAD, script], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=120)
    for f in ("part.FCStd", "asm.FCStd"):
        assert os.path.exists(os.path.join(root, f)), f


def fails(cl, cmd, **kw):
    try:
        cl.call(cmd, **kw)
    except RuntimeError as e:
        return str(e).splitlines()[0]
    raise AssertionError("%s %r did not fail" % (cmd, kw))


def changes(diff):
    return {b["body"]: b["change"] for b in diff["bodies"]}


def docs(cl):
    r, _ = cl.call("script", code="result = sorted(FreeCAD.listDocuments())")
    return r["result"]


def volume(cl, name):
    """The volume of body `name` of the open document now."""
    return next(x["volume"] for x in cl.call("snapshot")[0]["bodies"] if x["body"] == name)


def main():
    tmp = tempfile.mkdtemp(prefix="vibecad-versions-")
    try:
        script = os.path.join(tmp, "vibecad_make_project.py")
        with open(script, "w") as f:
            f.write(BUILD)
        a, b = os.path.join(tmp, "A"), os.path.join(tmp, "B")
        make_project(a, 10, script)
        make_project(b, 20, script)
        cl = Client()
        cl.call("open", path=os.path.join(a, "asm.FCStd"))
        timeline = cl.call("timeline")[0]
        undo = cl.call("tree")[0]["undo"]
        open_docs = docs(cl)
        print("documents open:", open_docs)

        # The open document's own file is refused, in either spelling.
        assert "own file" in fails(cl, "load_version", path=os.path.join(a, "asm.FCStd"))
        assert "own file" in fails(cl, "load_version", path=os.path.join(a, ".", "ASM.FCStd"))
        assert docs(cl) == open_docs

        # The assembly of folder B: its link shows B's bigger part, not the open A's.
        r, _ = cl.call("load_version", path=os.path.join(b, "asm.FCStd"), label="bigger")
        assert r["state"] == "v1" and r["label"] == "bigger", r
        vols = {x["body"]: x["volume"] for x in r["bodies"]}
        assert abs(vols["Link"] - 8000) < 1e-3 and abs(vols["Own"] - 125) < 1e-3, vols
        assert docs(cl) == open_docs, "every document the command opened is closed again"
        assert cl.call("tree")[0]["undo"] == undo, "undo"
        assert dict(cl.call("timeline")[0], id=0) == dict(timeline, id=0), "timeline"
        d, _ = cl.call("diff", before="v1", state="current")
        assert changes(d) == {"Link": "changed", "Own": "unchanged"}, changes(d)
        link = next(x for x in d["bodies"] if x["body"] == "Link")
        # The shapes outlive their documents: a boolean and a volume after the close.
        assert abs(link["volume_before"] - 8000) < 1e-3 and abs(link["volume_after"] - 1000) < 1e-3, link
        assert abs(link["removed"]["volume"] - 7000) < 1e-3 and not link["added"]["solids"], link
        cl.call("slice", state="current", before="v1", axis="z", offsets=[5.0])
        assert "v1" not in [x["id"] for x in cl.call("timeline")[0]["states"]], "no version in the timeline"

        # A part file on its own.
        cl.call("open", path=os.path.join(a, "part.FCStd"))
        open_docs = docs(cl)
        cl.call("load_version", path=os.path.join(b, "part.FCStd"))
        d, _ = cl.call("diff", before="v2")
        assert changes(d) == {"Box": "changed"} and abs(d["bodies"][0]["delta_volume"] - -7000) < 1e-3, d["bodies"]
        assert docs(cl) == open_docs

        # The last eight are kept.
        for _ in range(8):
            cl.call("load_version", path=os.path.join(b, "part.FCStd"))
        assert "no state v2" in fails(cl, "diff", before="v2"), "older versions are dropped"
        cl.call("diff", before="v10")

        # save_as names the undo steps made since the open or the last save, oldest first.
        out = os.path.join(tmp, "saved.FCStd")
        assert cl.call("save_as", path=out)[0]["steps"] == []
        cl.call("script", code="show(Part.makeBox(1, 2, 3), 'First')")
        cl.call("primitive", kind="box", length=2, width=2, height=2)
        steps = cl.call("save_as", path=out)[0]["steps"]
        print("steps after a script and a primitive:", steps)
        assert len(steps) == 2 and "box" in steps[1].lower(), steps
        assert cl.call("save_as", path=out)[0]["steps"] == [], "a save starts the list again"
        cl.call("undo")
        assert cl.call("save_as", path=out)[0]["steps"] == [], "undo past the save leaves none"

        # More edits than FreeCAD's undo stack holds still all count.
        for _ in range(25):
            cl.call("primitive", kind="box", length=2, width=2, height=2)
        assert len(cl.call("save_as", path=out)[0]["steps"]) == 25
        # An undone step is not reported, a redone one is, and a new edit drops what redo held.
        cl.call("script", code="show(Part.makeBox(1, 1, 1), 'Second')")
        cl.call("primitive", kind="box", length=2, width=2, height=2)
        cl.call("undo")
        cl.call("redo")
        cl.call("undo")
        cl.call("primitive", kind="cylinder", radius=1, height=2)
        steps = cl.call("save_as", path=out)[0]["steps"]
        assert len(steps) == 2 and steps[0] == "Script" and "ylinder" in steps[1], steps

        # A reload closes the documents the links pulled in, so they are read again: the part
        # is rewritten on disk (from the bigger copy) while the assembly is open.
        c = os.path.join(tmp, "C")
        make_project(c, 10, script)
        cl.call("open", path=os.path.join(c, "asm.FCStd"))
        assert abs(volume(cl, "Link") - 1000) < 1e-3
        shutil.copy(os.path.join(b, "part.FCStd"), os.path.join(c, "part.FCStd"))
        cl.call("open", path=os.path.join(c, "asm.FCStd"), reload=True)
        assert abs(volume(cl, "Link") - 8000) < 1e-3, "the link shows the part as the file now is"
        assert docs(cl) == ["asm", "part"], docs(cl)
        # Opening another document leaves none of the first one's documents behind.
        cl.call("open", path=os.path.join(a, "part.FCStd"))
        assert len(docs(cl)) == 1, docs(cl)
        cl.close()
        print("all version tests passed")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
