//! `vibecad --mcp`: an MCP server on stdio (JSON-RPC 2.0, one message per line) whose tools
//! drive the running VibeCAD window through its agent bridge (see `agent.rs`). It holds no
//! state of its own: each tool call is one connection to the window.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use crate::agent::discovery_file;

const PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "Tools for the FreeCAD document the person sees, open in the VibeCAD window or in FreeCAD \
itself with the VibeCAD addon; every call shows in the window's AGENTIC tab, or in FreeCAD's VibeCAD agent panel. \
Every solid body has a timeline: a state (\"s0\" at open, then \
one per edit that changed a shape, and one per snapshot) keeps each body's exact shape. To check an edit: \
note the state before (set_property returns state_before and state_after), then call diff for the exact \
added and removed solids, and slice for cross-sections (like an MRI) along any axis, optionally compared \
with an earlier state. To try an edit without making it, pass dry_run: the document stays as it was and \
the result is a trial state (\"t1\", ...) that diff and slice take like any other. A sketch's dimensions \
are properties named \"Constraints.<name>\" (get_sketch lists them). To model: new_sketch on a plane or \
flat face, sketch_edit to draw, constrain and dimension (each reply has a picture of the sketch and its \
closed profiles), then extrude, revolve, loft or sweep sketches; primitive makes a box, cylinder, sphere \
or torus. For shapes sketches and properties do not make (generated surfaces, anything computed) run_script runs Python in the window's FreeCAD as one undoable step, \
with the same states and dry_run. After modelling, call validate: it lists the degenerate places \
(thin walls, narrow gaps, steps, sharp edges) that sketches missing each other by a hair leave, each with \
the feature that made it. Nothing is written to disk until save. Lengths are in mm, \
angles in degrees, volumes in mm^3. The person can pause you from the window or leave \
you a note, which arrives at the end of a tool result.";

