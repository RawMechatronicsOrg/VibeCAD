//! Modelling commands: construction planes, extrude, revolve, loft, sweep, primitives (box,
//! cylinder, sphere, torus), fillet and chamfer, mirror, patterns and copies. Each one shows a small dialog over the view; its fields are filled from the
//! selection when it starts and from clicks in the view or the tree while it is open, and OK
//! sends one request to the worker (see `Modelling` in `worker/vibecad_worker.py`). The marking
//! menu (Alt held over the view) offers the commands that fit what is picked on a wheel.

use std::f32::consts::{PI, TAU};

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Stroke, Vec2, pos2, vec2};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Sketch,
    Plane,
    Extrude,
    Revolve,
    Loft,
    Sweep,
    Box,
    Cylinder,
    Sphere,
    Torus,
    Fillet,
    Chamfer,
    Mirror,
    Circular,
    Linear,
    Copy,
}

impl Op {
    pub fn title(self) -> &'static str {
        match self {
            Op::Sketch => "Create sketch",
            Op::Plane => "Construction plane",
            Op::Extrude => "Extrude",
            Op::Revolve => "Revolve",
            Op::Loft => "Loft",
            Op::Sweep => "Sweep",
            Op::Box => "Box",
            Op::Cylinder => "Cylinder",
            Op::Sphere => "Sphere",
            Op::Torus => "Torus",
            Op::Fillet => "Fillet",
            Op::Chamfer => "Chamfer",
            Op::Mirror => "Mirror",
            Op::Circular => "Circular pattern",
            Op::Linear => "Linear pattern",
            Op::Copy => "Copy",
        }
    }

    /// The short name under its ribbon button.
    pub fn label(self) -> &'static str {
        match self {
            Op::Sketch => "Sketch",
            Op::Plane => "Plane",
            Op::Circular => "Circular",
            Op::Linear => "Linear",
            o => o.title(),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Op::Sketch => "Start a sketch: click a flat face or a plane, or choose XY, XZ or YZ; then draw in it",
            Op::Plane => "A plane on a flat face, another plane or an origin plane, moved along its normal and tilted",
            Op::Extrude => "Pull a flat face out or push it in to cut: drag the arrow, or type the distance; or extrude a sketch",
            Op::Revolve => "Turn a sketch or a flat face about an axis: X, Y, Z, an edge, or a line of a sketch",
            Op::Loft => "A solid through two or more sketches, in the order you click them",
            Op::Sweep => "Sweep a sketch or a flat face along a path: a sketch, or edges of a part",
            Op::Box => "A box: on a flat face (in its middle) or a plane, else at the origin",
            Op::Cylinder => "A cylinder: on a flat face (in its middle) or a plane, else at the origin",
            Op::Sphere => "A sphere: its centre in the middle of a flat face, on a plane, else at the origin",
            Op::Torus => "A torus: lying on a flat face (in its middle) or a plane, else at the origin",
            Op::Fillet => "Round edges: click them in the view (a face stands for all its edges), drag the arrow for the radius",
            Op::Chamfer => "Bevel edges: click them in the view (a face stands for all its edges), drag the arrow for the size",
            Op::Mirror => "Mirror a part across a plane: a new solid, or joined into its body",
            Op::Circular => "Repeat a part around an axis",
            Op::Linear => "Repeat a part in a row along a direction",
            Op::Copy => "Copy a part, moved: independent, or a link that follows the original",
        }
    }

    /// What the number the size box by the pointer sets is called (see `Command::amount`).
    pub fn amount_name(self) -> &'static str {
        match self {
            Op::Chamfer => "Size",
            Op::Extrude => "Distance",
            Op::Revolve => "Angle",
            Op::Box => "Length",
            _ => "Radius",
        }
    }

    /// The unit of that number, as the size box shows it.
    pub fn amount_unit(self) -> &'static str {
        if self == Op::Revolve { "°" } else { "mm" }
    }

    /// Whether the command has one number a size box by the pointer can set: Loft and Sweep
    /// have none.
    pub fn has_amount(self) -> bool {
        !matches!(self, Op::Loft | Op::Sweep) && (self.primitive().is_some() || matches!(self, Op::Extrude | Op::Revolve | Op::Fillet | Op::Chamfer))
    }

    /// Whether the command acts on a whole part, picked first.
    fn has_target(self) -> bool {
        matches!(self, Op::Mirror | Op::Circular | Op::Linear | Op::Copy)
    }

    /// The primitives: the worker's `primitive` kind, and the sizes it takes with their names
    /// in the dialog.
    fn primitive(self) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
        Some(match self {
            Op::Box => ("box", &[("length", "Length"), ("width", "Width"), ("height", "Height")]),
            Op::Cylinder => ("cylinder", &[("radius", "Radius"), ("height", "Height")]),
            Op::Sphere => ("sphere", &[("radius", "Radius")]),
            Op::Torus => ("torus", &[("radius", "Radius"), ("radius2", "Tube radius")]),
            _ => return None,
        })
    }

    /// What its reference field takes, if it has one.
    fn reference(self) -> Option<RefKind> {
        match self {
            Op::Sketch | Op::Plane | Op::Mirror | Op::Box | Op::Cylinder | Op::Sphere | Op::Torus => Some(RefKind::Plane),
            Op::Extrude | Op::Revolve | Op::Sweep => Some(RefKind::Profile),
            Op::Loft => Some(RefKind::Sections),
            Op::Fillet | Op::Chamfer => Some(RefKind::Edges),
            Op::Circular => Some(RefKind::Axis),
            Op::Linear => Some(RefKind::Direction),
            Op::Copy => None,
        }
    }

    /// What its second field takes, after the reference: a revolve's axis, a sweep's path.
    fn second(self) -> Option<RefKind> {
        match self {
            Op::Revolve => Some(RefKind::Axis),
            Op::Sweep => Some(RefKind::Path),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    /// A flat face, a construction plane, or an origin plane.
    Plane,
    /// A sketch (a click on one of its lines picks it), or a flat face.
    Profile,
    /// Sketches (or flat faces) in order; a second click takes one out.
    Sections,
    /// A sketch, or edges of one object.
    Path,
    /// Edges of one object; a face stands for all its edges.
    Edges,
    /// An origin axis, or a round face (its axis).
    Axis,
    /// An origin axis, or a flat face (its normal).
    Direction,
}

impl RefKind {
    fn bases(self) -> &'static [&'static str] {
        match self {
            RefKind::Plane => &["XY", "XZ", "YZ"],
            RefKind::Axis | RefKind::Direction => &["X", "Y", "Z"],
            RefKind::Profile | RefKind::Edges | RefKind::Sections | RefKind::Path => &[],
        }
    }

    /// Whether the field keeps a list (in `Command::edges`) rather than one pick.
    fn is_list(self) -> bool {
        matches!(self, RefKind::Edges | RefKind::Sections | RefKind::Path)
    }

    fn prompt(self) -> &'static str {
        match self {
            RefKind::Plane => "click a flat face or a plane",
            RefKind::Profile => "click a sketch or a flat face",
            RefKind::Sections => "click sketches in order",
            RefKind::Path => "click a sketch, or edges",
            RefKind::Edges => "click edges",
            RefKind::Axis => "click an edge, a sketch line or a round face",
            RefKind::Direction => "click a flat face",
        }
    }

    fn caption(self) -> &'static str {
        match self {
            RefKind::Plane => "Plane",
            RefKind::Profile => "Profile",
            RefKind::Sections => "Sections",
            RefKind::Path => "Path",
            RefKind::Edges => "Edges",
            RefKind::Axis => "Axis",
            RefKind::Direction => "Direction",
        }
    }
}

