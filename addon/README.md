# VibeCAD in FreeCAD

This folder is a FreeCAD 26.3 addon. It brings VibeCAD's agent tools into FreeCAD's own window,
so an agent can model in the FreeCAD you already use: the same MCP server (`vibecad --mcp`), the
same tools, states, diffs, cross-sections, dry runs, scripts and validators, and the same
pictures. The agent works on the document you have open, and every edit it makes is a step of
FreeCAD's own undo.

## Install

1. Install FreeCAD 26.3 or newer, and build VibeCAD (`cargo build --release`): the addon needs
   `vibecad.exe` for the MCP server.
2. Link this folder into FreeCAD's user Mod folder (once; FreeCAD then loads the addon from the
   repository, and an edit applies on FreeCAD's next start):

   ```powershell
   powershell -ExecutionPolicy Bypass -File addon\install.ps1
   ```

   `-Remove` takes the link away again. The script links into the newest FreeCAD user folder
   it finds (`%APPDATA%\FreeCAD\v26-3` and later); `-FreeCadUserDir` names another. On other
   systems link this folder as `<FreeCAD user data>/Mod/VibeCAD` (`App.getUserAppDataDir()` in
   FreeCAD's Python console gives the user data folder). Link it rather than copy it: the
   addon takes the worker from `../worker` and `vibecad.exe` from `../target/release` of the
   repository it sits in. A copy needs `worker/vibecad_worker.py` copied into
   `vibecad_addon/`, and `VIBECAD_EXE` set to `vibecad.exe`.
3. Start FreeCAD. The report view says `VibeCAD: agent bridge on 127.0.0.1:<port>`.
4. Tools → VibeCAD agent opens the agent's panel. Its Copy setup button copies the command that
   adds the MCP server to Claude Code; run it in a terminal once:

   ```
   claude mcp add vibecad -- "D:\path\to\VibeCAD\target\release\vibecad.exe" --mcp
   ```

   The command is the same as for the VibeCAD window. The server reaches whichever started
   last, the window or FreeCAD, through `agent.json` in `%LOCALAPPDATA%\VibeCAD`. The one
   that wrote it removes it when it closes, so the other is then out of reach until it starts
   again.

## The agent's panel

The panel lists every call of the agent as it runs, with its arguments, how long it took, the
pictures the agent got and the result text. Pause refuses the agent's calls until it is pressed
again. A note typed in the panel goes to the agent at the end of its next result.

## Marking menu

Hold Alt over the 3D view with no command open: a wheel opens around the pointer with the
commands for what is picked. Move toward one to light it, then let Alt go (or click) to start
it. Let go in the middle, or press Esc, and nothing happens.

| Picked | Left | Up | Right | Down |
|---|---|---|---|---|
| an edge | Fillet | | Chamfer | |
| a sketch, or a line of one | Extrude | Revolve | Sweep | Loft |
| nothing, a construction plane or an origin plane | Box | Cylinder | Sphere | Torus |

A box by the pointer takes the first size: the fillet radius or chamfer size, the extrude
distance (negative cuts), the revolve angle with its axis (the sketch's V or H axis, or X, Y,
Z), or a primitive's length or radius. The feature shows as a translucent preview while you
type: blue adds, red cuts. Enter makes it, one undoable step; Esc closes the box and leaves
nothing. A size FreeCAD cannot make says so in red in the box. Sweep and Loft open FreeCAD's
own task dialog with the sketch picked.

Differences from the VibeCAD window: fillet and chamfer take every edge picked on the object
(Ctrl-click adds edges); the revolve axis is chosen in the box, not clicked in the view; a
face offers nothing (no push-pull arrow); the icons are FreeCAD's. The wheel does not open
while a text field has focus, a task dialog is open or something is in edit. While the size
box is open, the agent's edits are refused, as during any command of yours.

## Scans

File → Import scan… adds a point cloud or a scanned mesh (PLY, STL, OBJ, E57, XYZ, PTS) as
VibeCAD does: an `App::FeaturePython` named `Scan` with the file's path and a Placement, one
undo step. FreeCAD neither reads nor stores the points. The addon draws them: it runs
`vibecad --scan-cache <file>`, VibeCAD's own fast reader, which writes its binary cache once,
and then puts the cache into FreeCAD's 3D view. Clouds are points in their own colours;
meshes are lit surfaces. The points deleted in VibeCAD (`ScanMask`) stay hidden. Documents
made in VibeCAD show their scans the same way.

On this machine 3 million points take about 1 s the first time and 0.5 s from the cache, and
10 million take 3.2 s and 1.5 s. FreeCAD stays responsive while they load.

- Scans are not picked in the 3D view, so the mouse does not slow down over millions of
  points: select them in the tree.
- A scan follows its own Placement at once; a change to the Placement of a group that holds
  it shows when the scan is next shown, or its own Placement changes.
- The scan's view provider class (`vibecad_addon.scans.ScanView`) is saved in the document.
  FreeCAD without the addon opens such a document, logs that the module is missing, and draws
  nothing for the scan.

## Ground grid

Every 3D view gets the VibeCAD window's ground grid: a square on z = 0 around the origin, sized
to what the document shows, with steps of 1, 2, 2.5 or 5 times a power of ten (25 mm for a part
a few hundred millimetres across, as Fusion shows), ten to twenty major cells of five minor
ones, finer as you zoom in. The X axis is red across it, the Y axis green, and the distance
from the origin is written at the major lines along the two edges farthest from the camera.
The grid is not picked and does not count when the view fits the model; a face lying on z = 0
covers it. It hides while a sketch is in edit, which draws its own grid. View → VibeCAD ground
grid turns it off and on, and FreeCAD keeps the choice.

## How it works

- `vibecad_addon/core.py` imports `worker/vibecad_worker.py`, the module the VibeCAD window
  runs in a headless FreeCAD, into FreeCAD's GUI. A `GuiWorker` per open document runs its
  commands on that document. Its timeline (states, trial states of dry runs) starts when the
  document opens and lives as long as it is open. Edits you make in FreeCAD between two calls of the agent become a
  state of their own (cause "edit in FreeCAD"), so `diff` against the state before a call
  shows only what the call changed. Visibility is FreeCAD's own: a new feature is shown and
  the feature and sketch under it hidden inside the step, as FreeCAD's commands do, so
  Ctrl+Z in FreeCAD shows them again.
- `vibecad_addon/bridge.py` serves the agent bridge of `src/agent.rs` from FreeCAD: the same
  `agent.json` (port, token, pid), the same one line of JSON each way. Calls run one at a time
  on Qt's main thread, the only one allowed to touch a document. A call that comes while
  FreeCAD opens or recomputes a document, or while a modal dialog is open, waits for it (up to
  a minute, then it is refused).
- `vibecad_addon/tools.py` maps the tools onto the worker's commands as the window does
  (`agent_call` and `finish_agent` in `src/app.rs`), and `pictures.py` draws the same pictures
  with Qt.
- While you are in the middle of a command (a task dialog open, a sketch in edit, the marking
  menu's size box open), the tools
  that change the document are refused with a message the agent reads: its edit would land
  inside your command. The tools that only read still work.

## Tests

```
python worker/test_mcp.py --freecad
python addon/tests/test_scans.py
python addon/tests/test_grid.py
```

and, inside a FreeCAD with the addon and a copy of `examples/plate.FCStd` open (through the
agent's `run_script`, for instance), `addon/tests/test_marking.py` (see its docstring): the
wheel's choices and pictures, previews that leave no step, Enter making one step of the right
volume, and the key path with Alt, a pointer move and typing.

The first runs the MCP test of the window against FreeCAD with the addon: it starts FreeCAD with a user
folder of its own (`FREECAD_USER_HOME`, with the addon linked into its `Mod`) and its own
`LOCALAPPDATA`, so your FreeCAD settings and the `agent.json` of a FreeCAD or VibeCAD you have
open are left alone. FreeCAD's report view goes to `home/freecad.log` in the test's output
folder.
The second reads scans through `vibecad --scan-cache` (fresh, then from the cache) and checks
the Coin nodes the addon builds from them: positions, the colours' byte order, and the points
and triangles a mask hides.
The third checks the grid's layout against the window's (`ground_grid_steps_like_fusion` in
`src/render.rs`): its steps, its lines, and which edges get the distances.

## Limits

- A call runs on FreeCAD's main thread, so FreeCAD does not respond while a long call (a big
  `validate`, a script) runs. A script is stopped after its time limit, as in the window, but
  a script that crashes FreeCAD takes your unsaved work with it: save first.
- The agent works on one document: the one it opened with `open_document`, else the one
  active when it first called. Switching tabs in FreeCAD does not move it (another document's
  states and objects can have the same names); `get_status` names its document and the active
  one. Opening a document does not close the others, unsaved or not.
- While you are in a FreeCAD command (a task dialog, a sketch in edit, any command holding the
  document's transaction, in any open document) the agent's edits are refused: its step would
  close your command's transaction, and your Cancel would no longer put things back.
- The time limit of a script stops it at its own lines. A script stuck inside one call into
  FreeCAD or OpenCASCADE runs that call to its end first.
