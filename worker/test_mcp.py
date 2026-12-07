"""Drive the MCP server end to end, the way an agent does: start the window on the sample, start
`vibecad --mcp` and talk JSON-RPC to it on stdio.

    python worker/test_mcp.py [path/to/vibecad.exe] [out_dir]
    python worker/test_mcp.py --freecad [path/to/freecad.exe] [path/to/vibecad.exe] [out_dir]

Needs a built window (default target/release/vibecad[.exe]) and FreeCAD. Writes the pictures
the agent got, and the document the agent saved, to out_dir (default: a temporary directory)
and closes the window at the end; the sample on disk is not changed.

With --freecad the same calls go to FreeCAD's own window running the VibeCAD addon (`addon/`),
linked into a FreeCAD user folder of its own, so the person's FreeCAD settings and addons are
left alone (FREECAD_USER_HOME). Both runs keep VibeCAD's agent.json in a temporary folder too, so a VibeCAD window
or FreeCAD the person has open keeps its MCP connection.
"""
import base64
import json
import math
import os
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, "target", "release", "vibecad.exe" if os.name == "nt" else "vibecad")
SAMPLE = os.path.join(ROOT, "examples", "plate.FCStd")
FREECAD = r"C:\Program Files\FreeCAD 26.3\bin\freecad.exe" if os.name == "nt" else "freecad"


def discovery_file():
    if os.name == "nt":
        return os.path.join(os.environ["LOCALAPPDATA"], "VibeCAD", "agent.json")
    if sys.platform == "darwin":
        return os.path.expanduser("~/Library/Application Support/VibeCAD/agent.json")
    base = os.environ.get("XDG_RUNTIME_DIR") or os.path.expanduser("~/.cache")
    return os.path.join(base, "vibecad", "agent.json")


class Mcp:
    def __init__(self, exe):
        self.p = subprocess.Popen([exe, "--mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8")
        self.n = 0

    def rpc(self, method, params=None):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params or {}}) + "\n")
        self.p.stdin.flush()
        msg = json.loads(self.p.stdout.readline())
        assert msg["id"] == self.n, msg
        if "error" in msg:
            raise RuntimeError(msg["error"])
        return msg["result"]

    def notify(self, method):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
        self.p.stdin.flush()

    def tool(self, name, **args):
        r = self.rpc("tools/call", {"name": name, "arguments": args})
        text = "".join(c["text"] for c in r["content"] if c["type"] == "text")
        images = [base64.b64decode(c["data"]) for c in r["content"] if c["type"] == "image"]
        return r["isError"], text, images


def json_part(text):
    """The JSON in a tool's text, after the picture legend if there is one."""
    return json.loads(text[text.index("{"):].split("\n\n[Note")[0])


def private_dirs(out):
    """LOCALAPPDATA (agent.json) and FREECAD_USER_HOME (FreeCAD's user folder) of the run's own."""
    env = dict(os.environ)
    for key, name in (("LOCALAPPDATA", "localappdata"), ("FREECAD_USER_HOME", "freecad")):
        env[key] = os.path.normpath(os.path.abspath(os.path.join(out, "home", name)))
        os.makedirs(env[key], exist_ok=True)  # FreeCAD ignores a FREECAD_USER_HOME that does not exist
    os.environ["LOCALAPPDATA"] = env["LOCALAPPDATA"]  # where discovery_file() and `vibecad --mcp` look
    return env


def start_freecad(freecad, env):
    """FreeCAD's window with the addon linked into its user folder, on the sample."""
    mods = os.path.join(env["FREECAD_USER_HOME"], "Mod")
    os.makedirs(mods, exist_ok=True)
    link = os.path.normpath(os.path.join(mods, "VibeCAD"))
    if not os.path.exists(link):
        subprocess.check_call(["cmd", "/c", "mklink", "/J", link, os.path.join(ROOT, "addon")], stdout=subprocess.DEVNULL)
    log = os.path.join(os.path.dirname(env["FREECAD_USER_HOME"]), "freecad.log")  # with what the addon reports
    return subprocess.Popen([freecad, "--log-file", log, SAMPLE], env=env)