/// Something picked in the view or the tree.
#[derive(Clone, PartialEq, Debug)]
pub struct Pick {
    pub obj: String,
    /// "Face6" for a face of the object; None for the object itself (a plane, a sketch).
    pub sub: Option<String>,
    /// How it reads in the dialog.
    pub text: String,
    /// The object itself can be a reference: a construction plane, or a sketch to extrude.
    pub whole: bool,
    /// The object is a sketch: a click on one of its lines may stand for all of it.
    pub sketch: bool,
}

impl Pick {
    /// The whole object picked, without the element: a sketch for a click on its line.
    fn object(&self) -> Pick {
        let text = self.text.split('.').next().unwrap_or(&self.text).to_string();
        Pick { obj: self.obj.clone(), sub: None, text, whole: self.whole, sketch: self.sketch }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Ref {
    None,
    /// An origin plane or axis: "XY", "Z", ...
    Base(&'static str),
    Picked(Pick),
}

/// Which field a click fills.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Target,
    Reference,
    /// The revolve's axis, the sweep's path.
    Second,
}

/// What a primitive makes: a solid of its own, or a feature added to or cut from a body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    New,
    Join,
    Cut,
}

pub enum Outcome {
    Open,
    Ok,
    Cancel,
}

pub struct Command {
    pub op: Op,
    target: Option<Pick>,
    reference: Ref,
    /// The list a field keeps: a fillet's or chamfer's edges (or faces), all of one object; a
    /// loft's sections in order; a sweep's path (a sketch, or edges of one object).
    edges: Vec<Pick>,
    /// A revolve's axis.
    axis: Ref,
    active: Slot,
    /// Extrude distance, or the fillet radius / chamfer size.
    distance: f64,
    symmetric: bool,
    /// Construction plane: along its normal, and turned about its X axis in degrees.
    offset: f64,
    angle: f64,
    join: bool,
    count: i64,
    /// Circular: the angle the copies spread over; linear: the step between them.
    sweep: f64,
    spacing: f64,
    shift: [f64; 3],
    linked: bool,
    /// Revolve, loft and sweep: cut the material away (a Groove, a subtractive loft or pipe).
    cut: bool,
    /// Loft: straight between the sections; back from the last to the first.
    ruled: bool,
    closed: bool,
    /// Sweep: keep the profile's turn along a curve in space.
    frenet: bool,
    /// A primitive's sizes, as `Op::primitive` names them, and what it makes.
    dims: [f64; 3],
    mode: Mode,
}

impl Command {
    /// A command started with `selection` (what is selected now) filling what it can, and
    /// `size` (the selected part's or the scene's extent) giving a copy its default shift.
    pub fn new(op: Op, selection: Option<Pick>, size: Option<[f32; 3]>) -> Self {
        let mut c = Command {
            op,
            target: None,
            edges: Vec::new(),
            axis: Ref::None,
            // The usual first guesses: a plane on XY, mirror across YZ, turn about Z, step along X.
            reference: match op {
                Op::Plane => Ref::Base("XY"),
                Op::Mirror => Ref::Base("YZ"),
                Op::Circular => Ref::Base("Z"),
                Op::Linear => Ref::Base("X"),
                _ => Ref::None,
            },
            active: if op.has_target() { Slot::Target } else { Slot::Reference },
            distance: if matches!(op, Op::Fillet | Op::Chamfer) { 1.0 } else { 10.0 },
            symmetric: false,
            offset: 10.0,
            angle: 0.0,
            join: false,
            count: if op == Op::Circular { 6 } else { 3 },
            sweep: 360.0,
            spacing: size.map_or(20.0, |s| (s[0] as f64 * 1.2).max(1.0)),
            shift: [size.map_or(20.0, |s| (s[0] as f64 * 1.2).max(1.0)), 0.0, 0.0],
            linked: false,
            cut: false,
            ruled: false,
            closed: false,
            frenet: false,
            dims: match op {
                Op::Cylinder => [10.0, 20.0, 0.0],
                Op::Sphere => [10.0, 0.0, 0.0],
                Op::Torus => [20.0, 5.0, 0.0],
                _ => [20.0, 20.0, 20.0],
            },
            mode: Mode::New,
        };
        if let Some(sel) = selection
            && (op.has_target() || sel.sub.is_some() || sel.whole)
        {
            c.take(sel);
        }
        // A primitive started on a face of a part joins that part, as in the big CAD tools.
        if op.primitive().is_some() && matches!(&c.reference, Ref::Picked(p) if p.sub.as_deref().is_some_and(|s| s.starts_with("Face"))) {
            c.mode = Mode::Join;
        }
        c
    }

    /// What the field being filled takes.
    fn active_kind(&self) -> Option<RefKind> {
        match self.active {
            Slot::Target => None,
            Slot::Reference => self.op.reference(),
            Slot::Second => self.op.second(),
        }
    }

    /// A sketch whose plane is chosen starts at once, as in Fusion: no OK needed.
    pub fn starts_now(&self) -> bool {
        self.op == Op::Sketch && self.reference != Ref::None
    }

    /// Whether a click in the view should try construction planes before faces.
    pub fn wants_plane(&self) -> bool {
        self.active == Slot::Reference && self.op.reference() == Some(RefKind::Plane)
    }

    /// Whether a click near an edge picks the edge (else the face under it) for this command.
    pub fn wants_edges(&self) -> bool {
        matches!(self.active_kind(), Some(RefKind::Edges | RefKind::Axis | RefKind::Direction | RefKind::Path))
    }

    /// Whether a click on a line of a sketch shown in the view picks it (before the faces).
    pub fn wants_sketches(&self) -> bool {
        matches!(self.active_kind(), Some(RefKind::Profile | RefKind::Sections | RefKind::Axis | RefKind::Path))
    }

    /// The object or plane the command highlights, beside the selection.
    pub fn referenced(&self) -> Option<&str> {
        match &self.reference {
            Ref::Picked(p) => Some(&p.obj),
            _ => None,
        }
    }