/// The tools, with their input schemas.
pub fn tools() -> Value {
    let state = json!({ "type": "string", "description": "A state id from get_timeline (\"s0\", \"s3\", ...), or \"current\" (the default)." });
    let body = json!({ "type": "string", "description": "Only this body (its object name from get_timeline or get_tree); default all solid bodies." });
    let change = |extra: Value| {
        let mut props = json!({
            "object": { "type": "string", "description": "Object name, e.g. \"Pad\"." },
            "property": { "type": "string", "description": "As get_properties names it: \"Length\", \"Placement.x\", or a sketch's dimension \"Constraints.HoleDiameter\"." },
            "value": { "description": "A number (in the property's unit: mm, degrees), boolean, string or enumeration value." },
            "expression": { "type": "string", "description": "Instead of value: bind the property to an expression, e.g. \"Spreadsheet.thickness * 2\" or \"HoleSketch.Constraints.HoleDiameter / 2\"; \"\" removes it." }
        });
        if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        props
    };
    let dry_run = json!({ "type": "boolean", "description": "Compute the result, then put the document back: no undo step, no state on the timeline. Returns the trial state's id (\"t1\", ...) for diff and slice. Refused while undone steps wait for redo, which it would drop." });
    json!([
        {
            "name": "get_status",
            "description": "The open document, FreeCAD's version, the selection in the window, whether the person paused the agent, and the project the document belongs to: its folder, git branch, files not committed and last commit. In a project, save commits the document to the branch, and your edits go to a branch of their own (agent/<time>) that the person merges.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_tree",
            "description": "The model tree: objects with name, label, type, children, visibility, error; undo and redo counts.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_properties",
            "description": "The properties of one object, with values, units, which are editable, and the expression a property is bound to. A sketch's dimensions are among them as \"Constraints.<name>\" (\"Constraints.<index>\" when unnamed).",
            "inputSchema": { "type": "object", "properties": { "object": { "type": "string", "description": "Object name, e.g. \"Pad\"." } }, "required": ["object"] }
        },
        {
            "name": "get_sketch",
            "description": "A sketch as data: its plane (origin, normal, x direction), its elements in the sketch's (x, y) (lines, circles, arcs, points, ...; construction ones marked) and its constraints with what they refer to; each dimension with its value, unit and the property name that set_property takes.",
            "inputSchema": { "type": "object", "properties": {
                "object": { "type": "string", "description": "The sketch's object name, e.g. \"HoleSketch\"." },
                "outlines": { "type": "boolean", "description": "Also return each profile's outline as [x0, y0, x1, y1, ...] (the picture shows them)." }
            }, "required": ["object"] }
        },
        {
            "name": "new_sketch",
            "description": "An empty sketch on a plane, attached so it follows what it lies on: on a flat face it goes into that part's body; on an origin plane into the body named, else the only body, else a new one. Returns its name and plane (origin, normal, x direction): the sketch's (x, y) are along x_dir and normal x x_dir.",
            "inputSchema": { "type": "object", "properties": {
                "plane": { "type": "object", "description": "{\"base\": \"XY\" | \"XZ\" | \"YZ\"}, or {\"object\": \"Pocket\", \"face\": \"Face5\"} for a flat face, or {\"object\": \"DatumPlane\"}.", "properties": {
                    "base": { "type": "string", "enum": ["XY", "XZ", "YZ"] },
                    "object": { "type": "string" },
                    "face": { "type": "string" }
                } },
                "body": { "type": "string", "description": "For an origin plane: the body (or one of its features) to put the sketch in." }
            }, "required": ["plane"] }
        },
        {
            "name": "sketch_edit",
            "description": "One undoable change to a sketch, done in this order: remove, add, constraints, construction, move. Coordinates are the sketch's (x, y) in mm, angles in degrees. A reference to an element is {\"geometry\": i} (its index, after remove) or {\"new\": k} (the k-th element this edit adds: a rectangle adds 4 lines bottom, right, top, left, and a center_rectangle also a centre point; a polyline one line per segment), with \"at\": start | end | center for one of its points; also {\"axis\": \"x\" | \"y\"} and {\"origin\": true}. Rectangles and polylines come joined, rectangles level. A change the solver cannot satisfy is refused and nothing stays. Returns the sketch (geometry, constraints with dimensions as Constraints.<name> properties, dof, profiles) and a picture of it.",
            "inputSchema": { "type": "object", "properties": {
                "object": { "type": "string", "description": "The sketch's object name." },
                "add": { "type": "array", "items": { "type": "object", "properties": {
                    "type": { "type": "string", "enum": ["line", "circle", "arc", "arc3", "point", "rectangle", "center_rectangle", "polyline"] },
                    "start": { "type": "array", "items": { "type": "number" }, "description": "line, arc3" },
                    "end": { "type": "array", "items": { "type": "number" }, "description": "line, arc3" },
                    "through": { "type": "array", "items": { "type": "number" }, "description": "arc3: a point on the arc between start and end" },
                    "center": { "type": "array", "items": { "type": "number" }, "description": "circle, arc, center_rectangle" },
                    "radius": { "type": "number", "description": "circle, arc" },
                    "start_angle": { "type": "number", "description": "arc, degrees from +x, counter-clockwise to end_angle" },
                    "end_angle": { "type": "number" },
                    "at": { "type": "array", "items": { "type": "number" }, "description": "point" },
                    "corner": { "type": "array", "items": { "type": "number" }, "description": "rectangle (with opposite), center_rectangle (a corner)" },
                    "opposite": { "type": "array", "items": { "type": "number" } },
                    "points": { "type": "array", "items": { "type": "array", "items": { "type": "number" } }, "description": "polyline" },
                    "closed": { "type": "boolean", "description": "polyline: join the last point to the first" },
                    "construction": { "type": "boolean", "description": "Construction geometry: a guide, never part of a profile." }
                }, "required": ["type"] } },
                "constraints": { "type": "array", "items": { "type": "object", "properties": {
                    "type": { "type": "string", "enum": ["coincident", "horizontal", "vertical", "parallel", "perpendicular", "tangent", "equal", "point_on_object", "midpoint", "symmetric", "concentric", "fix", "distance", "distance_x", "distance_y", "radius", "diameter", "angle"] },
                    "refs": { "type": "array", "description": "coincident: two points; horizontal/vertical: a line or two points; parallel/perpendicular/equal/tangent/concentric: two elements; point_on_object/midpoint: a point then a curve/line; symmetric: two points then a line or point; fix: one element; distance: a line, two points, or a point then a line; distance_x/y: a line, a point (from the origin) or two points; radius/diameter: a circle or arc; angle: a line (from +x) or two lines.", "items": { "type": "object", "properties": {
                        "geometry": { "type": "integer" }, "new": { "type": "integer" },
                        "at": { "type": "string", "enum": ["start", "end", "center"] },
                        "axis": { "type": "string", "enum": ["x", "y"] }, "origin": { "type": "boolean" }
                    } } },
                    "value": { "type": "number", "description": "Dimensions: mm, or degrees for angle." },
                    "name": { "type": "string", "description": "Name the dimension, to set it later as Constraints.<name>." },
                    "driving": { "type": "boolean", "description": "false: a reference dimension that only measures." }
                }, "required": ["type", "refs"] } },
                "remove": { "type": "object", "properties": {
                    "geometry": { "type": "array", "items": { "type": "integer" } },
                    "constraints": { "type": "array", "items": { "type": "integer" } }
                } },
                "construction": { "type": "array", "items": { "type": "object", "properties": {
                    "geometry": { "type": "integer" }, "new": { "type": "integer" }, "on": { "type": "boolean" }
                } } },
                "move": { "type": "object", "description": "Drag a point of an element to (x, y); the solver moves the rest as the constraints allow.", "properties": {
                    "geometry": { "type": "integer" }, "new": { "type": "integer" },
                    "at": { "type": "string", "enum": ["start", "end", "center"] },
                    "to": { "type": "array", "items": { "type": "number" } }
                } },
                "dry_run": dry_run,
                "outlines": { "type": "boolean", "description": "Also return the profiles' outlines." }
            }, "required": ["object"] }
        },
        {
            "name": "extrude",
            "description": "Extrude a sketch's closed profiles (all of them; open curves must be construction or removed first), or push/pull a flat face of a part, by distance: positive adds material (a Pad), negative cuts (a Pocket). One undo step; returns state_before and state_after for diff and slice.",
            "inputSchema": { "type": "object", "properties": {
                "object": { "type": "string", "description": "A sketch, or the part whose face is pushed or pulled." },
                "face": { "type": "string", "description": "For a part: its flat face, e.g. \"Face6\"." },
                "distance": { "type": "number", "description": "mm along the sketch's (or face's) normal; negative cuts." },
                "symmetric": { "type": "boolean", "description": "Half to each side of the sketch." }
            }, "required": ["object", "distance"] }
        },
        {
            "name": "revolve",
            "description": "Turn a sketch's closed profiles (or a flat face of a part) about an axis: a PartDesign Revolution (a Groove with cut) when the sketch is in a body, else a Part Revolution. One undo step; returns state_before and state_after.",
            "inputSchema": { "type": "object", "properties": {
                "object": { "type": "string", "description": "A sketch, or the part whose flat face is turned." },
                "face": { "type": "string", "description": "For a part: its flat face, e.g. \"Face6\"." },
                "axis": { "type": "object", "description": "{base: \"X\" | \"Y\" | \"Z\"} (the origin's axes), or {object, edge: \"Edge3\"}: a straight edge of a part or a line of a sketch; in a body also a sketch's \"V_Axis\", \"H_Axis\" or construction line \"Axis0\" as the edge." },
                "angle": { "type": "number", "description": "Degrees, default 360; negative turns the other way." },
                "cut": { "type": "boolean", "description": "Cut it away from the body (a Groove)." }
            }, "required": ["object", "axis"] }
        },
        {
            "name": "loft",
            "description": "A solid through two or more sketches (closed profiles) in the order given: a PartDesign AdditiveLoft (SubtractiveLoft with cut) when they are in a body, else a Part Loft. One undo step.",
            "inputSchema": { "type": "object", "properties": {
                "sections": { "type": "array", "minItems": 2, "items": { "type": "object", "properties": {
                    "object": { "type": "string" }, "face": { "type": "string", "description": "A flat face of a part instead of a sketch." }
                }, "required": ["object"] } },
                "ruled": { "type": "boolean", "description": "Straight between sections instead of smooth." },
                "closed": { "type": "boolean", "description": "Back from the last section to the first." },
                "cut": { "type": "boolean" }
            }, "required": ["sections"] }
        },
        {
            "name": "sweep",
            "description": "Sweep a sketch's closed profile (or a flat face) along a path: a PartDesign AdditivePipe (SubtractivePipe with cut) in a body, else a Part Sweep. The profile should stand across the path's start. One undo step.",
            "inputSchema": { "type": "object", "properties": {
                "object": { "type": "string", "description": "The profile sketch, or the part whose flat face is swept." },
                "face": { "type": "string" },
                "path": { "type": "object", "description": "{object: a sketch} (all its lines, one connected curve), or {object, edges: [\"Edge3\", ...]} for edges of a part." },
                "frenet": { "type": "boolean", "description": "Keep the profile's turn along a curve in space (a helix)." },
                "cut": { "type": "boolean" }
            }, "required": ["object", "path"] }
        },
        {
            "name": "primitive",
            "description": "A box, cylinder, sphere or torus. mode \"new\" (default): a Part solid of its own, attached to the face or plane; \"join\" or \"cut\": a PartDesign additive or subtractive primitive in the body of the face or plane (or of body, or the only body), a cut going into the material behind the plane. On a face it stands in the face's middle (a box by the middle of its bottom); on a plane or with none, at its origin (a box by its corner). One undo step.",
            "inputSchema": { "type": "object", "properties": {
                "kind": { "type": "string", "enum": ["box", "cylinder", "sphere", "torus"] },
                "length": { "type": "number", "description": "Box, along the plane's X (mm)." },
                "width": { "type": "number", "description": "Box, along the plane's Y." },
                "height": { "type": "number", "description": "Box and cylinder, along the plane's normal." },
                "radius": { "type": "number", "description": "Cylinder, sphere; the torus's ring." },
                "radius2": { "type": "number", "description": "The torus's tube, below radius." },
                "plane": { "type": "object", "description": "{base: \"XY\" | \"XZ\" | \"YZ\"}, {object, face} for a flat face, or {object} for a construction plane. Leave out for the origin." },
                "mode": { "type": "string", "enum": ["new", "join", "cut"] },
                "body": { "type": "string", "description": "The body to join or cut on an origin plane." }
            }, "required": ["kind"] }
        },
        {
            "name": "set_property",
            "description": "Set a property to a value, or bind it to an expression, and recompute (one undo step). Returns invalid objects with their errors, state_before and state_after and the bodies whose shape changed: pass them to diff or slice. With dry_run nothing stays changed.",
            "inputSchema": { "type": "object", "properties": change(json!({ "dry_run": dry_run })), "required": ["object", "property"] }
        },
        {
            "name": "set_properties",
            "description": "Several set_property changes with one recompute: one undo step and one state, so dimensions that only make sense together never pass through a broken model. A change that is refused (unknown object or property, bad expression) refuses them all.",
            "inputSchema": { "type": "object", "properties": {
                "changes": { "type": "array", "minItems": 1, "items": { "type": "object", "properties": change(json!({})), "required": ["object", "property"] } },
                "dry_run": dry_run
            }, "required": ["changes"] }
        },
        {
            "name": "run_script",
            "description": "Run a Python script inside the window's FreeCAD, for what the other tools cannot make (a surface through computed points, lofts and sweeps, shapes built in a loop or by a formula) or measure. One undo step and one state, as set_properties; a script that raises, or runs over 5 minutes, leaves the document as it was, and the error names its line. The script sees `doc` (the open document), `FreeCAD` (also `App`), `Part`, `math`, `params`, and `show(shape, name)`: put a Part shape into the document as the object `name`, replacing that object's shape when it exists, so the same code run again with other params changes its result instead of adding a copy. Returns what it printed (output), its variable `result` if it sets one, the objects created and removed, invalid objects with their errors, state_before, state_after and the bodies whose shape changed. Only solids are bodies for diff and slice: an open surface is drawn, but has no states. Leave opening, saving, undo and transactions to the tools.",
            "inputSchema": { "type": "object", "properties": {
                "code": { "type": "string", "description": "Python source, e.g. \"show(Part.makeSphere(params['r']), 'Ball')\"." },
                "params": { "type": "object", "description": "Values the script reads as params[\"name\"]. Keep the numbers here and the code general: to change the shape, send the same code with other params." },
                "title": { "type": "string", "description": "A few words naming the step, for undo and the timeline." },
                "dry_run": dry_run
            }, "required": ["code"] }
        },
        { "name": "undo", "description": "Undo the last model edit.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "redo", "description": "Redo the last undone edit.", "inputSchema": { "type": "object", "properties": {} } },
        {
            "name": "snapshot",
            "description": "Record the document's state now under a label, to slice or compare later. Returns its state id and each body's volume.",
            "inputSchema": { "type": "object", "properties": { "label": { "type": "string" } } }
        },
        {
            "name": "get_timeline",
            "description": "Every state, and per solid body the states at which its shape changed, with volume, area and volume change.",
            "inputSchema": { "type": "object", "properties": { "body": body } }
        },
        {
            "name": "slice",
            "description": "Cross-sections of the bodies by parallel planes (normal . p = offset), like MRI slices: a picture of all cuts at one scale, and per cut its regions with area, centre, box and holes (circular holes with diameter and centre). With `before`, each cut is split into what both states have (grey), what was added (green) and what was removed (red).",
            "inputSchema": { "type": "object", "properties": {
                "state": state,
                "before": { "type": "string", "description": "An earlier state id to compare with, or in a project a commit of the document's file: \"commit:HEAD\" (the last commit), \"commit:main\", \"commit:a1b2c3d\"." },
                "body": body,
                "axis": { "type": "string", "enum": ["x", "y", "z"], "description": "Plane normal along an axis (default z). Plane coordinates (u, v): z gives (x, y), x gives (y, z), y gives (x, z)." },
                "normal": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3, "description": "Any plane normal, instead of axis." },
                "offsets": { "type": "array", "items": { "type": "number" }, "description": "Plane positions along the normal, in mm (at most 24)." },
                "count": { "type": "integer", "minimum": 1, "maximum": 24, "description": "Evenly spread planes over the bodies, when offsets are not given (default 5)." },
                "box": { "type": "array", "items": { "type": "number" }, "minItems": 6, "maxItems": 6, "description": "[x0, y0, z0, x1, y1, z1]: cut only what lies in this box, drawn at the box's own scale: a close look at one place (validate gives each place's view_box)." },
                "outlines": { "type": "boolean", "description": "Also return every outline as [u0, v0, u1, v1, ...] (large)." }
            } }
        },
        {
            "name": "diff",
            "description": "What changed in each body between two states, as exact solids: added (in `state`, not in `before`) and removed, each with volume, box, centre and per solid a shape guess (box, cylinder) and its faces by surface (plane normal and offset, cylinder radius and axis, ...). Also a picture of three cuts (x, y, z) through the changed region.",
            "inputSchema": { "type": "object", "properties": {
                "before": { "type": "string", "description": "The earlier state id, or in a project a commit of the document's file: \"commit:HEAD\" (the last commit), \"commit:main\" (another branch), \"commit:a1b2c3d\"." },
                "state": state,
                "body": body,
                "sections": { "type": "boolean", "description": "Include the three cuts (default true)." }
            }, "required": ["before"] }
        },
        {
            "name": "validate",
            "description": "Run the model validators over the bodies and list the places they find, worst first. The validator \"degenerate\" finds what is too small to be meant, measured on the exact faces: thin walls, narrow gaps, steps and strips, short edges, edges where the material or a slit thins out to nothing, and where a solid touches itself. Per place: kind, kinds (findings of each), what (in words, naming faces and edges), size in mm (the smallest: a wall's thickness, a gap's width) or angle in degrees, at (a point in it), bbox, faces, edges, and since: the feature at which it first shows and the sketches that feature is built from, which is where to mend it. The first places come with a picture: a close cut through each. After mending, call it again: the place should be gone.",
            "inputSchema": { "type": "object", "properties": {
                "state": state,
                "body": body,
                "validators": { "type": "array", "items": { "type": "string", "enum": ["degenerate"] }, "description": "Which validators to run; default all." },
                "min_size": { "type": "number", "exclusiveMinimum": 0, "description": "What is too small, in mm. Default 0.1, or a thousandth of the bodies' box if that is less; the reply says what was used." },
                "min_angle": { "type": "number", "exclusiveMinimum": 0, "description": "Edges whose faces meet at less than this many degrees are sharp (default 10)." },
                "sections": { "type": "integer", "minimum": 0, "maximum": 8, "description": "How many of the first places get a close cut in the picture (default 4)." },
                "seconds": { "type": "number", "exclusiveMinimum": 0, "description": "Time the check may take (default 30); bodies it did not finish say so and incomplete is true." }
            } }
        },
        {
            "name": "save",
            "description": "Save the document to its file, or with path to another .FCStd file, which then becomes its file. A path to an existing file other than the document's own is refused unless overwrite is true.",
            "inputSchema": { "type": "object", "properties": {
                "path": { "type": "string", "description": "An absolute path ending in .FCStd; default the document's own file." },
                "overwrite": { "type": "boolean", "description": "Replace an existing file at path." }
            } }
        },
        {
            "name": "open_document",
            "description": "Open a .FCStd file. The VibeCAD window refuses while it has unsaved edits; FreeCAD opens it beside the documents open there, and the tools then work on it.",
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }
        }
    ])
}

