"""Scans drawn from VibeCAD's scan cache (`vibecad_addon/scans.py`): `vibecad --scan-cache`
builds the cache of a small coloured cloud and of a mesh, and the addon turns each into Coin
nodes in FreeCAD's console: every point, its colour in Coin's byte order, a mask's deleted
points left out, a mesh's triangles at deleted corners dropped.

    python addon/tests/test_scans.py

The vibecad program is VIBECAD_EXE, else the repository's release build; FreeCAD's console is
FREECADCMD, else FreeCAD 26.3's. Writes only to a temporary directory (the cache too).
"""
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))

# Runs in FreeCAD's console: draws each cache and writes what Coin holds.
INNER = r'''
import json, sys
sys.path.insert(0, ADDON)
import numpy as np
from vibecad_addon import scans as S
out = {}
for name, (info, deleted) in CASES.items():
    mask = np.array(deleted, dtype=bool) if deleted is not None else None
    node, origin, drawn = S.build_nodes(info["cache"], info, (lambda n, v, fp, mask=mask: mask) if mask is not None else None)
    found = {}
    for i in range(node.getNumChildren()):
        c = node.getChild(i)
        kind = c.getTypeId().getName().getString()
        if kind == "Coordinate3":
            found["points"] = [list(c.point[k].getValue()) for k in range(c.point.getNum())]
        elif kind == "PackedColor":
            found["colors"] = [c.orderedRGBA[k] & 0xFFFFFFFF for k in range(c.orderedRGBA.getNum())]
        elif kind == "IndexedFaceSet":
            found["index"] = [c.coordIndex[k] for k in range(c.coordIndex.getNum())]
        elif kind == "Normal":
            found["normals"] = c.vector.getNum()
    out[name] = {"origin": origin, "drawn": drawn, **found}
with open(RESULT, "w") as f:
    json.dump(out, f)
'''


def exe():
    p = os.environ.get("VIBECAD_EXE") or os.path.join(ROOT, "target", "release", "vibecad.exe" if os.name == "nt" else "vibecad")
    if not os.path.isfile(p):
        sys.exit("no vibecad program at %s: build it or set VIBECAD_EXE" % p)
    return p


def freecadcmd():
    p = os.environ.get("FREECADCMD") or r"C:\Program Files\FreeCAD 26.3\bin\freecadcmd.exe"
    if not os.path.isfile(p):
        sys.exit("no FreeCAD console at %s: set FREECADCMD" % p)
    return p


def scan_cache(path, env):
    r = subprocess.run([exe(), "--scan-cache", path], capture_output=True, text=True, env=env, timeout=120)
    return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])


def cached_triangles(cache):
    """The triangles of a mesh's cache, as lists of three point indices."""
    with open(cache, "rb") as f:
        data = f.read()
    hlen = struct.unpack_from("<Q", data, 8)[0]
    header = json.loads(data[16:16 + hlen])
    n = sum(c["count"] for c in header["chunks"])
    at = 16 + hlen + 20 * n
    return [list(struct.unpack_from("<3I", data, at + 12 * k)) for k in range(header["triangles"])]


def main():
    tmp = tempfile.mkdtemp(prefix="vibecad-addon-scans-")
    try:
        env = dict(os.environ, LOCALAPPDATA=tmp, VIBECAD_CACHE_DIR=os.path.join(tmp, "cache"))
        # Four points far from the origin, each its own colour.
        cloud = os.path.join(tmp, "cloud.ply")
        pts = [(1000.0, 2000.0, 5.0, 255, 0, 0), (1010.0, 2000.0, 5.0, 0, 255, 0),
               (1000.0, 2010.0, 5.0, 0, 0, 255), (1010.0, 2010.0, 6.0, 10, 20, 30)]
        with open(cloud, "wb") as f:
            f.write(b"ply\nformat binary_little_endian 1.0\nelement vertex 4\nproperty float x\nproperty float y\n"
                    b"property float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nend_header\n")
            for p in pts:
                f.write(struct.pack("<3f3B", *p))
        # Two triangles of a square.
        mesh = os.path.join(tmp, "square.ply")
        with open(mesh, "w") as f:
            f.write("ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n"
                    "element face 2\nproperty list uchar int vertex_indices\nend_header\n"
                    "0 0 0\n10 0 0\n10 10 0\n0 10 0\n3 0 1 2\n3 0 2 3\n")

        code, info = scan_cache(cloud, env)
        assert code == 0 and info["points"] == 4 and info["triangles"] == 0 and not info["from_cache"], info
        assert os.path.isfile(info["cache"]) and info["cache"].startswith(tmp), info
        code, again = scan_cache(cloud, env)
        assert again["from_cache"] and again["cache"] == info["cache"], again
        code, minfo = scan_cache(mesh, env)
        assert code == 0 and minfo["points"] == 4 and minfo["triangles"] == 2, minfo
        code, missing = scan_cache(os.path.join(tmp, "gone.ply"), env)
        assert code == 1 and "gone.ply" in missing["error"], missing

        # A corner of one triangle only (where it is in the cache's order is the cache's to say).
        tris = cached_triangles(minfo["cache"])
        corner = next(v for v in range(4) if (v in tris[0]) != (v in tris[1]))
        result = os.path.join(tmp, "result.json")
        cases = {"cloud": (info, None), "cloud_masked": (info, [True, False, False, False]),
                 "mesh": (minfo, None), "mesh_masked": (minfo, [v == corner for v in range(4)])}
        script = os.path.join(tmp, "inner.py")
        with open(script, "w") as f:
            f.write("ADDON = %r\nRESULT = %r\nCASES = %r\n" % (os.path.join(ROOT, "addon"), result, cases) + INNER)
        subprocess.run([freecadcmd(), script], capture_output=True, text=True, timeout=300)
        if not os.path.isfile(result):
            sys.exit("FreeCAD's console wrote no result: run %s on %s to see why" % (freecadcmd(), script))
        with open(result) as f:
            got = json.load(f)

        c = got["cloud"]
        assert c["drawn"] == {"points": 4, "triangles": 0}, c["drawn"]
        # Each point back where it was, with its own colour as 0xRRGGBBAA.
        placed = {tuple(round(v + o, 3) for v, o in zip(p, c["origin"])): col for p, col in zip(c["points"], c["colors"])}
        want = {p[:3]: (p[3] << 24 | p[4] << 16 | p[5] << 8 | 0xFF) for p in pts}
        assert placed == want, (placed, want)
        # The first point of the cache's order deleted: the other three stay.
        m = got["cloud_masked"]
        assert m["drawn"]["points"] == 3 and len(m["points"]) == 3 and c["points"][0] not in m["points"], m

        s = got["mesh"]
        assert s["drawn"] == {"points": 4, "triangles": 2} and len(s["index"]) == 8 and s["index"][3::4] == [-1, -1], s
        assert s["normals"] == 4 and "colors" not in s, s
        assert sorted(map(sorted, tris)) == sorted(map(sorted, (s["index"][0:3], s["index"][4:7]))), (tris, s)
        # That corner deleted: its triangle goes, the other stays.
        sm = got["mesh_masked"]
        kept = [t for t in tris if corner not in t]
        assert sm["drawn"]["triangles"] == 1 and sm["index"] == kept[0] + [-1], (sm, kept)
        print("test_scans: ok")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
