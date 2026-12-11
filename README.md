# VibeCAD

[![Build](https://github.com/RawMechatronicsOrg/VibeCAD/actions/workflows/build.yml/badge.svg)](https://github.com/RawMechatronicsOrg/VibeCAD/actions/workflows/build.yml)
[![Latest release](https://img.shields.io/github/v/release/RawMechatronicsOrg/VibeCAD)](https://github.com/RawMechatronicsOrg/VibeCAD/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**A better window on FreeCAD, for you and for your agent.**

VibeCAD is a front end to FreeCAD, not a fork of its modelling core and not a new file format.
FreeCAD runs headless in its own process and does all the modelling; VibeCAD draws its shapes
with wgpu and edits its documents through it. Documents stay ordinary `.FCStd` files that
FreeCAD opens as before, colours included, so the two can be used side by side and nothing
has to be converted, in either direction.

**[Download for Windows](https://github.com/RawMechatronicsOrg/VibeCAD/releases/latest/download/vibecad-windows-x86_64.zip)** ·
**[Download for Linux](https://github.com/RawMechatronicsOrg/VibeCAD/releases/latest/download/vibecad-linux-x86_64.tar.gz)** ·
[All releases](https://github.com/RawMechatronicsOrg/VibeCAD/releases)

![The VibeCAD window: ribbon, model tree, 3D view with the sample plate, view cube and timeline](docs/screenshot.png)

## What you get

For you:

- **The layout of the big CAD tools.** A ribbon, the 3D view filling the window, the model tree
  and the properties floating over it, a view cube, and a timeline of what each body is built
  from, with a rollback marker to drag.
- **Sketching in place, as in Fusion.** Draw, constrain and dimension on a face or a plane;
  FreeCAD's Sketcher solves.
- **Direct handles.** Hold Alt to push or pull a picked face by its arrow, or to open a wheel of
  what fits a picked edge (fillet, chamfer) and type the size; drag a fillet's radius and see
  the round follow. What an extrude would add shows in blue, what it would cut in red.
- **Native FreeCAD objects.** Sketch, plane, extrude, revolve, loft, sweep, box, cylinder,
  sphere, torus, fillet, chamfer, mirror, patterns and copies are made as the Pads, Pockets,
  Revolutions, Lofts, Pipes, primitives and other features FreeCAD knows.
- **Checks that point at the mistake.** The validators list thin walls, slits, steps and other
  places too small to be meant, show each in the view, and name the feature and the sketch to
  mend.
- **Scans beside the model.** Point clouds and scanned meshes (PLY, STL, OBJ, E57, XYZ/PTS)
  of tens of millions of points, drawn with the model and placed like any object, meshes as
  their surfaces; FreeCAD keeps only the file's path. Select points with a lasso or a click, delete them (undoably,
  saved in the document, the file untouched), colour them by height or normal, save what is
  left as PLY.
- **Large assemblies that open at once.** Boxes first, then the meshes, tessellated by several
  processes and kept in a disk cache.
- **Projects with their history.** A project is a folder of parts and assemblies, versioned with
  git under the hood: saving commits, a branch is a variant of the design, and any older version
  opens read-only or is compared with the open document body by body.

For your agent:

- **An MCP server built in.** `vibecad --mcp` connects Claude Code, or any other MCP client, to
  the document open in the window: the agent edits what you see, and you see what it edits.
- **Tools to model with.** Read the tree, the properties and the sketches; draw and constrain
  sketches, extrude, revolve, loft and sweep them, make boxes, cylinders, spheres and tori, set
  properties and expressions; undo, redo, save.
- **Tools to check its own work.** Every edit leaves a state. `diff` gives the exact solids
  added and removed between two states, `slice` cuts the bodies like an MRI and returns
  pictures, `validate` finds the places too small to be meant, and a dry run tries an edit
  without making it.
- **You stay in charge.** The AGENTIC tab shows every call as it happens, with its pictures;
  pause the agent or leave it a note there.

It is a prototype: see [Limits](#limits) for what is missing.

## Install

1. Install [FreeCAD](https://www.freecad.org/downloads.php) 26.3 or newer. VibeCAD uses it and
   does not come with it.
2. Download the archive for your system (above), unpack it and start `vibecad`. To see a model
   at once, give it the sample: `vibecad examples/plate.FCStd`.

On Windows the program is not signed, so SmartScreen asks before its first start (More info →
Run anyway). The Linux build needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36) and
a Vulkan driver.

VibeCAD looks for FreeCAD's console (`freecadcmd`) in `C:\Program Files\FreeCAD*\bin`, in
`/Applications/FreeCAD.app` on macOS, then on `PATH`. Set `VIBECAD_FREECAD_CMD` to its full path
if it is elsewhere.

`examples/plate.FCStd` is a PartDesign body: a constrained sketch, a pad and a pocket. Select
`Pad` in the tree and change `Length` to see the model recompute.

## Connect your agent

With a document open in the window, add VibeCAD to your agent once. For Claude Code (AGENTIC →
Copy setup puts this command, with the right path, on the clipboard):

```
claude mcp add vibecad -- "C:\path\to\vibecad.exe" --mcp
```

Then ask it for a change to the model. [Agents (MCP)](#agents-mcp) lists the tools.

### In FreeCAD itself

The same tools work in FreeCAD's own window through the addon in [`addon/`](addon/README.md):
link it into FreeCAD with `addon\install.ps1`, start FreeCAD, and the same `claude mcp add` command
connects your agent to the document open there. Tools → VibeCAD agent shows its calls.

## Updates

On start VibeCAD asks GitHub once whether there is a newer release. If there is, the status
line says so with a link to its downloads; nothing is downloaded or installed by itself, and a
failed check is silent. Set `VIBECAD_NO_UPDATE_CHECK` to turn the check off.

## Build from source

Needs Rust (1.88 or newer) and FreeCAD, as above.

```
cargo run --release -- examples/plate.FCStd
```

Rebuild the sample with `freecadcmd examples/make_sample.py` from the repository root.

Every push to `main` or `development` and every pull request is tested and built for Windows
and Linux by `.github/workflows/build.yml`. To
publish a release, set the version in `Cargo.toml`, then tag that commit `v` plus the version
and push the tag: the workflow attaches both archives to a new GitHub release, and running
copies of VibeCAD offer it on their next start.

```
git tag v0.2.0
git push origin v0.2.0
```

## The window

Started without a file, the window opens on its home screen, as Fusion does: New design, Open
and New project on the left, and the documents opened or saved lately as cards with a picture
of the model, newest first. The picture is the 3D view as it was when the document was last
opened or saved here (kept in the per-user cache folder); a document never opened here shows
the thumbnail FreeCAD's GUI stores in the FCStd. Click a card to open it; pin it to keep it at
the top; right-click it to show the file in Explorer, copy its path or take it off the list (the
file stays). Type in the search box to filter by name, folder or project, and Enter opens the
first match. HOME in the ribbon comes back here with the document still open; any other tab, or
Esc, goes back to it. Dropping an FCStd or a `.vibecad` project anywhere on the window opens it.
The list is `recent.json` beside the settings.

Projects are listed apart from documents of their own: a document saved in a project's folder
puts the project at the top of the list, not the document. Clicking a project's card shows its
history in place of the list: its branches side by side, left to right, oldest commit first, each
commit a card with a picture of the project's main document as that commit has it. Pick a commit
to see the parts it changed against the commit before it, each drawn as it is now with what the
commit added in green and what it removed in red; a part made or deleted is all green or all red.
Open this version opens that commit's document read-only; Open project opens the folder's
current one. The pictures are made one at a time in the background (FreeCAD reads each version
beside the open document, which stays as it was) and kept in the cache folder by commit. HOME is
there in every mode; on the home screen it goes back from a project to the list.

Add files… (on a project's history, or in the project panel's Files), or dropping FCStd files on
a project's history, adds FreeCAD documents to the project and commits them. A document is copied
in with every document it links to that is not in the project yet (an assembly brings its
parts), keeping their places relative to each other, and the copies link to each other, so the
project needs nothing outside its folder. A document copied in before is not copied again, even
for another assembly: what links to it links to that copy. A name already taken gets " (2)";
nothing in the project is overwritten, and the source files are only read. A document already in
the project that linked to files outside it is saved again to link to their copies. The first
document added to a project without a main document becomes it. The copying runs in a FreeCAD of
its own, so the open document is not touched; what it has not saved is not in the copy.

The window follows the layout of the big CAD tools: a ribbon on top (FILE, EDIT, VIEW), the 3D
view under it filling the window, the model tree and the properties of the selected object as
translucent panels floating over the view (fold them by their header), and a view cube in the
top-right corner. Click a face of the cube for that view, an edge or a corner for the views in
between, drag it to orbit; the house next to it goes back to the isometric view.

As in Fusion, the tree lists parts only; what a PartDesign body is built from (sketches, pads,
pockets, fillets, patterns) is on the timeline along the bottom, in the order it is built, each
sketch just before the feature made from it. Click a step to select it. The orange rollback
marker sits after the body's tip, the feature whose shape is the body's: drag it back to see the
body as it was at an earlier step (the steps after it fade), and forward again. That is FreeCAD's
Set tip, so it is undone with Undo and saved with the document.

The view has a light background and a ground grid on the XY plane through the origin, as in
Fusion: minor and major lines (steps of 1, 2, 2.5 or 5 × 10^n mm; a major cell of about 90 pixels,
so the lines and their labels get finer as you zoom in),
the X axis red and the Y axis green, and the distance from the origin along the two far edges.
Labels are left out where the ground is seen too edge-on to read. Parts hide the grid; the
labels are drawn over the view and are not hidden by parts yet.
VIEW → DISPLAY → Grid switches it. VIEW → DISPLAY also switches the palette (objects that only have FreeCAD's
default grey get a muted colour each, by their name; off: the document's colours only). The
EDGE WIDTH slider sets the edge width from 1 to 4 pixels (default 1.5).

| Input | Does |
| --- | --- |
| drag | orbit |
| right or middle drag, shift + drag | pan |
| wheel | zoom |
| click | select the corner near the cursor, else the edge near it, else the face under it (and its object) |
| hold Alt | on a selected edge, the marking menu: point at a choice, let Alt go; on a selected flat face, its push-pull arrow (see [Modelling](#modelling)) |
| double click, `F` | fit all |
| `0` `1` `2` `3` | isometric (from the front-right), front, top, right |
| `O` | orthographic / perspective |
| Ctrl+N, Ctrl+O, Ctrl+S, Ctrl+Shift+S, Ctrl+E | new, open, save, save as, export |
| Ctrl+Z, Ctrl+Y | undo, redo |
| Esc | close the open command, else clear the selection |
| Del | delete the selected object |

## Projects

A part is a document of features; an assembly is a document of links to parts in other files.
A project keeps them together: a folder with a metafile `<name>.vibecad` at its root, versioned
with git (libgit2, built into VibeCAD: git itself need not be installed). FILE → New project
makes a folder one: it writes the metafile, a `.gitattributes` that marks `.FCStd` files binary
and a `.gitignore` for FreeCAD's backups, and commits what the folder holds. Open the metafile
(Ctrl+O, or `vibecad frame.vibecad`) to open the project and its document, the one marked
"opens first";
opening any document inside a project's folder opens its project too.

The metafile holds only what is nowhere else:

```json
{ "vibecad_project": 1, "name": "frame", "root": "assembly/frame.FCStd" }
```

The list of parts is the folder itself, and what an assembly is made of is in its links, which
FreeCAD keeps as paths relative to the assembly's file.

The project panel on the left (FILE → Project shows or hides it) has three parts:

- **Branches.** Every branch, the one the folder holds lit. Click another to switch to it: its
  files go in the folder and the document opens again (files changed and not committed are
  committed first, after asking). Merge here takes a branch's work into the lit one. A field
  makes a new branch from the lit one. Switching and merging wait while FreeCAD is still saving,
  loading or editing.
- **Files.** Every file of the project, marked M (changed), + (new) or D (deleted) since the
  last commit. Click a document to open it; right-click makes it the one opened with the project.
  A field and Commit commit every change, those other programs made included.
- **History.** The branch's commits, newest first. Click one for its Compare and Open read-only
  buttons (right-click gives them too). Compare sets it against the open
  document: the Compare panel lists the bodies that changed with their change of volume, and
  cuts through the changed region (green: added since that version, red: removed). Double-click
  one to open that version's copy, read-only (Save as keeps it under another name).

Saving a document of the project commits it to the branch, with the steps made since the last
save as the message ("frame.FCStd: Sketch, Extrude, Fillet"). FreeCAD documents are zip files,
so git keeps each saved version whole and never merges inside one: a merge takes each file from
one side, and asks which, file by file, when both branches changed it. Keep parts in files of
their own and two branches rarely touch the same one.

When the agent changes a document of a project, its edits go to a branch of their own,
`agent/<date-time>` (UTC), made from the branch you were on; the panel then offers to merge it
back or to return without it. The branch is made at the agent's first edit that changed
something; when you had edits not saved yet, the agent stays on your branch instead, so that your
edits are not carried off with its own. Leaving the agent's branch while its edits are not saved
saves them there first, so its work is never lost by switching. Untick "Agent edits on a branch of their own" to let it
work on your branch. `get_status` tells the agent the project, branch and files not committed,
and `diff` and `slice` take `before: "commit:HEAD"` (or a branch, or a commit id) to compare with
a committed version.

FILE → New project makes a folder a project. A folder inside another git repository (a home
folder kept in git, say) gets a repository of its own unless you choose to keep the versions in
the outer one, whose branches are then shared with everything else in it; the panel names that
repository. A folder with more than 2000 files or 2 GB asks first, since all of it is committed.
Older versions written for opening or comparing go to the system's temporary folder, read-only,
and are removed after a week.

## Modelling

EDIT holds the operations. Each opens a dialog where the properties are; it starts from what is
selected, and while it is open a click in the view or the tree fills its lit field (the part, or
a face or plane). OK makes one undoable step; the new object is selected, so its numbers can be
changed in the property panel afterwards. Everything made is a native FreeCAD object, so FreeCAD
opens the document as before.

| Command | Takes | Makes |
| --- | --- | --- |
| Sketch | a flat face, a construction plane or XY/XZ/YZ (picking it starts the sketch) | `Sketcher::SketchObject` attached to it, open in sketch mode |
| Plane | a flat face, a construction plane or XY/XZ/YZ; offset, angle | `PartDesign::Plane` attached to it |
| Extrude | a flat face, or a sketch (in the tree, or a click on its line); distance (drag the arrow), both sides | `Pad` (positive) or `Pocket` (negative) |
| Revolve | a sketch or a flat face, then the axis: X/Y/Z, an edge, a line of a sketch, a round face; angle, cut away | `PartDesign::Revolution` or `Groove`; `Part::Revolution` for a sketch outside a body |
| Sweep | a sketch or a flat face, then the path: a sketch, or edges of one part; Frenet, cut away | `PartDesign::AdditivePipe` or `SubtractivePipe`; `Part::Sweep` outside a body |
| Loft | two or more sketches (or flat faces), in the order clicked; ruled, closed, cut away | `PartDesign::AdditiveLoft` or `SubtractiveLoft`; `Part::Loft` outside a body |
| Box, Cylinder, Sphere, Torus | a flat face (stood in its middle), a plane or XY/XZ/YZ, or nothing (the origin); sizes; new solid, join or cut | `Part::Box` ... attached to the face or plane, or `PartDesign::AdditiveBox` ... / `SubtractiveBox` ... in the body |
| Fillet, Chamfer | edges of one part (a face stands for all its edges); radius or size (drag the arrow) | `PartDesign::Fillet` / `Chamfer` |
| Mirror | a part, a plane; new solid or join | `Part::Mirroring`, or `PartDesign::Mirrored` of the whole body |
| Circular | a part, X/Y/Z or a round face (its axis); count, angle | `PartDesign::PolarPattern` of the whole body |
| Linear | a part, X/Y/Z or a flat face (its normal); count, spacing | `PartDesign::LinearPattern` of the whole body |
| Copy | a part; move X/Y/Z, linked | an independent copy, or an `App::Link` |
| Delete | the selection | removes it; refused while another object uses it |

- A feature goes after its body's tip and becomes the tip; only the tip of a body is drawn, as in
  FreeCAD. Patterns and joined mirrors work on the whole body, which may then hold several solids.
- A plain solid (a Part feature, an imported shape, a mirror image) that gets a PartDesign
  feature first becomes the base of a new body, as FreeCAD's "body from a solid" does; its face
  numbers stay the same. A link shows another part, so it is mirrored and copied, not changed.
- A step whose result fails to compute, or leaves no solid, is undone at once and its error is
  shown; nothing half-made stays in the document.
- Revolve, sweep and loft follow the sketch, as Extrude does: a sketch in a PartDesign body gets
  the body's feature (a Revolution, a Pipe, a Loft, or with "Cut away" a Groove or a subtractive
  one, which needs a solid in the body to cut); a sketch outside any body gets the Part
  workbench's object, a solid of its own (cut away is refused there). A flat face as the profile
  goes through its part's body. The sections of a loft are all in one body or all outside. A
  sketch's profiles must be closed, as for Extrude. These stay native and parametric: changing
  the sketch or the angle in the property panel changes the solid.
- A click on a line of a sketch shown in the view picks it (it lights up under the pointer, and
  wins over the face behind it), with no command open or while a command waits for a sketch,
  an axis or a path: the sketch for a profile, a section or a path, the line itself for an
  axis. A sketch in the tree works too. In Revolve and Sweep, once the profile is picked the
  axis or path field is next.
- Revolve, Sweep, Loft and the primitives show what they would make while their dialog is open:
  the solid they add as a faint blue tint with its edges, what they cut in red, following each
  change of a field or a pick (one worker reply behind). The worker makes the real feature in
  a step it then undoes (the command with `preview`), and sends back that feature's own solid
  (a Revolution's turned profile, not the whole body); nothing stays in the document or its
  undo history.
- Primitives: started on a face of a part they join it (PartDesign additive primitive in its
  body); otherwise they start as a new solid, a `Part` primitive. New solid is attached to the
  face or plane, so it follows when that moves; Join and Cut make the PartDesign feature in the
  body of the face or plane, or on an origin plane in the selection's body (else the only body,
  else a new one), and a cut points into the material behind the plane. On a face a box stands
  by the middle of its bottom, a cylinder by its base's centre, a sphere and a torus by their
  centre, at the face's centre of mass; on a plane or at the origin they stand at its origin,
  a box by its corner, as FreeCAD puts them. FreeCAD's primitives keep their sizes as
  properties.
- Construction planes are drawn as translucent orange squares over the model, centred where
  the model's centre falls on them, and can be clicked. A placement (a plane's
  `AttachmentOffset`, an object's `Placement`) shows as six numbers: x, y, z, yaw, pitch, roll.

**Sketch mode.** Create sketch (EDIT → CREATE → Sketch), or a double click on a sketch in the
timeline or the tree, opens the sketch in place: the camera turns to face it, its x to the right,
and the ribbon holds its tools instead of the tabs' buttons. Line (L) draws segments end to end
until Esc or a double click; Rectangle (R) takes two corners, Center rect the centre and a corner;
Circle (C) the centre and a point on it; Arc (A) its start, its end and a point on it; Point (P).
A click snaps to a point of the sketch or its origin within a few pixels (and is joined to it
with a coincident constraint), else lines up with the click before it (and the line gets a
horizontal or vertical constraint), else rounds to a step that follows the zoom; the shape to
come is previewed dashed with its length or size. Each finished shape is one `sketch_edit`, one
undo step, solved by FreeCAD. With no tool, a click picks elements (Ctrl or Shift adds); Del
deletes them and X makes them construction geometry (dashed orange, never part of a profile).

CONSTRAIN holds Dimension (D) and the constraints: coincident (two points, or a point onto a
curve), horizontal/vertical (a line or two points, whichever it is nearer), parallel,
perpendicular, tangent, equal, midpoint, concentric and fix. A constraint tool takes clicks on
points and elements (points win within a few pixels) and adds the constraint once it has what it
needs; elements picked before the tool apply at once. Dimension takes a line (its length), a
circle (diameter), an arc (radius), two points, a point and a line, or two lines (their angle, or
their distance when parallel), and opens a box by the pointer with the value it measures: type
the value, Enter. Dimensions are drawn by what they measure, the other constraints as small
marks (H, V, //, ...); a click picks one (Del removes it) and a double click on a dimension opens
its value. With no tool, a point or a line can be dragged: while the pointer moves, dry runs show
where the solver puts everything, and the release makes one move (with undone steps waiting for
redo, which a dry run would drop, only the release moves it).
The sketch is drawn over the view from the worker's description: blue while it can still move,
black once fully constrained; its closed profiles are shaded orange (triangulated by the worker).
A panel where the properties stand shows its elements, constraints, degrees of freedom and
profiles. Esc drops the shape being drawn, then the tool, then the picked elements, then leaves
the sketch, as Finish sketch does; the sketch stays selected, so Extrude takes it as its profile.

**Edges, corners and handles.** An edge under the cursor lights up light blue; a click picks it
(blue), as a face is picked, and the property panel says which (`picked Edge3`). A corner
(vertex) within a few points of the cursor wins over its edges: it lights up as a dot, and a
click picks it (`Vertex2`). Only edges and corners of the faces under and around the cursor
count, so those hidden behind the part are not picked. Corners are picked with no command open;
a command that takes edges takes edges only. In Fillet and Chamfer each click on an edge adds it or takes it
out again. While Alt is held, a selected flat face carries an arrow along its normal, standing
where the pointer was on the face when Alt went down (on the nearest point of its border when
the pointer was off it); it stays there while the pointer moves on. Drag it to push or pull the
face, as Fusion's press-pull does (Alt may be let go once the drag has begun).
That opens Extrude with the distance dragged; the solid it would add shows in blue, what it
would cut in red, and OK (or Enter) makes it. The Extrude dialog has the same arrow. Fillet and
Chamfer have one on their first edge for the radius or size, pointing where the round or the
bevel goes: into the part at an edge that sticks out, out of it at an inside corner. Dragging
along it makes the size larger, and the faces the fillet or chamfer would add show as a faint
blue tint with a blue outline, so the part shows through, following the drag; the label says when FreeCAD cannot make that size. The worker makes them
on a copy of the shape (`fillet_preview`), so the document does not change until OK. Values
snap to round steps that follow the zoom. The edges come from the worker on
demand (`edges`: per edge its polyline, the faces it bounds, the way out of its corner and
whether that corner sticks out, and per vertex where it is and the edges that end there), the face from `face` (its triangles,
centre and outward normal), and are kept until the model changes.

**Marking menu.** Hold Alt over the view with something picked and no command open: a wheel
opens around the pointer with the commands for what is picked. Move the pointer towards one to
light it and let Alt go (or click) to start it; let go in the middle, or press Esc, and nothing
happens. For an edge the wheel holds Fillet (left) and Chamfer (right); for a sketch (picked in
the tree, by a click on one of its lines, or as it stays selected after Finish sketch) Extrude
(left), Revolve (up), Sweep (right) and Loft (down); with nothing picked, or a construction
plane, Box (left), Cylinder (up), Sphere (right) and Torus (down), at the origin or on the
plane. The command starts as from the ribbon, with what is picked in its dialog. For an edge
the arrow stands on the edge, and a box by the pointer takes the radius or size; for Extrude
the distance, for Revolve the angle (click the axis while the box is open), for a
primitive its first size (a box's length, a radius); Sweep and Loft open their dialog only. It shows the size the arrow is dragged to, and once the arrow is let
go the size is selected, so typing replaces it: type it, Enter (or the OK beside it) makes the fillet or chamfer (one undoable step, the
same `fillet` request as the dialog's OK), Esc closes the command; the other commands make
their step the same way. Over a face Alt shows its push-pull arrow instead; over a corner or a
whole part it does nothing yet. Alt with Ctrl or
Shift, or with a text field being typed in, opens nothing.

Typed numbers apply on Enter or when the field loses focus. Opening another file or closing the
window asks before unsaved edits are lost. If FreeCAD crashes, File → Restart FreeCAD starts a new
one and reopens the file.

## Validators

EDIT → INSPECT → Check opens a panel that lists what the validators find in the model, worst
first, and keeps it up to date: while it is open the check runs again after every change (not
while a sketch is drawn), so a place that was mended leaves the list. Every place has a dot in
the view. A click on a row turns the view to the place and draws its box; a second click goes
close. The row says how small it is, what it is and in which part; picked, it says which faces
and edges, and the feature at which the place first shows, with the sketch that feature is
built from: that is where to mend it. "Smaller than" sets what counts as too small (left alone:
0.1 mm, or a thousandth of the model's size if that is less). Whether the panel is open is kept
between runs, like the other switches.

The validators are a stack in the worker (`VALIDATORS` in `vibecad_worker.py`): each is a
generator that looks at one body's shape and yields findings (kind, size, where, the faces and
edges). Findings that lie together, whichever validator made them, become one place. The
first validator, `degenerate`, finds what is too small to be meant, the kind of thing several
extruded sketches leave when they miss each other by a hair:

| Kind | What |
| --- | --- |
| thin wall | two faces closer than the limit with material between them |
| narrow gap | the same with air between them: a slit, or two solids nearly touching |
| step | two faces less than the limit apart that are neither back to back nor face to face: offset, or parted by a strip (a chamfer or fillet under the limit reads so) |
| narrow face, short edge | a strip narrower, an edge shorter than the limit; a pin or hole thinner than it |
| sharp edge, sharp slit | material, or air, that thins out to nothing: faces meeting at under 10° |
| touching faces, edge of several faces | a solid that touches itself, or another solid of the body, without being joined |

It measures the exact faces (OCCT's distance between two faces, the surfaces' normals), so a
sliver of a hundredth of a millimetre is found as surely as a large one; nothing is sampled.
Faces are paired by their boxes first: a plate with 900 holes took 0.6 s. Findings are joined into a
place by the distance between their shapes, not by their boxes, so a part that lies askew gives
the same places. The feature a place is "since" is found by running the same check on the
shapes of the body's features, halving between the first and the tip (which takes a place that
is there at a feature to stay to the tip); a place has no "since" when the time ran out or a
feature on the way could not be checked whole.

## How it works

```
 vibecad (Rust: eframe/egui + wgpu)          freecadcmd + worker/vibecad_worker.py
 ┌───────────────────────────────┐  TCP     ┌──────────────────────────────────────┐
 │ tree · properties · 3D view   │ 127.0.0.1│ FreeCAD App layer: Document, Part,   │
 │ scene.rs: split per face,     │◄────────►│ PartDesign, Sketcher, OCCT           │
 │   instances, feature edges    │  frames  │ MeshPart tessellation, cached per    │
 │ render.rs: MSAA view, face ids│          │ shape; GuiDocument.xml read/restored │
 └───────────────────────────────┘          └──────────────────────────────────────┘
```

- **Worker.** `src/worker.rs` writes the embedded `vibecad_worker.py` into a new private
  directory, listens on a free localhost port and starts `freecadcmd` with `VIBECAD_ADDR` and a
  random `VIBECAD_TOKEN`; the script connects back and must greet with the token. The listener
  closes after that one connection, and the directory is removed once FreeCAD has read the script. Every message is a JSON header plus an optional binary payload, both
  length-prefixed (see the script's docstring). Commands: `open`, `new`, `tree`, `props`,
  `set_prop`, `set_props`, `script`, `sketch`, `new_sketch`, `sketch_edit`, `set_visible`, `set_tip`, `undo`, `redo`, `scene`, `save_as`, `export`, the modelling
  ones (`datum_plane`, `extrude`, `revolve`, `loft`, `sweep`, `primitive`, `fillet`, `mirror`,
  `pattern`, `copy`, `delete`), `edges`,
  `face` and `fillet_preview` for picking edges and drawing handles and previews, and the agent's (`snapshot`, `timeline`,
  `slice`, `diff`), `load_version` (an older version's file read as a state `v1`, `v2`, ...
  that `diff` and `slice` take, its documents closed again), `validate`, `add_scan` and
  `scan_mask`. Requests go out as
  they are made; replies come back in order, a scene's stream frames before its reply, except
  that `tree` and `props` asked while a scene streams are answered at once, between its frames,
  so the tree and the properties of a selected part do not wait for a large assembly to load.
  The window writes each request from a thread of its own the moment it is made, and matches
  replies to requests by id.
- **Tessellators.** The worker does not tessellate itself: it starts processes of its own
  (`VIBECAD_TESSELLATORS`; by default one per core but one, at most 4; 0 meshes in the worker), each a
  `freecadcmd` running the same script with `VIBECAD_ROLE=tessellator` and connecting back to
  the worker with a token, as the worker does to the window. A shape goes to an idle one as
  BREP text (`exportBrepToString`) with the tolerance, and its mesh comes back in the same
  format as the scene's. Faces keep their order through BREP, so face numbers, colours and
  picking are unchanged; OCCT may split a face along the other diagonal or add a point or two
  on a curved one, within the tolerance. A crash in OCCT costs a process, which is started
  again, not the document: the shape is tried once more, and one that stops a second
  tessellator is reported in `skipped` and not meshed again in that session. On Windows the
  tessellators sit in a job object that ends them with the worker, even when the window kills
  it; elsewhere they end once the worker's connection closes, after the shape they are on. On
  `open` and `new` the shapes still being meshed for the old document are dropped. If no
  tessellator can be started (`freecadcmd` unknown: the window passes its path in
  `VIBECAD_FREECAD_CMD`) the worker meshes itself, as before. The scene's `stats` say how many
  tessellators there were and how many meshes they made (`pooled`).
- **Scene.** The worker tessellates each distinct shape once (`MeshPart.meshFromShape` with one
  segment per face) and sends instances that place it, so the 265 links of an assembly with 121
  parts cost 121 meshes. Curves are cut into segments of at most 10° (0.17 rad), so circles are round on screen.
  Edges are taken from the mesh, so they lie exactly on the triangles: where a curved face meets
  another (a cylinder's rims, a fillet's borders), where flat faces fold by more than 40°, and
  where they fold by 25-40° in a line that carries on a drawn edge (hysteresis). The facets of a
  solid sewn from a mesh (a cable, a bought screw) show no seams, and their normals are smoothed
  where triangles turn by less than 40°, so they shade round. Shapes without faces (sketches)
  bring their B-rep edges.
- **Loading in stages.** `scene` streams: first, before any tessellation, every instance's
  placement, colours and its shape's box (FreeCAD's `BoundBox`); the window draws those as
  translucent boxes and fits the view, so the tree, selection and orbiting work at once. Then
  the meshes, handed to the tessellators biggest box first and sent as they finish, in batches
  about every 0.3 s; each batch is uploaded as its
  own chunk of GPU buffers and replaces its boxes, and faces are numbered in arrival order, so
  picking, highlight and culling work on a partial scene. Progress frames count faces, not
  objects; the view shows a bar with the percentage, the part being tessellated and the time
  left. After an edit the old scene stays until the new one's first meshes arrive. A request
  that changes the scene (`scene`, `open`, `set_prop`, `undo`, …) arriving mid-stream ends the
  stream (the worker looks between two meshes, and at least every 0.3 s while it waits for the
  tessellators) and the window ignores what was left of it. Shapes already handed out are
  meshed to the end and go to the caches; the next scene waits for those it still needs instead
  of meshing them again, so an edit during a load costs little.
- **Mesh caches.** In memory by shape hash, so after an edit only changed shapes are
  tessellated again. On disk in `%LOCALAPPDATA%\VibeCAD\cache` (`$XDG_CACHE_HOME/vibecad`,
  `~/Library/Caches/VibeCAD`; `VIBECAD_CACHE_DIR` overrides), keyed by the SHA-256 of the
  `.FCStd` file the shape comes from, the object's name, the tolerance, FreeCAD's version and a
  cache version. A document edited in this session (`set_prop`, undo, redo) uses no disk entry
  until it is saved, so an edited shape is never served from a stale one (the key is taken when
  a shape is handed out, so a save or an undo while it is meshed cannot misfile it). Entries past 1 GB are
  dropped, least recently used first. Hashing each shape's BREP instead was measured and
  rejected: 3 s and 76 MB of strings for the Orbiter assembly, against 13 ms for its file.
- **Drawing.** Each mesh is uploaded once (vertices split per face, so faces keep sharp normals
  and their own id), in the chunk of the batch it came in. Instances are drawn on the GPU: every frame the window tests each
  instance's box against the view, packs the visible ones (matrix, instance id, where its faces
  start in the face numbering) into an instance buffer, and draws each mesh once for all its
  visible instances. Face colours sit in a storage buffer, one per face of every instance, so
  FreeCAD's per-face colours stay. The worker marks a mesh `closed` when the shape is closed
  solids and its triangles are watertight, consistently wound and enclose the solids' volume
  (so they face outward); such meshes are drawn with back faces culled, with the winding
  flipped for mirrored instances. Open shells, sketches and anything else are drawn from both
  sides. The status line shows how many objects and triangles the last frame drew.
- **Shading.** Plastic lit in linear light and written back as sRGB: a soft sky and ground, a
  headlight, a key light from above-front, a soft highlight and a faint fresnel rim, with a gentle
  shoulder so light parts do not burn out. (Lighting the sRGB values directly darkened and greyed
  every face turned from the light.) Two-sided. The view is drawn with 4x MSAA (1x where the
  GPU's formats lack it, or with `VIBECAD_NO_MSAA` set) and resolved into the texture egui shows.
  Edges are not GPU lines: each segment becomes a screen-facing quad in the vertex shader (from
  the edge points in a storage buffer), clipped at the near plane before the divide, with a soft
  falloff across its width and alpha blending; the ends reach half the width past the points so
  corners close. Faces carry a depth bias so the edges on them win; hidden edges stay hidden.
- **Picking.** Face ids are drawn in their own single-sample pass into an `R32Uint` target,
  without lighting, only when a click asks: the pass replays the last frame's camera and
  culled instances, scissored to the clicked pixel, and the pixel is read back and mapped to
  `Object.FaceN`. Edges are not drawn there, so a click on an edge picks the face under it.
- **Scans.** FILE → Import scan adds an `App::FeaturePython` named `Scan` with two
  properties, `ScanFile` (the file's path) and `Placement`; FreeCAD neither reads nor stores
  the points, and opens the document as before, the scan an empty object in its tree. The tree
  reply gives each scan its file (found again next to the document when the stored path is
  gone) and its placement, and the window reads the file itself, on a thread per scan
  (`src/cloud`): PLY (text, binary either endian; colours and normals when it has them, and
  its faces), STL (text or binary; corners shared, area-weighted normals), OBJ (`v` lines and
  `f` lines, `v/vt/vn` and negative indices), text lists (XYZ, ASC, PTS, TXT, CSV: x y z, then
  colours or normals as the first line shows; read in 32 MB blocks parsed on every core) and
  E57 (every scan of the file, placed by its pose, intensity as grey where there are no
  colours). Faces of more than three corners are cut into triangles; a file whose faces leave
  more than a tenth of its points out (a scan partly meshed) is read as a cloud. Lengths are millimetres,
  E57's metres. The points are centred (positions `f32` around an `f64` origin), sorted along
  a Morton curve (keys made once, the file's order breaking ties) and cut into chunks of
  32 768 neighbours, each shuffled, so that any first part of a chunk is an even sample of it.
  Points without normals take them from their mesh's faces (each corner the sum of its faces'
  normals), or, in a cloud, from the plane through their 12 nearest neighbours: a k-d tree per
  chunk over it and the chunks before and after it in that order, its points copied side by
  side. So every scan is lit as a surface, from both sides. A mesh's triangles are renumbered
  to the points' new order, sorted by their first corner and cut into chunks of 65 536 with
  their boxes. The result goes to a cache next to the mesh cache (`scans`, 20 bytes a point
  and 12 a triangle), keyed by the file's path, size and time, so a scan read once opens again
  in the time it takes to read the cache. The status line says how long each stage of a first
  reading took. On the GPU each scan is a few storage
  buffers of up to 128 MB, uploaded one per frame; every frame its chunks are culled against
  the view, and each visible chunk draws as many of its points as its size on screen needs
  (about one per 1.2 pixels across), as discs grown to cover the chunk, within a budget of
  12 million points a frame (`VIBECAD_POINT_BUDGET`) over all scans; points are depth-tested
  with the model. A scanned mesh keeps all its points in one buffer, which its triangles index
  (one index buffer); every frame its chunks of triangles in view are drawn whole, neighbouring
  ones in one draw, lit by the points' normals, and a triangle with a deleted corner is dropped
  in the fragment shader (a mesh with nothing deleted is drawn by a shader that never discards,
  so hidden fragments are rejected early). SCAN → Surface off draws meshes as points too. A scan is placed by its own Placement and the parts it sits in, drawn while
  it and every group holding it are visible, lit while it is selected, and read again when its
  file changes (path, size or time) or turns up after being missing. The cache has a folder
  per cache version (`scans/v3`), so builds of other versions keep theirs, and one reading per
  file: a new one replaces it, broken ones go, and past 16 GB in all the least recently opened
  go first.
- **Working on points (SCAN tab).** Each point carries two marks, selected and deleted, two
  bits in the order of the cache, sixteen points a word, kept in the window and copied to a
  storage buffer beside the points; the shader colours a selected point orange and drops a
  deleted one. Select points turns the left button into a lasso (the camera stays on the
  others): the lasso is filled into a bitmap of the pixels it covers, and every point not
  deleted is projected and looked up in it, chunk by chunk in parallel, chunks whose box
  misses the lasso passed over; a click takes the point nearest the eye within 8 pixels.
  Shift adds, Ctrl removes, Esc clears and then leaves the tool; Del deletes while it is on.
  Invert works on the scans with a selection (else the selected scan, else all shown), and
  Delete only on scans shown. Delete points writes the scan's deleted points, one
  bit each, to a mask file (`VIBEMASK`, the cache version, the count of points and a
  fingerprint of the scan: its box, origin and every 4096th point) that
  `scan_mask` copies into the document as the scan's `ScanMask` (an
  `App::PropertyFileIncluded`): one undo step, saved inside the `.FCStd`, the scan's file left
  as it is; the tree gives its copy, which the window reads back once the worker has answered
  (a refused or undone change shows the document's mask again). Restore shows the points at
  once and sets an empty mask.
  Save as PLY writes the points left, in document coordinates (x, y, z as doubles), with
  their normals and colours, and a mesh's triangles whose corners are all left. How points are drawn (the file's colours, one colour, a ramp
  over the scan's height, or the direction of their normals; lit or flat; their size) is a
  setting kept with the others.
- **Colours and visibility** live in `GuiDocument.xml`, which a headless FreeCAD neither reads
  nor writes. The worker reads them from the file at open and puts that file (and the colour
  files it names) back after a save, with the visibility set in VibeCAD written in, so FreeCAD
  shows the document as VibeCAD did. Objects added in VibeCAD get FreeCAD's default look.

## Agents (MCP)

An agent such as Claude Code works on the document open in the window, through an MCP server
that is VibeCAD itself started with `--mcp`. Add it once (AGENTIC → Copy setup puts this
command, with the right path, on the clipboard):

```
claude mcp add vibecad -- "C:\path\to\vibecad.exe" --mcp
```

`vibecad --mcp` speaks MCP on stdio and passes each tool call to the running window: the window
listens on a random localhost port and writes it, with a random token, to `agent.json` in
`%LOCALAPPDATA%\VibeCAD` (`~/Library/Application Support/VibeCAD`, `$XDG_RUNTIME_DIR/vibecad`),
removed when the window closes. So the agent edits and sees the same document as the person at
the screen, with one FreeCAD.

Tools: `get_status`, `get_tree`, `get_properties`, `get_sketch`, `new_sketch`, `sketch_edit`,
`extrude`, `revolve`, `loft`, `sweep`, `primitive`, `set_property`, `set_properties`, `run_script`, `undo`, `redo`, `save`,
`open_document` (refused while there are unsaved edits), and for checking what an edit did:

- **Properties.** `get_properties` leaves out what reads as noise (shapes, materials, the raw
  expression engine); entries the tools cannot set (links, lists, vectors) are read-only, and a
  property bound to an expression carries it. A sketch's dimensions are properties too:
  `Constraints.<name>`, or `Constraints.<index>` (from 0) when unnamed, in mm or degrees; a
  reference dimension is read-only. The property panel edits them the same way.
- **`get_sketch`**: a sketch's plane, its elements in its own (x, y) (lines, circles, arcs,
  points, ellipses, B-splines; construction ones marked) and its constraints with what they
  refer to, each dimension with its value and property name.
- **`set_property` / `set_properties`**: a value, or an `expression` (`"Spreadsheet.t * 2"`;
  `""` removes it). `set_properties` makes several changes with one recompute: one undo step,
  one state. A change that is refused refuses them all; objects left invalid come back with
  FreeCAD's error. With `dry_run` the document is put back as it was (no undo step, no state on
  the timeline) and the result is kept as a trial state, `t1`, `t2`, ... (the last 20), that
  `diff` and `slice` take like any other. A dry run is refused while undone steps wait for
  redo: FreeCAD drops them as soon as any transaction opens.
- **`save`**: to the document's file, or to another absolute `.FCStd` path, which becomes its
  file; an existing file other than its own is replaced only with `overwrite`.
- **Sketching.** `new_sketch` makes an empty `Sketcher::SketchObject` on an origin plane, a
  construction plane or a flat face, attached so it follows it (in the body of the face's part;
  on an origin plane in the body named, the only body, or a new one). `sketch_edit` makes one
  undoable change to it: remove elements or constraints, add lines, circles, arcs (by centre and
  angles, or through three points), points, rectangles (by corners or centre) and polylines,
  add constraints (coincident, horizontal, vertical, parallel, perpendicular, tangent, equal,
  point on object, midpoint, symmetric, concentric, fix) and dimensions (distance, distance x/y,
  radius, diameter, angle; named ones become `Constraints.<name>` properties), switch elements
  to construction, and drag a point under the solver. FreeCAD's solver does the solving; a
  change it cannot satisfy is refused and undone. Every reply has the sketch as data (geometry,
  constraints, degrees of freedom, closed profiles) and a picture of it, profiles filled.
  `extrude` extrudes a sketch's closed profiles (a Pad, or a Pocket for a negative distance) or
  pushes or pulls a flat face. A sketch with open curves is refused until they are closed,
  construction or gone. `revolve` turns a sketch (or a flat face) about `{base: "Z"}`, an edge
  of a part or a line of a sketch (`{object, edge}`), in a body also a sketch's `V_Axis`,
  `H_Axis` or construction line `Axis0`, by `angle` (default 360); `loft` goes through
  `sections` in order (`ruled`, `closed`); `sweep` takes a `path` (a sketch, or a part's
  `edges`) and `frenet`; each takes `cut`, and makes the same objects as the window's commands.
  `primitive` makes a box, cylinder, sphere or torus with its sizes on a `plane` (an origin
  plane, a flat face or a construction plane; none is the origin), `mode` new, join or cut.
- **`run_script`**: Python source run inside the window's FreeCAD, for what no other tool makes
  (a surface through computed points, shapes built in a loop) or measures. It
  is one undo step and one state, and takes `dry_run` like `set_properties`. The script sees
  `doc`, `FreeCAD` (also `App`), `Part`, `math`, `params` (the call's `params`) and
  `show(shape, name)`, which puts a shape into the document as the `Part::Feature` `name` and
  replaces that object's shape when it is there: the same code with other `params` changes
  its result, it does not add a copy. Back come what it printed, its variable `result`, the
  objects it created and removed, and the states to `diff` and `slice`. A script that raises
  leaves the document as it was, and the error names its line; so does one still running after
  5 minutes, stopped between two Python instructions (a single call into OCCT runs to its
  end). A script that changed nothing leaves no undo step, keeps the steps redo can bring
  back, and leaves the document unmodified. The
  script is not kept in the document: what stays are ordinary FreeCAD objects.

  ```python
  # params: {"n": 12, "size": 60, "height": 4}
  n, size, h = params["n"], params["size"], params["height"]
  pts = [[App.Vector(size * i / n, size * j / n, 10 + h * math.sin(4 * i / n) * math.cos(4 * j / n))
          for j in range(n + 1)] for i in range(n + 1)]
  top = Part.BSplineSurface()
  top.interpolate(pts)
  show(top.toShape().extrude(App.Vector(0, 0, -50)).common(Part.makeBox(size, size, 50)), "Wave")
  ```

  The script runs with the rights of the person's FreeCAD: it can read and write files and
  start programs. Only a client that holds the token in `agent.json` (readable by this user
  only) can send one, each call shows in the feed with its code, and Pause refuses them.

- **States and timelines.** The worker keeps the exact shape of every solid body (a PartDesign
  Body, or any solid no other shape takes as input) at each state: `s0` at open, one after
  every edit that changed a shape (`set_property(ies)`, undo, redo; also edits made by hand), and
  one per `snapshot`. `get_timeline` lists, per body, the states at which it changed, with its
  volume and the change of volume. `set_property` returns `state_before` and `state_after`.
- **`slice`**: cuts of the bodies by parallel planes along x, y, z or any normal, at given
  offsets or spread evenly, like the slices of an MRI. The agent gets a picture of all cuts at
  one scale, and per cut its regions with area, centre, box and holes (circular ones with their
  diameter and centre). Given an earlier state, each cut is split exactly (2D booleans) into
  what both states have (grey), what was added (green) and what was removed (red).
- **`diff`**: per body, the exact added and removed solids between two states (3D booleans),
  each with its volume, box, centre, a shape guess (box, cylinder) and its faces by surface
  (plane normal and offset, cylinder radius and axis, cone, sphere, torus); and a picture of
  three cuts through the changed region, one per axis, each at its own scale.
- **`validate`**: the places the validators find (see Validators), worst first: kind, size or
  angle, what it is in words, a point, the box, the faces and edges, and `since`, the feature
  and sketches that made it. The first four come with a picture, a cut through a small box
  around each (`view_box`), across the wall, gap or step. `slice` takes such a box as `box`
  and cuts only what lies in it, at the box's scale, for a look from another side or a
  comparison with an earlier state. `min_size` and `min_angle` say what is too small; `state`
  checks an earlier or a trial state (without `since`).

The AGENTIC tab shows a feed of the agent's calls as they happen: arguments, time taken,
result, and the pictures the agent got. **Pause** makes the window refuse the agent's calls
(it is told the person paused it) until clicked again; a **note** typed in the feed goes out
with the agent's next tool result.

## Tests

```
cargo test                                         # scene decoding, the camera, the shader (naga)
python worker/test_worker.py examples/plate.FCStd  # the worker protocol, against a real FreeCAD
python worker/test_modelling.py                    # the modelling commands, against a real FreeCAD
python worker/test_sketch.py                       # sketches: make, draw, constrain, drag, extrude
python worker/test_validate.py                     # validators: a plate with a step, a thin wall, a slit, sharp edges
python worker/test_scan.py                         # scans: made, moved, masked, saved, found next to the moved document, undone
python worker/test_mcp.py                          # MCP end to end: opens the window, drives it, closes it
python worker/test_mcp.py --freecad                # the same, against FreeCAD with the addon (addon/README.md)
```

`test_modelling.py` runs every modelling command on the example plate and checks what is drawn
and where (planes on faces and origin planes, extrude both ways, fillet, chamfer, mirror three
ways, patterns about an axis and a hole, copies, deletes; revolve in a body and outside, about
an origin axis and about a sketch's own line, a quarter groove measured by volume; lofts in a
body, ruled, and through three free sketches; a sweep of a free circle along a sketch line and
of one in the body along the plate's edge; each primitive new, joined and cut, on a face, on
origin planes and at the origin, sizes and volumes checked; their previews, which leave no step
and come from the feature's own solid), that refused and failed steps leave nothing behind,
and undoes each step.

`test_worker.py` gives the worker an empty disk cache, checks the scene stream (boxes first,
progress in faces, each mesh once, biggest first when nothing was tessellated), that a `tree`
sent during a scene longer than a second is answered before it, opens every file again in a new
process to check that all meshes come from the disk cache, that an edited shape does not, and
that a second `scene` sent mid-stream ends the first. On the sample it runs scripts: a wavy
block made, changed by the same script with other params, tried dry and undone; one that only
measures; and ones that raise, exit, never end or have a syntax error, which must leave the
document and its undo history as they were. Last it loads every file twice more from
an empty cache, meshed in the worker (`VIBECAD_TESSELLATORS=0`) and by the tessellators, and
checks that the tessellators made every mesh and that the meshes agree: the same faces and
flags, triangle counts within 1 %, the same box within the tolerance. Give it a large assembly
too, so the tessellators run in parallel:

```
python worker/test_worker.py examples/plate.FCStd path/to/assembly.FCStd
```

`VIBECAD_SELFTEST=<dir> vibecad examples/plate.FCStd` drives the window itself: it keeps a frame
of the boxes and one of a partly loaded scene while the document streams in, zooms in and back,
picks faces (a grid of points and two inside the first object's box), selects `Pad`, sets
`Length` to 12, undoes, extrudes the top face and puts a construction plane over it through the
modelling commands, draws and dimensions a sketch, clicks on an edge and on a corner, and makes
a 2 mm fillet from the marking menu with Alt, pointer moves and keys given to the window as
input (then undoes it), holds Alt over a face and checks that its arrow stands under the
pointer, stays there when the pointer moves, stands on the border when Alt goes down off the
face, and drags into an extrude, drags a fillet's arrow with the pointer (a chamfer started as
the marking menu starts it) and checks that the size, the preview and the size box follow, types
3, clicks the box's OK and checks the 3 mm chamfer, starts Box with the top face selected
(Join, 20 mm) and makes it, starts Revolve with a sketch on XZ selected and clicks the sketch's
line on the Z axis in the view for the axis, checks that its preview came, makes the
revolution, undoes both; then with the sketch selected holds Alt, moves the pointer up to
Revolve, lets Alt go, clicks the axis, types 180 in the size box and Enter (a half revolution,
undone), and with nothing selected chooses Box to the left of the wheel and types 15 (a
`Part::Box` 15 long, undone); writes frames as BMP (`5-edge`, `6-vertex`, `7-wheel`,
`8-filleted`, `9-alt-face`, `10-fillet-drag`, `11-alt-off-face`, `10-box-dialog`,
`12-revolve-dialog`, `14-wheel-sketch`, `15-wheel-nothing` are the whole window)
and `report.json` to `<dir>`, and quits. The report's `load` entry is the timeline of the first
scene (boxes, first meshes, all meshes, in ms after the request, and the worker's cache hits);
`perf` gives the GPU memory of the scene, the time to decode and upload it, the objects and
triangles drawn and the time per frame (30 frames drawn and waited for) for the fitted and the
zoomed view. It also runs on other documents, where the `Pad` steps just report an error.

## Limits

- Projects: there is no push, pull or remote: the history lives in the folder's own repository
  (use git itself to share it). Every saved version of a `.FCStd` is kept whole, and a project's
  scans are committed like any other file, so a large scan in the folder makes the repository
  large (`.gitignore` it, or keep it outside). The agent's branch and the branch it came from are
  remembered only while the window runs. The comparison is body by body and only of solids; it
  is not drawn in the 3D view. Opening a project's file from a FreeCAD tab does not follow the
  project. An assembly's links to files outside the project's folder are not versioned: an older
  version reads them as they are now, or not at all when they are relative and point above the
  folder.
- Scans: every point of a scan is held in memory (about 20 bytes a point, twice that while it is
  first read and sorted) and on the GPU; a scan larger than the GPU's memory is not shown, and
  points are not streamed from disk. Measured on 16 cores, without the cache: 30 million points
  of a 343 MB binary PLY without normals in 4.3 s (read 0.6, sort 0.2, normals 3.4; before:
  6.1 s, sort 1.5 and normals 4.0); 5 million lines of XYZ in 1.0 s (read 0.2, before 0.5); a
  mesh of 1.5 million points and 3 million triangles in 0.23 s, its normals from the faces in
  13 ms. From the cache: 0.1 s for the 30 million. Fitting normals to a cloud is most of a
  first reading: a nearest-neighbour query costs about 0.9 µs. A scanned mesh is drawn whole,
  with no level of detail, and one whose points pass the GPU's largest storage buffer or 1 GB
  (made in one frame) is shown as points. Where a deleted corner's triangles meet a kept one,
  a pixel of their shared edge may stay. Without the point tool a click passes through a scan to the model (a
  scan is selected in the tree), and the lasso takes the points behind others too. The
  selection is not undone by Ctrl+Z (deleting is). A saved mask names points by their place
  in the cache, so a VibeCAD that orders points differently (another cache version), or a
  file changed since, shows every point and says so. Scans are not in the MCP tools yet. The points stay
  in memory after they are on the GPU (the next steps, fitting shapes to them, read them). A
  scan far from the origin keeps its points' spacing (its transform is composed in `f64`),
  but the camera is `f32`, so orbiting a scan millions of millimetres out steps. LAS/LAZ, texture
  coordinates and OBJ's normals are not read; an E57's normals extension is not read either (normals are
  fitted). Text columns are guessed from the first line of numbers.
- The `degenerate` validator does not find a wall or a gap between two faces that share a
  corner (away from the edge they meet at), a face that comes close to itself unless it is round
  (a pin, a hole), or a strip that is narrow at one spot only. It checks each body on its own:
  two bodies that nearly touch or overlap are not compared. A body of more than 20 000 faces (a
  solid sewn from a mesh) is skipped unless named. A check holds the worker for up to 10 s from
  the window (30 s from an agent, or what it asks); what it did not finish is said, not hidden.
  The places are drawn over the view without depth, and a place does not select its faces.
- No sketcher, and a construction plane cannot be put on an edge. Properties of type length,
  angle, number, integer, bool, string, enumeration and placement are editable; others are shown
  as text.
- Construction planes, picked edges, handles and the previews (extrude, fillet, chamfer,
  revolve, sweep, loft, primitives) are drawn over the view without depth, so they show through
  parts in front of them. The fillet
  preview shows only the faces it adds, and while the arrow is dragged it is one worker reply
  behind.
- Revolve, sweep, loft and the primitives have no handle to drag. Their preview is a dry run,
  which FreeCAD would not do without dropping the steps waiting for redo: right after an undo
  they show no preview until the next edit (OK still works). On a large body each preview
  recomputes the new feature, as OK does. A sketch's
  construction lines are not drawn in the view, so the window cannot pick one as an axis (an
  agent can, as `Axis0`, ...); draw the axis as a line of the sketch or pick an edge. Outside a
  body a revolve's axis is an origin axis or an edge only. A Part primitive attached to a face
  of a body is attached to that face of the body's tip, and follows its number if a later
  feature renumbers the faces, as a sketch on a face does. A box stood in a face's middle keeps
  its corner where it was put when its size changes later.
- Lighting edges under the cursor picks the scene once per resting position; on a scene where
  that takes over 15 ms it is turned off for the session (clicks still pick edges).
- One element is selected at a time: Shift or Ctrl does not add edges, faces or corners to the
  selection (in Fillet and Chamfer each click adds or removes an edge). No command takes a
  corner yet; a picked corner selects its part for those that take a part.
- The marking menu has choices for an edge, a sketch, a construction plane and nothing picked;
  over a face it shows the push-pull arrow, over a corner or a part Alt does nothing. It opens only with no command open. The self-test drives it with input
  given to egui; a real Alt key on Windows was not pressed in a test (winit leaves the window
  menu alone when the window has none, so Alt alone does not take the focus).
- The first view of a large assembly takes time: the 158 000-face Orbiter assembly shows its
  boxes 0.5 s after it is open, its first mesh after 2.3 s and all of it after about 19 s
  (some 3 s of that checking which shapes are closed solids); from the disk cache all of it
  takes 0.6 s. OCCT meshes each shape on one thread: `MeshPart` has no parallel option, and
  four Python threads saved only 17 % (9.6 s instead of 11.5 s for the meshing alone), hence
  processes. On the Orbiter assembly as it is now (51 distinct shapes, 93 500 faces, 16 cores)
  a cold load took 12.8 s meshed in the worker, 7.5 s with 2 tessellators, 4.5 s with 4 and 4.0 s
  with 8; past 4 the biggest parts set the pace. Writing the shapes as BREP costs the worker
  about 1.8 s of that, spread over the load. Each tessellator is a FreeCAD of about 70 MB, and
  the first scene after start waits for them to connect (some 0.1 s). A shape on which OCCT
  hangs keeps its tessellator, and the scene waits for it, without a time limit.
- Boxes are FreeCAD's bounding boxes, which for some curved shapes are much larger than the
  shape; they are only a placeholder until the mesh arrives.
- Meshes share one vertex, one index and one edge buffer per batch. The window asks the GPU
  for its full buffer size and refuses a batch that does not fit, with a message; links to
  the same part cost no extra GPU memory. Culling works per object: a single huge part in
  view is drawn whole, and nothing hidden behind other parts is skipped.
- The view reads face colours from a storage buffer in the vertex shader, which OpenGL-level
  backends lack; on a machine where wgpu falls back to OpenGL the view stays empty with a
  message. With back faces culled, a perspective view whose near plane cuts a closed solid
  shows through it rather than its inner walls. A curved part whose tessellated volume is off
  from the solid's by more than 2 % is drawn from both sides (correct, only slower).
- Each edit reloads the tree and the scene; quick edits in a row are not merged.
- A link to a whole sub-assembly (`App::Part`) is drawn, but tessellated again on every reload.
- The tree and the timeline follow `Group`; a sketch no feature uses stays where it is in its
  body's order. The rollback marker stops only after features that make a shape (not after a
  sketch or a datum).
- Run on Windows only so far; the Linux build is compiled and tested by the workflow, not yet
  tried by hand. On Linux it needs `freecadcmd` on `PATH` (or
  `VIBECAD_FREECAD_CMD`); FreeCAD from Flatpak, Snap or an AppImage is not found yet, and the
  Flatpak and Snap sandboxes may not see the script in the temp directory. File dialogs use the
  XDG desktop portal, which must be running.
