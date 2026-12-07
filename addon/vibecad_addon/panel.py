"""The agent's panel in FreeCAD: the VibeCAD window's AGENTIC feed as a dock. It lists every
call of the agent as it runs, with the pictures the agent got; Pause refuses the agent's calls,
and a note typed here goes to the agent with its next result."""
import json
import os
import time

from PySide6 import QtCore, QtGui, QtWidgets

from . import core

MAX_ENTRIES = 200
STATUS = {"running": ("…", "#3a7bd5"), "done": ("ok", "#289650"), "failed": ("error", "#d04040"),
          "paused": ("paused", "#d68c28")}


def vibecad_exe():
    """The vibecad executable `vibecad --mcp` runs: VIBECAD_EXE, else the repository's build."""
    if os.environ.get("VIBECAD_EXE"):
        return os.environ["VIBECAD_EXE"]
    root = os.path.dirname(os.path.dirname(core.HERE))
    name = "vibecad.exe" if os.name == "nt" else "vibecad"
    for kind in ("release", "debug"):
        p = os.path.join(root, "target", kind, name)
        if os.path.isfile(p):
            return p
    return name


class Entry(QtWidgets.QFrame):
    def __init__(self, entry, started_at):
        super().__init__()
        self.setFrameShape(QtWidgets.QFrame.Shape.NoFrame)
        lay = QtWidgets.QVBoxLayout(self)
        lay.setContentsMargins(2, 4, 2, 4)
        lay.setSpacing(2)
        self.head = QtWidgets.QLabel()
        lay.addWidget(self.head)
        args = entry.get("args")
        if isinstance(args, dict) and args:
            text = json.dumps(args, separators=(",", ":"))
            a = QtWidgets.QLabel()
            a.setFont(QtGui.QFontDatabase.systemFont(QtGui.QFontDatabase.SystemFont.FixedFont))
            a.setToolTip(text[:4000])
            a.setText(a.fontMetrics().elidedText(text, QtCore.Qt.TextElideMode.ElideRight, 360))
            lay.addWidget(a)
        self.body = QtWidgets.QVBoxLayout()
        lay.addLayout(self.body)
        self.entry, self.at = entry, entry["started"] - started_at
        self.update_head()

    def update_head(self):
        e = self.entry
        word, color = STATUS.get(e["status"], ("?", "#888"))
        took = " &nbsp;<span style='color:#888'>%d ms</span>" % (e["took"] * 1000) if e.get("took") is not None else ""
        self.head.setText("<span style='color:%s'>%s</span> &nbsp;<span style='color:#888'>%.1fs</span> &nbsp;<b>%s</b>%s"
                          % (color, word, self.at, e["tool"], took))

    def finish(self, width):
        self.update_head()
        for img in self.entry.get("images") or []:
            pic = QtWidgets.QLabel()
            pix = QtGui.QPixmap.fromImage(img)
            if pix.width() > width:
                pix = pix.scaledToWidth(width, QtCore.Qt.TransformationMode.SmoothTransformation)
            pic.setPixmap(pix)
            pic.setToolTip("What the agent got: same scale in every tile; grey both states, green added, red removed")
            self.body.addWidget(pic)
        text = self.entry.get("text") or ""
        if text:
            toggle = QtWidgets.QToolButton()
            toggle.setText("result")
            toggle.setCheckable(True)
            toggle.setArrowType(QtCore.Qt.ArrowType.RightArrow)
            toggle.setToolButtonStyle(QtCore.Qt.ToolButtonStyle.ToolButtonTextBesideIcon)
            toggle.setAutoRaise(True)
            box = QtWidgets.QPlainTextEdit(text[:6000])
            box.setReadOnly(True)
            box.setFont(QtGui.QFontDatabase.systemFont(QtGui.QFontDatabase.SystemFont.FixedFont))
            box.setMaximumHeight(220)
            box.setVisible(False)

            def flip(on, t=toggle, b=box):
                b.setVisible(on)
                t.setArrowType(QtCore.Qt.ArrowType.DownArrow if on else QtCore.Qt.ArrowType.RightArrow)

            toggle.toggled.connect(flip)
            self.body.addWidget(toggle)
            self.body.addWidget(box)