pub fn serve() -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                reply(&mut out, json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }))?;
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // a notification
        let params = &msg["params"];
        let result = match msg["method"].as_str().unwrap_or("") {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "vibecad", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => Ok(call_tool(params["name"].as_str().unwrap_or(""), params.get("arguments").cloned().unwrap_or(json!({})))),
            m => Err(json!({ "code": -32601, "message": format!("unknown method {m}") })),
        };
        let msg = match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        };
        reply(&mut out, msg)?;
    }
    Ok(())
}

fn reply(out: &mut impl Write, msg: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &msg)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

/// A tool result in MCP's shape; trouble reaching the window is a tool error the agent reads.
fn call_tool(name: &str, args: Value) -> Value {
    match ask_window(name, &args) {
        Ok(r) => {
            let mut content = vec![json!({ "type": "text", "text": r["text"].as_str().unwrap_or("") })];
            for img in r["images"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                content.push(json!({ "type": "image", "data": img["data"], "mimeType": img["mime"] }));
            }
            json!({ "content": content, "isError": r["ok"].as_bool() != Some(true) })
        }
        Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
    }
}

/// Reads the discovery file and connects to the port it names.
///
/// A window or FreeCAD that dies without closing leaves its agent.json behind, naming a port nobody
/// listens on. On Windows a second copy can hide the live one: a process started from a packaged
/// app (Claude Desktop is one) writes new files under LOCALAPPDATA into the package's private copy
/// of that directory, and this server, started by the same app, reads that copy before the real
/// file. A FreeCAD the agent launched leaves such a copy; once it is gone the copy hides the
/// agent.json of the FreeCAD the person started. A refused connection means nothing listens on that
/// port, so the file is stale: remove it, which uncovers the real file if it was the private copy,
/// and read again.
fn connect(file: &std::path::Path) -> Result<(TcpStream, Value)> {
    let mut removed = Vec::new();
    loop {
        let info: Value = std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).with_context(|| {
            let stale = if removed.is_empty() { String::new() } else { format!("; removed a stale one that named {}", removed.join(", ")) };
            format!(
                "neither VibeCAD nor FreeCAD with the VibeCAD addon is running (no {}{stale}); ask the person to start one",
                file.display()
            )
        })?;
        let port = info["port"].as_u64().context("agent.json has no port")? as u16;
        match TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(3)) {
            Ok(sock) => return Ok((sock, info)),
            // Two copies at most: the private one and the real one.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && removed.len() < 2 => {
                removed.push(format!("port {port} (pid {})", info["pid"]));
                if std::fs::remove_file(file).is_err() {
                    return Err(e).context("VibeCAD (or FreeCAD with its addon) does not answer; it may have closed");
                }
            }
            Err(e) => return Err(e).context("VibeCAD (or FreeCAD with its addon) does not answer; it may have closed"),
        }
    }
}