def main(exe, out, freecad=None):
    os.makedirs(out, exist_ok=True)
    env = private_dirs(out)
    window = start_freecad(freecad, env) if freecad else subprocess.Popen([exe, SAMPLE], env=env)
    try:
        deadline = time.time() + 90
        while True:
            try:
                with open(discovery_file()) as f:
                    if json.load(f)["pid"] == window.pid:
                        break
            except (OSError, ValueError, KeyError):
                pass
            assert time.time() < deadline, "the window wrote no agent.json"
            time.sleep(0.2)
        m = Mcp(exe)
        init = m.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}})
        m.notify("notifications/initialized")
        names = [t["name"] for t in m.rpc("tools/list")["tools"]]
        print("server:", init["serverInfo"], "tools:", names)
        while True:  # FreeCAD starts and the window opens the sample
            err, text, _ = m.tool("get_status")
            st = json.loads(text)
            if st["document"] and not st.get("loading_scene"):
                break
            assert time.time() < deadline, st
            time.sleep(0.5)
        print("status:", st)
        err, text, _ = m.tool("set_property", object="Pad", property="Length", value=12.0)
        edit = json_part(text)
        print("set_property:", edit)
        assert not err and edit["changed_bodies"] == ["Body"], text
        err, text, imgs = m.tool("diff", before=edit["state_before"])
        d = json_part(text)
        print("diff:", d["bodies"][0]["change"], d["bodies"][0]["delta_volume"], [s["shape"] for s in d["bodies"][0]["added"]["solids"]])
        assert not err and len(imgs) == 1 and imgs[0][1:4] == b"PNG", text[:300]
        open(os.path.join(out, "diff.png"), "wb").write(imgs[0])
        err, text, imgs = m.tool("slice", before=edit["state_before"], axis="z", count=4)
        print("slice z:", text.splitlines()[0])
        assert not err and len(imgs) == 1, text[:300]
        open(os.path.join(out, "slice_z.png"), "wb").write(imgs[0])
        err, text, imgs = m.tool("slice", axis="y", offsets=[25.0])
        cut = json_part(text)
        holes = [h for r in cut["slices"][0]["layers"]["section"]["regions"] for h in r["holes"]]
        print("slice y=25: regions", len(cut["slices"][0]["layers"]["section"]["regions"]), "holes", holes)
        open(os.path.join(out, "slice_y.png"), "wb").write(imgs[0])
        err, text, _ = m.tool("undo")
        err, text, _ = m.tool("get_timeline")
        tl = json_part(text)
        print("timeline:", [(c["state"], c["cause"], c.get("delta_volume")) for c in tl["bodies"]["Body"]["changes"]])
        assert [c["cause"] for c in tl["bodies"]["Body"]["changes"]][-1] == "undo", tl
        err, text, _ = m.tool("get_sketch", object="HoleSketch")
        sk = json_part(text)
        print("get_sketch:", [(c["property"], c["value"]) for c in sk["constraints"] if "property" in c])
        assert not err and sk["constraints"][0]["property"] == "Constraints.HoleDiameter", text[:300]
        err, text, _ = m.tool("set_property", object="HoleSketch", property="Constraints.HoleDiameter", value=24.0, dry_run=True)
        print("dry run with a redo step waiting refused:", err, text[:70])
        assert err, "a dry run would drop the redo step"
        err, text, _ = m.tool("redo")
        err, text, _ = m.tool("set_property", object="HoleSketch", property="Constraints.HoleDiameter", value=24.0, dry_run=True)
        trial = json_part(text)
        print("dry run:", trial)
        assert not err and trial["dry_run"] and trial["changed_bodies"] == ["Body"], text
        err, text, imgs = m.tool("diff", before=trial["state_before"], state=trial["trial"])
        assert not err and json_part(text)["bodies"][0]["delta_volume"] < 0 and len(imgs) == 1, text[:300]
        open(os.path.join(out, "dry_run_diff.png"), "wb").write(imgs[0])
        err, text, _ = m.tool("set_properties", changes=[
            {"object": "HoleSketch", "property": "Constraints.HoleDiameter", "value": 24.0},
            {"object": "Pad", "property": "Length", "expression": "HoleSketch.Constraints.HoleDiameter / 4"}])
        both = json_part(text)
        print("set_properties:", both)
        assert not err and both["changed_bodies"] == ["Body"], text
        err, text, _ = m.tool("set_property", object="Pad", property="Length")
        print("neither value nor expression:", err, text[:60])
        assert err
        dome = "r = params['r']\nshow(Part.makeSphere(r).common(Part.makeBox(2 * r, 2 * r, r, App.Vector(-r, -r, 0))), 'Dome')\nresult = r"
        err, text, _ = m.tool("run_script", code=dome, params={"r": 10.0}, title="dome")
        made = json_part(text)
        print("run_script:", made)
        assert not err and made["created"] == ["Dome"] and made["changed_bodies"] == ["Dome"] and made["result"] == 10.0, text
        err, text, _ = m.tool("run_script", code=dome, params={"r": 14.0}, dry_run=True)
        trial = json_part(text)
        assert not err and trial["dry_run"] and trial["changed_bodies"] == ["Dome"] and trial["created"] == [], text
        err, text, imgs = m.tool("slice", state=trial["trial"], before=trial["state_before"], body="Dome", axis="y", offsets=[0.0])
        assert not err and len(imgs) == 1, text[:300]
        open(os.path.join(out, "script_dry_run_slice.png"), "wb").write(imgs[0])
        err, text, _ = m.tool("run_script", code="result = doc.getObject('Dome').Shape.Volume")
        print("run_script that measures:", text[:160])
        assert not err and abs(json_part(text)["result"] - 2 / 3 * 3.141592653589793 * 1000) < 1, text
        err, text, _ = m.tool("run_script", code="show(Part.makeBox(1, 1, 1), 'Junk')\nraise RuntimeError('no')")
        print("run_script that raises:", err, text[:90])
        assert err and "line 2" in text, text
        err, text, _ = m.tool("get_tree")
        tree = [n["name"] for n in json_part(text)["nodes"]]
        assert "Dome" in tree and "Junk" not in tree, tree
        saved_to = os.path.join(out, "agent_saved.FCStd")
        if os.path.exists(saved_to):  # from an earlier run into the same out_dir
            os.remove(saved_to)
        err, text, _ = m.tool("save", path=saved_to)
        print("save:", err, text[:120])
        assert not err and os.path.exists(saved_to), text
        err, text, _ = m.tool("get_status")
        assert json.loads(text)["path"] == saved_to and not json.loads(text)["unsaved_edits"], text
        err, text, _ = m.tool("save", path=SAMPLE)
        print("overwriting another file refused:", err, text[:70])
        assert err
        # Sketch on the plate's top face, dimension it, extrude it.
        err, text, _ = m.tool("new_sketch", plane={"object": "Pocket", "face": "Face5"})
        made = json_part(text)
        print("new_sketch:", err, made["created"], made["sketch"]["plane"])
        assert not err and made["sketch"]["plane"]["normal"] == [0.0, 0.0, 1.0], text[:300]
        name = made["created"]
        err, text, imgs = m.tool("sketch_edit", object=name, add=[
            {"type": "center_rectangle", "center": [20, 25], "corner": [30, 33]},
            {"type": "circle", "center": [62, 25], "radius": 6}],
            constraints=[{"type": "distance_x", "refs": [{"new": 0}], "value": 24, "name": "Width"},
                         {"type": "diameter", "refs": [{"new": 5}], "value": 10}])
        edit = json_part(text)
        print("sketch_edit:", err, "dof", edit["sketch"]["dof"], "profiles", [p["area"] for p in edit["sketch"]["profiles"]])
        assert not err and len(imgs) == 1 and len(edit["sketch"]["profiles"]) == 2, text[:400]
        assert "outer" not in edit["sketch"]["profiles"][0], "outlines only when asked"
        open(os.path.join(out, "sketch.png"), "wb").write(imgs[0])
        err, text, _ = m.tool("extrude", object=name, distance=3.0)
        ext = json_part(text)
        err2, text2, _ = m.tool("diff", before=ext["state_before"], sections=False)
        added = json_part(text2)["bodies"][0]["added"]["volume"]
        print("extrude:", err, ext["created"], "added", added)
        assert not err and abs(added - sum(p["area"] for p in edit["sketch"]["profiles"]) * 3.0) < 1e-3, text2[:300]
        # The plate is 6 thick: with 7 mm as too small, its faces are a thin wall, shown in a picture.
        err, text, imgs = m.tool("validate")
        clean = json_part(text)
        print("validate:", err, clean["min_size"], [(p["kind"], p.get("size")) for p in clean["places"]])
        assert not err and not clean["incomplete"] and clean["validators"][0]["name"] == "degenerate", text[:300]
        err, text, imgs = m.tool("validate", min_size=7.0)
        thin = json_part(text)
        worst = thin["places"][0]
        print("validate under 7 mm:", [(p["kind"], p.get("size"), p["since"]["feature"]) for p in thin["places"]], text.splitlines()[0][:150])
        assert not err and len(imgs) == 1 and imgs[0][1:4] == b"PNG" and "section" not in worst and "view_box" in worst, text[:400]
        # Where the solver puts the sketch's rectangle varies from run to run, and with it what is
        # worst; the plate's own thickness is under 7 mm in any case.
        assert any("thin wall" in p["kinds"] for p in thin["places"]) and worst["since"]["feature"], thin["places"]
        open(os.path.join(out, "validate.png"), "wb").write(imgs[0])
        err, text, imgs = m.tool("slice", axis="x", count=1, box=worst["view_box"])
        assert not err and len(imgs) == 1, text[:300]
        err, text, _ = m.tool("validate", validators=["nope"])
        assert err, "an unknown validator is refused"
        # A box of its own at the origin, then a cylinder turned round Z from a sketch on XZ in
        # the plate's body: a quarter of it in the plate's corner already.
        err, text, _ = m.tool("primitive", kind="box", length=5, width=5, height=5, plane={"base": "XY"})
        box = json_part(text)
        print("primitive:", err, box["created"], box["changed_bodies"])
        assert not err and box["changed_bodies"], text[:300]
        err, text, _ = m.tool("new_sketch", plane={"base": "XZ"}, body="Body")
        turned = json_part(text)["created"]
        m.tool("sketch_edit", object=turned, add=[{"type": "rectangle", "corner": [0, 0], "opposite": [10, 30]}])
        err, text, _ = m.tool("revolve", object=turned, axis={"base": "Z"})
        rev = json_part(text)
        err2, text2, _ = m.tool("diff", before=rev["state_before"], sections=False)
        added = json_part(text2)["bodies"][0]["added"]["volume"]
        print("revolve:", err, rev["created"], "added", added)
        assert not err and abs(added - math.pi * 100 * (30 - 6 / 4)) < 1e-2, (text[:300], text2[:300])
        err, text, _ = m.tool("revolve", object=turned, axis={"object": "Body"})
        print("revolve about a whole body refused:", err, text[:90])
        assert err
        if freecad:
            # FreeCAD's own undo (Ctrl+Z) of the agent's revolve shows again what the step hid.
            probe = ("b = doc.getObject('Body')\nresult = {'tip': b.Tip.Name, 'tip_shown': b.Tip.Visibility, "
                     "'sketch_shown': doc.getObject(%r).Visibility}" % turned)
            undo = ("from PySide6 import QtCore\nimport FreeCADGui\n"
                    "QtCore.QTimer.singleShot(0, lambda: FreeCADGui.runCommand('Std_Undo'))\nresult = 0")
            before = json_part(m.tool("run_script", code=probe)[1])["result"]
            m.tool("run_script", code=undo)
            time.sleep(1)
            after = json_part(m.tool("run_script", code=probe)[1])["result"]
            print("Ctrl+Z of the revolve:", before, "->", after)
            assert before["tip"] == rev["created"] and before["tip_shown"] and not before["sketch_shown"], before
            assert after["tip"] != rev["created"] and after["tip_shown"] and after["sketch_shown"], after
        err, text, _ = m.tool("diff", before="s99")
        print("bad state refused:", err, text[:60])
        assert err
        m.p.stdin.close()
        m.p.wait(10)
        print("pictures in", out)
    finally:
        window.kill()
        window.wait(10)
        if freecad:  # the link to the repository's addon/, so deleting `out` cannot reach the repository
            link = os.path.join(env["FREECAD_USER_HOME"], "Mod", "VibeCAD")
            if os.path.isdir(link):
                os.rmdir(link)


if __name__ == "__main__":
    argv = sys.argv[1:]
    freecad = None
    if argv[:1] == ["--freecad"]:
        argv = argv[1:]
        freecad = os.path.abspath(argv.pop(0)) if argv and argv[0].lower().endswith(("freecad.exe", "freecad")) else FREECAD
    main(os.path.abspath(argv[0]) if argv else EXE, argv[1] if len(argv) > 1 else tempfile.mkdtemp(prefix="vibecad-mcp-"), freecad)