class Panel(QtWidgets.QDockWidget):
    """The feed the bridge reports to (`started`, `finished`, `take_note`)."""

    def __init__(self, parent=None):
        super().__init__("VibeCAD agent", parent)
        self.setObjectName("VibeCAD_AgentPanel")
        self.bridge = None
        self.started_at = time.time()
        self.entries = []
        root = QtWidgets.QWidget()
        lay = QtWidgets.QVBoxLayout(root)
        lay.setContentsMargins(4, 4, 4, 4)
        top = QtWidgets.QHBoxLayout()
        self.pause = QtWidgets.QPushButton("Pause")
        self.pause.setCheckable(True)
        self.pause.setToolTip("Refuse the agent's calls until it is pressed again")
        self.pause.toggled.connect(self._paused)
        copy = QtWidgets.QPushButton("Copy setup")
        copy.setToolTip("Copy the command that adds VibeCAD's MCP server to Claude Code")
        copy.clicked.connect(self._copy_setup)
        top.addWidget(self.pause)
        top.addWidget(copy)
        top.addStretch(1)
        lay.addLayout(top)
        self.state = QtWidgets.QLabel()
        self.state.setWordWrap(True)
        lay.addWidget(self.state)
        lay.addWidget(QtWidgets.QLabel("<small>Note to the agent, sent with its next result:</small>"))
        self.note = QtWidgets.QPlainTextEdit()
        self.note.setPlaceholderText("e.g. the hole should go through the flange")
        self.note.setMaximumHeight(60)
        lay.addWidget(self.note)
        self.sent = QtWidgets.QLabel()
        self.sent.setWordWrap(True)
        lay.addWidget(self.sent)
        self.scroll = QtWidgets.QScrollArea()
        self.scroll.setWidgetResizable(True)
        inner = QtWidgets.QWidget()
        self.list = QtWidgets.QVBoxLayout(inner)
        self.list.setContentsMargins(0, 0, 0, 0)
        self.empty = QtWidgets.QLabel("No calls yet. Connect an agent: Copy setup, then run the command in a terminal.")
        self.empty.setWordWrap(True)
        self.list.addWidget(self.empty)
        self.list.addStretch(1)
        self.scroll.setWidget(inner)
        lay.addWidget(self.scroll, 1)
        self.setWidget(root)

    def attach(self, bridge):
        self.bridge = bridge
        if bridge.error:
            self.state.setText("<span style='color:#d04040'>%s</span>" % bridge.error)
        else:
            self.state.setText("<small>listening on 127.0.0.1:%d</small>" % bridge.port)

    def _paused(self, on):
        if self.bridge is not None:
            self.bridge.paused = on
        self.pause.setText("Paused: press to resume" if on else "Pause")

    def _copy_setup(self):
        cmd = 'claude mcp add vibecad -- "%s" --mcp' % vibecad_exe()
        QtWidgets.QApplication.clipboard().setText(cmd)
        self.sent.setText("<small>copied: %s</small>" % cmd)

    # ---- the bridge's feed ----------------------------------------------------------

    def started(self, entry):
        self.empty.setVisible(False)
        w = Entry(entry, self.started_at)
        self.list.insertWidget(self.list.count() - 1, w)
        self.entries.append(w)
        while len(self.entries) > MAX_ENTRIES:
            old = self.entries.pop(0)
            old.setParent(None)
            old.deleteLater()
        QtCore.QTimer.singleShot(0, lambda: self.scroll.verticalScrollBar().setValue(self.scroll.verticalScrollBar().maximum()))

    def finished(self, entry, note):
        for w in reversed(self.entries):
            if w.entry is entry:
                w.finish(max(self.scroll.viewport().width() - 12, 120))
                break
        if note:
            self.sent.setText("<small>sent: %s</small>" % note.replace("<", "&lt;"))
        QtCore.QTimer.singleShot(0, lambda: self.scroll.verticalScrollBar().setValue(self.scroll.verticalScrollBar().maximum()))

    def take_note(self):
        note = self.note.toPlainText()
        if note.strip():
            self.note.clear()
        return note