    /// Fill the active field with a pick, then move on to the next empty field.
    pub fn take(&mut self, p: Pick) {
        match self.active {
            Slot::Target => {
                // A face picked for the part means the part; it may also be the reference.
                let text = p.text.split('.').next().unwrap_or(&p.text).to_string();
                self.target = Some(Pick { obj: p.obj, sub: None, text, whole: false, sketch: false });
                if self.op.reference().is_some() {
                    self.active = Slot::Reference;
                }
            }
            Slot::Reference | Slot::Second => {
                let slot = self.active;
                let Some(kind) = self.active_kind() else { return };
                let face = p.sub.as_deref().is_some_and(|s| s.starts_with("Face"));
                let edge = p.sub.as_deref().is_some_and(|s| s.starts_with("Edge"));
                match kind {
                    RefKind::Edges => self.toggle_edge(p),
                    RefKind::Sections if p.sketch || face => {
                        let p = if face { p } else { p.object() };
                        match self.edges.iter().position(|e| e.obj == p.obj && e.sub == p.sub) {
                            Some(i) => {
                                self.edges.remove(i);
                            }
                            None => self.edges.push(p),
                        }
                    }
                    // A sketch is the whole path; edges of a part gather, as a fillet's do.
                    RefKind::Path if p.sketch => self.edges = vec![p.object()],
                    RefKind::Path if edge => {
                        if self.edges.first().is_some_and(|e| e.sketch) {
                            self.edges.clear();
                        }
                        self.toggle_edge(p);
                    }
                    RefKind::Sections | RefKind::Path => {}
                    // The worker says when a face is not flat.
                    RefKind::Plane if face || (p.sub.is_none() && p.whole) => self.reference = Ref::Picked(p),
                    RefKind::Profile if face || p.sketch => {
                        self.reference = Ref::Picked(if face { p } else { p.object() });
                    }
                    // A straight or circular edge is an axis too, a sketch's line among them.
                    RefKind::Axis | RefKind::Direction if face || edge => {
                        if slot == Slot::Second {
                            self.axis = Ref::Picked(p);
                        } else {
                            self.reference = Ref::Picked(p);
                        }
                    }
                    _ => {}
                }
                // The profile given, the axis or the path is next.
                if slot == Slot::Reference && self.op.second().is_some() && matches!(self.reference, Ref::Picked(_)) && self.second_empty() {
                    self.active = Slot::Second;
                }
            }
        }
    }

    /// The one pick a field keeps: the reference, or the revolve's axis.
    fn single(&mut self, slot: Slot) -> &mut Ref {
        if slot == Slot::Second { &mut self.axis } else { &mut self.reference }
    }

    fn second_empty(&self) -> bool {
        match self.op.second() {
            Some(RefKind::Path) => self.edges.is_empty(),
            Some(_) => self.axis == Ref::None,
            None => true,
        }
    }

    /// A click on an edge or face for a fillet: added, or taken out when it was in. Picks on
    /// another object start the list again. A sketch's line rounds nothing.
    fn toggle_edge(&mut self, p: Pick) {
        if p.sketch {
            return;
        }
        // A corner rounds nothing: only edges and faces go in the list.
        let Some(sub) = p.sub.as_ref().filter(|s| s.starts_with("Edge") || s.starts_with("Face")) else { return };
        if self.edges.first().is_some_and(|e| e.obj != p.obj) {
            self.edges.clear();
        }
        match self.edges.iter().position(|e| e.sub.as_ref() == Some(sub)) {
            Some(i) => {
                self.edges.remove(i);
            }
            None => self.edges.push(p),
        }
    }

    /// The object and the edges ("Edge3") of a fillet or chamfer, or of a sweep's path, for
    /// the view to draw.
    pub fn picked_edges(&self) -> Option<(&str, Vec<u32>)> {
        if self.op.reference() == Some(RefKind::Sections) {
            return None;
        }
        let first = self.edges.first()?;
        let edges = self.edges.iter().filter_map(|e| e.sub.as_deref()?.strip_prefix("Edge")?.parse().ok()).collect();
        Some((&first.obj, edges))
    }

    /// The face an extrude pushes or pulls, when one is picked.
    pub fn extrude_face(&self) -> Option<(&str, &str)> {
        match (&self.reference, self.op) {
            (Ref::Picked(p), Op::Extrude) => Some((&p.obj, p.sub.as_deref().filter(|s| s.starts_with("Face"))?)),
            _ => None,
        }
    }

    /// What a drag handle or the size box changes: the extrude distance, the fillet radius /
    /// chamfer size, the revolve's angle, a primitive's first size (a box's length, a radius).
    pub fn amount(&self) -> f64 {
        match self.op {
            Op::Revolve => self.sweep,
            _ if self.op.primitive().is_some() => self.dims[0],
            _ => self.distance,
        }
    }

    pub fn amount_mut(&mut self) -> &mut f64 {
        match self.op {
            Op::Revolve => &mut self.sweep,
            _ if self.op.primitive().is_some() => &mut self.dims[0],
            _ => &mut self.distance,
        }
    }

    /// Whether what it makes is cut from the body: its preview is red, not blue.
    pub fn cuts(&self) -> bool {
        if self.op.primitive().is_some() { self.mode == Mode::Cut } else { self.cut }
    }

    /// The worker command and its arguments; an error says what is missing.
    pub fn request(&self, context: Option<&str>) -> Result<(&'static str, Value), String> {
        let target = || self.target.as_ref().map(|t| t.obj.clone()).ok_or_else(|| "pick the part first".to_string());
        let reference = || match &self.reference {
            Ref::None => Err(format!("choose the {}", self.op.reference().map_or("reference", |k| k.caption()).to_lowercase())),
            r => Ok(ref_json(r)),
        };
        let picked = || match &self.reference {
            Ref::Picked(p) => Ok(p.clone()),
            _ => Err(self.op.reference().map_or("pick a face", |k| k.prompt()).to_string()),
        };
        Ok(match self.op {
            Op::Sketch => ("new_sketch", json!({ "plane": reference()?, "context": context, "outlines": true })),
            Op::Plane => ("datum_plane", json!({ "ref": reference()?, "offset": self.offset, "angle": self.angle, "context": context })),
            Op::Extrude => {
                let p = picked()?;
                ("extrude", json!({ "obj": p.obj, "sub": p.sub, "distance": self.distance, "symmetric": self.symmetric }))
            }
            Op::Revolve => {
                let p = picked()?;
                let axis = match &self.axis {
                    Ref::None => return Err("choose the axis: X, Y or Z, or click an edge or a line of a sketch".into()),
                    r => ref_json(r),
                };
                ("revolve", json!({ "obj": p.obj, "sub": p.sub, "axis": axis, "angle": self.sweep, "cut": self.cut }))
            }
            Op::Loft => {
                if self.edges.len() < 2 {
                    return Err("click two or more sketches, in order".into());
                }
                let sections: Vec<Value> = self.edges.iter().map(|e| ref_json(&Ref::Picked(e.clone()))).collect();
                ("loft", json!({ "sections": sections, "ruled": self.ruled, "closed": self.closed, "cut": self.cut }))
            }
            Op::Sweep => {
                let p = picked()?;
                let path = match self.edges.as_slice() {
                    [] => return Err("choose the path: click a sketch, or edges".into()),
                    [one] if one.sketch => json!({ "obj": one.obj }),
                    [first, ..] => json!({ "obj": first.obj, "subs": self.edges.iter().filter_map(|e| e.sub.as_deref()).collect::<Vec<_>>() }),
                };
                ("sweep", json!({ "obj": p.obj, "sub": p.sub, "path": path, "frenet": self.frenet, "cut": self.cut }))
            }
            Op::Box | Op::Cylinder | Op::Sphere | Op::Torus => {
                let (kind, sizes) = self.op.primitive().unwrap_or(("box", &[]));
                let mut args = json!({
                    "kind": kind,
                    "plane": if self.reference == Ref::None { Value::Null } else { ref_json(&self.reference) },
                    "mode": match self.mode { Mode::New => "new", Mode::Join => "join", Mode::Cut => "cut" },
                    "context": context,
                });
                for (i, (key, _)) in sizes.iter().enumerate() {
                    args[*key] = json!(self.dims[i]);
                }
                ("primitive", args)
            }
            Op::Fillet | Op::Chamfer => {
                let first = self.edges.first().ok_or_else(|| "click the edges to round".to_string())?;
                let subs: Vec<&str> = self.edges.iter().filter_map(|e| e.sub.as_deref()).collect();
                ("fillet", json!({ "obj": first.obj, "subs": subs, "size": self.distance, "chamfer": self.op == Op::Chamfer }))
            }
            Op::Mirror => ("mirror", json!({ "obj": target()?, "plane": reference()?, "join": self.join })),
            Op::Circular => ("pattern", json!({ "obj": target()?, "kind": "circular", "axis": reference()?, "count": self.count, "angle": self.sweep })),
            Op::Linear => ("pattern", json!({ "obj": target()?, "kind": "linear", "axis": reference()?, "count": self.count, "spacing": self.spacing })),
            Op::Copy => ("copy", json!({ "obj": target()?, "offset": self.shift, "linked": self.linked })),
        })
    }

