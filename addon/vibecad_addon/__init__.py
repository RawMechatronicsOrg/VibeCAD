"""VibeCAD in FreeCAD: the agent bridge `vibecad --mcp` talks to, the agent's panel, the
marking menu with its previews, scans drawn from VibeCAD's scan cache, the ground grid, and
VibeCAD's own 3D view of a document in a tab (viewer.py).

`start()` runs from InitGui.py; the parts start once FreeCAD's main window is up. Each part
that fails to start says so in the report view and leaves the others working."""
import traceback

import FreeCAD
import FreeCADGui as Gui

_state = {}


def _log(text):
    FreeCAD.Console.PrintMessage("VibeCAD: %s\n" % text)


def _warn(text):
    FreeCAD.Console.PrintWarning("VibeCAD: %s\n" % text)


class _ShowPanel:
    def GetResources(self):
        return {"MenuText": "VibeCAD agent", "ToolTip": "Show the panel of the agent's calls (VibeCAD's MCP bridge)"}

    def Activated(self):
        panel = _state.get("panel")
        if panel is not None:
            panel.show()
            panel.raise_()

    def IsActive(self):
        return "panel" in _state


class _Manipulator:
    """Puts VibeCAD's commands into every workbench's menus."""

    def modifyMenuBar(self):
        items = [{"append": "VibeCAD_AgentPanel", "menuItem": "Std_DlgCustomize"}]
        if "VibeCAD_ImportScan" in Gui.listCommands():
            items.append({"insert": "VibeCAD_ImportScan", "menuItem": "Std_Export"})
        if "VibeCAD_Grid" in Gui.listCommands():
            items.append({"append": "VibeCAD_Grid", "menuItem": "Std_AxisCross"})
        if "VibeCAD_Navigation" in Gui.listCommands():
            after = "VibeCAD_Grid" if "VibeCAD_Grid" in Gui.listCommands() else "Std_AxisCross"
            items.append({"append": "VibeCAD_Navigation", "menuItem": after})
        if "VibeCAD_View" in Gui.listCommands():
            after = next((c for c in ("VibeCAD_Navigation", "VibeCAD_Grid") if c in Gui.listCommands()), "Std_AxisCross")
            items.append({"append": "VibeCAD_View", "menuItem": after})
        return items


def _start_parts():
    from PySide6 import QtCore, QtWidgets

    from . import bridge, core, panel

    mw = Gui.getMainWindow()
    core.start()
    p = _state["panel"] = panel.Panel(mw)
    mw.addDockWidget(QtCore.Qt.DockWidgetArea.RightDockWidgetArea, p)
    p.hide()
    b = _state["bridge"] = bridge.Bridge(feed=p, parent=mw)
    p.attach(b)
    QtWidgets.QApplication.instance().aboutToQuit.connect(b.close)
    if b.error:
        _warn(b.error)
    else:
        _log("agent bridge on 127.0.0.1:%d (%s)" % (b.port, b.file))
    Gui.addCommand("VibeCAD_AgentPanel", _ShowPanel())
    for name in ("scans", "marking", "grid", "navigation", "viewer"):
        try:
            module = __import__("vibecad_addon." + name, fromlist=["start"])
            module.start()
        except ImportError as e:
            if getattr(e, "name", "") != "vibecad_addon." + name:
                _warn("%s did not start: %s" % (name, traceback.format_exc()))
        except Exception:
            _warn("%s did not start: %s" % (name, traceback.format_exc()))
    _state["manipulator"] = _Manipulator()
    Gui.addWorkbenchManipulator(_state["manipulator"])
    # The workbench open now built its menus before the manipulator was there.
    try:
        Gui.activeWorkbench().reloadActive()
    except Exception:
        pass


def start():
    if _state:
        return
    _state["starting"] = True
    from PySide6 import QtCore

    def go():
        if Gui.getMainWindow() is None:
            QtCore.QTimer.singleShot(200, go)
            return
        try:
            _start_parts()
        except Exception:
            _warn("did not start: %s" % traceback.format_exc())

    QtCore.QTimer.singleShot(0, go)


def running_bridge():
    """The running agent bridge, or None."""
    return _state.get("bridge")