fn ask_window(tool: &str, args: &Value) -> Result<Value> {
    let file = discovery_file().context("no directory for agent.json")?;
    let (mut sock, info) = connect(&file)?;
    let mut req = serde_json::to_vec(&json!({ "token": info["token"], "tool": tool, "args": args }))?;
    req.push(b'\n');
    sock.write_all(&req)?;
    let mut line = String::new();
    BufReader::new(sock.take(256 << 20)).read_line(&mut line)?;
    if line.is_empty() {
        bail!("VibeCAD closed the connection");
    }
    Ok(serde_json::from_str(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discovery_in_temp(name: &str, port: u16) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("vibecad-mcp-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("agent.json");
        std::fs::write(&file, json!({ "port": port, "token": "t", "pid": 1 }).to_string()).unwrap();
        file
    }

    #[test]
    fn a_stale_discovery_file_is_removed() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let file = discovery_in_temp("stale", port);
        let err = connect(&file).unwrap_err().to_string();
        assert!(!file.exists());
        assert!(err.contains(&format!("removed a stale one that named port {port}")), "{err}");
    }

    #[test]
    fn a_live_discovery_file_is_kept() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let file = discovery_in_temp("live", listener.local_addr().unwrap().port());
        let (_, info) = connect(&file).unwrap();
        assert_eq!(info["token"], "t");
        assert!(file.exists());
    }
}