    /// The dialog's fields and its OK and Cancel buttons.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Outcome {
        // Enter in a number field commits the number; it is OK only when no field has focus.
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        ui.weak(self.op.hint());
        ui.add_space(4.0);
        let mut out = Outcome::Open;
        egui::Grid::new("command").num_columns(2).spacing(vec2(8.0, 6.0)).show(ui, |ui| {
            if self.op.has_target() {
                ui.label("Part");
                let text = self.target.as_ref().map(|t| t.text.clone());
                if pick_field(ui, text, self.active == Slot::Target, "click a part").clicked() {
                    self.active = Slot::Target;
                }
                ui.end_row();
            }
            for (slot, kind) in [(Slot::Reference, self.op.reference()), (Slot::Second, self.op.second())] {
                let Some(kind) = kind else { continue };
                ui.label(kind.caption());
                ui.horizontal(|ui| {
                    for &b in kind.bases() {
                        if ui.selectable_label(*self.single(slot) == Ref::Base(b), b).clicked() {
                            *self.single(slot) = Ref::Base(b);
                            self.active = slot;
                            if self.op == Op::Sketch {
                                out = Outcome::Ok; // the plane is all a sketch needs
                            }
                        }
                    }
                    let name = |p: &Pick| p.text.split('.').next().unwrap_or("").to_string();
                    let text = match (kind.is_list(), self.single(slot).clone(), self.edges.as_slice()) {
                        (true, _, []) => None,
                        (true, _, [one]) => Some(one.text.clone()),
                        (true, _, all) if kind == RefKind::Sections => Some(all.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join(" → ")),
                        (true, _, all) => Some(format!("{}: {} edges", name(&all[0]), all.len())),
                        (false, Ref::Picked(p), _) => Some(p.text.clone()),
                        _ => None,
                    };
                    let active = self.active == slot && !matches!(self.single(slot), Ref::Base(_));
                    if pick_field(ui, text, active, kind.prompt()).clicked() {
                        self.active = slot;
                        if matches!(self.single(slot), Ref::Base(_)) {
                            *self.single(slot) = Ref::None;
                        }
                    }
                });
                ui.end_row();
            }
            match self.op {
                Op::Sketch => {}
                Op::Plane => {
                    number(ui, "Offset", &mut self.offset, " mm");
                    number(ui, "Angle", &mut self.angle, "°");
                }
                Op::Extrude => {
                    number(ui, "Distance", &mut self.distance, " mm");
                    ui.label("");
                    ui.checkbox(&mut self.symmetric, "Both sides");
                    ui.end_row();
                }
                Op::Revolve => {
                    number(ui, "Angle", &mut self.sweep, "°");
                    check(ui, &mut self.cut, "Cut away", "Take the turned profile out of the body: a Groove");
                }
                Op::Loft => {
                    check(ui, &mut self.ruled, "Ruled", "Straight between the sections, not smooth through them");
                    check(ui, &mut self.closed, "Closed", "Back from the last section to the first, as a ring");
                    check(ui, &mut self.cut, "Cut away", "Take the loft out of the body");
                }
                Op::Sweep => {
                    check(ui, &mut self.frenet, "Frenet", "Keep the profile's turn along a curve in space, as along a helix");
                    check(ui, &mut self.cut, "Cut away", "Take the swept profile out of the body");
                }
                Op::Box | Op::Cylinder | Op::Sphere | Op::Torus => {
                    let sizes = self.op.primitive().map_or(&[][..], |p| p.1);
                    for (i, (_, label)) in sizes.iter().enumerate() {
                        number(ui, label, &mut self.dims[i], " mm");
                    }
                    ui.label("Result");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.mode, Mode::New, "New solid").on_hover_text("A solid of its own, attached to the face or plane");
                        ui.selectable_value(&mut self.mode, Mode::Join, "Join").on_hover_text("Added to the body of the face or plane");
                        ui.selectable_value(&mut self.mode, Mode::Cut, "Cut").on_hover_text("Cut from the body, into the material behind the face or plane");
                    });
                    ui.end_row();
                }
                Op::Fillet | Op::Chamfer => number(ui, self.op.amount_name(), &mut self.distance, " mm"),
                Op::Mirror => {
                    ui.label("Result");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.join, false, "New solid").on_hover_text("A solid of its own that follows the original");
                        ui.selectable_value(&mut self.join, true, "Join").on_hover_text("Added to the part's own body");
                    });
                    ui.end_row();
                }
                Op::Circular => {
                    count(ui, &mut self.count);
                    number(ui, "Angle", &mut self.sweep, "°");
                }
                Op::Linear => {
                    count(ui, &mut self.count);
                    number(ui, "Spacing", &mut self.spacing, " mm");
                }
                Op::Copy => {
                    for (i, axis) in ["Move X", "Move Y", "Move Z"].into_iter().enumerate() {
                        number(ui, axis, &mut self.shift[i], " mm");
                    }
                    ui.label("");
                    ui.checkbox(&mut self.linked, "Linked").on_hover_text("A link: it changes with the original");
                    ui.end_row();
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(RichText::new("  OK  ").strong()).on_hover_text("Enter").clicked() {
                out = Outcome::Ok;
            }
            if ui.button("Cancel").on_hover_text("Esc").clicked() {
                out = Outcome::Cancel;
            }
        });
        if !typing && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            out = Outcome::Ok;
        }
        out
    }
}

/// A reference as the worker takes it: {"base": "XY"}, {"obj", "sub"} or {"obj"}.
fn ref_json(r: &Ref) -> Value {
    match r {
        Ref::None => Value::Null,
        Ref::Base(b) => json!({ "base": b }),
        Ref::Picked(p) => match &p.sub {
            Some(s) => json!({ "obj": p.obj, "sub": s }),
            None => json!({ "obj": p.obj }),
        },
    }
}

