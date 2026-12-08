"""The MCP tools of `vibecad --mcp`, answered in FreeCAD: each call from the agent becomes a
worker command on the active document, and its reply the text and pictures the agent gets,
as the VibeCAD window shapes them (`agent_call` and `finish_agent` in `src/app.rs`)."""
import json
import os

import FreeCAD
import FreeCADGui as Gui

from . import core, pictures


class Refused(Exception):
    """A call the agent got wrong: its text is the error the agent reads."""


class Result:
    def __init__(self, text="", images=None, error=False):
        self.text, self.images, self.error = text, list(images or []), error


def _plane(p):
    """The plane of `new_sketch` ({base} | {object, face} | {object}) as the worker takes it."""
    p = p if isinstance(p, dict) else {}
    if isinstance(p.get("base"), str):
        return {"base": p["base"]}
    if isinstance(p.get("object"), str):
        return {"obj": p["object"], "sub": p.get("face") if isinstance(p.get("face"), str) else ""}
    raise Refused("plane: {base: \"XY\" | \"XZ\" | \"YZ\"}, or {object, face} for a flat face, or {object} for a construction plane")


def _ref(p, element):
    """An origin axis or an element ({base} | {object, <element>} | {object}) as the worker takes it."""
    p = p if isinstance(p, dict) else {}
    if isinstance(p.get("base"), str):
        return {"base": p["base"]}
    if isinstance(p.get("object"), str):
        if isinstance(p.get(element), str):
            return {"obj": p["object"], "sub": p[element]}
        return {"obj": p["object"]}
    raise Refused("give {base} or {object, %s}" % element)


def _change(c):
    """One change of `set_properties` ({object, property, value | expression}) as `set_props` takes it."""
    obj, prop = c.get("object"), c.get("property")
    if not isinstance(obj, str) or not isinstance(prop, str):
        raise Refused("a change needs object and property: %s" % json.dumps(c))
    if "value" in c and "expression" not in c:
        return {"obj": obj, "prop": prop, "value": c["value"]}
    if "expression" in c and "value" not in c:
        if not isinstance(c["expression"], str):
            raise Refused("%s.%s: an expression is a string (\"\" clears it)" % (obj, prop))
        return {"obj": obj, "prop": prop, "expression": c["expression"]}
    raise Refused("%s.%s: give either a value or an expression" % (obj, prop))


def _dry(a):
    d = a.get("dry_run")
    if d is not None and not isinstance(d, bool):
        raise Refused("dry_run is true or false, not %s" % json.dumps(d))
    return d is True


def agent_document(host):
    """The document the agent works on: the one it opened or worked on last, while it is open,
    else the active one. Switching tabs in FreeCAD does not move the agent to another document,
    whose states and objects could have the same names as its own."""
    docs = FreeCAD.listDocuments()
    doc = docs.get(host.document) if host.document else None
    if doc is None:
        doc = FreeCAD.ActiveDocument
        host.document = doc.Name if doc is not None else None
    return doc


def _status(host):
    doc = agent_document(host)
    gui_doc = Gui.getDocument(doc.Name) if doc is not None else None
    obj, sub = core.selection()
    active = FreeCAD.ActiveDocument
    return {
        "document": doc.Label if doc is not None else None,
        "active_document": active.Label if active is not None else None,
        "path": (doc.FileName or None) if doc is not None else None,
        "unsaved_edits": bool(gui_doc.Modified) if gui_doc is not None else False,
        "freecad": ".".join(FreeCAD.Version()[:3]),
        "freecad_error": None,
        "host": "FreeCAD",
        "documents": [d.Label for d in FreeCAD.listDocuments().values()],
        "note": "the tools work on `document`; open_document switches them to another file",
        "selection": {"object": obj.Name, "sub": sub} if obj is not None else None,
        "paused": host.paused,
    }


def _save_path(doc, a):
    """Where `save` writes: the document's own file, or the absolute .FCStd path given, which
    may replace another file only with `overwrite`."""
    given = a.get("path")
    if not isinstance(given, str) or not given:
        if not doc.FileName:
            raise Refused("the document has no file yet: give a path")
        return doc.FileName
    p = given if os.path.splitext(given)[1] else given + ".FCStd"
    if not os.path.isabs(p):
        raise Refused("%s is not an absolute path" % given)
    if os.path.splitext(p)[1].lower() != ".fcstd":
        raise Refused("%s: a FreeCAD document is saved as .FCStd" % given)
    same = doc.FileName and os.path.normcase(os.path.abspath(doc.FileName)) == os.path.normcase(os.path.abspath(p))
    if os.path.exists(p) and not same and a.get("overwrite") is not True:
        raise Refused("%s exists and is not this document's file; pass overwrite: true to replace it" % p)
    return p


