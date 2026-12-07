"""The ground grid's layout (`vibecad_addon/grid.py`), checked in FreeCAD's console: the same
steps as the VibeCAD window's grid (src/render.rs, ground_grid_steps_like_fusion), the lines
of the square, and which edges get the distances.

    python addon/tests/test_grid.py

FreeCAD's console is FREECADCMD, else FreeCAD 26.3's. Writes only to a temporary directory.
"""
import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ADDON = os.path.dirname(HERE)

# Runs in FreeCAD's console.
INNER = r'''
import json, sys
sys.path.insert(0, ADDON)
from vibecad_addon import grid as G
checks = []
def check(name, ok, detail=None):
    checks.append({"check": name, "ok": bool(ok), "detail": None if ok else repr(detail)})

g = G.around((0, 0, 0), (80, 50, 6))
check("an 80 x 50 plate: 10 mm major, 2 mm minor", g[1:] == (10.0, 2.0), g)
check("its square: whole major steps, past the part", g[0] >= 92 and abs(g[0] / g[1] - round(g[0] / g[1])) < 1e-9, g)
g = G.around((-180, -170, 0), (160, 175, 300))
check("a few hundred mm across: 25 mm steps, as Fusion", g[1] == 25.0 and g[0] >= 207, g)
near = G.for_scale(g, 40.0)
check("zoomed in: finer in the same steps", near == (g[0], 2.5, 0.5), near)
check("zoomed out: never coarser than the scene's", G.for_scale(g, 0.01)[1] == 25.0, G.for_scale(g, 0.01))
t = G.around((0.1, 0.1, 0.1), (0.2, 0.2, 0.2))
check("a tiny part still gets a grid", t[0] > 0 and t[2] > 0, t)
check("steps 1, 2, 2.5, 5", [G.nice_step(v) for v in (0.9, 1.6, 2.4, 4, 7, 40)] == [1, 2, 2.5, 5, 5, 50],
      [G.nice_step(v) for v in (0.9, 1.6, 2.4, 4, 7, 40)])

sq = (100.0, 50.0, 10.0)
minors, majors = G.lines(sq)
check("major lines: every 50 mm except the axes and the outline", len(majors) == 4 and all(abs(a[0]) == 50 or abs(a[1]) == 50 for a, b in majors), majors)
check("minor lines: every 10 mm except the major ones", len(minors) == 2 * (19 - 3), len(minors))
xs = sorted({a[0] for a, b in minors if a[0] == b[0]})
check("no minor line on a major one or an axis", 0 not in xs and 50 not in xs and -50 not in xs, xs)
check("lines span the square", all(min(a[1], b[1]) == -100 and max(a[1], b[1]) == 100 for a, b in majors if a[0] == b[0]), majors)
part_minor, part_major = G.lines(sq, (0, 0, 30, 30))
check("over a region: only the lines there, cut to it", all(0 <= a[0] <= 30 and 0 <= b[1] <= 30 for a, b in part_minor) and len(part_minor) == 6, part_minor)
check("a region outside the square: nothing", G.lines(sq, (200, 200, 300, 300)) == ([], []))
dense = G.lines((1000.0, 1.0, 0.2))
check("too many minor lines: only the major ones", dense[0] == [] and len(dense[1]) > 0, (len(dense[0]), len(dense[1])))

far = G.label_places((100.0, 50.0, 10.0), (0.5, 0.6, -0.6))
check("looking towards +X +Y: the +Y and +X edges get the distances", sorted(o for o, a in far) == [(0, 1), (1, 0)], far)
far = G.label_places((100.0, 50.0, 10.0), (-0.7, 0.1, -0.7))
check("looking towards -X: the -X edge first", far[0][0] == (-1, 0), far)
check("distances read without a sign", [G.label_text(v) for v in (-25, 0, 2.5, 1/3)] == ["25", "0", "2.5", "0.333"],
      [G.label_text(v) for v in (-25, 0, 2.5, 1/3)])
check("seen from below: hidden, ortho looking up or a perspective eye under the ground",
      G.from_below(0.5, 100, True) and G.from_below(-0.5, -10, False))
check("seen from above or edge on: shown",
      not G.from_below(-0.5, -100, True) and not G.from_below(0.0, 0, True) and not G.from_below(0.5, 10, False))
check("lines over a light background stay light", G.over((0.32, 0.33, 0.35), 0.16, (0.97, 0.97, 0.97))[0] > 0.85)
with open(RESULT, "w") as f:
    json.dump(checks, f)
'''


def freecadcmd():
    p = os.environ.get("FREECADCMD") or r"C:\Program Files\FreeCAD 26.3\bin\freecadcmd.exe"
    if not os.path.isfile(p):
        sys.exit("no FreeCAD console at %s: set FREECADCMD" % p)
    return p


def main():
    with tempfile.TemporaryDirectory() as tmp:
        result = os.path.join(tmp, "result.json")
        script = os.path.join(tmp, "inner.py")
        with open(script, "w", encoding="utf-8") as f:
            f.write("ADDON = %r\nRESULT = %r\n" % (ADDON, result) + INNER)
        subprocess.run([freecadcmd(), script], capture_output=True, timeout=300)
        if not os.path.isfile(result):
            sys.exit("FreeCAD's console wrote no result")
        with open(result) as f:
            checks = json.load(f)
    failed = [c for c in checks if not c["ok"]]
    for c in failed:
        print("FAIL", c["check"], c["detail"])
    print("test_grid: %d of %d ok" % (len(checks) - len(failed), len(checks)))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