/// A field showing what was picked; lit while a click in the view fills it.
fn pick_field(ui: &mut egui::Ui, text: Option<String>, active: bool, prompt: &str) -> egui::Response {
    let shown = match (&text, active) {
        (Some(t), _) => RichText::new(t),
        (None, true) => RichText::new(prompt).italics(),
        (None, false) => RichText::new("—").weak(),
    };
    let r = ui.add(egui::Button::selectable(active, shown).truncate());
    if active { r.on_hover_text(prompt) } else { r.on_hover_text("Click, then pick in the view or the tree") }
}

fn number(ui: &mut egui::Ui, label: &str, v: &mut f64, unit: &str) {
    ui.label(label);
    let speed = (v.abs() * 0.01).clamp(0.01, 10.0);
    ui.add(egui::DragValue::new(v).speed(speed).max_decimals(4).suffix(unit));
    ui.end_row();
}

fn check(ui: &mut egui::Ui, v: &mut bool, label: &str, hint: &str) {
    ui.label("");
    ui.checkbox(v, label).on_hover_text(hint);
    ui.end_row();
}

fn count(ui: &mut egui::Ui, n: &mut i64) {
    ui.label("Count");
    ui.add(egui::DragValue::new(n).range(2..=1000).speed(0.1));
    ui.end_row();
}

// ---- marking menu ------------------------------------------------------------------------

/// The commands the marking menu offers for what is picked: one per side of the wheel, the
/// first to the left and the rest clockwise. An edge of a part: Fillet, Chamfer. A sketch (or a
/// line of it): Extrude, Revolve, Sweep, Loft. Nothing picked, or a construction plane: the
/// primitives, at the origin or on the plane. Empty: nothing for that yet (a face, whose Alt
/// shows its push-pull arrow; a corner; a whole part).
pub fn marking_choices(picked: Option<&Pick>) -> &'static [Op] {
    const PRIMITIVES: [Op; 4] = [Op::Box, Op::Cylinder, Op::Sphere, Op::Torus];
    match picked {
        None => &PRIMITIVES,
        Some(p) if p.sketch => &[Op::Extrude, Op::Revolve, Op::Sweep, Op::Loft],
        Some(p) if p.whole && p.sub.is_none() => &PRIMITIVES,
        Some(p) if p.sub.as_deref().is_some_and(|s| s.starts_with("Edge")) => &[Op::Fillet, Op::Chamfer],
        _ => &[],
    }
}

/// The wheel's ring, in points from its centre; inside `WHEEL_DEAD` the pointer lights nothing.
const WHEEL_IN: f32 = 28.0;
const WHEEL_OUT: f32 = 96.0;
const WHEEL_DEAD: f32 = 16.0;

/// The angle on screen (y down, so growing clockwise) at which choice `k` of `n` sits.
fn wheel_angle(k: usize, n: usize) -> f32 {
    PI + k as f32 * TAU / n as f32
}

/// The choice the pointer points at, `delta` from the wheel's centre: none in the middle.
pub fn wheel_choice(delta: Vec2, n: usize) -> Option<usize> {
    if n == 0 || delta.length() < WHEEL_DEAD {
        return None;
    }
    let turns = (delta.y.atan2(delta.x) - PI).rem_euclid(TAU) / (TAU / n as f32);
    Some(turns.round() as usize % n)
}

/// The wheel around `center`: a segment per choice with its icon and name, the one pointed at
/// (`hot`) lit. `what` names what it acts on.
pub fn paint_wheel(painter: &egui::Painter, center: Pos2, choices: &[Op], hot: Option<usize>, pointer: Option<Pos2>, what: &str) {
    let (fill, ink, rim) = if painter.ctx().global_style().visuals.dark_mode {
        (Color32::from_rgba_unmultiplied(34, 38, 46, 235), Color32::from_gray(225), Color32::from_gray(90))
    } else {
        (Color32::from_rgba_unmultiplied(250, 250, 252, 240), Color32::from_gray(30), Color32::from_gray(170))
    };
    let lit = Color32::from_rgb(30, 120, 230);
    let at = |angle: f32, r: f32| center + vec2(angle.cos(), angle.sin()) * r;
    let sector = |from: f32, to: f32, color: Color32| {
        let steps = ((to - from) / 0.08).ceil().max(2.0) as u32;
        let mut mesh = egui::epaint::Mesh::default();
        for i in 0..=steps {
            let a = from + (to - from) * i as f32 / steps as f32;
            mesh.colored_vertex(at(a, WHEEL_IN), color);
            mesh.colored_vertex(at(a, WHEEL_OUT), color);
            if i > 0 {
                let j = 2 * i;
                mesh.add_triangle(j - 2, j - 1, j);
                mesh.add_triangle(j - 1, j + 1, j);
            }
        }
        painter.add(egui::Shape::mesh(mesh));
    };
    let font = |size| egui::FontId::proportional(size);
    let n = choices.len();
    for (k, &op) in choices.iter().enumerate() {
        let (mid, half) = (wheel_angle(k, n), PI / n as f32);
        let on = hot == Some(k);
        sector(mid - half + 0.03, mid + half - 0.03, if on { lit } else { fill });
        let color = if on { Color32::WHITE } else { ink };
        let c = at(mid, (WHEEL_IN + WHEEL_OUT) * 0.5);
        paint_icon(painter, Rect::from_center_size(c - vec2(0.0, 10.0), vec2(20.0, 20.0)), op, color);
        painter.text(c + vec2(0.0, 4.0), egui::Align2::CENTER_TOP, op.label(), font(13.0), color);
    }
    painter.circle_stroke(center, WHEEL_OUT, Stroke::new(1.0, rim));
    painter.circle_stroke(center, WHEEL_IN, Stroke::new(1.0, rim));
    painter.text(center - vec2(0.0, WHEEL_OUT + 6.0), egui::Align2::CENTER_BOTTOM, what, font(12.0), ink);
    // Which way the pointer points, from the middle.
    if let Some(p) = pointer.filter(|p| (*p - center).length() > WHEEL_DEAD) {
        let d = (p - center).normalized();
        painter.line_segment([center + d * 6.0, center + d * (WHEEL_IN - 4.0)], Stroke::new(2.0, lit));
    }
    painter.circle_filled(center, 3.0, lit);
}

/// A construction plane as the view draws it: translucent orange, as in the big CAD tools.
pub fn paint_plane(painter: &egui::Painter, corners: &[Pos2], lit: bool) {
    let fill = Color32::from_rgba_unmultiplied(236, 150, 50, if lit { 90 } else { 40 });
    let line = Color32::from_rgba_unmultiplied(214, 120, 30, if lit { 255 } else { 170 });
    painter.add(egui::Shape::convex_polygon(corners.to_vec(), fill, Stroke::NONE));
    painter.add(egui::Shape::closed_line(corners.to_vec(), Stroke::new(if lit { 2.0 } else { 1.2 }, line)));
}