def _open(host, a):
    path = a.get("path")
    if not isinstance(path, str) or not os.path.isfile(path):
        raise Refused("path: an existing .FCStd file, as an absolute path")
    for d in FreeCAD.listDocuments().values():
        if d.FileName and os.path.normcase(os.path.abspath(d.FileName)) == os.path.normcase(os.path.abspath(path)):
            doc = d
            break
    else:
        doc = FreeCAD.openDocument(path)
    host.document = doc.Name
    core.worker(doc)
    return {"name": doc.Name, "label": doc.Label, "path": doc.FileName}


def request(tool, a):
    """(worker command, its request) for a tool, or a reply of the tool's own as ("", result)."""
    s = lambda k: a.get(k) if isinstance(a.get(k), str) else ""
    if tool == "get_tree":
        return "tree", {}
    if tool == "get_properties":
        return "props", {"obj": s("object")}
    if tool == "get_sketch":
        return "sketch", {"obj": s("object"), "outlines": True}
    if tool == "new_sketch":
        return "new_sketch", {"plane": _plane(a.get("plane")), "context": a.get("body"), "outlines": True}
    if tool == "sketch_edit":
        req = {k: v for k, v in a.items() if k != "object"}
        req.update(obj=s("object"), outlines=True)
        return "sketch_edit", req
    if tool == "extrude":
        d = a.get("distance")
        if not isinstance(d, (int, float)) or isinstance(d, bool):
            raise Refused("distance: a number of mm, negative to cut")
        return "extrude", {"obj": s("object"), "sub": a.get("face"), "distance": d, "symmetric": a.get("symmetric")}
    if tool == "revolve":
        angle = a.get("angle") if isinstance(a.get("angle"), (int, float)) and not isinstance(a.get("angle"), bool) else 360.0
        return "revolve", {"obj": s("object"), "sub": a.get("face"), "axis": _ref(a.get("axis"), "edge"),
                           "angle": angle, "cut": a.get("cut")}
    if tool == "loft":
        if not isinstance(a.get("sections"), list):
            raise Refused("sections: a list of {object} (sketches) or {object, face}, in order")
        return "loft", {"sections": [_ref(x, "face") for x in a["sections"]], "ruled": a.get("ruled"),
                        "closed": a.get("closed"), "cut": a.get("cut")}
    if tool == "sweep":
        path = a.get("path") if isinstance(a.get("path"), dict) else {}
        if not isinstance(path.get("object"), str):
            raise Refused("path: {object} for a sketch, or {object, edges: [\"Edge3\", ...]}")
        return "sweep", {"obj": s("object"), "sub": a.get("face"), "path": {"obj": path["object"], "subs": path.get("edges")},
                         "frenet": a.get("frenet"), "cut": a.get("cut")}
    if tool == "primitive":
        req = {"kind": s("kind"), "plane": None if a.get("plane") is None else _plane(a.get("plane")),
               "mode": a.get("mode"), "context": a.get("body")}
        for k in ("length", "width", "height", "radius", "radius2"):
            req[k] = a.get(k)
        return "primitive", req
    if tool in ("set_property", "set_properties"):
        dry = _dry(a)
        if tool == "set_property":
            changes = [a]
        else:
            changes = a.get("changes")
            if not isinstance(changes, list) or not changes:
                raise Refused("changes: give at least one {object, property, value or expression}")
        req = {"changes": [_change(c if isinstance(c, dict) else {}) for c in changes]}
        if dry:
            req["dry_run"] = True
        return "set_props", req
    if tool == "validate":
        req = dict(a)
        req.setdefault("sections", 4)  # the first places come with a picture
        return "validate", req
    if tool == "run_script":
        if not isinstance(a.get("code"), str):
            raise Refused("code: give the script's Python source")
        return "script", {"code": a["code"], "params": a.get("params"), "title": a.get("title"), "dry_run": _dry(a)}
    if tool == "undo":
        return "undo", {}
    if tool == "redo":
        return "redo", {}
    if tool == "snapshot":
        return "snapshot", {"label": a.get("label")}
    if tool == "get_timeline":
        return "timeline", {"body": a.get("body")}
    if tool in ("slice", "diff"):
        return tool, {k: v for k, v in a.items() if k != "outlines"}
    raise Refused("unknown tool %s" % tool)


