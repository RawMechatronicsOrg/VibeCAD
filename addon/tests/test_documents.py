"""Documents opened and closed under the addon's feet, in a running FreeCAD GUI: a command whose
script closes its own document leaves no lock on the name, and a document listed before its
GUI side exists does not break the code that walks the open documents.

Run inside FreeCAD's GUI with the addon loaded, for instance through the addon's bridge with
`run_script`:

    import sys; sys.path.insert(0, r"<repo>/addon/tests"); import test_documents
    result = test_documents.run()

It makes and closes its own documents only (named VibeCADTestClose*), and returns every check,
passed or not.
"""
import FreeCAD

from vibecad_addon import core, marking, tools

NAME = "VibeCADTestClose"


def run():
    checks = []

    def check(name, ok, detail=None):
        checks.append({"check": name, "ok": bool(ok), "detail": None if ok else repr(detail)})

    for n in list(FreeCAD.listDocuments()):
        if n.startswith(NAME):
            FreeCAD.closeDocument(n)

    doc = FreeCAD.newDocument(NAME)
    err = None
    try:
        core.run("script", {"code": "FreeCAD.closeDocument(doc.Name)"}, doc)
    except Exception as e:
        err = str(e)
    check("the script closed its document", NAME not in FreeCAD.listDocuments())
    check("no lock is left on the name", NAME not in core._running, dict(core._running))
    check("the error, if any, says the document was closed", err is None or "closed" in err, err)

    doc = FreeCAD.newDocument(NAME)
    try:
        doc2 = FreeCAD.getDocument(doc.Name)
        reply = core.run("script", {"code": "result = doc.Name"}, doc2)
        check("the same name opened again takes commands", reply.get("result") == doc2.Name, reply)
    except Exception as e:
        check("the same name opened again takes commands", False, e)
    finally:
        FreeCAD.closeDocument(doc.Name)

    check("gui_document of a name with no GUI side is None", core.gui_document("NoSuchDocument") is None)
    try:
        marking._views()
        tools.in_command()
        check("walking the open documents works", True)
    except Exception as e:
        check("walking the open documents works", False, e)

    return {"passed": sum(c["ok"] for c in checks), "of": len(checks), "checks": checks}