/// The ribbon icon of a command, drawn with lines like the others.
pub fn paint_icon(p: &egui::Painter, r: Rect, op: Op, c: Color32) {
    let s = Stroke::new(1.5, c);
    let thin = Stroke::new(1.0, c);
    let at = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());
    let poly = |pts: &[(f32, f32)], closed: bool, st: Stroke| {
        let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| at(x, y)).collect();
        p.add(if closed { egui::Shape::closed_line(pts, st) } else { egui::Shape::line(pts, st) });
    };
    let arrow = |from: (f32, f32), to: (f32, f32)| {
        p.line_segment([at(from.0, from.1), at(to.0, to.1)], s);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let len = (dx * dx + dy * dy).sqrt().max(1e-3);
        let (ux, uy) = (dx / len * 0.18, dy / len * 0.18);
        poly(&[(to.0 - ux - uy * 0.6, to.1 - uy + ux * 0.6), to, (to.0 - ux + uy * 0.6, to.1 - uy - ux * 0.6)], false, s);
    };
    match op {
        Op::Sketch => {
            // A rectangle and a circle on a sheet, a pencil across.
            poly(&[(0.05, 0.25), (0.75, 0.25), (0.75, 0.95), (0.05, 0.95)], true, thin);
            poly(&[(0.15, 0.45), (0.45, 0.45), (0.45, 0.8), (0.15, 0.8)], true, s);
            p.circle_stroke(at(0.6, 0.62), r.width() * 0.1, s);
            poly(&[(0.55, 0.5), (0.95, 0.05), (1.0, 0.12), (0.6, 0.55), (0.55, 0.5)], false, s);
        }
        Op::Plane => {
            // A parallelogram seen at an angle, filled faintly orange.
            let quad = [(0.2, 0.2), (1.0, 0.2), (0.8, 0.8), (0.0, 0.8)];
            let pts: Vec<Pos2> = quad.iter().map(|&(x, y)| at(x, y)).collect();
            p.add(egui::Shape::convex_polygon(pts, Color32::from_rgba_unmultiplied(236, 150, 50, 70), Stroke::NONE));
            poly(&quad, true, s);
        }
        Op::Extrude => {
            poly(&[(0.05, 0.7), (0.55, 0.7), (0.95, 0.5), (0.45, 0.5)], true, thin);
            poly(&[(0.05, 0.7), (0.05, 0.95), (0.55, 0.95), (0.95, 0.75), (0.95, 0.5)], false, thin);
            p.line_segment([at(0.55, 0.7), at(0.55, 0.95)], thin);
            arrow((0.5, 0.6), (0.5, 0.02));
        }
        Op::Revolve => {
            // A profile beside a dashed axis, an arrow turning round the axis below it.
            p.extend(egui::Shape::dashed_line(&[at(0.45, 0.0), at(0.45, 1.0)], thin, 3.0, 2.0));
            poly(&[(0.55, 0.08), (0.85, 0.08), (0.85, 0.48), (0.55, 0.48)], true, s);
            let ring = |t: f32| (0.45 + 0.47 * t.cos(), 0.78 + 0.16 * t.sin());
            let pts: Vec<(f32, f32)> = (0..=24).map(|i| ring(PI * (0.35 + 1.5 * i as f32 / 24.0))).collect();
            poly(&pts, false, s);
            arrow(ring(PI * 1.75), ring(PI * 1.95));
        }
        Op::Loft => {
            // A square below, a circle above, joined at the sides.
            poly(&[(0.05, 0.85), (0.6, 0.85), (0.95, 0.7), (0.4, 0.7)], true, s);
            let ring: Vec<Pos2> = (0..=24).map(|i| at(0.5 + 0.22 * (TAU * i as f32 / 24.0).cos(), 0.2 + 0.08 * (TAU * i as f32 / 24.0).sin())).collect();
            p.add(egui::Shape::line(ring, s));
            p.line_segment([at(0.05, 0.85), at(0.28, 0.2)], thin);
            p.line_segment([at(0.95, 0.7), at(0.72, 0.2)], thin);
        }
        Op::Sweep => {
            // A circle swept along a curve.
            let path: Vec<Pos2> = (0..=16).map(|i| {
                let t = i as f32 / 16.0;
                at(0.1 + 0.8 * t, 0.85 - 0.7 * t * t)
            }).collect();
            p.add(egui::Shape::line(path, thin));
            p.add(egui::Shape::ellipse_stroke(at(0.1, 0.85), vec2(r.width() * 0.07, r.height() * 0.13), s));
            p.add(egui::Shape::ellipse_stroke(at(0.9, 0.15), vec2(r.width() * 0.13, r.height() * 0.07), s));
        }
        Op::Box => {
            poly(&[(0.1, 0.35), (0.6, 0.35), (0.6, 0.9), (0.1, 0.9)], true, s);
            poly(&[(0.1, 0.35), (0.4, 0.1), (0.9, 0.1), (0.6, 0.35)], false, s);
            poly(&[(0.9, 0.1), (0.9, 0.65), (0.6, 0.9)], false, s);
        }
        Op::Cylinder => {
            p.add(egui::Shape::ellipse_stroke(at(0.5, 0.2), vec2(r.width() * 0.35, r.height() * 0.12), s));
            p.line_segment([at(0.15, 0.2), at(0.15, 0.8)], s);
            p.line_segment([at(0.85, 0.2), at(0.85, 0.8)], s);
            let bottom: Vec<Pos2> = (0..=16).map(|i| at(0.5 - 0.35 * (PI * i as f32 / 16.0).cos(), 0.8 + 0.12 * (PI * i as f32 / 16.0).sin())).collect();
            p.add(egui::Shape::line(bottom, s));
        }
        Op::Sphere => {
            p.circle_stroke(at(0.5, 0.5), r.width() * 0.42, s);
            let equator: Vec<Pos2> = (0..=16).map(|i| at(0.5 - 0.42 * (PI * i as f32 / 16.0).cos(), 0.5 + 0.13 * (PI * i as f32 / 16.0).sin())).collect();
            p.add(egui::Shape::line(equator, thin));
        }
        Op::Torus => {
            p.add(egui::Shape::ellipse_stroke(at(0.5, 0.5), vec2(r.width() * 0.46, r.height() * 0.3), s));
            p.add(egui::Shape::ellipse_stroke(at(0.5, 0.47), vec2(r.width() * 0.17, r.height() * 0.08), s));
        }
        Op::Fillet | Op::Chamfer => {
            // A block's corner, rounded or cut.
            p.line_segment([at(0.1, 0.9), at(0.1, 0.1)], s);
            p.line_segment([at(0.9, 0.9), at(0.1, 0.9)], s);
            p.line_segment([at(0.1, 0.1), at(0.45, 0.1)], s);
            p.line_segment([at(0.9, 0.9), at(0.9, 0.55)], s);
            if op == Op::Chamfer {
                p.line_segment([at(0.45, 0.1), at(0.9, 0.55)], s);
            } else {
                let pts: Vec<Pos2> = (0..=12)
                    .map(|i| {
                        let t = std::f32::consts::FRAC_PI_2 * i as f32 / 12.0;
                        at(0.45 + 0.45 * t.sin(), 0.55 - 0.45 * t.cos())
                    })
                    .collect();
                p.add(egui::Shape::line(pts, s));
            }
        }
        Op::Mirror => {
            poly(&[(0.05, 0.3), (0.38, 0.15), (0.38, 0.85), (0.05, 0.7)], true, s);
            poly(&[(0.95, 0.3), (0.62, 0.15), (0.62, 0.85), (0.95, 0.7)], true, thin);
            for y in [0.0f32, 0.25, 0.5, 0.75] {
                p.line_segment([at(0.5, y), at(0.5, y + 0.15)], thin);
            }
        }
        Op::Circular => {
            let pts: Vec<Pos2> = (0..=32)
                .map(|i| {
                    let t = std::f32::consts::TAU * i as f32 / 32.0;
                    at(0.5 + 0.32 * t.cos(), 0.5 + 0.32 * t.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, thin));
            for k in 0..6 {
                let t = std::f32::consts::TAU * k as f32 / 6.0;
                p.circle_filled(at(0.5 + 0.38 * t.cos(), 0.5 + 0.38 * t.sin()), r.width() * 0.09, c);
            }
        }
        Op::Linear => {
            for k in 0..3 {
                let x = 0.05 + k as f32 * 0.33;
                p.rect_stroke(Rect::from_min_max(at(x, 0.35), at(x + 0.24, 0.65)), 1.0, if k == 0 { s } else { thin }, egui::StrokeKind::Middle);
            }
        }
        Op::Copy => {
            p.rect_stroke(Rect::from_min_max(at(0.05, 0.05), at(0.6, 0.6)), 1.0, thin, egui::StrokeKind::Middle);
            p.rect_stroke(Rect::from_min_max(at(0.4, 0.4), at(0.95, 0.95)), 1.0, s, egui::StrokeKind::Middle);
        }
    }
}