def shape(tool, v, outlines):
    """The worker's reply to a tool's command as the agent gets it: text, and pictures."""
    v = {k: x for k, x in v.items() if k not in ("id", "ok")}
    out = Result()
    if tool == "slice":
        img = pictures.render_slices(v, 1024)
        if img is not None:
            out.images.append(img)
        data = v if outlines else pictures.without_outlines(v)
        out.text = "%s\n%s" % (pictures.slice_legend(v), _json(data))
    elif tool == "diff":
        img = pictures.render_sections(v.get("sections") or {}, 1200)
        if img is not None:
            out.images.append(img)
            out.text = ("Picture: cuts through the centre of the changed region, normal to x, y and z (left to right; "
                        "planes (y, z), (x, z), (x, y)), with v up, each at its own scale. Grey: in both states, green: added, red: removed.\n")
        out.text += _json(pictures.without_outlines(v))
    elif tool in ("get_sketch", "new_sketch", "sketch_edit"):
        sk = v if tool == "get_sketch" else (v.get("sketch") or {})
        img = pictures.render_sketch(sk, 720)
        if img is not None:
            out.images.append(img)
            out.text = pictures.sketch_legend(sk) + "\n"
        out.text += _json(v if outlines else pictures.without_profile_outlines(v))
    elif tool == "validate":
        places = pictures.render_places(v, 384)
        if places is not None:
            out.images.append(places[0])
            out.text = places[1] + "\n"
        out.text += _json(pictures.without_sections(v))
    else:
        out.text = _json(v)
    return out


def _json(v):
    return json.dumps(v, separators=(",", ":"), allow_nan=False)


# Tools that change the document (dry runs too: they open a transaction and put it back).
EDITS = {"new_sketch", "sketch_edit", "extrude", "revolve", "loft", "sweep", "primitive", "set_property",
         "set_properties", "run_script", "undo", "redo", "save", "open_document"}


def busy():
    """Why FreeCAD cannot take a call now, or None: it is opening or recomputing a document, or
    runs a nested event loop (a modal dialog, a progress bar) that answered this call early."""
    from PySide6 import QtCore
    if QtCore.QThread.currentThread().loopLevel() > 1:
        return "a dialog or a long operation is open in FreeCAD"
    if FreeCAD.isRestoring():
        return "FreeCAD is opening a document"
    for d in FreeCAD.listDocuments().values():
        if d.Restoring or d.Recomputing or d.Transacting:
            return "FreeCAD is busy with %s" % d.Label
    return None


def in_command():
    """The command the person has open in FreeCAD (a task dialog, a sketch being edited), or None:
    the agent's edits would land in the middle of it."""
    for name in FreeCAD.listDocuments():
        gui_doc = core.gui_document(name)
        if gui_doc is not None and gui_doc.getInEdit() is not None:
            return "%s is being edited" % gui_doc.getInEdit().Object.Label
    if Gui.Control.activeDialog():
        return "a task dialog is open"
    # A command of FreeCAD's own holds the application's transaction: the agent's step would
    # close it, and its Cancel would no longer put back what it changed.
    if FreeCAD.getActiveTransaction() is not None:
        return "the command %s is running" % FreeCAD.getActiveTransaction()[0]
    try:
        from . import marking
        c = marking.controller()
        if c is not None and c.open_box() is not None:
            return "a size box of the marking menu is open"
    except ImportError:
        pass
    return None


def call(host, tool, args):
    """Answer one tool call: a Result."""
    a = args if isinstance(args, dict) else {}
    if host.paused:
        return Result("The person watching FreeCAD paused the agent; nothing was done. Wait for them, or ask them in the chat.",
                      error=True)
    try:
        if tool == "get_status":
            return Result(_json(_status(host)))
        if tool in EDITS and in_command():
            raise Refused("the person is in the middle of a command in FreeCAD (%s); nothing was done. Ask them to "
                          "finish or close it." % in_command())
        if tool == "open_document":
            return Result(_json(_open(host, a)))
        doc = agent_document(host)
        if doc is None:
            raise Refused("no document is open; use open_document or ask the person")
        if tool == "save":
            path = _save_path(doc, a)
            return Result(_json(core.run("save_as", {"path": path}, doc)))
        cmd, req = request(tool, a)
        reply = core.run(cmd, req, doc)
        Gui.updateGui()
        return shape(tool, reply, a.get("outlines") is True)
    except Refused as e:
        return Result(str(e), error=True)
    except Exception as e:  # the worker's error, as the window reports it
        return Result(core.error_text(e), error=True)