/// The ribbon icon of Delete: a bin.
pub fn paint_delete(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let at = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());
    p.line_segment([at(0.1, 0.2), at(0.9, 0.2)], s);
    p.add(egui::Shape::line(vec![at(0.38, 0.2), at(0.38, 0.05), at(0.62, 0.05), at(0.62, 0.2)], s));
    p.add(egui::Shape::closed_line(vec![at(0.2, 0.2), at(0.8, 0.2), at(0.72, 0.95), at(0.28, 0.95)], s));
    for x in [0.42f32, 0.58] {
        p.line_segment([at(x, 0.35), at(x, 0.8)], Stroke::new(1.0, c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(obj: &str, n: u32) -> Pick {
        Pick { obj: obj.into(), sub: Some(format!("Face{n}")), text: format!("{obj}.Face{n}"), whole: false, sketch: false }
    }

    #[test]
    fn a_picked_face_starts_an_extrude() {
        let c = Command::new(Op::Extrude, Some(face("Pocket", 5)), None);
        let (cmd, args) = c.request(None).unwrap();
        assert_eq!(cmd, "extrude");
        assert_eq!(args["obj"], "Pocket");
        assert_eq!(args["sub"], "Face5");
        assert_eq!(args["distance"], 10.0);
    }

    #[test]
    fn an_extrude_without_a_profile_asks_for_one() {
        let c = Command::new(Op::Extrude, None, None);
        assert!(c.request(None).unwrap_err().contains("flat face"));
    }

    #[test]
    fn mirror_takes_the_part_then_a_plane() {
        let mut c = Command::new(Op::Mirror, Some(face("Pocket", 3)), Some([80.0, 50.0, 6.0]));
        // The selection gave the part; the plane starts as YZ.
        let (_, args) = c.request(None).unwrap();
        assert_eq!(args["obj"], "Pocket");
        assert_eq!(args["plane"], json!({ "base": "YZ" }));
        assert!(c.wants_plane());
        c.take(face("Pocket", 6));
        let (_, args) = c.request(None).unwrap();
        assert_eq!(args["plane"], json!({ "obj": "Pocket", "sub": "Face6" }));
        assert_eq!(c.target.as_ref().unwrap().text, "Pocket");
    }

    #[test]
    fn a_plane_on_a_selected_face_uses_it_and_otherwise_starts_on_xy() {
        let c = Command::new(Op::Plane, Some(face("Pocket", 5)), None);
        assert_eq!(c.request(None).unwrap().1["ref"], json!({ "obj": "Pocket", "sub": "Face5" }));
        let c = Command::new(Op::Plane, Some(Pick { obj: "Body".into(), sub: None, text: "Body".into(), whole: false, sketch: false }), None);
        let (_, args) = c.request(Some("Body")).unwrap();
        assert_eq!(args["ref"], json!({ "base": "XY" }));
        assert_eq!(args["context"], "Body");
    }

    #[test]
    fn an_axis_needs_a_face_not_a_whole_object() {
        let mut c = Command::new(Op::Circular, None, None);
        c.take(Pick { obj: "Body".into(), sub: None, text: "Body".into(), whole: false, sketch: false });
        assert_eq!(c.reference, Ref::Base("Z"));
        c.take(Pick { obj: "Plane".into(), sub: None, text: "Plane".into(), whole: true, sketch: false });
        assert_eq!(c.reference, Ref::Base("Z"), "a whole object is no axis");
        c.take(face("Pocket", 7));
        assert_eq!(c.request(None).unwrap().1["axis"], json!({ "obj": "Pocket", "sub": "Face7" }));
    }

    #[test]
    fn a_fillet_collects_edges_of_one_object_and_toggles_them() {
        let edge = |obj: &str, n: u32| Pick { obj: obj.into(), sub: Some(format!("Edge{n}")), text: format!("{obj}.Edge{n}"), whole: false, sketch: false };
        let mut c = Command::new(Op::Fillet, Some(edge("Pocket", 3)), None);
        c.take(edge("Pocket", 5));
        c.take(face("Pocket", 2));
        assert_eq!(c.request(None).unwrap().1["subs"], json!(["Edge3", "Edge5", "Face2"]));
        c.take(edge("Pocket", 3));
        assert_eq!(c.picked_edges(), Some(("Pocket", vec![5])));
        c.take(edge("Pad", 1));
        assert_eq!(c.request(None).unwrap().1, json!({ "obj": "Pad", "subs": ["Edge1"], "size": 1.0, "chamfer": false }));
        let empty = Command::new(Op::Chamfer, None, None);
        assert!(empty.request(None).is_err());
    }

    #[test]
    fn an_edge_is_no_plane_or_profile_but_is_an_axis() {
        let edge = Pick { obj: "Pocket".into(), sub: Some("Edge7".into()), text: "Pocket.Edge7".into(), whole: false, sketch: false };
        let mut c = Command::new(Op::Extrude, None, None);
        c.take(edge.clone());
        assert!(c.request(None).is_err() && !c.wants_edges());
        let mut c = Command::new(Op::Mirror, None, None);
        c.take(Pick { obj: "Body".into(), sub: None, text: "Body".into(), whole: false, sketch: false });
        c.take(edge.clone());
        assert_eq!(c.request(None).unwrap().1["plane"], json!({ "base": "YZ" }));
        let mut c = Command::new(Op::Circular, None, None);
        c.take(Pick { obj: "Body".into(), sub: None, text: "Body".into(), whole: false, sketch: false });
        assert!(c.wants_edges());
        c.take(edge);
        assert_eq!(c.request(None).unwrap().1["axis"], json!({ "obj": "Pocket", "sub": "Edge7" }));
    }

    #[test]
    fn a_corner_is_no_edge_to_round() {
        let corner = Pick { obj: "Pocket".into(), sub: Some("Vertex2".into()), text: "Pocket.Vertex2".into(), whole: false, sketch: false };
        let c = Command::new(Op::Fillet, Some(corner), None);
        assert!(c.picked_edges().is_none() && c.request(None).is_err());
    }

    #[test]
    fn the_marking_menu_offers_fillet_left_and_chamfer_right_for_an_edge() {
        let on = |sub: Option<&str>, whole: bool, sketch: bool| Pick { obj: "X".into(), sub: sub.map(str::to_string), text: "X".into(), whole, sketch };
        assert_eq!(marking_choices(Some(&on(Some("Edge4"), false, false))), &[Op::Fillet, Op::Chamfer]);
        for nothing in [on(Some("Face2"), false, false), on(Some("Vertex1"), false, false), on(None, false, false)] {
            assert!(marking_choices(Some(&nothing)).is_empty(), "{nothing:?}");
        }
        // A sketch, or a line of it: the solids made from sketches, Extrude to the left.
        assert_eq!(marking_choices(Some(&on(Some("Edge2"), true, true))), &[Op::Extrude, Op::Revolve, Op::Sweep, Op::Loft]);
        assert_eq!(marking_choices(Some(&on(None, true, true)))[1], Op::Revolve);
        // Nothing picked, or a construction plane: the primitives.
        assert_eq!(marking_choices(None), &[Op::Box, Op::Cylinder, Op::Sphere, Op::Torus]);
        assert_eq!(marking_choices(Some(&on(None, true, false))), marking_choices(None));
        assert_eq!(wheel_choice(vec2(-40.0, 5.0), 2), Some(0), "left");
        assert_eq!(wheel_choice(vec2(40.0, -30.0), 2), Some(1), "right");
        assert_eq!(wheel_choice(vec2(3.0, 4.0), 2), None, "the middle lights nothing");
        assert_eq!(wheel_choice(vec2(40.0, 0.0), 0), None);
        // Four: left, up, right, down.
        let four: Vec<_> = [(-1.0, 0.0), (0.0, -1.0), (1.0, 0.0), (0.0, 1.0)].iter().map(|&(x, y)| wheel_choice(vec2(x, y) * 50.0, 4)).collect();
        assert_eq!(four, [Some(0), Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn a_copy_moves_by_the_parts_width_and_a_bit() {
        let c = Command::new(Op::Copy, Some(face("Pocket", 1)), Some([80.0, 50.0, 6.0]));
        let (cmd, args) = c.request(None).unwrap();
        assert_eq!(cmd, "copy");
        assert!((args["offset"][0].as_f64().unwrap() - 96.0).abs() < 1e-9);
        assert_eq!(args["linked"], false);
    }

    fn sketch_line(obj: &str, n: u32) -> Pick {
        Pick { obj: obj.into(), sub: Some(format!("Edge{n}")), text: format!("{obj}.Edge{n}"), whole: true, sketch: true }
    }

    fn sketch(obj: &str) -> Pick {
        Pick { obj: obj.into(), sub: None, text: obj.into(), whole: true, sketch: true }
    }

    #[test]
    fn a_revolve_takes_the_sketch_then_its_axis() {
        // A click on a line of the sketch gives the sketch; the axis field is next.
        let mut c = Command::new(Op::Revolve, None, None);
        assert!(c.wants_sketches() && !c.wants_edges());
        c.take(sketch_line("Sketch", 2));
        assert!(c.request(None).unwrap_err().contains("axis"));
        assert!(c.wants_edges(), "the axis takes edges");
        // A line of another sketch is the axis.
        c.take(sketch_line("Axis", 1));
        let (cmd, args) = c.request(None).unwrap();
        assert_eq!(cmd, "revolve");
        assert_eq!(args, json!({ "obj": "Sketch", "sub": null, "axis": { "obj": "Axis", "sub": "Edge1" }, "angle": 360.0, "cut": false }));
        c.axis = Ref::Base("Z");
        assert_eq!(c.request(None).unwrap().1["axis"], json!({ "base": "Z" }));
        // A plane is no profile.
        let mut c = Command::new(Op::Revolve, Some(Pick { obj: "Plane".into(), sub: None, text: "Plane".into(), whole: true, sketch: false }), None);
        assert_eq!(c.reference, Ref::None);
        c.take(face("Pocket", 5));
        assert_eq!(c.request(None).unwrap_err(), "choose the axis: X, Y or Z, or click an edge or a line of a sketch");
    }

    #[test]
    fn a_loft_keeps_its_sections_in_order_and_a_second_click_takes_one_out() {
        let mut c = Command::new(Op::Loft, Some(sketch("Low")), None);
        assert!(c.request(None).is_err());
        c.take(sketch_line("High", 3));
        c.take(sketch("Top"));
        c.take(face("Pocket", 2)); // a plain edge of a part is no section; a face is
        c.take(Pick { obj: "Pocket".into(), sub: Some("Edge1".into()), text: "Pocket.Edge1".into(), whole: false, sketch: false });
        c.take(sketch("Top"));
        let (cmd, args) = c.request(None).unwrap();
        assert_eq!(cmd, "loft");
        assert_eq!(args["sections"], json!([{ "obj": "Low" }, { "obj": "High" }, { "obj": "Pocket", "sub": "Face2" }]));
        assert!(c.picked_edges().is_none());
    }

    #[test]
    fn a_sweep_takes_a_sketch_or_edges_for_its_path() {
        let mut c = Command::new(Op::Sweep, Some(sketch("Profile")), None);
        c.take(sketch_line("Path", 4));
        assert_eq!(c.request(None).unwrap().1["path"], json!({ "obj": "Path" }));
        let edge = |n: u32| Pick { obj: "Pocket".into(), sub: Some(format!("Edge{n}")), text: format!("Pocket.Edge{n}"), whole: false, sketch: false };
        c.take(edge(3));
        c.take(edge(5));
        assert_eq!(c.request(None).unwrap().1["path"], json!({ "obj": "Pocket", "subs": ["Edge3", "Edge5"] }));
        assert_eq!(c.picked_edges(), Some(("Pocket", vec![3, 5])));
        c.take(sketch("Path"));
        assert_eq!(c.request(None).unwrap().1["path"], json!({ "obj": "Path" }));
    }

    #[test]
    fn a_primitive_on_a_face_joins_and_otherwise_stands_at_the_origin() {
        let c = Command::new(Op::Cylinder, Some(face("Pocket", 5)), None);
        let (cmd, args) = c.request(Some("Pocket")).unwrap();
        assert_eq!(cmd, "primitive");
        assert_eq!(args, json!({ "kind": "cylinder", "plane": { "obj": "Pocket", "sub": "Face5" }, "mode": "join", "context": "Pocket", "radius": 10.0, "height": 20.0 }));
        let c = Command::new(Op::Torus, None, None);
        let args = c.request(None).unwrap().1;
        assert_eq!((args["plane"].clone(), args["mode"].clone(), args["radius2"].clone()), (Value::Null, json!("new"), json!(5.0)));
        assert!(c.wants_plane());
        let c = Command::new(Op::Box, None, None);
        let args = c.request(None).unwrap().1;
        assert_eq!((args["length"].clone(), args["width"].clone(), args["height"].clone()), (json!(20.0), json!(20.0), json!(20.0)));
    }
}
