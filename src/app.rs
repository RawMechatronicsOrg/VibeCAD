//! The window: menu, model tree, 3D view and property panel around one FreeCAD worker.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use eframe::egui::{self, Color32, KeyboardShortcut, Modifiers, PointerButton, Sense};
use glam::{Vec2, Vec3};
use serde_json::{Value, json};

use crate::agent::{self, Bridge, Call, FeedEntry, Status, ToolResult};
use crate::attached;
use crate::camera::{Camera, View};
use crate::modelling::{self, Command, Op, Outcome, Pick};
use crate::navigation::{Gesture, Held, Scheme};
use crate::profile::{Profile, Settings};
use crate::recent::{self, Recent};
use crate::render::{Frame, GroundGrid, Renderer};
use crate::scene::SceneData;
use crate::selftest::{SelfTest, Stage, write_bmp};
use crate::sketcher::{Constrain, Tool};
use crate::ui_chrome::{self, Action, CubeAction, RibbonState, ScanRibbon, SketchRibbon, Tab};
use crate::update;
use crate::worker::{Body, Event, Part, Progress, Worker};

mod file_watch;
mod handles;
mod home;
mod project_home;
mod project_panel;
mod scan_edit;
mod scans;
mod sketch_mode;
mod validation;

#[derive(Clone)]
enum Pending {
    Open(PathBuf),
    /// The document's file read again: another program changed it.
    Reload(PathBuf),
    /// The document of the FreeCAD this view is a tab of.
    Attach,
    Tree,
    Scene { fit: bool },
    Props,
    Edit,
    /// A modelling command; its reply names the object it made.
    Create,
    /// The edges of an object, for picking them; asked in the given model generation.
    Edges(String, u64),
    /// What a fillet or chamfer would add, for its `fillet` request, asked in the given generation.
    Preview(u64, Value),
    /// A face, for its handle and preview.
    Face(u64),
    /// Saving to this file; it becomes the document's file once saved.
    Save(PathBuf),
    Export,
    /// A read-only call of the agent; its answer goes back to the agent only.
    AgentQuery,
    /// The window's own check of the model (see validation.rs).
    Validate,
    /// The sketch being edited, described again.
    SketchData,
    /// A change to the sketch being edited, adding this many elements.
    SketchEdit(usize),
    /// A dry run of a drag in the sketch: where the solver would put everything.
    SketchPreview,
    /// A scan's new mask of deleted points: a file written for the worker to take in, or none
    /// to restore them all.
    ScanMask { obj: String, file: Option<PathBuf> },
    /// An older version of the document read by the worker, for comparing; its label.
    LoadVersion(String),
    /// The open document compared with an older version (see project_panel.rs).
    Compare(String),
    /// A new empty document: after a checkout left the open one's file out.
    New,
    /// Meshes of a project's version for the home screen's history (see project_home.rs).
    Versions(project_home::Job),
}

/// A tool call of the agent waiting for the worker.
struct AgentJob {
    call: Call,
    /// Its entry in the feed.
    entry: usize,
    outlines: bool,
    /// The call's own request, sent once this one (reading an older version) answers with the
    /// state to put in its `before`.
    then: Option<(String, Value)>,
    /// The person had edits not saved when the call came (see `agent_edited`).
    person_unsaved: bool,
}

struct Node {
    label: String,
    kind: String,
    children: Vec<String>,
    visible: bool,
    error: bool,
    /// The corners of a construction plane the view draws, in document coordinates.
    plane: Option<[Vec3; 4]>,
    /// A body's tip: the feature whose shape is the body's, where the rollback marker sits.
    tip: Option<String>,
    /// A scan: its file and placement (see scans.rs).
    scan: Option<scans::ScanRef>,
}

#[derive(Default)]
struct Tree {
    nodes: HashMap<String, Node>,
    roots: Vec<String>,
    /// The bodies' features in the order they are built, body by body: the timeline.
    history: Vec<String>,
    /// The body each feature of the timeline belongs to.
    owner: HashMap<String, String>,
    undo: u64,
    redo: u64,
}

const BODY: &str = "PartDesign::Body";
const SKETCH: &str = "Sketcher::SketchObject";

impl Tree {
    /// The tree lists parts; what a body is built from goes to the timeline. A feature holds
    /// the sketches it is made from, so they come just before it.
    fn build_history(&mut self) {
        fn steps(t: &Tree, name: &str, body: &str, depth: usize, out: &mut Vec<(String, String)>) {
            let Some(n) = t.nodes.get(name) else { return };
            if depth > 32 || out.iter().any(|(o, _)| o == name) {
                return;
            }
            for c in &n.children {
                steps(t, c, body, depth + 1, out);
            }
            out.push((name.to_string(), body.to_string()));
        }
        fn bodies<'a>(t: &'a Tree, name: &'a str, depth: usize, seen: &mut HashSet<&'a str>, out: &mut Vec<&'a str>) {
            let Some(n) = t.nodes.get(name) else { return };
            if depth > 32 || !seen.insert(name) {
                return;
            }
            if n.kind == BODY {
                out.push(name);
                return;
            }
            for c in &n.children {
                bodies(t, c, depth + 1, seen, out);
            }
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        for r in &self.roots {
            bodies(self, r, 0, &mut seen, &mut found);
        }
        let mut out = Vec::new();
        for b in found {
            for c in &self.nodes[b].children {
                steps(self, c, b, 1, &mut out);
            }
        }
        self.history = out.iter().map(|(f, _)| f.clone()).collect();
        self.owner = out.into_iter().collect();
    }

    /// The rows from a root down to the one that shows `obj`: its own, or its body's when it is
    /// a feature the tree leaves to the timeline. Walks the tree as `tree_node` draws it.
    fn row_path(&self, obj: &str) -> Option<Vec<String>> {
        fn walk(t: &Tree, name: &str, target: &str, depth: usize, seen: &mut HashSet<String>, path: &mut Vec<String>) -> bool {
            let Some(n) = t.nodes.get(name) else { return false };
            if depth > 32 || !seen.insert(name.to_string()) {
                return false;
            }
            path.push(name.to_string());
            if name == target || (n.kind != BODY && n.children.iter().any(|c| walk(t, c, target, depth + 1, seen, path))) {
                return true;
            }
            path.pop();
            false
        }
        let find = |target: &str| {
            let (mut seen, mut path) = (HashSet::new(), Vec::new());
            self.roots.iter().any(|r| walk(self, r, target, 0, &mut seen, &mut path)).then_some(path)
        };
        find(obj).or_else(|| find(self.owner.get(obj)?))
    }
}

/// An assembly's component: a click in the view selects it whole, and it can be made the
/// active one to pick inside it. Folders (`App::DocumentObjectGroup`) only sort the tree.
fn is_component(kind: &str) -> bool {
    matches!(kind, "App::Part" | "Assembly::AssemblyObject")
}

impl Tree {
    /// What a click in the view on `obj` selects: the outermost component that holds it inside
    /// the `active` one (inside the whole document when none is active, or when the click is
    /// outside it). None when no component holds it there: the object itself is selected.
    fn component_for(&self, obj: &str, active: Option<&str>) -> Option<String> {
        let path = self.row_path(obj)?;
        let inside = active.and_then(|a| path.iter().position(|p| p == a)).map_or(0, |i| i + 1);
        let holders = path.get(inside..path.len() - 1)?;
        holders.iter().find(|p| self.nodes.get(*p).is_some_and(|n| is_component(&n.kind))).cloned()
    }

    /// The component that holds `name`'s row, if any.
    fn parent_component(&self, name: &str) -> Option<String> {
        let path = self.row_path(name)?;
        path[..path.len() - 1].iter().rev().find(|p| self.nodes.get(*p).is_some_and(|n| is_component(&n.kind))).cloned()
    }

    /// The hidden components, and the hidden groups that hold a component: what makes every
    /// component show. What a component holds keeps its own visibility.
    fn hidden_components(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (name, node) in &self.nodes {
            if !is_component(&node.kind) {
                continue;
            }
            for p in self.row_path(name).unwrap_or_default() {
                if self.nodes.get(&p).is_some_and(|n| !n.visible) && !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// `name` and everything under it, a body's features included.
    fn descendants<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        let (mut out, mut stack, mut seen) = (Vec::new(), vec![name], HashSet::new());
        while let Some(n) = stack.pop() {
            if seen.insert(n) {
                out.push(n);
                stack.extend(self.nodes.get(n).iter().flat_map(|node| node.children.iter().map(String::as_str)));
            }
        }
        out
    }
}

/// The id of a tree row's fold, the same at any depth, so a selection made in the view can open it.
fn tree_fold_id(name: &str) -> egui::Id {
    egui::Id::unique(("tree", name))
}

/// Open or fold a row of the tree; rows start folded.
fn set_fold(ctx: &egui::Context, name: &str, open: bool) {
    let mut fold = egui::collapsing_header::CollapsingState::load_with_default_open(ctx, tree_fold_id(name), false);
    fold.set_open(open);
    fold.store(ctx);
}

/// What picking needs from the scene shown; the vertices themselves live on the GPU. It grows
/// as the meshes of a stream arrive.
struct SceneIndex {
    data: SceneData,
    by_obj: HashMap<String, u32>,
    /// Time spent decoding the meshes on the worker thread, in milliseconds.
    build_ms: f64,
}

/// A scene stream being received.
struct Loading {
    id: u64,
    /// Fit the camera to it (a document was opened).
    fit: bool,
    started: Instant,
    progress: Option<Progress>,
    /// When tessellation progress started counting, for the time left.
    counting_since: Option<(Instant, u64)>,
    /// Boxes of a refresh, held back until its first meshes so the old scene does not flash
    /// into boxes on every edit.
    held: Option<Box<SceneData>>,
    boxes_ms: Option<f64>,
    first_meshes_ms: Option<f64>,
    batches: u32,
    /// The camera as the automatic fit left it; if the user has not moved it when the last
    /// mesh arrives, it is fitted again to the exact bounds.
    fitted: Option<[f32; 8]>,
}

/// An open (or reload) request and how far FreeCAD got reading the file.
struct Opening {
    id: u64,
    name: String,
    again: bool,
    started: Instant,
    done: u64,
    total: u64,
}

/// What the view shows while something loads: a title, a fraction (None: not known, the bar
/// sweeps), a second line and a note on the right.
struct LoadStatus {
    title: String,
    fraction: Option<f32>,
    detail: Option<String>,
    note: Option<String>,
}

#[derive(Clone, PartialEq)]
struct Selection {
    obj: String,
    /// "Face6" when a face was picked in the view.
    sub: Option<String>,
    face_id: u32,
}

/// An edit in progress in the property panel, committed to the worker when finished.
enum EditBuf {
    Float(f64),
    Int(i64),
    Bool(bool),
    Text(String),
    Enum(String),
}

pub struct App {
    ctx: egui::Context,
    worker: Worker,
    freecad: Option<String>,
    worker_error: Option<String>,
    renderer: Renderer,
    camera: Camera,
    pending: HashMap<u64, Pending>,
    doc_label: Option<String>,
    doc_path: Option<PathBuf>,
    tree: Tree,
    scene: Option<SceneIndex>,
    selection: Option<Selection>,
    /// An object selected elsewhere than in the tree: the tree opens the groups that hold its
    /// row and scrolls to it.
    reveal: Option<String>,
    /// The component a click in the view picks inside (see `Tree::component_for`); None is the
    /// whole document. Made active by a double click on its row in the tree.
    active: Option<String>,
    props: Option<Value>,
    edits: HashMap<String, EditBuf>,
    error: Option<String>,
    info: Option<String>,
    show_edges: bool,
    /// Edge width in pixels.
    edge_width: f32,
    /// Default-grey objects get a palette colour each.
    palette: bool,
    /// Shadows, ambient occlusion and materials.
    studio_light: bool,
    /// The view drawn as a blueprint.
    blueprint: bool,
    show_log: bool,
    show_grid: bool,
    /// How mouse drags move the camera.
    navigation: Scheme,
    open_on_ready: Option<PathBuf>,
    /// The document has edits that are not saved.
    modified: bool,
    tab: Tab,
    /// Where the 3D view was drawn last frame; the floating panels sit over it.
    view_rect: Option<egui::Rect>,
    loading: Option<Loading>,
    /// The document FreeCAD is reading, while its open request waits.
    opening: Option<Opening>,
    /// When the document shown was asked for, for the load timeline.
    opened_at: Option<Instant>,
    /// How the last scene stream went, in milliseconds since it was asked for.
    last_load: Option<Value>,
    selftest: Option<SelfTest>,
    /// Where an MCP client reaches this window (see agent.rs), or why it cannot.
    bridge: Result<Bridge, String>,
    agent_jobs: HashMap<u64, AgentJob>,
    feed: Vec<FeedEntry>,
    show_feed: bool,
    agent_paused: bool,
    /// Left for the agent by the person watching; goes out with the next tool result.
    agent_note: String,
    note_sent: Option<String>,
    started: Instant,
    /// The user's settings, kept between runs.
    profile: Profile,
    /// The window's inner size in points when last not maximized, and whether it is now.
    window_size: [f32; 2],
    maximized: bool,
    /// The box the ground grid is sized for: the document's last drawn extent, so the grid
    /// stays put when everything is hidden.
    ground: Option<(Vec3, Vec3)>,
    /// A rollback marker being dragged: its body and the feature it would roll back to.
    rollback: Option<(String, String)>,
    /// The modelling command whose dialog is open.
    command: Option<Command>,
    /// Construction planes as drawn last frame, in points, for clicks on them.
    plane_outlines: Vec<(String, Vec<egui::Pos2>)>,
    /// Edges and drag handles in the view.
    gizmos: handles::Gizmos,
    /// The validators' panel and the places it lists.
    validation: validation::Validation,
    /// The sketch being edited in place, when one is.
    sketch: Option<sketch_mode::SketchMode>,
    /// Whether GitHub has a newer release; a default one once its notice is dismissed.
    update: update::Check,
    /// The scans of the document, read or being read.
    scans: scans::Scans,
    /// Only the 3D view, of the document open in the FreeCAD this window draws a tab of.
    attached: Option<attached::Tab>,
    /// Tells when another program, FreeCAD most often, writes the document's file.
    file_watch: file_watch::FileWatch,
    /// The project the document belongs to: a folder versioned with git (see project_panel.rs).
    project: Option<project_panel::ProjectView>,
    show_project: bool,
    /// The agent changed the document since it was opened or saved: unsaved edits then are
    /// not only the person's.
    agent_changed_since_save: bool,
    /// The home screen and the documents opened lately (see home.rs).
    home: home::Home,
    /// The view is to be kept as a document's picture for the home screen.
    thumb: Option<Thumb>,
    /// Documents being added to a project, on a thread (see project_add.rs).
    adding: Option<project_panel::Adding>,
}

/// A picture of the view to take for the home screen, once the view shows the document.
struct Thumb {
    doc: PathBuf,
    /// Frames to draw first, so that the studio light's shading has settled.
    frames: u8,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Option<PathBuf>, profile: Profile, s: Settings, problem: Option<String>) -> Self {
        Self::with_worker(cc, start_worker(&cc.egui_ctx), None, open, profile, s, problem)
    }

    /// The view of a FreeCAD tab (`vibecad --attach`): the FreeCAD that started it gives a
    /// token in VIBECAD_TOKEN and reads one line of JSON from stdout, the address to connect
    /// to: {"addr"}. It gets this view's frames there and sends back its tab's input.
    pub fn attached(cc: &eframe::CreationContext<'_>, profile: Profile, s: Settings) -> anyhow::Result<Self> {
        use std::io::Write as _;
        let token = std::env::var("VIBECAD_TOKEN").ok().filter(|t| t.len() >= 16);
        let token = token.ok_or_else(|| anyhow::anyhow!("--attach needs the token of the FreeCAD that starts it in VIBECAD_TOKEN"))?;
        let ctx = cc.egui_ctx.clone();
        let (worker, addr) = Worker::attach(token, move || ctx.request_repaint())?;
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", json!({ "addr": addr.to_string() }))?;
        out.flush()?;
        let tab = attached::Tab::new(worker.frames());
        Ok(Self::with_worker(cc, worker, Some(tab), None, profile, s, None))
    }

    fn with_worker(
        cc: &eframe::CreationContext<'_>,
        worker: Worker,
        attached: Option<attached::Tab>,
        open: Option<PathBuf>,
        profile: Profile,
        s: Settings,
        problem: Option<String>,
    ) -> Self {
        let rs = cc.wgpu_render_state.as_ref().expect("VibeCAD needs the wgpu renderer");
        let ctx = cc.egui_ctx.clone();
        let in_freecad = attached.is_some();
        // The self-test and a FreeCAD tab keep no list; the home screen greets a window started
        // without a document.
        let selftest = SelfTest::from_env().is_some();
        let (recent, recent_problem) = if selftest || in_freecad { (Recent::off(), None) } else { Recent::load() };
        let home = home::Home::new(&ctx, open.is_none() && !selftest && !in_freecad, recent);
        let problem = problem.or(recent_problem);
        App {
            worker,
            attached,
            ctx,
            freecad: None,
            worker_error: None,
            renderer: Renderer::new(rs),
            camera: Camera { ortho: s.ortho, ..Camera::default() },
            pending: HashMap::new(),
            doc_label: None,
            doc_path: None,
            tree: Tree::default(),
            scene: None,
            selection: None,
            reveal: None,
            active: None,
            props: None,
            edits: HashMap::new(),
            error: problem,
            info: None,
            show_edges: s.show_edges,
            edge_width: s.edge_width,
            palette: s.palette,
            studio_light: s.studio_light,
            blueprint: s.blueprint,
            show_log: s.show_log,
            show_grid: s.show_grid,
            navigation: s.navigation,
            open_on_ready: open,
            modified: false,
            tab: s.tab,
            view_rect: None,
            loading: None,
            opened_at: None,
            opening: None,
            last_load: None,
            bridge: if SelfTest::from_env().is_some() {
                Err("off in the self-test".into()) // it would take the user's window's agent.json
            } else if in_freecad {
                Err("off in a FreeCAD tab: the agent works through FreeCAD's own bridge".into())
            } else {
                let c = cc.egui_ctx.clone();
                Bridge::start(move || c.request_repaint()).map_err(|e| format!("agent bridge: {e:#}"))
            },
            selftest: SelfTest::from_env(),
            agent_jobs: HashMap::new(),
            feed: Vec::new(),
            show_feed: s.tab == Tab::Agentic,
            agent_paused: false,
            agent_note: String::new(),
            note_sent: None,
            started: Instant::now(),
            profile,
            window_size: s.window_size,
            maximized: s.maximized,
            ground: None,
            rollback: None,
            command: None,
            plane_outlines: Vec::new(),
            gizmos: handles::Gizmos::default(),
            validation: validation::Validation::new(s.show_check),
            sketch: None,
            scans: scans::Scans::new(s.scan_display),
            file_watch: {
                let c = cc.egui_ctx.clone();
                file_watch::FileWatch::start(move || c.request_repaint())
            },
            project: None,
            show_project: s.show_project,
            agent_changed_since_save: false,
            home,
            thumb: None,
            adding: None,
            update: if SelfTest::from_env().is_some() || in_freecad {
                update::Check::default()
            } else {
                let c = cc.egui_ctx.clone();
                update::Check::start(move || c.request_repaint())
            },
        }
    }

    fn request(&mut self, cmd: &str, args: Value, kind: Pending) -> Option<u64> {
        if self.worker_error.is_some() {
            self.error = Some("FreeCAD is not running: File → Restart FreeCAD".into());
            return None;
        }
        let id = self.worker.send(cmd, args);
        if matches!(kind, Pending::Open(_)) {
            // The opening's progress shows in the view.
            self.home.shown = false;
        }
        if let Pending::Open(path) | Pending::Reload(path) = &kind {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            self.opening = Some(Opening { id, name, again: matches!(kind, Pending::Reload(_)), started: Instant::now(), done: 0, total: 0 });
        }
        if let Pending::Scene { fit } = kind {
            // A newer scene replaces the one streaming; the worker ends that one early, and
            // whatever of it still arrives is ignored.
            self.loading = Some(Loading {
                id,
                fit,
                started: Instant::now(),
                progress: None,
                counting_since: None,
                held: None,
                boxes_ms: None,
                first_meshes_ms: None,
                batches: 0,
                fitted: None,
            });
        }
        self.pending.insert(id, kind);
        Some(id)
    }

    /// True when there is nothing unsaved, or the user agrees to lose it.
    fn may_discard(&self) -> bool {
        !self.modified
            || rfd::MessageDialog::new()
                .set_title("VibeCAD")
                .set_description("The document has unsaved changes. Discard them?")
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_level(rfd::MessageLevel::Warning)
                .show()
                == rfd::MessageDialogResult::Yes
    }

    /// A fresh FreeCAD process, reopening the document from its file.
    fn restart(&mut self) {
        if !self.may_discard() {
            return;
        }
        // The new FreeCAD numbers its replies from 1 again: no call may wait for an old one.
        let ctx = self.ctx.clone();
        for (_, job) in std::mem::take(&mut self.agent_jobs) {
            self.finish_agent(&ctx, job, Err(&"FreeCAD was restarted".to_string()));
        }
        self.project_restarted();
        self.worker = start_worker(&self.ctx);
        self.freecad = None;
        self.worker_error = None;
        self.pending.clear();
        self.loading = None;
        self.validation.clear();
        self.open_on_ready = self.doc_path.clone();
        self.modified = false;
        self.error = None;
    }

    /// FreeCAD works on something of the open document's. The home screen's history pictures
    /// (`Pending::Versions`) read other files and leave the document alone, so they do not count.
    fn busy(&self) -> bool {
        self.pending.values().any(|p| !matches!(p, Pending::Versions(_)))
    }

    // ---- actions ---------------------------------------------------------------------

    fn open(&mut self, path: PathBuf) -> Option<u64> {
        self.opened_at = Some(Instant::now());
        let arg = json!({ "path": path.to_string_lossy() });
        self.request("open", arg, Pending::Open(path))
    }

    /// Read the document's file again when another program wrote it, unless that would lose
    /// edits made here and the person keeps them. It waits for whatever the window is
    /// writing or reading to finish: its own save, an open, an edit, an agent's call.
    fn reload_if_changed_on_disk(&mut self) {
        let writing = self.pending.values().any(|p| {
            matches!(p, Pending::Open(_) | Pending::Reload(_) | Pending::Save(_) | Pending::Edit | Pending::Create | Pending::SketchEdit(_) | Pending::ScanMask { .. })
        });
        if writing || !self.agent_jobs.is_empty() || !self.file_watch.take_change() {
            return;
        }
        let Some(path) = self.doc_path.clone() else { return };
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        if self.modified {
            let reload = rfd::MessageDialog::new()
                .set_title("VibeCAD")
                .set_description(format!(
                    "{name} was changed by another program. Load it again and lose the edits not saved here?"
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_level(rfd::MessageLevel::Warning)
                .show()
                == rfd::MessageDialogResult::Yes;
            if !reload {
                self.info = Some(format!("{name} changed on disk; saving here replaces that version"));
                return;
            }
        }
        self.info = Some(format!("{name} changed on disk: loading it again"));
        self.opened_at = Some(Instant::now());
        let arg = json!({ "path": path.to_string_lossy(), "reload": true });
        self.request("open", arg, Pending::Reload(path));
    }

    fn open_dialog(&mut self) {
        if !self.may_discard() {
            return;
        }
        if let Some(p) = rfd::FileDialog::new()
            .add_filter("FreeCAD document or VibeCAD project", &["FCStd", "fcstd", "FCSTD", "vibecad"])
            .pick_file()
        {
            self.open_path(p);
        }
    }

    fn save(&mut self, choose: bool) {
        if self.doc_label.is_none() {
            return;
        }
        if !choose && let Some(v) = self.viewing_version() {
            self.error = Some(format!("this is version {v}, read-only: Save as keeps a copy of it"));
            return;
        }
        if !choose && self.doc_path.as_deref().is_some_and(project_panel::in_version_copy) {
            self.error = Some("this is an older version's copy, read-only: Save as keeps a copy of it".into());
            return;
        }
        let path = match (&self.doc_path, choose) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new()
                .add_filter("FreeCAD document", &["FCStd"])
                .set_file_name(format!("{}.FCStd", self.doc_label.as_deref().unwrap_or("model")))
                .save_file()
                .map(|p| with_default_extension(p, "FCStd")),
        };
        match path {
            Some(p) if project_panel::in_version_copy(&p) => self.error = Some("older versions' copies are not written to: save somewhere else".into()),
            Some(p) => {
                self.save_to(p);
            }
            None => {}
        }
    }

    fn save_to(&mut self, path: PathBuf) -> Option<u64> {
        self.request("save_as", json!({ "path": path.to_string_lossy() }), Pending::Save(path))
    }

    fn export_dialog(&mut self) {
        if self.doc_label.is_none() {
            return;
        }
        let stem = self.doc_label.clone().unwrap_or_else(|| "model".into());
        if let Some(p) = rfd::FileDialog::new()
            .add_filter("STEP", &["step", "stp"])
            .add_filter("STL mesh", &["stl"])
            .add_filter("3MF", &["3mf"])
            .add_filter("OBJ", &["obj"])
            .set_file_name(format!("{stem}.step"))
            .save_file()
            .map(|p| with_default_extension(p, "step"))
        {
            self.request("export", json!({ "path": p.to_string_lossy() }), Pending::Export);
        }
    }

    /// After anything that may change the model: reload tree, shapes and the open property list.
    /// The properties are asked for once the tree is back (see `on_tree`): the change may have
    /// removed the selected object (an undo of the feature just made), and asking about it
    /// before the tree drops it from the selection would be an error.
    fn refresh(&mut self) {
        self.gizmos.clear();
        self.validation.dirty = true;
        self.request("tree", json!({}), Pending::Tree);
        self.request("scene", json!({}), Pending::Scene { fit: false });
    }

    fn undo(&mut self, redo: bool) -> Option<u64> {
        if self.doc_label.is_some() { self.request(if redo { "redo" } else { "undo" }, json!({}), Pending::Edit) } else { None }
    }

    fn select(&mut self, sel: Option<Selection>) {
        let changed_obj = self.selection.as_ref().map(|s| &s.obj) != sel.as_ref().map(|s| &s.obj);
        self.selection = sel;
        if changed_obj {
            self.reveal = self.selection.as_ref().map(|s| s.obj.clone());
            self.props = None;
            self.edits.clear();
            if let Some(s) = &self.selection {
                let obj = s.obj.clone();
                self.request("props", json!({ "obj": obj }), Pending::Props);
            }
        }
    }

    // ---- modelling ---------------------------------------------------------------------

    /// What `obj` (and its face `sub`) reads as in a command's dialog.
    fn pick_of(&self, obj: &str, sub: Option<&str>) -> Pick {
        let node = self.tree.nodes.get(obj);
        let label = node.map_or(obj, |n| n.label.as_str());
        Pick {
            obj: obj.to_string(),
            sub: sub.map(str::to_string),
            text: match sub {
                Some(s) => format!("{label}.{s}"),
                None => label.to_string(),
            },
            whole: node.is_some_and(|n| n.kind == "PartDesign::Plane" || n.kind == SKETCH),
            sketch: node.is_some_and(|n| n.kind == SKETCH),
        }
    }

    fn start_command(&mut self, op: Op) {
        let selection = self.selection.as_ref().map(|s| self.pick_of(&s.obj, s.sub.as_deref()));
        // The selected part's size, else the scene's: a copy moves by about its width.
        let scene = self.scene.as_ref();
        let bbox = self
            .selection
            .as_ref()
            .and_then(|s| scene?.data.instances.get(*scene?.by_obj.get(&s.obj)? as usize - 1)?.bbox)
            .or_else(|| scene?.data.bbox);
        let size = bbox.map(|(lo, hi)| (hi - lo).to_array());
        self.command = Some(Command::new(op, selection, size));
        if self.command.as_ref().is_some_and(Command::starts_now) {
            self.run_command();
        }
    }

    fn run_command(&mut self) {
        let Some(c) = &self.command else { return };
        let context = self.selection.as_ref().map(|s| s.obj.as_str());
        match c.request(context).map_err(|e| format!("{}: {e}", c.op.title())) {
            Ok((cmd, args)) => {
                self.request(cmd, args, Pending::Create);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn delete_selected(&mut self) {
        if let Some(sel) = self.selection.clone() {
            self.request("delete", json!({ "obj": sel.obj }), Pending::Edit);
            self.select(None);
        }
    }

    /// A click in the view or the tree: it fills the open command's field, or selects.
    fn picked(&mut self, sel: Option<Selection>) {
        if self.command.is_none() {
            self.select(sel);
            return;
        }
        // While a command is open, a click on empty space changes nothing.
        let Some(s) = sel else { return };
        let pick = self.pick_of(&s.obj, s.sub.as_deref());
        if let Some(c) = self.command.as_mut() {
            c.take(pick);
        }
        self.select(Some(s));
        if self.command.as_ref().is_some_and(Command::starts_now) && !self.pending.values().any(|p| matches!(p, Pending::Create)) {
            self.run_command();
        }
    }

    /// The construction plane drawn under a point of the view, if any.
    fn plane_at(&self, pos: egui::Pos2) -> Option<Selection> {
        self.plane_outlines
            .iter()
            .rev()
            .find(|(_, outline)| ui_chrome::inside_convex(pos, outline))
            .map(|(name, _)| Selection { obj: name.clone(), sub: None, face_id: 0 })
    }

    /// Construction planes over the view, translucent; lit when selected or used by the command.
    fn paint_planes(&mut self, painter: &egui::Painter, rect: egui::Rect, view_proj: glam::Mat4) {
        let project = |p: Vec3| -> Option<egui::Pos2> {
            let c = view_proj * p.extend(1.0);
            (c.w > 1e-6).then(|| {
                let n = c.truncate() / c.w;
                egui::pos2(rect.left() + (n.x * 0.5 + 0.5) * rect.width(), rect.top() + (0.5 - n.y * 0.5) * rect.height())
            })
        };
        let lit = |name: &str| {
            self.selection.as_ref().is_some_and(|s| s.obj == name) || self.command.as_ref().and_then(Command::referenced) == Some(name)
        };
        let mut outlines = Vec::new();
        for (name, node) in &self.tree.nodes {
            let Some(corners) = node.plane else { continue };
            let Some(outline) = corners.iter().map(|&c| project(c)).collect::<Option<Vec<_>>>() else { continue };
            modelling::paint_plane(painter, &outline, lit(name));
            outlines.push((name.clone(), outline));
        }
        self.plane_outlines = outlines;
    }

    fn set_prop(&mut self, obj: &str, prop: &str, value: Value) -> Option<u64> {
        self.request("set_prop", json!({ "obj": obj, "prop": prop, "value": value }), Pending::Edit)
    }

    /// Select what is under a pixel of the 3D view (or clear the selection on empty space).
    fn pick_at(&mut self, px: u32, py: u32) -> Option<String> {
        let picked = self.face_at(px, py);
        let text = picked.as_ref().map(|(_, t)| t.clone());
        self.info = text.as_ref().map(|t| format!("picked {t}"));
        self.select(picked.map(|(sel, _)| sel));
        text
    }

    /// The face under a pixel of the 3D view, and how it reads ("Pad.Face6").
    fn face_at(&mut self, px: u32, py: u32) -> Option<(Selection, String)> {
        let id = self.renderer.pick(px, py);
        self.scene.as_ref().and_then(|s| {
            let f = s.data.faces.get((id as usize).checked_sub(1)?)?;
            let inst = &s.data.instances[f.instance as usize];
            let sub = format!("Face{}", f.face + 1);
            Some((Selection { obj: inst.obj.clone(), sub: Some(sub.clone()), face_id: id }, format!("{}.{sub}", inst.label)))
        })
    }

    fn fit(&mut self) {
        if let Some((lo, hi)) = self.model_box() {
            self.camera.fit(lo, hi);
        }
    }

    /// What the view shows: the scene's shapes and the scans, in document coordinates.
    fn model_box(&self) -> Option<(Vec3, Vec3)> {
        let shapes = self.scene.as_ref().and_then(|s| s.data.bbox);
        match (shapes, self.scans_box()) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        }
    }

    /// The camera, to tell whether the user moved it.
    fn camera_state(&self) -> [f32; 8] {
        let c = &self.camera;
        [c.target.x, c.target.y, c.target.z, c.distance, c.yaw, c.pitch, c.ortho as u8 as f32, c.aspect]
    }

    // ---- worker replies ----------------------------------------------------------------

    fn handle_events(&mut self, ctx: &egui::Context) {
        loop {
            let ev = match self.attached.as_mut() {
                Some(tab) => tab.next_event(&self.worker.events),
                None => self.worker.events.try_recv().ok(),
            };
            let Some(ev) = ev else { break };
            // New content changes the size of the floating panels; they settle one frame later.
            ctx.request_repaint();
            match ev {
                Event::Ready { freecad } => {
                    self.freecad = Some(freecad);
                    if self.attached.is_some() {
                        self.opened_at = Some(Instant::now());
                        self.request("attach", json!({}), Pending::Attach);
                    } else if let Some(p) = self.open_on_ready.take() {
                        self.open_path(p);
                    }
                }
                // FreeCAD changed its document: show it as it is now.
                Event::Notice(n) if n == "changed" => {
                    if self.doc_label.is_some() {
                        self.refresh();
                    }
                }
                Event::Notice(_) => {}
                // A FreeCAD tab's input goes to egui before the pass (`attached::Tab::pull`).
                Event::Input(_) => {}
                Event::Died(e) if self.attached.is_some() => {
                    // The FreeCAD this view belongs to went away, or closed the tab. Nothing is
                    // left to show, and a window that may never be painted again cannot be
                    // trusted to close itself.
                    eprintln!("vibecad --attach: {e}");
                    std::process::exit(0);
                }
                Event::Died(e) => {
                    let why = format!("FreeCAD stopped: {e}");
                    for (_, job) in std::mem::take(&mut self.agent_jobs) {
                        self.finish_agent(ctx, job, Err(&why));
                    }
                    self.worker_error = Some(e);
                    self.pending.clear();
                    self.loading = None;
                }
                Event::Stream { id, part } => self.on_stream(id, part),
                Event::Reply(r) => {
                    if let Some(mut job) = self.agent_jobs.remove(&r.id) {
                        if let (Some((cmd, mut args)), Ok(Body::Json(v))) = (job.then.take(), &r.result) {
                            // The version is read: now the comparison the agent asked for.
                            args["before"] = v["state"].clone();
                            self.pending.remove(&r.id);
                            match self.request(&cmd, args, Pending::AgentQuery) {
                                Some(id) => {
                                    self.agent_jobs.insert(id, job);
                                }
                                None => self.finish_agent(ctx, job, Err(&"FreeCAD is not running in the window".to_string())),
                            }
                            continue;
                        }
                        match &r.result {
                            Ok(Body::Json(v)) => self.finish_agent(ctx, job, Ok(v)),
                            Err(e) => self.finish_agent(ctx, job, Err(e)),
                        }
                    }
                    let Some(kind) = self.pending.remove(&r.id) else { continue };
                    match r.result {
                        Err(_) if matches!(kind, Pending::Edges(..) | Pending::Face(_) | Pending::Preview(..)) => self.on_geometry_error(&kind),
                        // A picture that could not be made says so on its card, not in the banner.
                        Err(e) if matches!(kind, Pending::Versions(_)) => {
                            if let Pending::Versions(job) = kind {
                                self.on_versions(r.id, job, Err(e));
                            }
                        }
                        Err(e) => {
                            if matches!(kind, Pending::Save(_)) {
                                // A failed save may have written part of a file.
                                self.file_watch.watch(self.doc_path.as_deref());
                            }
                            if let Pending::ScanMask { obj, file } = &kind {
                                self.scan_mask_done(obj, file.as_deref());
                            }
                            if matches!(kind, Pending::Validate) {
                                self.validation.failed(r.id, &e);
                            }
                            if matches!(kind, Pending::LoadVersion(_) | Pending::Compare(_)) {
                                self.compare_failed(r.id);
                            }
                            if matches!(kind, Pending::Open(_)) {
                                self.project_open_failed();
                            }
                            if matches!(kind, Pending::Open(_) | Pending::New) {
                                if self.doc_label.is_none() && self.attached.is_none() {
                                    self.home.show();
                                }
                            }
                            // A drag the solver will not follow is shown by the sketch staying put.
                            if !matches!(kind, Pending::SketchPreview) {
                                self.error = Some(e);
                            }
                            if self.loading.as_ref().is_some_and(|l| l.id == r.id) {
                                self.loading = None;
                            }
                            // A failed edit may still have touched the model.
                            if matches!(kind, Pending::Edit | Pending::Create | Pending::SketchEdit(_) | Pending::ScanMask { .. }) {
                                self.refresh();
                            }
                            if matches!(kind, Pending::SketchEdit(_) | Pending::SketchData | Pending::SketchPreview) {
                                self.on_sketch_error(&kind);
                            }
                        }
                        Ok(body) => self.on_reply(ctx, r.id, kind, body),
                    }
                }
            }
        }
    }

    fn on_reply(&mut self, ctx: &egui::Context, id: u64, kind: Pending, body: Body) {
        let Body::Json(v) = body;
        {
            match kind {
                kind @ (Pending::Open(_) | Pending::Reload(_) | Pending::Attach | Pending::New) => {
                    self.sketch = None;
                    self.validation.clear();
                    self.doc_label = v["label"].as_str().map(str::to_string);
                    // A reload keeps the view where the person left it.
                    let fit = !matches!(kind, Pending::Reload(_));
                    let opened = matches!(kind, Pending::Open(_));
                    self.doc_path = match kind {
                        Pending::Open(path) | Pending::Reload(path) => Some(path),
                        _ => v["path"].as_str().map(PathBuf::from),
                    };
                    // A FreeCAD tab shows FreeCAD's own document, which needs no watching.
                    let watched = if self.attached.is_some() { None } else { self.doc_path.as_deref() };
                    self.file_watch.watch(watched);
                    self.selection = None;
                    self.active = None;
                    self.props = None;
                    self.scene = None;
                    self.modified = false;
                    self.agent_changed_since_save = false;
                    self.clear_points();
                    self.error = None;
                    match self.doc_path.clone() {
                        Some(path) if opened && self.attached.is_none() => {
                            self.project_follow(&path);
                            self.remember_document(&path);
                            // A picture for the home screen, unless one newer than the file is kept.
                            if self.wants_thumbnail(&path) && recent::thumbnail_stale(&path) {
                                self.thumb = Some(Thumb { doc: path, frames: 5 });
                            }
                        }
                        _ => self.show_title(),
                    }
                    // Opened or new, by the person or the agent: the document takes the window.
                    if fit {
                        self.home.shown = false;
                    }
                    self.request("tree", json!({}), Pending::Tree);
                    self.request("scene", json!({}), Pending::Scene { fit });
                }
                Pending::Tree => self.on_tree(&v),
                Pending::Props => {
                    if self.selection.as_ref().is_some_and(|s| Some(s.obj.as_str()) == v["obj"].as_str()) {
                        self.edits.clear();
                        self.props = Some(v);
                    }
                }
                Pending::Edit => {
                    if let Some(broken) = v["broken"].as_array().filter(|b| !b.is_empty()) {
                        let names: Vec<&str> = broken.iter().filter_map(Value::as_str).collect();
                        self.error = Some(format!("recompute left these objects invalid: {}", names.join(", ")));
                    }
                    // A script that only measured changed nothing: nothing to save or reload,
                    // but the property panel may hold a typed value to put back.
                    if v["document_changed"].as_bool() != Some(false) {
                        self.modified = true;
                        self.refresh();
                        self.sketch_resync();
                    } else if let Some(obj) = self.selection.as_ref().map(|s| s.obj.clone()) {
                        self.request("props", json!({ "obj": obj }), Pending::Props);
                    }
                }
                Pending::Edges(_, g) => self.on_edges(g, &v),
                Pending::Face(g) => self.on_face(g, &v),
                Pending::Preview(g, args) => self.on_preview(g, args, Some(&v)),
                Pending::Create => {
                    // The command did its step: close its dialog and select what it made.
                    self.command = None;
                    self.modified = true;
                    if let Some(made) = v["created"].as_str() {
                        // Its properties are asked for with the tree `refresh` asks for.
                        self.selection = Some(Selection { obj: made.to_string(), sub: None, face_id: 0 });
                        self.props = None;
                        self.edits.clear();
                    }
                    if let Some(broken) = v["broken"].as_array().filter(|b| !b.is_empty()) {
                        let names: Vec<&str> = broken.iter().filter_map(Value::as_str).collect();
                        self.error = Some(format!("recompute left these objects invalid: {}", names.join(", ")));
                    }
                    self.refresh();
                    // A new sketch opens for drawing, as in Fusion.
                    if let (Some(made), Some(sk)) = (v["created"].as_str(), v.get("sketch")) {
                        self.edit_sketch(made, Some(sk));
                    }
                }
                Pending::Save(path) => {
                    // Its own save is not another program's change.
                    self.file_watch.watch(Some(&path));
                    self.doc_path = Some(path.clone());
                    self.modified = false;
                    self.agent_changed_since_save = false;
                    let restored = v["gui_entries_restored"].as_array().map_or(0, Vec::len);
                    self.info = Some(format!(
                        "saved {}{}",
                        v["path"].as_str().unwrap_or(""),
                        if restored > 0 { " (colours kept)" } else { "" }
                    ));
                    self.commit_saved(&path, &v["steps"]);
                    self.remember_document(&path);
                    if self.wants_thumbnail(&path) {
                        self.thumb = Some(Thumb { doc: path, frames: 1 });
                    }
                }
                Pending::Export => {
                    self.info = Some(format!("exported {} objects to {}", v["objects"], v["path"].as_str().unwrap_or("")));
                }
                Pending::Scene { .. } => self.on_scene_done(id, &v),
                Pending::AgentQuery => {}
                Pending::LoadVersion(label) => self.on_version_loaded(id, label, &v),
                Pending::Compare(label) => self.on_compared(id, label, v),
                Pending::Versions(job) => self.on_versions(id, job, Ok(v)),
                Pending::Validate => self.on_validated(id, &v),
                Pending::SketchData => self.on_sketch_data(&v),
                Pending::SketchEdit(adds) => self.on_sketch_edit(adds, &v),
                Pending::SketchPreview => self.on_sketch_preview(Some(&v)),
                Pending::ScanMask { obj, file } => {
                    self.scan_mask_done(&obj, file.as_deref());
                    self.on_reply(ctx, id, Pending::Edit, Body::Json(v));
                }
            }
        }
    }

    fn on_tree(&mut self, v: &Value) {
        let mut t = Tree {
            roots: v["roots"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
            undo: v["undo"].as_u64().unwrap_or(0),
            redo: v["redo"].as_u64().unwrap_or(0),
            ..Default::default()
        };
        for n in v["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let name = n["name"].as_str().unwrap_or("").to_string();
            t.nodes.insert(name, Node {
                label: n["label"].as_str().unwrap_or("").to_string(),
                kind: n["type"].as_str().unwrap_or("").to_string(),
                children: n["children"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                visible: n["visible"].as_bool().unwrap_or(true),
                error: n["error"].as_bool().unwrap_or(false),
                plane: n["plane"].as_array().and_then(|c| {
                    let p: Vec<Vec3> = c.iter().filter_map(|q| Some(Vec3::new(q[0].as_f64()? as f32, q[1].as_f64()? as f32, q[2].as_f64()? as f32))).collect();
                    p.try_into().ok()
                }),
                tip: n["tip"].as_str().map(String::from),
                scan: scans::ScanRef::parse(&n["scan"]),
            });
        }
        t.build_history();
        if self.active.as_ref().is_some_and(|a| !t.nodes.get(a).is_some_and(|n| is_component(&n.kind))) {
            self.active = None;
        }
        if self.selection.as_ref().is_some_and(|s| !t.nodes.contains_key(&s.obj)) {
            self.selection = None;
            self.props = None;
        } else if let Some(obj) = self.selection.as_ref().map(|s| s.obj.clone()) {
            self.request("props", json!({ "obj": obj }), Pending::Props);
        }
        self.tree = t;
        self.sync_scans();
    }

    /// A frame of the scene stream being received; frames of a replaced stream are dropped.
    fn on_stream(&mut self, id: u64, part: Result<Part, String>) {
        if let Ok(Part::Opening { done, total }) = part {
            if let Some(o) = self.opening.as_mut().filter(|o| o.id == id) {
                (o.done, o.total) = (done, total);
            }
            return;
        }
        let Some(l) = self.loading.as_mut().filter(|l| l.id == id) else { return };
        let since = l.started.elapsed().as_secs_f64() * 1e3;
        match part {
            Err(e) => self.error = Some(e),
            Ok(Part::Boxes(boxes)) => {
                l.boxes_ms = Some(since);
                // Opening shows the boxes at once; a refresh keeps the old scene until meshes come.
                if l.fit || self.scene.is_none() {
                    self.show_layout(*boxes);
                } else {
                    l.held = Some(boxes);
                }
            }
            Ok(Part::Progress(p)) => self.note_progress(p),
            Ok(Part::Opening { .. }) => {}
            Ok(Part::Meshes(batch, p)) => {
                if l.first_meshes_ms.is_none() {
                    l.first_meshes_ms = Some(since);
                }
                l.batches += 1;
                if let Some(boxes) = l.held.take() {
                    self.show_layout(*boxes);
                }
                self.note_progress(p);
                let Some(s) = self.scene.as_mut() else { return };
                s.build_ms += batch.decode_ms;
                match s.data.add_meshes(&batch) {
                    Ok(placed) => {
                        if let Err(e) = self.renderer.add_meshes(&s.data, &batch, &placed) {
                            self.error = Some(e);
                        }
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
                self.find_selected_face();
            }
        }
    }

    fn note_progress(&mut self, p: Progress) {
        if let Some(l) = self.loading.as_mut() {
            if l.counting_since.is_none() {
                l.counting_since = Some((Instant::now(), p.done_faces));
            }
            l.progress = Some(p);
        }
    }

    /// Show a new scene as boxes: every instance in its place, before any mesh.
    fn show_layout(&mut self, data: SceneData) {
        if let Err(e) = self.renderer.set_layout(&data) {
            self.error = Some(e);
        }
        let by_obj = data.instances.iter().enumerate().map(|(i, inst)| (inst.obj.clone(), i as u32 + 1)).collect();
        self.scene = Some(SceneIndex { data, by_obj, build_ms: 0.0 });
        // Face ids are given out as meshes arrive; find the picked face again by name then.
        if let Some(sel) = self.selection.as_mut() {
            sel.face_id = 0;
        }
        if let Some(l) = self.loading.as_mut()
            && l.fit
        {
            // Another document: its own extent, not the last one's.
            self.ground = None;
            if let Some((lo, hi)) = self.scene.as_ref().and_then(|s| s.data.bbox) {
                self.camera.fit(lo, hi);
            }
            let state = self.camera_state();
            if let Some(l) = self.loading.as_mut() {
                l.fitted = Some(state);
            }
        }
    }

    /// The selected face's id, once its mesh is here (ids are numbered in arrival order).
    fn find_selected_face(&mut self) {
        let (Some(sel), Some(s)) = (self.selection.as_mut(), self.scene.as_ref()) else { return };
        if sel.face_id != 0 {
            return;
        }
        let Some(face) = sel.sub.as_deref().and_then(|t| t.strip_prefix("Face")?.parse::<u32>().ok()?.checked_sub(1)) else { return };
        let Some(&inst) = s.by_obj.get(&sel.obj) else { return };
        if let Some(base) = s.data.instances[inst as usize - 1].face_base {
            sel.face_id = base + face + 1;
        }
    }

    /// The scene stream ended: the worker's final reply.
    fn on_scene_done(&mut self, id: u64, v: &Value) {
        let Some(mut l) = self.loading.take_if(|l| l.id == id) else { return };
        if v["cancelled"].as_bool() == Some(true) {
            return; // a newer scene is on its way
        }
        if let Some(boxes) = l.held.take() {
            self.show_layout(*boxes); // a scene without meshes
        }
        let failed: Vec<u32> = v["failed_meshes"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as u32).collect()).unwrap_or_default();
        if let Some(s) = self.scene.as_mut()
            && !failed.is_empty()
        {
            let dropped = s.data.drop_meshes(&failed);
            self.renderer.drop_boxes(&dropped);
        }
        let skipped: Vec<String> = v["skipped"]
            .as_array()
            .map(|a| a.iter().map(|x| format!("{}: {}", x["obj"].as_str().unwrap_or("?"), x["error"].as_str().unwrap_or(""))).collect())
            .unwrap_or_default();
        if !skipped.is_empty() {
            self.error = Some(format!("not drawn: {}", skipped.join("; ")));
        }
        // Fitted to the boxes while loading: fit to the exact bounds now, if the view was left alone.
        if l.fitted.is_some_and(|f| f == self.camera_state()) {
            self.fit();
            // Scans still being read are fitted to as they come, while the view is left alone.
            self.scans.auto_fit = Some(self.camera_state());
        }
        // Times count from the scene request; the open before it took `scene_after_open_ms`.
        let after_open = self.opened_at.filter(|_| l.fit).map(|t| l.started.duration_since(t).as_secs_f64() * 1e3);
        self.last_load = Some(json!({
            "scene_after_open_ms": after_open,
            "boxes_ms": l.boxes_ms,
            "first_meshes_ms": l.first_meshes_ms,
            "done_ms": l.started.elapsed().as_secs_f64() * 1e3,
            "batches": l.batches,
            "worker": v["stats"],
        }));
    }

    // ---- UI ----------------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let cmd = Modifiers::COMMAND;
        let sc = |m, k| KeyboardShortcut::new(m, k);
        let fire = |s: KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(&s));
        if fire(sc(cmd, egui::Key::O)) {
            self.open_dialog();
        }
        if fire(sc(cmd, egui::Key::N)) {
            self.new_document();
        }
        if fire(sc(cmd | Modifiers::SHIFT, egui::Key::S)) {
            self.save(true);
        } else if fire(sc(cmd, egui::Key::S)) {
            self.save(false);
        }
        if fire(sc(cmd | Modifiers::SHIFT, egui::Key::Z)) || fire(sc(cmd, egui::Key::Y)) {
            self.undo(true);
        } else if fire(sc(cmd, egui::Key::Z)) {
            self.undo(false);
        }
        if fire(sc(cmd, egui::Key::E)) {
            self.export_dialog();
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let pressed = |k| ctx.input(|i| i.key_pressed(k) && i.modifiers.is_none());
        if self.home.shown {
            // The view's keys do nothing on the home screen; Esc goes back to the document.
            if pressed(egui::Key::Escape) && self.doc_label.is_some() {
                self.home.shown = false;
            }
            return;
        }
        if pressed(egui::Key::F) {
            self.fit();
        }
        for (k, v) in [(egui::Key::Num0, View::Iso), (egui::Key::Num1, View::Front), (egui::Key::Num2, View::Top), (egui::Key::Num3, View::Right)] {
            if pressed(k) {
                self.camera.set_view(v);
            }
        }
        if pressed(egui::Key::O) {
            self.camera.ortho = !self.camera.ortho;
        }
        if self.sketch.is_some() {
            if pressed(egui::Key::Escape) {
                self.sketch_escape();
            }
            if pressed(egui::Key::Delete) {
                self.sketch_delete();
            }
            if pressed(egui::Key::X) {
                self.sketch_construction();
            }
            for (k, t) in [(egui::Key::L, Tool::Line), (egui::Key::R, Tool::Rectangle), (egui::Key::C, Tool::Circle), (egui::Key::A, Tool::Arc), (egui::Key::P, Tool::Point)] {
                if pressed(k) {
                    self.set_sketch_tool(Some(t));
                }
            }
            if pressed(egui::Key::D) {
                self.set_constrain_tool(Some(Constrain::Dimension));
            }
            return;
        }
        if self.point_keys(pressed(egui::Key::Escape), pressed(egui::Key::Delete) && self.command.is_none()) {
            return;
        }
        if pressed(egui::Key::Escape) {
            // Esc closes an open command's dialog first, then clears the selection.
            if self.command.take().is_none() {
                self.select(None);
            }
        }
        if pressed(egui::Key::Delete) && self.command.is_none() {
            self.delete_selected();
        }
    }

    fn ribbon(&mut self, ui: &mut egui::Ui) {
        let state = RibbonState {
            home: self.home.shown,
            has_doc: self.doc_label.is_some(),
            project: self.project.is_some().then_some(self.show_project),
            has_selection: self.selection.is_some(),
            command: self.command.as_ref().map(|c| c.op),
            can_open: self.freecad.is_some() && self.worker_error.is_none(),
            undo: self.tree.undo,
            redo: self.tree.redo,
            ortho: self.camera.ortho,
            edges: self.show_edges,
            log: self.show_log,
            grid: self.show_grid,
            palette: self.palette,
            studio: self.studio_light,
            blueprint: self.blueprint,
            edge_width: self.edge_width,
            feed: self.show_feed,
            paused: self.agent_paused,
            agent: self.bridge.as_ref().map(|b| b.port).map_err(Clone::clone),
            agent_calls: self.feed.len(),
            agent_running: !self.agent_jobs.is_empty(),
            navigation: self.navigation,
            validation: self.validation.show,
            scan: ScanRibbon {
                scans: !self.scans.slots.is_empty(),
                tool: self.scans.tool,
                selected: self.points_selected(),
                deleted: self.points_deleted(),
                display: self.scans.display,
            },
            sketch: self.sketch.as_ref().map(|m| SketchRibbon {
                label: m.data.as_ref().map_or_else(|| m.obj.clone(), |d| d.label.clone()),
                tool: m.drawing.as_ref().map(|d| d.tool),
                constrain: m.constrain,
                picked: m.selected.len(),
                picked_any: m.selected.len() + m.selected_constraints.len(),
            }),
        };
        let tab_before = self.tab;
        let (busy, freecad, dead) = (self.busy(), self.freecad.clone(), self.worker_error.is_some());
        let actions = ui_chrome::ribbon(ui, &mut self.tab, &state, |ui| match (dead, freecad) {
            (true, _) => {
                ui.colored_label(Color32::LIGHT_RED, "FreeCAD stopped");
            }
            (false, None) => {
                ui.spinner();
                ui.label("starting FreeCAD…");
            }
            (false, Some(v)) => {
                if busy {
                    ui.spinner();
                }
                ui.weak(format!("FreeCAD {v}"));
            }
        });
        if self.tab == Tab::Agentic && tab_before != Tab::Agentic {
            self.show_feed = true;
        }
        for a in actions {
            match a {
                // HOME on the home screen goes back from a project's history to the list.
                Action::Home if self.home.shown => self.home.project = None,
                Action::Home => self.home.show(),
                Action::LeaveHome => self.home.shown = false,
                Action::New => self.new_document(),
                Action::Open => self.open_dialog(),
                Action::NewProject => self.new_project_dialog(),
                Action::ToggleProject => self.show_project = !self.show_project,
                Action::Save => self.save(false),
                Action::SaveAs => self.save(true),
                Action::Export => self.export_dialog(),
                Action::ImportScan => self.import_scan_dialog(),
                Action::PointTool => self.toggle_point_tool(),
                Action::DeletePoints => self.delete_points(),
                Action::InvertPoints => self.invert_points(),
                Action::ClearPoints => self.clear_points(),
                Action::RestorePoints => self.restore_points(),
                Action::SavePoints => self.save_points_dialog(),
                Action::ScanDisplay(d) => self.scans.display = d,
                Action::Restart => self.restart(),
                Action::Quit => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Action::Undo => {
                    self.undo(false);
                }
                Action::Redo => {
                    self.undo(true);
                }
                Action::Fit => self.fit(),
                Action::Projection(ortho) => self.camera.ortho = ortho,
                Action::ToggleEdges => self.show_edges = !self.show_edges,
                Action::ToggleLog => self.show_log = !self.show_log,
                Action::ToggleGrid => self.show_grid = !self.show_grid,
                Action::TogglePalette => self.palette = !self.palette,
                Action::ToggleStudio => self.studio_light = !self.studio_light,
                Action::ToggleBlueprint => self.blueprint = !self.blueprint,
                Action::EdgeWidth(w) => self.edge_width = w,
                Action::ToggleFeed => self.show_feed = !self.show_feed,
                Action::TogglePause => self.agent_paused = !self.agent_paused,
                Action::ClearFeed => {
                    // Calls still running are answered by their place in the feed.
                    if self.agent_jobs.is_empty() {
                        self.feed.clear();
                    }
                }
                Action::CopyMcpSetup => {
                    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "vibecad".into());
                    let cmd = format!("claude mcp add vibecad -- \"{exe}\" --mcp");
                    ui.ctx().copy_text(cmd.clone());
                    self.info = Some(format!("copied: {cmd}"));
                }
                Action::Navigation(n) => self.navigation = n,
                Action::Command(op) => self.start_command(op),
                Action::Delete => self.delete_selected(),
                Action::Validate => self.toggle_validation(),
                Action::SketchTool(t) => self.set_sketch_tool(t),
                Action::SketchConstrain(c) => self.set_constrain_tool(c),
                Action::SketchConstruction => self.sketch_construction(),
                Action::SketchDelete => self.sketch_delete(),
                Action::FinishSketch => self.finish_sketch(),
            }
        }
    }

    /// The model tree and the property list, floating translucent over the 3D view.
    fn overlays(&mut self, ctx: &egui::Context) {
        let Some(view) = self.view_rect else { return };
        let title = self.doc_label.clone().unwrap_or_else(|| "No document".into());
        ui_chrome::overlay(ctx, "tree", view, view.left_top() + egui::vec2(10.0, 10.0), egui::Align2::LEFT_TOP, 260.0, view.height() - 20.0, &title, |ui| {
            self.tree_panel(ui)
        });
        // The feed takes the lower part of the right side; a command's dialog or the properties keep the rest.
        let feed_height = (view.height() * 0.55).max(200.0);
        let right_height = if self.show_feed { (view.height() - feed_height - 190.0).max(120.0) } else { view.height() - 200.0 };
        let top = view.right_top() + egui::vec2(-10.0, 150.0);
        if self.sketch.is_some() {
            ui_chrome::overlay(ctx, "sketch", view, top, egui::Align2::RIGHT_TOP, 290.0, right_height, "Sketch", |ui| self.sketch_panel(ui));
            self.sketch_editor(ctx);
        } else if let Some(op) = self.command.as_ref().map(|c| c.op) {
            // A command's dialog stands where the properties do, as in the big CAD tools.
            let mut outcome = Outcome::Open;
            ui_chrome::overlay(ctx, "command", view, top, egui::Align2::RIGHT_TOP, 290.0, right_height, op.title(), |ui| {
                if let Some(c) = self.command.as_mut() {
                    outcome = c.ui(ui);
                }
            });
            match outcome {
                // One step per OK: a second press before the reply would make it twice.
                Outcome::Ok if !self.pending.values().any(|p| matches!(p, Pending::Create)) => self.run_command(),
                Outcome::Cancel => self.command = None,
                Outcome::Ok | Outcome::Open => {}
            }
        } else if self.selection.is_some() {
            ui_chrome::overlay(ctx, "props", view, top, egui::Align2::RIGHT_TOP, 290.0, right_height, "Properties", |ui| {
                self.props_panel(ui)
            });
        }
        if self.show_feed {
            let at = view.right_bottom() + egui::vec2(-10.0, -24.0);
            ui_chrome::overlay(ctx, "feed", view, at, egui::Align2::RIGHT_BOTTOM, 430.0, feed_height, "Agent", |ui| self.feed_panel(ui));
        }
        if self.comparing() {
            let at = view.left_bottom() + egui::vec2(280.0, -24.0);
            let height = (view.height() * 0.6).max(200.0);
            ui_chrome::overlay(ctx, "compare", view, at, egui::Align2::LEFT_BOTTOM, 380.0, height, "Compare", |ui| self.compare_panel(ui));
        }
        if self.validation.show {
            // Beside the tree, along the bottom of the view.
            let at = view.left_bottom() + egui::vec2(280.0, -24.0);
            let height = (view.height() * 0.45).max(160.0);
            ui_chrome::overlay(ctx, "validation", view, at, egui::Align2::LEFT_BOTTOM, 340.0, height, "Check", |ui| self.validation_panel(ui));
        }
    }

    fn tree_panel(&mut self, ui: &mut egui::Ui) {
        let roots = self.tree.roots.clone();
        let mut actions = Vec::new();
        let mut seen = HashSet::new();
        let reveal = self.reveal.take().and_then(|obj| self.tree.row_path(&obj));
        if let Some(path) = &reveal {
            for name in &path[..path.len() - 1] {
                set_fold(ui.ctx(), name, true);
            }
        }
        if !roots.is_empty() {
            ui.horizontal(|ui| {
                if ui.small_button("Collapse all").on_hover_text("Fold every group of the tree").clicked() {
                    for (name, node) in &self.tree.nodes {
                        if !node.children.is_empty() {
                            set_fold(ui.ctx(), name, false);
                        }
                    }
                }
                let hidden = self.tree.hidden_components();
                let show = ui
                    .add_enabled(!hidden.is_empty(), egui::Button::new("Show all components").small())
                    .on_hover_text("Show every hidden component and the groups that hold it; what is hidden inside a component stays hidden")
                    .on_disabled_hover_text("Every component is shown");
                if show.clicked() {
                    actions.push(TreeAction::Show(hidden));
                }
            });
            ui.separator();
        }
        let scroll_to = reveal.as_ref().and_then(|p| p.last()).map(String::as_str);
        for r in &roots {
            self.tree_node(ui, r, 0, &mut seen, scroll_to, &mut actions);
        }
        for a in actions {
            match a {
                TreeAction::Select(obj) => self.picked(Some(Selection { obj, sub: None, face_id: 0 })),
                TreeAction::EditSketch(obj) => self.edit_sketch(&obj, None),
                TreeAction::Activate(obj) => {
                    // A second double click leaves it for the component around it.
                    self.active = if self.active.as_deref() == Some(obj.as_str()) { self.tree.parent_component(&obj) } else { Some(obj) };
                    let label = self.active.as_ref().and_then(|a| self.tree.nodes.get(a)).map_or("the document", |n| n.label.as_str());
                    self.info = Some(format!("working inside {label}"));
                }
                TreeAction::Show(objs) => {
                    for o in &objs {
                        if let Some(n) = self.tree.nodes.get_mut(o) {
                            n.visible = true;
                        }
                    }
                    self.request("set_visible", json!({ "objs": objs, "visible": true }), Pending::Edit);
                }
                TreeAction::Visible(obj, v) => {
                    if let Some(n) = self.tree.nodes.get_mut(&obj) {
                        n.visible = v;
                    }
                    self.request("set_visible", json!({ "obj": obj, "visible": v }), Pending::Edit);
                }
            }
        }
    }

    fn tree_node(&self, ui: &mut egui::Ui, name: &str, depth: usize, seen: &mut HashSet<String>, scroll_to: Option<&str>, actions: &mut Vec<TreeAction>) {
        let Some(node) = self.tree.nodes.get(name) else { return };
        if !seen.insert(name.to_string()) || depth > 32 {
            return;
        }
        // A body is lit while one of its features is selected in the timeline or the view.
        let selected = self.selection.as_ref().is_some_and(|s| s.obj == name || self.tree.owner.get(&s.obj).is_some_and(|b| b == name));
        let mut row = |ui: &mut egui::Ui| {
            let mut vis = node.visible;
            if ui.checkbox(&mut vis, "").on_hover_text("Show in the 3D view").changed() {
                actions.push(TreeAction::Visible(name.to_string(), vis));
            }
            let kind = ui_chrome::object_kind(if node.scan.is_some() { ui_chrome::SCAN } else { &node.kind });
            let component = is_component(&node.kind);
            let active = self.active.as_deref() == Some(name);
            let mut tip = format!("{}\n{}\n\n{name} · {}", node.label, kind.about, node.kind);
            if active {
                tip.push_str("\n\nActive: clicks in the view pick the components inside it. Double-click to leave it.");
            } else if component {
                tip.push_str("\n\nDouble-click to make it active and pick inside it.");
            }
            ui_chrome::kind_badge(ui, kind.family, !node.visible).on_hover_text(&tip);
            // The label, then what the object is, smaller and greyed.
            let visuals = &ui.style().visuals;
            let label_color = if node.error {
                Color32::LIGHT_RED
            } else if active {
                visuals.hyperlink_color
            } else if node.visible {
                visuals.text_color()
            } else {
                visuals.weak_text_color()
            };
            let body = egui::TextStyle::Body.resolve(ui.style());
            let mut text = egui::text::LayoutJob::default();
            text.append(&node.label, 0.0, egui::TextFormat::simple(body.clone(), label_color));
            let small = egui::FontId::new(body.size * 0.8, body.family);
            if active {
                text.append("active", 6.0, egui::TextFormat::simple(small.clone(), visuals.hyperlink_color));
            } else if !kind.name.is_empty() {
                text.append(kind.name, 6.0, egui::TextFormat::simple(small, visuals.weak_text_color()));
            }
            // Cut long names to the panel's width; the full one is in the tooltip.
            let r = ui.add(egui::Button::selectable(selected, text).truncate()).on_hover_text(tip);
            if scroll_to == Some(name) {
                r.scroll_to_me(None);
            }
            if r.double_clicked() && node.kind == SKETCH {
                actions.push(TreeAction::EditSketch(name.to_string()));
            } else if r.double_clicked() && component {
                actions.push(TreeAction::Activate(name.to_string()));
            } else if r.clicked() {
                actions.push(TreeAction::Select(name.to_string()));
            }
        };
        if node.children.is_empty() || node.kind == BODY {
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                row(ui);
            });
        } else {
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), tree_fold_id(name), false)
                .show_header(ui, row)
                .body(|ui| {
                    for c in &node.children {
                        self.tree_node(ui, c, depth + 1, seen, scroll_to, actions);
                    }
                });
        }
    }

    /// Along the bottom, as in Fusion: every body's features in the order they are built.
    fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        let mut chosen = None;
        let mut edit = None;
        // Where the marker of each body may stop: after a feature that can be its tip.
        let mut stops: Vec<(String, String, f32)> = Vec::new();
        let mut markers: Vec<(String, egui::Response)> = Vec::new();
        let tip_of = |body: &str| match &self.rollback {
            Some((b, f)) if b == body => Some(f.as_str()),
            _ => self.tree.nodes.get(body).and_then(|n| n.tip.as_deref()),
        };
        egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let several = self.tree.history.first().map(|f| &self.tree.owner[f]) != self.tree.history.last().map(|f| &self.tree.owner[f]);
                let mut body: Option<&String> = None;
                let mut past_tip = false;
                for f in &self.tree.history {
                    let Some(node) = self.tree.nodes.get(f) else { continue };
                    let owner = &self.tree.owner[f];
                    if body != Some(owner) {
                        if several {
                            if body.is_some() {
                                ui.add_space(6.0);
                                ui.separator();
                            }
                            let label = self.tree.nodes.get(owner).map_or(owner.as_str(), |n| n.label.as_str());
                            ui.weak(label);
                        }
                        body = Some(owner);
                        past_tip = false;
                    }
                    let kind = ui_chrome::object_kind(&node.kind);
                    let selected = self.selection.as_ref().is_some_and(|s| &s.obj == f);
                    let mut tip = format!("{}  ({})\n{}", node.label, if kind.name.is_empty() { &node.kind } else { kind.name }, kind.about);
                    if past_tip {
                        tip.push_str("\n\nRolled back: after the marker, not part of the body's shape now.");
                    }
                    if node.kind == SKETCH {
                        tip.push_str("\n\nDouble-click to edit it.");
                    }
                    let step = ui_chrome::timeline_step(ui, kind.family, selected, node.error, past_tip).on_hover_text(tip);
                    if step.double_clicked() && node.kind == SKETCH {
                        edit = Some(f.clone());
                    } else if step.clicked() {
                        chosen = Some(f.clone());
                    }
                    if kind.family.makes_shape() {
                        stops.push((owner.clone(), f.clone(), step.rect.right()));
                    }
                    if tip_of(owner) == Some(f.as_str()) {
                        let marker = ui_chrome::rollback_marker(ui, egui::Id::unique(("rollback", owner)))
                            .on_hover_text("Rollback marker: the body's shape is made by the features before it.\nDrag it to roll the body back or forward.");
                        markers.push((owner.clone(), marker));
                        past_tip = true;
                    }
                }
            });
        });
        for (body, m) in markers {
            if m.dragged()
                && let Some(x) = m.interact_pointer_pos().map(|p| p.x)
            {
                // Snap to the nearest place the marker may stop, as it is dragged.
                let near = stops.iter().filter(|(b, ..)| *b == body).min_by(|a, b| (a.2 - x).abs().total_cmp(&(b.2 - x).abs()));
                if let Some((_, f, _)) = near {
                    self.rollback = Some((body.clone(), f.clone()));
                }
            }
            if m.drag_stopped()
                && let Some((b, f)) = self.rollback.take().filter(|(b, _)| *b == body)
                && let Some(n) = self.tree.nodes.get_mut(&b)
                && n.tip.as_ref() != Some(&f)
            {
                n.tip = Some(f.clone());
                self.request("set_tip", json!({ "body": b, "feature": f }), Pending::Edit);
            }
        }
        if let Some(obj) = chosen {
            self.select(Some(Selection { obj, sub: None, face_id: 0 }));
        }
        if let Some(obj) = edit {
            self.edit_sketch(&obj, None);
        }
    }

    fn props_panel(&mut self, ui: &mut egui::Ui) {
        let Some(props) = self.props.clone() else {
            ui.weak(if self.selection.is_some() { "loading…" } else { "Select an object in the tree or the view." });
            return;
        };
        let obj = props["obj"].as_str().unwrap_or("").to_string();
        ui.strong(props["label"].as_str().unwrap_or(""));
        ui.weak(format!("{obj} · {}", props["type"].as_str().unwrap_or("")));
        if let Some(sub) = self.selection.as_ref().and_then(|s| s.sub.clone()) {
            ui.label(format!("picked {sub}"));
        }
        for e in props["errors"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            ui.colored_label(Color32::LIGHT_RED, e.as_str().unwrap_or(""));
        }
        if let Some(s) = self.scan_summary(&obj) {
            ui.label(s);
        }
        ui.separator();
        let list = props["props"].as_array().cloned().unwrap_or_default();
        let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
        for p in list {
            let g = p["group"].as_str().unwrap_or("Base").to_string();
            match groups.iter_mut().find(|(n, _)| *n == g) {
                Some((_, v)) => v.push(p),
                None => groups.push((g, vec![p])),
            }
        }
        let mut commits: Vec<(String, Value)> = Vec::new();
        for (group, items) in &groups {
            egui::CollapsingHeader::new(group).default_open(true).show(ui, |ui| {
                egui::Grid::new(("props", group)).num_columns(2).striped(true).show(ui, |ui| {
                    for p in items {
                        self.prop_row(ui, p, &mut commits);
                        ui.end_row();
                    }
                });
            });
        }
        for (name, value) in commits {
            self.set_prop(&obj, &name, value);
        }
    }

    fn prop_row(&mut self, ui: &mut egui::Ui, p: &Value, commits: &mut Vec<(String, Value)>) {
        let name = p["name"].as_str().unwrap_or("").to_string();
        ui.label(&name).on_hover_text(p["type"].as_str().unwrap_or(""));
        let kind = p["kind"].as_str().unwrap_or("text");
        if p["readonly"].as_bool() == Some(true) || kind == "text" {
            let text = p["text"].as_str().unwrap_or("");
            ui.add(egui::Label::new(text).truncate()).on_hover_text(text);
            return;
        }
        let buf = self.edits.entry(name.clone()).or_insert_with(|| match kind {
            "float" => EditBuf::Float(p["value"].as_f64().unwrap_or(0.0)),
            "int" => EditBuf::Int(p["value"].as_i64().unwrap_or(0)),
            "bool" => EditBuf::Bool(p["value"].as_bool().unwrap_or(false)),
            "enum" => EditBuf::Enum(p["value"].as_str().unwrap_or("").to_string()),
            _ => EditBuf::Text(p["value"].as_str().unwrap_or("").to_string()),
        });
        match buf {
            EditBuf::Float(v) => {
                let unit = p["unit"].as_str().unwrap_or("");
                let speed = (v.abs() * 0.01).clamp(0.01, 10.0);
                // Typed values apply on Enter or when the field loses focus, not per keystroke.
                let mut dv = egui::DragValue::new(v).speed(speed).max_decimals(4).update_while_editing(false);
                if !unit.is_empty() {
                    dv = dv.suffix(format!(" {unit}"));
                }
                let r = ui.add(dv);
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    commits.push((name, json!(*v)));
                }
            }
            EditBuf::Int(v) => {
                let r = ui.add(egui::DragValue::new(v).speed(0.2).update_while_editing(false));
                if r.drag_stopped() || (r.changed() && !r.dragged()) {
                    commits.push((name, json!(*v)));
                }
            }
            EditBuf::Bool(v) => {
                if ui.checkbox(v, "").changed() {
                    commits.push((name, json!(*v)));
                }
            }
            EditBuf::Enum(v) => {
                let options: Vec<String> = p["options"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let before = v.clone();
                egui::ComboBox::from_id_salt(("enum", &name)).selected_text(v.as_str()).show_ui(ui, |ui| {
                    for o in &options {
                        ui.selectable_value(v, o.clone(), o);
                    }
                });
                if *v != before {
                    commits.push((name, json!(v.clone())));
                }
            }
            EditBuf::Text(v) => {
                let r = ui.text_edit_singleline(v);
                if r.lost_focus() && v.as_str() != p["value"].as_str().unwrap_or("") {
                    commits.push((name, json!(v.clone())));
                }
            }
        }
    }

    fn status_panel(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = self.worker_error.clone() {
            ui.colored_label(Color32::LIGHT_RED, format!("FreeCAD worker: {e}"));
        }
        ui.horizontal(|ui| {
            if let Some(e) = self.error.clone() {
                if ui.small_button("x").on_hover_text("Dismiss").clicked() {
                    self.error = None;
                }
                ui.colored_label(Color32::LIGHT_RED, e);
            } else if let Some(s) = self.scan_status() {
                ui.spinner();
                ui.label(s);
            } else if let Some(i) = &self.info {
                ui.label(i);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some([major, minor, patch]) = self.update.newer() {
                    if ui.small_button("x").on_hover_text("Dismiss").clicked() {
                        self.update = update::Check::default();
                    }
                    ui.hyperlink_to(format!("VibeCAD {major}.{minor}.{patch} is out: download"), update::download_url())
                        .on_hover_text(concat!("This is ", env!("CARGO_PKG_VERSION"), ". Opens the release page in the browser."));
                    ui.separator();
                }
                let r = self.renderer.stats;
                let picked = self.points_selected();
                if picked > 0 {
                    ui.colored_label(Color32::from_rgb(230, 130, 20), format!("{picked} points selected ·"));
                }
                if r.drawn_scan_triangles > 0 {
                    ui.weak(format!("scans: {:.1} M triangles drawn ·", r.drawn_scan_triangles as f64 / 1e6));
                }
                if r.drawn_points > 0 {
                    ui.weak(format!("scans: {:.1} M points drawn, {} MB ·", r.drawn_points as f64 / 1e6, self.renderer.cloud_bytes() >> 20))
                        .on_hover_text("Points of the scans drawn in the last frame: fewer of those far away, within a budget per frame. MB: the scans' points on the GPU.");
                }
                if let Some(s) = &self.scene {
                    // Drawn: what the last frame kept after culling the objects out of view.
                    let frame_ms = ui.input(|i| i.stable_dt) * 1e3;
                    ui.weak(format!("drawn {}/{} objects, {} triangles · frame {frame_ms:.1} ms", r.drawn_instances, s.data.instances.len(), r.drawn_triangles))
                        .on_hover_text("Objects whose box is outside the view are not drawn. Frame: time of the last window frame.");
                    let (loaded, meshes) = s.data.loaded();
                    ui.weak(format!(
                        "{} objects · {} faces · {} triangles ({loaded} of {meshes} unique shapes) ·",
                        s.data.instances.len(),
                        s.data.faces.len(),
                        s.data.triangles(),
                    ));
                }
            });
        });
        if self.show_log {
            ui.separator();
            let lines: Vec<String> = self.worker.log.lock().unwrap().iter().cloned().collect();
            egui::ScrollArea::vertical().max_height(160.0).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                for l in lines {
                    ui.monospace(l);
                }
            });
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui) {
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let ppp = ui.ctx().pixels_per_point();
        let size = ((rect.width() * ppp).round().max(1.0) as u32, (rect.height() * ppp).round().max(1.0) as u32);
        self.camera.aspect = rect.width() / rect.height().max(1.0);
        if let Some(b) = self.model_box() {
            self.ground = Some(b);
        }

        let d = resp.drag_delta();
        let delta = Vec2::new(d.x, d.y);
        // A press on a handle's arrow drags the handle, not the camera.
        if !self.drag_handle(ui, &resp) && !self.sketch_drag(ui, &resp) && !self.lasso_drag(ui, &resp, rect, ppp) && resp.dragged() {
            let held = ui.input(|i| Held {
                left: i.pointer.button_down(PointerButton::Primary),
                middle: i.pointer.button_down(PointerButton::Middle),
                right: i.pointer.button_down(PointerButton::Secondary),
                shift: i.modifiers.shift,
                ctrl: i.modifiers.command,
            });
            match self.navigation.gesture(held) {
                Some(Gesture::Orbit) => self.camera.orbit(delta),
                Some(Gesture::Look) => self.camera.look(delta),
                Some(Gesture::Pan) => self.camera.pan(delta, rect.height()),
                // Up zooms in, about twice per 100 points.
                Some(Gesture::Zoom) => self.camera.zoom(-delta.y * 4.6),
                None => {}
            }
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.camera.zoom(scroll);
            }
        }
        if resp.double_clicked() {
            if !self.sketch_double_click(resp.interact_pointer_pos()) {
                self.fit();
            }
        } else if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            if self.sketch.is_some() {
                let add = ui.input(|i| i.modifiers.shift || i.modifiers.command);
                self.sketch_click(pos, add);
            } else if self.scans.tool {
                self.click_points(ui, pos, rect, ppp);
            } else {
                self.click_view(pos, ((pos.x - rect.min.x) * ppp) as u32, ((pos.y - rect.min.y) * ppp) as u32, ppp);
            }
        } else if self.sketch.is_some() {
            self.sketch_hover(resp.hover_pos().filter(|_| !resp.dragged()));
        } else if self.scans.tool {
            self.gizmos.hover = None;
        } else {
            self.hover(ui, &resp, rect);
        }

        let mut f = self.frame(size, self.background(ui.visuals().dark_mode));
        if let Some(grid) = f.grid {
            f.labels = ui_chrome::ground_labels(&ui.painter_at(rect), grid, rect, f.view_proj, f.forward);
        }
        self.renderer.render(size, &f);
        if let Some(tex) = self.renderer.texture_id {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(tex, rect, uv, Color32::WHITE);
        }
        self.paint_planes(&ui.painter_at(rect), rect, f.view_proj);
        self.paint_handles(&ui.painter_at(rect), rect, f.view_proj);
        self.paint_places(&ui.painter_at(rect), rect, f.view_proj);
        self.paint_sketch(&ui.painter_at(rect), rect, f.view_proj);
        self.paint_lasso(&ui.painter_at(rect));
        if let Some(prompt) = self.sketch_prompt().or_else(|| self.scan_prompt().map(String::from)) {
            let at = egui::pos2(rect.center().x, rect.top() + 14.0);
            let painter = ui.painter_at(rect);
            let galley = painter.layout_no_wrap(prompt, egui::FontId::proportional(13.0), ui.visuals().text_color());
            let back = egui::Rect::from_center_size(at + egui::vec2(0.0, galley.size().y * 0.5), galley.size() + egui::vec2(16.0, 8.0));
            painter.rect_filled(back, 5.0, ui.visuals().panel_fill.gamma_multiply(0.85));
            painter.galley(back.min + egui::vec2(8.0, 4.0), galley, ui.visuals().text_color());
        }
        self.view_rect = Some(rect);
        if let CubeAction::Home = ui_chrome::view_cube(ui, rect, &mut self.camera) {
            self.camera.set_view(View::Iso);
            self.fit();
        }

        let painter = ui.painter_at(rect);
        let hint = if self.worker_error.is_some() {
            Some("FreeCAD worker stopped — see the status line, or FILE → Restart")
        } else if self.load_status().is_some() {
            None
        } else if self.doc_label.is_none() {
            Some("Open a FreeCAD document: FILE → Open (Ctrl+O)")
        } else {
            None
        };
        if let Some(h) = hint {
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, h, egui::FontId::proportional(16.0), ui.visuals().weak_text_color());
        }
        self.progress_panel(ui, rect);
        painter.text(
            rect.left_bottom() + egui::vec2(8.0, -6.0),
            egui::Align2::LEFT_BOTTOM,
            format!("{} · double-click/F: fit · 0-3: views · cube: click a face, edge or corner", self.navigation.hint()),
            egui::FontId::proportional(11.0),
            ui.visuals().weak_text_color(),
        );
    }
}

impl App {
    /// What is loading now, from FreeCAD starting to the last mesh; None when nothing is.
    fn load_status(&self) -> Option<LoadStatus> {
        let seconds = |t: Instant| Some(format!("{} s", t.elapsed().as_secs()));
        if self.worker_error.is_some() {
            return None;
        }
        if self.freecad.is_none() {
            return Some(LoadStatus { title: "Starting FreeCAD…".into(), fraction: None, detail: None, note: None });
        }
        if let Some(o) = self.opening.as_ref().filter(|o| self.pending.contains_key(&o.id)) {
            let known = o.total > 0;
            return Some(LoadStatus {
                title: format!("{} {}", if o.again { "Loading again" } else { "Opening" }, o.name),
                fraction: known.then(|| (o.done as f32 / o.total as f32).clamp(0.0, 1.0)),
                detail: Some(if known { format!("FreeCAD is reading it: {} of {} objects", o.done, o.total) } else { "FreeCAD is reading it".into() }),
                note: seconds(o.started),
            });
        }
        let l = self.loading.as_ref()?;
        match &l.progress {
            Some(p) if p.total_faces > 0 && self.scene.is_some() => {
                let frac = (p.done_faces as f32 / p.total_faces as f32).clamp(0.0, 1.0);
                // Time left from the pace since counting started; cached shapes make it jump early on.
                let eta = l.counting_since.and_then(|(t0, d0)| {
                    let (secs, done) = (t0.elapsed().as_secs_f64(), p.done_faces.saturating_sub(d0));
                    (secs > 1.0 && done > 0).then(|| secs * (p.total_faces - p.done_faces) as f64 / done as f64)
                });
                // Link paths run long; their end names the part.
                let detail = p.obj.as_ref().map(|obj| {
                    let chars: Vec<char> = obj.chars().collect();
                    if chars.len() > 58 { std::iter::once('…').chain(chars[chars.len() - 57..].iter().copied()).collect() } else { obj.clone() }
                });
                Some(LoadStatus {
                    title: format!("Loading shapes {:.0}%", frac * 100.0),
                    fraction: Some(frac),
                    detail,
                    note: eta.map(|eta| if eta >= 60.0 { format!("about {} min left", (eta / 60.0).ceil()) } else { format!("about {} s left", eta.ceil().max(1.0)) }),
                })
            }
            // A refresh after an edit is usually done before anyone could read a panel.
            _ if !l.fit && self.scene.is_some() && l.started.elapsed().as_secs_f32() < 0.5 => None,
            // Before the boxes, and between them and the first shape FreeCAD meshes.
            _ => Some(LoadStatus {
                title: if self.scene.is_none() { "Reading shapes…".into() } else { "Preparing meshes…".into() },
                fraction: None,
                detail: None,
                note: seconds(l.started),
            }),
        }
    }

    /// While something loads: a panel with a bar, over the middle of an empty view or the
    /// bottom of the scene. The bar sweeps where how far is not known, so the view never sits
    /// still while the window waits.
    fn progress_panel(&self, ui: &egui::Ui, view: egui::Rect) {
        let Some(s) = self.load_status() else { return };
        // The sweep and the seconds move on their own.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        let v = ui.visuals();
        let size = egui::vec2(400.0_f32.min(view.width() - 20.0), 62.0);
        let center = if self.scene.is_none() { view.center() } else { egui::pos2(view.center().x, view.bottom() - 64.0) };
        let panel = egui::Rect::from_center_size(center, size);
        let painter = ui.painter_at(view);
        painter.rect(panel, 6.0, v.panel_fill.gamma_multiply(0.82), egui::Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color.gamma_multiply(0.6)), egui::StrokeKind::Inside);
        let font = egui::FontId::proportional(12.0);
        let left = panel.left_top() + egui::vec2(10.0, 8.0);
        painter.text(left, egui::Align2::LEFT_TOP, &s.title, font.clone(), v.text_color());
        if let Some(d) = &s.detail {
            painter.text(left + egui::vec2(0.0, 17.0), egui::Align2::LEFT_TOP, d, font.clone(), v.weak_text_color());
        }
        if let Some(n) = &s.note {
            painter.text(panel.right_top() + egui::vec2(-10.0, 8.0), egui::Align2::RIGHT_TOP, n, font, v.weak_text_color());
        }
        let bar = egui::Rect::from_min_size(panel.left_bottom() + egui::vec2(10.0, -14.0), egui::vec2(panel.width() - 20.0, 6.0));
        painter.rect_filled(bar, 3.0, v.extreme_bg_color);
        let (from, to) = match s.fraction {
            Some(f) => (0.0, f),
            None => {
                // A third of the bar sliding across, once every 1.4 s.
                let t = (ui.input(|i| i.time) / 1.4).fract() as f32;
                let x = t * 1.35 - 0.35;
                (x.max(0.0), (x + 0.35).min(1.0))
            }
        };
        let fill = egui::Rect::from_x_y_ranges(bar.left() + bar.width() * from..=bar.left() + bar.width() * to, bar.y_range());
        painter.rect_filled(fill, 3.0, v.selection.bg_fill);
    }

    fn capture(&self, t: &SelfTest, name: &str) -> Value {
        match self.renderer.read_color() {
            Some((w, h, px)) => {
                let path = t.dir.join(name);
                let ok = write_bmp(&path, w, h, &px).is_ok();
                json!({ "file": path.to_string_lossy(), "written": ok, "size": [w, h] })
            }
            None => json!({ "file": null }),
        }
    }

    fn top_z(&self) -> Option<f32> {
        self.scene.as_ref().and_then(|s| s.data.bbox).map(|(_, hi)| hi.z)
    }

    /// Points of the view, as fractions, inside the first drawn instance's box: its centre, and
    /// three quarters of the way to its far corner (the centre may be a hole).
    fn geometry_points(&self) -> Vec<(f32, f32)> {
        let Some(s) = self.scene.as_ref() else { return Vec::new() };
        let Some((lo, hi)) = s.data.instances.iter().find(|i| i.face_base.is_some()).and_then(|i| i.bbox) else { return Vec::new() };
        let Some((w, h)) = self.renderer.size() else { return Vec::new() };
        let vp = self.camera.view_proj(w as f32 / h.max(1) as f32, self.drawn_box());
        [0.5, 0.75]
            .into_iter()
            .map(|t| {
                let q = vp.project_point3(lo + (hi - lo) * t);
                ((q.x * 0.5 + 0.5).clamp(0.0, 1.0), (0.5 - q.y * 0.5).clamp(0.0, 1.0))
            })
            .collect()
    }

    fn selftest_step(&mut self, ctx: &egui::Context) {
        let Some(mut t) = self.selftest.take() else { return };
        if let Some(e) = &self.worker_error {
            t.log("worker", json!({ "error": e }));
            t.stage = Stage::Done;
        }
        // While the first scene streams in, keep a frame of the boxes and one of a partial scene.
        if t.stage == Stage::WaitScene
            && let Some(s) = &self.scene
        {
            let (loaded, meshes) = s.data.loaded();
            if loaded == 0 && meshes > 0 && !t.seen_boxes {
                t.seen_boxes = true;
                let shot = self.capture(&t, "0-boxes.bmp");
                t.log("boxes", json!({ "ms": self.loading.as_ref().map(|l| l.started.elapsed().as_secs_f64() * 1e3), "frame": shot }));
            } else if loaded > 0 && loaded < meshes && !t.seen_partial {
                t.seen_partial = true;
                let shot = self.capture(&t, "0-partial.bmp");
                let at = self.loading.as_ref().map(|l| l.started.elapsed().as_secs_f64() * 1e3);
                t.log("partial", json!({ "ms": at, "meshes": [loaded, meshes], "frame": shot }));
            }
        }
        // Each stage starts once the previous requests are answered and a few frames were drawn.
        if t.stage != Stage::Done && (self.busy() || self.scene.is_none()) {
            t.frames_idle = 0;
            self.selftest = Some(t);
            return;
        }
        t.frames_idle += 1;
        if t.frames_idle < 3 {
            self.selftest = Some(t);
            return;
        }
        t.frames_idle = 0;
        match t.stage {
            Stage::WaitScene => {
                let shot = self.capture(&t, "0-opened.bmp");
                let perf = self.perf();
                t.log("opened", json!({ "top_z": self.top_z(), "error": self.error, "frame": shot, "perf": perf, "load": self.last_load }));
                // Zoom into the middle of the model: most of it leaves the view.
                self.camera.distance *= 0.15;
                t.stage = Stage::Zoom;
            }
            Stage::Zoom => {
                self.render_now();
                let shot = self.capture(&t, "0-zoomed.bmp");
                let perf = self.perf();
                t.log("zoomed", json!({ "frame": shot, "perf": perf }));
                self.fit();
                t.stage = Stage::Pick;
            }
            Stage::Pick => {
                let (w, h) = self.renderer.size().unwrap_or((1, 1));
                let mut hits = Vec::new();
                // A grid of points, and points inside the first instance's box, which land on geometry.
                let mut points = vec![(0.5f32, 0.5f32), (0.62, 0.70), (0.02, 0.02)];
                points.extend(self.geometry_points());
                points.push((0.30, 0.55));
                for (fx, fy) in points {
                    let hit = self.pick_at((w as f32 * fx) as u32, (h as f32 * fy) as u32);
                    hits.push(json!({ "at": [fx, fy], "picked": hit, "face_id": self.selection.as_ref().map(|s| s.face_id) }));
                }
                // the last pick stays selected: draw it and keep the frame
                self.render_now();
                let shot = self.capture(&t, "1-picked.bmp");
                t.log("pick", json!({ "hits": hits, "frame": shot }));
                t.stage = Stage::SelectPad;
                self.select(Some(Selection { obj: "Pad".into(), sub: None, face_id: 0 }));
            }
            Stage::SelectPad => {
                let length = self
                    .props
                    .as_ref()
                    .and_then(|p| p["props"].as_array()?.iter().find(|q| q["name"] == "Length").cloned());
                t.log("props Pad", json!({ "Length": length }));
                self.set_prop("Pad", "Length", json!(12.0));
                t.stage = Stage::Edit;
            }
            Stage::Edit => {
                let shot = self.capture(&t, "2-length12.bmp");
                t.log("Pad.Length = 12", json!({ "top_z": self.top_z(), "undo": self.tree.undo, "error": self.error, "frame": shot }));
                self.undo(false);
                t.stage = Stage::Undo;
            }
            Stage::Undo => {
                t.log("undo", json!({ "top_z": self.top_z(), "undo": self.tree.undo, "redo": self.tree.redo }));
                // The top face pulled up by the dialog's default 10 mm, as the ribbon's Extrude does.
                self.select(Some(Selection { obj: "Pocket".into(), sub: Some("Face5".into()), face_id: 0 }));
                self.start_command(Op::Extrude);
                self.run_command();
                t.stage = Stage::Extrude;
            }
            Stage::Extrude => {
                let shot = self.capture(&t, "3-extruded.bmp");
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                t.log("extrude Pocket.Face5", json!({ "top_z": self.top_z(), "made": made, "dialog_open": self.command.is_some(), "error": self.error, "frame": shot }));
                // A construction plane 10 mm over the same face.
                self.select(Some(Selection { obj: "Pocket".into(), sub: Some("Face5".into()), face_id: 0 }));
                self.start_command(Op::Plane);
                self.run_command();
                t.stage = Stage::Plane;
            }
            Stage::Plane => {
                let planes: Vec<Value> = self.tree.nodes.iter().filter_map(|(n, node)| Some(json!({ "obj": n, "z": node.plane?.map(|c| c.z) }))).collect();
                t.log("plane over Pocket.Face5", json!({ "planes": planes, "drawn": self.plane_outlines.len(), "error": self.error }));
                // Create sketch with the top face selected starts it at once and opens sketch mode.
                self.select(Some(Selection { obj: "Pocket".into(), sub: Some("Face5".into()), face_id: 0 }));
                self.start_command(Op::Sketch);
                t.stage = Stage::Sketch;
            }
            Stage::Sketch => {
                let mode = self.sketch.as_ref().map(|m| json!({ "obj": m.obj, "loaded": m.data.is_some() }));
                t.log("create sketch on Pocket.Face5", json!({ "mode": mode, "error": self.error }));
                // A rectangle, a circle and an open L of lines, clicked where the view shows those points.
                let clicks: [(Option<Tool>, &[(f64, f64)]); 4] = [
                    (Some(Tool::Rectangle), &[(10.0, 10.0), (40.0, 30.0)]),
                    (Some(Tool::Circle), &[(60.0, 25.0), (66.0, 25.0)]),
                    (Some(Tool::Line), &[(5.0, 42.0), (25.0, 42.0), (25.0, 48.0)]),
                    (Some(Tool::Rectangle), &[]),
                ];
                let mut sent = Vec::new();
                for (tool, points) in clicks {
                    self.set_sketch_tool(tool);
                    for &(x, y) in points {
                        if let Some(pos) = self.sketch_screen_point(glam::DVec2::new(x, y)) {
                            self.sketch_click(pos, false);
                            sent.push(json!([x, y, pos.x, pos.y]));
                        }
                    }
                    if tool == Some(Tool::Line) {
                        self.sketch_escape();
                    }
                }
                // The rectangle tool waits for its first corner with the pointer over (70, 40).
                if let Some(pos) = self.sketch_screen_point(glam::DVec2::new(70.0, 40.0)) {
                    self.sketch_hover(Some(pos));
                }
                t.log("sketch clicks", json!({ "clicks": sent }));
                t.stage = Stage::SketchDimension;
            }
            Stage::SketchDimension => {
                // Dimensions as the Dimension tool takes them: a click on the rectangle's
                // bottom, 24 typed; a click on the circle, 12 typed. Then Fix on the circle.
                let mut typed = Vec::new();
                for (at, value) in [((25.0, 10.0), "24"), ((60.0, 31.0), "12")] {
                    self.set_constrain_tool(Some(Constrain::Dimension));
                    if let Some(pos) = self.sketch_screen_point(glam::DVec2::new(at.0, at.1)) {
                        self.sketch_click(pos, false);
                        typed.push(json!({ "at": [at.0, at.1], "prompt": self.sketch_prompt() }));
                        self.sketch_apply_value(Some(value));
                    }
                }
                self.set_constrain_tool(Some(Constrain::Fix));
                if let Some(pos) = self.sketch_screen_point(glam::DVec2::new(66.0, 25.0)) {
                    self.sketch_click(pos, false);
                }
                self.set_sketch_tool(Some(Tool::Rectangle));
                t.log("sketch dimensions", json!({ "typed": typed, "error": self.error }));
                t.stage = Stage::SketchDraw;
            }
            Stage::SketchDraw => {
                if let Some(pos) = self.sketch_screen_point(glam::DVec2::new(70.0, 40.0)) {
                    self.sketch_hover(Some(pos));
                }
                let (slot, c) = (t.window.clone(), ctx.clone());
                ctx.request_screenshot(move |image| {
                    let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                    *slot.lock().unwrap() = Some((image.size[0] as u32, image.size[1] as u32, rgba));
                    c.request_repaint();
                });
                t.stage = Stage::SketchShot;
            }
            Stage::SketchShot => {
                let shot = t.window.lock().unwrap().take();
                let Some((w, h, rgba)) = shot else {
                    ctx.request_repaint(); // the screenshot comes with a later frame
                    self.selftest = Some(t);
                    return;
                };
                let path = t.dir.join("4-sketch-mode.bmp");
                let saved = write_bmp(&path, w, h, &rgba).is_ok();
                let d = self.sketch.as_ref().and_then(|m| m.data.as_ref());
                let summary = d.map(|d| {
                    json!({
                        "elements": d.count,
                        "constraints": d.constraints.iter().map(|c| c.kind.clone()).collect::<Vec<_>>(),
                        "profiles": d.profiles.len(),
                        "dof": d.dof,
                    })
                });
                t.log("sketch mode", json!({ "sketch": summary, "prompt": self.sketch_prompt(), "window": saved.then(|| path.to_string_lossy().to_string()), "error": self.error }));
                self.finish_sketch();
                t.stage = Stage::SketchSaved;
            }
            Stage::SketchSaved => {
                t.log("finish sketch", json!({ "mode_left": self.sketch.is_none(), "selected": self.selection.as_ref().map(|s| s.obj.clone()) }));
                self.select(None);
                self.camera.set_view(View::Iso);
                self.fit();
                t.stage = Stage::EdgeAsk;
            }
            Stage::EdgeAsk => {
                // A part in view, and its edges and corners from the worker.
                let (w, h) = self.renderer.size().unwrap_or((1, 1));
                let mut points = vec![(0.62f32, 0.70f32)];
                points.extend(self.geometry_points());
                let hit = points.into_iter().find_map(|(fx, fy)| self.face_at((w as f32 * fx) as u32, (h as f32 * fy) as u32)).map(|(s, _)| s.obj);
                if let Some(obj) = &hit {
                    self.ask_edges(obj);
                }
                t.log("edges asked", json!({ "obj": hit }));
                t.edge_at = None;
                t.stage = if hit.is_some() { Stage::EdgePick } else { Stage::Done };
                t.report["part"] = json!(hit);
            }
            Stage::EdgePick => {
                let obj = t.report["part"].as_str().unwrap_or("").to_string();
                let picked = self.selftest_click(&obj, false, ctx.pixels_per_point());
                t.edge_at = picked.as_ref().map(|p| p.1);
                t.log("click on an edge", json!({ "picked": picked.map(|p| p.0), "info": self.info, "props_for": self.selection.as_ref().map(|s| &s.obj) }));
                t.stage = Stage::VertexPick;
            }
            Stage::VertexPick => {
                let Some(shot) = self.window_shot(ctx, &mut t, "5-edge.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let obj = t.report["part"].as_str().unwrap_or("").to_string();
                let picked = self.selftest_click(&obj, true, ctx.pixels_per_point());
                t.log("click on a corner", json!({ "picked": picked.map(|p| p.0), "info": self.info, "edge_frame": shot }));
                t.stage = Stage::WheelOpen;
            }
            Stage::WheelOpen => {
                let Some(shot) = self.window_shot(ctx, &mut t, "6-vertex.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                // The edge again, then Alt held with the pointer over it.
                let obj = t.report["part"].as_str().unwrap_or("").to_string();
                let picked = self.selftest_click(&obj, false, ctx.pixels_per_point());
                t.log("edge for the marking menu", json!({ "picked": picked.as_ref().map(|p| &p.0), "vertex_frame": shot }));
                match picked {
                    Some((_, at)) => {
                        t.edge_at = Some(at);
                        t.inject.events.extend([egui::Event::PointerMoved(at), egui::Event::ModifiersChanged(Modifiers::ALT)]);
                        t.inject.focus = true;
                        t.stage = Stage::WheelPoint;
                    }
                    None => t.stage = Stage::Done,
                }
            }
            Stage::WheelPoint => {
                t.log("Alt held", self.marking_state());
                // Towards the left side: Fillet.
                if let Some(at) = t.edge_at {
                    t.inject.events.push(egui::Event::PointerMoved(at - egui::vec2(60.0, 8.0)));
                }
                t.stage = Stage::WheelChoose;
            }
            Stage::WheelChoose => {
                let Some(shot) = self.window_shot(ctx, &mut t, "7-wheel.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.marking_state();
                state["frame"] = json!(shot);
                t.log("pointer moved left", state);
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                t.stage = Stage::SizeType;
            }
            Stage::SizeType => {
                let mut state = self.marking_state();
                state["command"] = json!(self.command.as_ref().map(|c| c.op.title()));
                state["edges"] = json!(self.command.as_ref().and_then(|c| c.picked_edges()).map(|(o, e)| (o.to_string(), e)));
                state["typing"] = json!(ctx.egui_wants_keyboard_input());
                t.log("Alt let go", state);
                let key = |down| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: down, repeat: false, modifiers: Modifiers::NONE };
                t.inject.events.extend([egui::Event::Text("2".into()), key(true), key(false)]);
                t.stage = Stage::Filleted;
            }
            Stage::Filleted => {
                let Some(shot) = self.window_shot(ctx, &mut t, "8-filleted.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let radius = self.props.as_ref().and_then(|p| p["props"].as_array()?.iter().find(|q| q["name"] == "Radius").cloned());
                t.log("size typed, Enter", json!({ "made": made, "type": kind, "radius": radius, "undo": self.tree.undo, "dialog_open": self.command.is_some(), "error": self.error, "frame": shot }));
                t.report["fillet"] = json!(made);
                t.inject.focus = false;
                self.undo(false);
                t.stage = Stage::FilletUndo;
            }
            Stage::FilletUndo => {
                let gone = t.report["fillet"].as_str().is_some_and(|f| !self.tree.nodes.contains_key(f));
                // The fillet was selected when it was undone: nothing may be asked about it after.
                t.log("undo the fillet", json!({ "gone": gone, "undo": self.tree.undo, "redo": self.tree.redo, "selected": self.selection.as_ref().map(|s| &s.obj), "error": self.error }));
                t.stage = Stage::FaceAlt;
            }
            Stage::FaceAlt => {
                // A face of the part, picked as a click would.
                let (w, h) = self.renderer.size().unwrap_or((1, 1));
                let mut points = vec![(0.62f32, 0.70f32)];
                points.extend(self.geometry_points());
                let ppp = ctx.pixels_per_point();
                let view = self.view_rect.map_or(egui::Pos2::ZERO, |r| r.min);
                let hit = points.into_iter().find_map(|(fx, fy)| {
                    let (px, py) = (w as f32 * fx, h as f32 * fy);
                    self.face_at(px as u32, py as u32).map(|hit| (hit, view + egui::vec2(px, py) / ppp))
                });
                t.face_at = hit.as_ref().map(|h| h.1);
                let hit = hit.map(|h| h.0);
                t.log("face for push-pull", json!({ "picked": hit.as_ref().map(|h| &h.1), "pointer": t.face_at.map(|p| [p.x, p.y]) }));
                self.select(hit.map(|h| h.0));
                // The undo changed the model: the part's edges are asked again, for the fillet steps.
                let part = t.report["part"].as_str().unwrap_or("").to_string();
                self.ask_edges(&part);
                t.stage = Stage::FaceAltCheck;
            }
            Stage::FaceAltCheck => {
                t.log("face, no Alt", self.selftest_handle());
                // Alt down with the pointer on the face: the arrow stands there.
                t.inject.focus = true;
                if let Some(p) = t.face_at {
                    t.inject.events.push(egui::Event::PointerMoved(p));
                }
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::ALT));
                t.stage = Stage::FaceAltShot;
            }
            Stage::FaceAltShot => {
                let Some(shot) = self.window_shot(ctx, &mut t, "9-alt-face.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.selftest_handle();
                state["frame"] = shot;
                state["wheel"] = self.marking_state()["wheel"].clone();
                t.log("face, Alt held", state);
                // The pointer moves on, Alt still held: the arrow stays.
                if let Some(p) = t.face_at {
                    t.inject.events.push(egui::Event::PointerMoved(p + egui::vec2(400.0, -250.0)));
                }
                t.stage = Stage::FaceAltMoved;
            }
            Stage::FaceAltMoved => {
                t.log("pointer moved off the face, Alt held", self.selftest_handle());
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                t.stage = Stage::FaceAltOff;
            }
            Stage::FaceAltOff => {
                t.log("Alt let go", self.selftest_handle());
                // Alt down again with the pointer off the face: the arrow stands on its border.
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::ALT));
                t.stage = Stage::FaceAltBorder;
            }
            Stage::FaceAltBorder => {
                let Some(shot) = self.window_shot(ctx, &mut t, "11-alt-off-face.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.selftest_handle();
                state["frame"] = shot;
                t.log("Alt down off the face", state);
                // Alt up, the pointer back on the face (away from the panels), Alt down again.
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                if let Some(p) = t.face_at {
                    t.inject.events.push(egui::Event::PointerMoved(p));
                }
                t.stage = Stage::FaceAltBack;
            }
            Stage::FaceAltBack => {
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::ALT));
                t.stage = Stage::FaceDragStart;
            }
            Stage::FaceDragStart => {
                let state = self.selftest_handle();
                t.log("Alt down on the face again", state.clone());
                // The arrow pressed and dragged 40 points along: an extrude, the arrow still there.
                let at = |k: &str| Some(egui::pos2(state["arrow"][k][0].as_f64()? as f32, state["arrow"][k][1].as_f64()? as f32));
                match (at("tail"), at("tip")) {
                    (Some(tail), Some(tip)) => {
                        let grab = tail + (tip - tail) * 0.5;
                        t.face_at = Some(grab + (tip - tail).normalized() * 40.0);
                        let button = |down| egui::Event::PointerButton { pos: grab, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::ALT };
                        t.inject.events.extend([egui::Event::PointerMoved(grab), button(true)]);
                        t.stage = Stage::FaceDragMove;
                    }
                    _ => {
                        t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                        t.stage = Stage::HandleDrag;
                    }
                }
            }
            Stage::FaceDragMove => {
                if let Some(to) = t.face_at {
                    t.inject.events.push(egui::Event::PointerMoved(to));
                }
                t.stage = Stage::FaceDragged;
            }
            Stage::FaceDragged => {
                let mut state = self.selftest_handle();
                state["command"] = json!(self.command.as_ref().map(|c| (c.op.title(), c.amount())));
                t.log("push-pull dragged", state);
                if let Some(to) = t.face_at {
                    t.inject.events.push(egui::Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::ALT });
                }
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                t.stage = Stage::FaceDragDone;
            }
            Stage::FaceDragDone => {
                let mut state = self.selftest_handle();
                state["command"] = json!(self.command.as_ref().map(|c| (c.op.title(), c.amount())));
                t.log("let go, Alt up", state);
                self.command = None;
                t.stage = Stage::HandleDrag;
            }
            Stage::HandleDrag => {
                // Chamfer on the edge as the marking menu starts it (the wheel's own steps are
                // above), its size box focused; its arrow and preview come with the next frames.
                let obj = t.report["part"].as_str().unwrap_or("").to_string();
                let picked = self.selftest_click(&obj, false, ctx.pixels_per_point());
                if let Some((_, at)) = &picked {
                    self.marking_pick(Op::Chamfer, *at);
                }
                t.log("chamfer on an edge", json!({ "picked": picked.map(|p| p.0), "command": self.command.as_ref().map(|c| c.op.title()) }));
                t.stage = Stage::HandleGrab;
            }
            Stage::HandleGrab => {
                let state = self.selftest_handle();
                t.log("fillet handle", state.clone());
                let at = |k: &str| Some(egui::pos2(state["arrow"][k][0].as_f64()? as f32, state["arrow"][k][1].as_f64()? as f32));
                match (at("tail"), at("tip")) {
                    (Some(tail), Some(tip)) => {
                        let grab = tail + (tip - tail) * 0.5;
                        t.edge_at = Some(grab + (tip - tail).normalized() * 40.0);
                        let button = |down| egui::Event::PointerButton { pos: grab, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE };
                        t.inject.events.extend([egui::Event::PointerMoved(grab), button(true)]);
                        t.stage = Stage::HandleMove;
                    }
                    _ => t.stage = Stage::Done,
                }
            }
            Stage::HandleMove => {
                // 40 points along the arrow, the button still down.
                if let Some(to) = t.edge_at {
                    t.inject.events.push(egui::Event::PointerMoved(to));
                }
                t.stage = Stage::HandleMoved;
            }
            Stage::HandleMoved => {
                let Some(shot) = self.window_shot(ctx, &mut t, "10-fillet-drag.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.selftest_handle();
                state["frame"] = shot;
                state["size"] = json!(self.command.as_ref().map(|c| c.amount()));
                state["size_box"] = self.marking_state()["size_box"].clone();
                state["typing"] = json!(ctx.egui_wants_keyboard_input());
                t.log("dragged along the arrow", state);
                if let Some(to) = t.edge_at {
                    t.inject.events.push(egui::Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
                }
                t.stage = Stage::HandleDone;
            }
            Stage::HandleDone => {
                let mut state = self.selftest_handle();
                state["size"] = json!(self.command.as_ref().map(|c| c.amount()));
                state["size_box"] = self.marking_state()["size_box"].clone();
                t.log("let go", state);
                // The size is selected again: "3" replaces it, and the box's OK (Enter was tried
                // with the wheel's fillet) makes the chamfer.
                t.inject.events.push(egui::Event::Text("3".into()));
                t.stage = Stage::ChamferOk;
            }
            Stage::ChamferOk => {
                let state = self.marking_state()["size_box"].clone();
                t.log("3 typed after the drag", state.clone());
                match (state["ok"][0].as_f64(), state["ok"][1].as_f64()) {
                    (Some(x), Some(y)) => {
                        let at = egui::pos2(x as f32, y as f32);
                        let button = |down| egui::Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE };
                        t.inject.events.extend([egui::Event::PointerMoved(at), button(true), button(false)]);
                        t.stage = Stage::ChamferTyped;
                    }
                    _ => t.stage = Stage::Done,
                }
            }
            Stage::ChamferTyped => {
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let size = self.props.as_ref().and_then(|p| p["props"].as_array()?.iter().find(|q| q["name"] == "Size").map(|q| q["text"].clone()));
                t.log("OK clicked", json!({ "made": made, "type": kind, "size": size, "dialog_open": self.command.is_some(), "error": self.error }));
                t.inject.focus = false;
                if kind.as_deref() == Some("PartDesign::Chamfer") {
                    self.undo(false);
                }
                self.command = None;
                t.stage = Stage::SolidsBox;
            }
            Stage::SolidsBox => {
                // The plate's top face selected, then Box from the ribbon: a box joined there.
                t.report["top_before_box"] = json!(self.top_z());
                self.select(Some(Selection { obj: "Pocket".into(), sub: Some("Face5".into()), face_id: 0 }));
                self.start_command(Op::Box);
                t.log("box on Pocket.Face5", json!({ "command": self.command.as_ref().map(|c| c.op.title()) }));
                t.stage = Stage::SolidsBoxShot;
            }
            Stage::SolidsBoxShot => {
                let Some(shot) = self.window_shot(ctx, &mut t, "10-box-dialog.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                t.log("box dialog", json!({ "window": shot, "request": self.command.as_ref().and_then(|c| c.request(None).ok()).map(|r| r.1) }));
                self.run_command();
                t.stage = Stage::SolidsBoxMade;
            }
            Stage::SolidsBoxMade => {
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let shot = self.capture(&t, "11-box.bmp");
                t.log("box made", json!({ "made": made, "type": kind, "top_z": self.top_z(), "dialog_open": self.command.is_some(), "error": self.error, "frame": shot }));
                if kind.as_deref() == Some("PartDesign::AdditiveBox") {
                    self.undo(false);
                }
                t.stage = Stage::SolidsRevolve;
            }
            Stage::SolidsRevolve => {
                t.log("box undone", json!({ "top_z": self.top_z(), "undo": self.tree.undo }));
                // A 30 x 10 rectangle on the body's XZ plane, from the Z axis out.
                let code = "import Sketcher\nbody = doc.getObject('Body')\nxz = [f for f in body.Origin.OriginFeatures if f.Role == 'XZ_Plane'][0]\nsk = body.newObject('Sketcher::SketchObject', 'Turned')\nsk.AttachmentSupport = [(xz, '')]\nsk.MapMode = 'FlatFace'\npts = [(0, 0), (30, 0), (30, 10), (0, 10)]\nfor i in range(4):\n    a, b = pts[i], pts[(i + 1) % 4]\n    sk.addGeometry(Part.LineSegment(App.Vector(a[0], a[1], 0), App.Vector(b[0], b[1], 0)))\nfor i in range(4):\n    sk.addConstraint(Sketcher.Constraint('Coincident', i, 2, (i + 1) % 4, 1))\n";
                self.request("script", json!({ "code": code, "title": "Sketch to turn" }), Pending::Edit);
                t.stage = Stage::SolidsAxis;
            }
            Stage::SolidsAxis if self.command.is_none() => {
                self.select(Some(Selection { obj: "Turned".into(), sub: None, face_id: 0 }));
                self.start_command(Op::Revolve);
                t.log("revolve with the sketch selected", json!({ "error": self.error, "wants_sketches": self.command.as_ref().map(|c| c.wants_sketches()) }));
                if self.command.is_none() {
                    t.stage = Stage::Done;
                }
            }
            Stage::SolidsAxis => {
                // The sketch's lines come from the worker; then its line on the Z axis is clicked.
                let picked = self.selftest_click_line("Turned", |p| p.x.abs() < 1e-3 && p.y.abs() < 1e-3, ctx.pixels_per_point());
                if picked.is_none() && t.frames_idle < 60 {
                    self.selftest = Some(t);
                    return;
                }
                let request = self.command.as_ref().map(|c| c.request(None).map(|r| r.1));
                t.log("axis clicked", json!({ "picked": picked, "info": self.info, "request": format!("{request:?}") }));
                t.stage = if picked.is_some() { Stage::SolidsAxisShot } else { Stage::Done };
            }
            Stage::SolidsAxisShot => {
                // The preview (the worker's dry run) has come once the stage starts: nothing is busy.
                let Some(shot) = self.window_shot(ctx, &mut t, "12-revolve-dialog.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                t.log("revolve dialog", json!({ "window": shot, "preview": self.selftest_handle()["preview"] }));
                self.run_command();
                t.stage = Stage::SolidsRevolved;
            }
            Stage::SolidsRevolved => {
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let bbox = self.scene.as_ref().and_then(|s| s.data.bbox).map(|(lo, hi)| [lo.to_array(), hi.to_array()]);
                let shot = self.capture(&t, "13-revolved.bmp");
                t.log("revolve made", json!({ "made": made, "type": kind, "bbox": bbox, "dialog_open": self.command.is_some(), "error": self.error, "frame": shot }));
                if kind.as_deref() == Some("PartDesign::Revolution") {
                    self.undo(false);
                }
                t.stage = Stage::WheelSketch;
            }
            Stage::WheelSketch => {
                // The sketch selected, Alt held with the pointer in the middle of the view.
                self.select(Some(Selection { obj: "Turned".into(), sub: None, face_id: 0 }));
                let at = self.view_rect.map_or(egui::pos2(400.0, 300.0), |r| r.center());
                t.edge_at = Some(at);
                t.inject.events.extend([egui::Event::PointerMoved(at), egui::Event::ModifiersChanged(Modifiers::ALT)]);
                t.inject.focus = true;
                t.stage = Stage::WheelSketchUp;
            }
            Stage::WheelSketchUp => {
                t.log("Alt held on the sketch", self.marking_state());
                if let Some(at) = t.edge_at {
                    t.inject.events.push(egui::Event::PointerMoved(at - egui::vec2(4.0, 60.0)));
                }
                t.stage = Stage::WheelSketchChoose;
            }
            Stage::WheelSketchChoose => {
                let Some(shot) = self.window_shot(ctx, &mut t, "14-wheel-sketch.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.marking_state();
                state["frame"] = json!(shot);
                t.log("pointer moved up", state);
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                t.stage = Stage::WheelSketchAxis;
            }
            Stage::WheelSketchAxis => {
                let mut state = self.marking_state();
                state["command"] = json!(self.command.as_ref().map(|c| c.op.title()));
                let picked = self.selftest_click_line("Turned", |p| p.x.abs() < 1e-3 && p.y.abs() < 1e-3, ctx.pixels_per_point());
                if picked.is_none() && t.frames_idle < 60 {
                    self.selftest = Some(t);
                    return;
                }
                state["axis"] = json!(picked);
                t.log("Alt let go, axis clicked", state);
                let key = |down| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: down, repeat: false, modifiers: Modifiers::NONE };
                t.inject.events.extend([egui::Event::Text("180".into()), key(true), key(false)]);
                t.stage = Stage::WheelSketchTyped;
            }
            Stage::WheelSketchTyped => {
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let angle = self.props.as_ref().and_then(|p| p["props"].as_array()?.iter().find(|q| q["name"] == "Angle").map(|q| q["text"].clone()));
                if kind.is_some() && angle.is_none() && t.frames_idle < 30 {
                    self.selftest = Some(t); // the properties of what was made are on their way
                    return;
                }
                t.log("180 typed, Enter", json!({ "made": made, "type": kind, "angle": angle, "dialog_open": self.command.is_some(), "error": self.error }));
                if kind.as_deref() == Some("PartDesign::Revolution") {
                    self.undo(false);
                }
                t.stage = Stage::WheelNothing;
            }
            Stage::WheelNothing => {
                self.select(None);
                let at = self.view_rect.map_or(egui::pos2(400.0, 300.0), |r| r.center());
                t.edge_at = Some(at);
                t.inject.events.extend([egui::Event::ModifiersChanged(Modifiers::NONE), egui::Event::PointerMoved(at), egui::Event::ModifiersChanged(Modifiers::ALT)]);
                t.stage = Stage::WheelNothingLeft;
            }
            Stage::WheelNothingLeft => {
                t.log("Alt held, nothing selected", self.marking_state());
                if let Some(at) = t.edge_at {
                    t.inject.events.push(egui::Event::PointerMoved(at - egui::vec2(60.0, 4.0)));
                }
                t.stage = Stage::WheelNothingChoose;
            }
            Stage::WheelNothingChoose => {
                let Some(shot) = self.window_shot(ctx, &mut t, "15-wheel-nothing.bmp") else {
                    self.selftest = Some(t);
                    return;
                };
                let mut state = self.marking_state();
                state["frame"] = json!(shot);
                t.log("pointer moved left", state);
                t.inject.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
                t.stage = Stage::WheelNothingType;
            }
            Stage::WheelNothingType => {
                let mut state = self.marking_state();
                state["command"] = json!(self.command.as_ref().map(|c| c.op.title()));
                t.log("Alt let go", state);
                let key = |down| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: down, repeat: false, modifiers: Modifiers::NONE };
                t.inject.events.extend([egui::Event::Text("15".into()), key(true), key(false)]);
                t.stage = Stage::WheelNothingTyped;
            }
            Stage::WheelNothingTyped => {
                let made = self.selection.as_ref().map(|s| s.obj.clone());
                let kind = made.as_ref().and_then(|m| self.tree.nodes.get(m)).map(|n| n.kind.clone());
                let length = self.props.as_ref().and_then(|p| p["props"].as_array()?.iter().find(|q| q["name"] == "Length").map(|q| q["text"].clone()));
                if kind.is_some() && length.is_none() && t.frames_idle < 30 {
                    self.selftest = Some(t);
                    return;
                }
                t.log("15 typed, Enter", json!({ "made": made, "type": kind, "length": length, "dialog_open": self.command.is_some(), "error": self.error }));
                t.inject.focus = false;
                if kind.as_deref() == Some("Part::Box") {
                    self.undo(false);
                }
                t.stage = Stage::Done;
            }
            Stage::Done => {
                t.finish();
                self.modified = false; // nothing to ask about when the test closes the window
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        self.selftest = Some(t);
    }

    /// A picture of the whole window as egui drew it, overlays and all, written to `name`: asked
    /// for in one frame, it comes with a later one (None until then), then its path or null.
    fn window_shot(&self, ctx: &egui::Context, t: &mut SelfTest, name: &str) -> Option<Value> {
        if !t.shot_asked {
            t.shot_asked = true;
            let (slot, c) = (t.window.clone(), ctx.clone());
            ctx.request_screenshot(move |image| {
                let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                *slot.lock().unwrap() = Some((image.size[0] as u32, image.size[1] as u32, rgba));
                c.request_repaint();
            });
            return None;
        }
        let Some((w, h, rgba)) = t.window.lock().unwrap().take() else {
            ctx.request_repaint();
            return None;
        };
        t.shot_asked = false;
        let path = t.dir.join(name);
        Some(json!(write_bmp(&path, w, h, &rgba).is_ok().then(|| path.to_string_lossy().to_string())))
    }

    /// The scene's instances the selection lights, sorted: the selected object's, or those of
    /// everything in the selected component.
    fn selected_instances(&self) -> Vec<u32> {
        let (Some(sel), Some(scene)) = (&self.selection, &self.scene) else { return Vec::new() };
        if let Some(&i) = scene.by_obj.get(&sel.obj) {
            return vec![i];
        }
        let mut out: Vec<u32> = self.tree.descendants(&sel.obj).into_iter().filter_map(|o| scene.by_obj.get(o).copied()).collect();
        out.sort_unstable();
        out
    }

    /// The frame the view draws now, at `size` pixels.
    fn frame(&self, size: (u32, u32), background: [f64; 3]) -> Frame {
        let selected_instances = self.selected_instances();
        let grid = self
            .show_grid
            // Nothing drawn yet in this document (all hidden, or empty): a 100 mm square.
            .then(|| self.ground.unwrap_or((Vec3::new(-50.0, -50.0, 0.0), Vec3::new(50.0, 50.0, 0.0))))
            .map(|(lo, hi)| GroundGrid::around(lo, hi).for_scale(self.camera.px_per_unit(size.1 as f32)));
        let mut drawn = self.drawn_box();
        if let Some(g) = grid {
            // The square is drawn a little past its outline.
            let h = g.half * 1.01;
            drawn = (drawn.0.min(Vec3::new(-h, -h, 0.0)), drawn.1.max(Vec3::new(h, h, 0.0)));
        }
        if self.studio_light
            && !self.blueprint
            && let Some((lo, hi)) = self.renderer.floor_box()
        {
            drawn = (drawn.0.min(lo), drawn.1.max(hi));
        }
        Frame {
            view_proj: self.camera.view_proj(size.0 as f32 / size.1.max(1) as f32, drawn),
            forward: self.camera.forward(),
            selected_face: self.selection.as_ref().map_or(0, |s| s.face_id),
            selected_instances,
            show_edges: self.show_edges,
            edge_width: self.edge_width,
            palette: self.palette,
            background,
            grid,
            labels: Vec::new(),
            clouds: self.scan_draws(),
            scan_display: self.scans.display,
            studio: self.studio_light,
            blueprint: self.blueprint,
            eye: self.camera.eye(),
            ortho: self.camera.ortho,
        }
    }

    /// The colour at the bottom of the view.
    fn background(&self, dark: bool) -> [f64; 3] {
        if self.blueprint {
            BLUEPRINT
        } else if dark {
            [0.035, 0.04, 0.05]
        } else {
            BACKGROUND
        }
    }

    /// The scene's box, or the camera's own sphere while there is no scene.
    fn drawn_box(&self) -> (Vec3, Vec3) {
        self.model_box().unwrap_or_else(|| {
            let r = Vec3::splat(self.camera.radius);
            (self.camera.target - r, self.camera.target + r)
        })
    }

    /// Redraw the view with the current selection (the self-test captures between frames).
    fn render_now(&mut self) {
        if let Some(size) = self.renderer.size() {
            let f = self.frame(size, self.background(false));
            self.renderer.render(size, &f);
        }
    }

    /// What the scene and the current view cost, for the self-test report.
    fn perf(&mut self) -> Value {
        let Some(size) = self.renderer.size() else { return Value::Null };
        let f = self.frame(size, self.background(false));
        let frame_ms = self.renderer.bench(size, &f, 30);
        let s = self.renderer.stats;
        json!({
            "build_ms": self.scene.as_ref().map(|s| s.build_ms),
            "load": self.last_load,
            "upload_ms": s.upload_ms,
            "gpu_bytes": s.gpu_bytes,
            "drawn_instances": s.drawn_instances,
            "drawn_triangles": s.drawn_triangles,
            "drawn_points": s.drawn_points,
            "scan_gpu_bytes": self.renderer.cloud_bytes(),
            "triangles": self.scene.as_ref().map(|s| s.data.triangles()),
            "frame_ms": frame_ms,
            "size": [size.0, size.1],
        })
    }
}

// ---- the agent: tool calls from the MCP bridge, and their feed -------------------------

impl App {
    fn agent_calls(&mut self, ctx: &egui::Context) {
        let calls: Vec<Call> = match &self.bridge {
            Ok(b) => b.calls.try_iter().collect(),
            Err(_) => return,
        };
        for call in calls {
            self.agent_call(ctx, call);
        }
    }

    fn agent_call(&mut self, ctx: &egui::Context, call: Call) {
        self.feed.push(FeedEntry {
            tool: call.tool.clone(),
            args: if call.args.as_object().is_some_and(|m| !m.is_empty()) { call.args.to_string() } else { String::new() },
            started: Instant::now(),
            at: self.started.elapsed().as_secs_f64(),
            status: Status::Running,
            took: None,
            text: String::new(),
            images: Vec::new(),
        });
        let entry = self.feed.len() - 1;
        if self.agent_paused {
            let text = "The person watching VibeCAD paused the agent; nothing was done. Wait for them, or ask them in the chat.";
            return self.answer_agent(ctx, call, entry, Status::Refused, ToolResult::err(text));
        }
        let a = &call.args;
        let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
        let ready = self.freecad.is_some() && self.worker_error.is_none();
        // The request that answers the call, when another must answer first (see `AgentJob`).
        let mut then = None;
        // (worker command, its arguments, how its reply is handled in the window)
        let job = match call.tool.as_str() {
            "get_status" => {
                let status = json!({
                    "document": self.doc_label,
                    "path": self.doc_path.as_ref().map(|p| p.to_string_lossy()),
                    "unsaved_edits": self.modified,
                    "freecad": self.freecad,
                    "freecad_error": self.worker_error,
                    "loading_scene": self.loading.is_some(),
                    "selection": self.selection.as_ref().map(|s| json!({ "object": s.obj, "sub": s.sub })),
                    "paused": self.agent_paused,
                    "project": self.project_status(),
                });
                return self.answer_agent(ctx, call, entry, Status::Done, ToolResult::ok(status.to_string()));
            }
            _ if !ready => Err("FreeCAD is not running in the window yet (or it stopped)".to_string()),
            "open_document" if self.modified => Err("the window has unsaved edits; ask the person to save or discard them".into()),
            "open_document" => Ok(self.open(PathBuf::from(s("path")))),
            _ if self.doc_label.is_none() => Err("no document is open; use open_document or ask the person".to_string()),
            "save" if self.viewing_version().is_some() && a["path"].as_str().is_none_or(str::is_empty) => {
                Err("the open document is an older version's read-only copy; ask the person, or save it with path to another file".into())
            }
            "get_tree" => Ok(self.request("tree", json!({}), Pending::AgentQuery)),
            "get_properties" => Ok(self.request("props", json!({ "obj": s("object") }), Pending::AgentQuery)),
            "get_sketch" => Ok(self.request("sketch", json!({ "obj": s("object"), "outlines": true }), Pending::AgentQuery)),
            "new_sketch" => agent_plane(&a["plane"])
                .map(|plane| self.request("new_sketch", json!({ "plane": plane, "context": a["body"], "outlines": true }), Pending::Edit)),
            "sketch_edit" => {
                let mut args = a.clone();
                if let Some(m) = args.as_object_mut() {
                    m.remove("object");
                    m.insert("obj".into(), json!(s("object")));
                    m.insert("outlines".into(), json!(true));
                }
                let dry = a["dry_run"].as_bool() == Some(true);
                Ok(self.request("sketch_edit", args, if dry { Pending::AgentQuery } else { Pending::Edit }))
            }
            "extrude" => match a["distance"].as_f64() {
                Some(d) => Ok(self.request(
                    "extrude",
                    json!({ "obj": s("object"), "sub": a["face"], "distance": d, "symmetric": a["symmetric"] }),
                    Pending::Edit,
                )),
                None => Err("distance: a number of mm, negative to cut".into()),
            },
            "revolve" => agent_ref(&a["axis"], "edge").map(|axis| {
                let args = json!({ "obj": s("object"), "sub": a["face"], "axis": axis, "angle": a["angle"].as_f64().unwrap_or(360.0), "cut": a["cut"] });
                self.request("revolve", args, Pending::Edit)
            }),
            "loft" => match a["sections"].as_array() {
                Some(list) => list.iter().map(|v| agent_ref(v, "face")).collect::<Result<Vec<_>, _>>().map(|sections| {
                    self.request("loft", json!({ "sections": sections, "ruled": a["ruled"], "closed": a["closed"], "cut": a["cut"] }), Pending::Edit)
                }),
                None => Err("sections: a list of {object} (sketches) or {object, face}, in order".into()),
            },
            "sweep" => match a["path"]["object"].as_str() {
                Some(o) => {
                    let path = json!({ "obj": o, "subs": a["path"]["edges"] });
                    Ok(self.request("sweep", json!({ "obj": s("object"), "sub": a["face"], "path": path, "frenet": a["frenet"], "cut": a["cut"] }), Pending::Edit))
                }
                None => Err("path: {object} for a sketch, or {object, edges: [\"Edge3\", ...]}".into()),
            },
            "primitive" => {
                let plane = if a["plane"].is_null() { Ok(Value::Null) } else { agent_plane(&a["plane"]) };
                plane.map(|plane| {
                    let mut args = json!({ "kind": s("kind"), "plane": plane, "mode": a["mode"], "context": a["body"] });
                    for key in ["length", "width", "height", "radius", "radius2"] {
                        args[key] = a[key].clone();
                    }
                    self.request("primitive", args, Pending::Edit)
                })
            }
            "set_property" | "set_properties" => {
                let changes = match a.get("dry_run") {
                    None | Some(Value::Bool(_)) if call.tool == "set_property" => Ok(vec![a.clone()]),
                    None | Some(Value::Bool(_)) => agent_changes(a),
                    Some(other) => Err(format!("dry_run is true or false, not {other}")),
                };
                changes.and_then(|c| c.iter().map(worker_change).collect::<Result<Vec<_>, _>>()).map(|changes| {
                    if a["dry_run"].as_bool() == Some(true) {
                        self.request("set_props", json!({ "changes": changes, "dry_run": true }), Pending::AgentQuery)
                    } else {
                        self.request("set_props", json!({ "changes": changes }), Pending::Edit)
                    }
                })
            }
            "validate" => {
                let mut args = a.clone();
                if let Some(m) = args.as_object_mut()
                    && !m.contains_key("sections")
                {
                    m.insert("sections".into(), json!(4)); // the first places come with a picture
                }
                Ok(self.request("validate", args, Pending::AgentQuery))
            }
            "run_script" => match (a["code"].as_str(), a.get("dry_run")) {
                (None, _) => Err("code: give the script's Python source".into()),
                (_, Some(other)) if !other.is_boolean() => Err(format!("dry_run is true or false, not {other}")),
                (Some(code), dry) => {
                    let dry = dry == Some(&Value::Bool(true));
                    let args = json!({ "code": code, "params": a["params"], "title": a["title"], "dry_run": dry });
                    Ok(self.request("script", args, if dry { Pending::AgentQuery } else { Pending::Edit }))
                }
            },
            "save" => self.agent_save_path(a).map(|p| self.save_to(p)),
            "undo" => Ok(self.undo(false)),
            "redo" => Ok(self.undo(true)),
            "snapshot" => Ok(self.request("snapshot", json!({ "label": a["label"] }), Pending::AgentQuery)),
            "get_timeline" => Ok(self.request("timeline", json!({ "body": a["body"] }), Pending::AgentQuery)),
            "slice" | "diff" => {
                let mut args = a.clone();
                if let Some(m) = args.as_object_mut() {
                    m.remove("outlines");
                }
                match a["before"].as_str().and_then(|b| b.strip_prefix("commit:")) {
                    None => Ok(self.request(&call.tool, args, Pending::AgentQuery)),
                    Some(rev) => self.version_of(rev).map(|path| {
                        then = Some((call.tool.clone(), args));
                        self.request("load_version", json!({ "path": path.to_string_lossy(), "label": rev }), Pending::AgentQuery)
                    }),
                }
            }
            other => Err(format!("unknown tool {other}")),
        };
        match job {
            Ok(Some(id)) => {
                let outlines = a["outlines"].as_bool() == Some(true);
                let person_unsaved = self.modified && !self.agent_changed_since_save;
                self.agent_jobs.insert(id, AgentJob { call, entry, outlines, then, person_unsaved });
            }
            Ok(None) => self.answer_agent(ctx, call, entry, Status::Failed, ToolResult::err("FreeCAD is not running in the window")),
            Err(e) => self.answer_agent(ctx, call, entry, Status::Failed, ToolResult::err(e)),
        }
    }

    /// Where the agent's `save` writes: the document's own file, or the absolute .FCStd path
    /// it gave, which may replace another file only with `overwrite`.
    fn agent_save_path(&self, a: &Value) -> Result<PathBuf, String> {
        let Some(given) = a["path"].as_str().filter(|p| !p.is_empty()) else {
            return match &self.doc_path {
                Some(d) if project_panel::in_version_copy(d) => Err("the open document is an older version's read-only copy: save it with path to another file".into()),
                Some(d) => Ok(d.clone()),
                None => Err("the document has no file yet: give a path".to_string()),
            };
        };
        let p = with_default_extension(PathBuf::from(given), "FCStd");
        if !p.is_absolute() {
            return Err(format!("{given} is not an absolute path"));
        }
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("fcstd")) {
            return Err(format!("{given}: a FreeCAD document is saved as .FCStd"));
        }
        if project_panel::in_version_copy(&p) {
            return Err(format!("{} is an older version's read-only copy: save to another path", p.display()));
        }
        if p.exists() && Some(&p) != self.doc_path.as_ref() && a["overwrite"].as_bool() != Some(true) {
            return Err(format!("{} exists and is not this document's file; pass overwrite: true to replace it", p.display()));
        }
        Ok(p)
    }

    /// The worker answered a call of the agent: shape the reply for it, pictures included.
    fn finish_agent(&mut self, ctx: &egui::Context, job: AgentJob, result: Result<&Value, &String>) {
        let AgentJob { call, entry, outlines, person_unsaved, .. } = job;
        if let Ok(v) = result
            && changes_document(&call)
            && v["document_changed"].as_bool() != Some(false)
        {
            self.agent_changed_since_save = true;
            self.agent_edited(person_unsaved);
        }
        let v = match result {
            Err(e) => return self.answer_agent(ctx, call, entry, Status::Failed, ToolResult::err(e.clone())),
            Ok(v) => {
                let mut v = v.clone();
                if let Some(m) = v.as_object_mut() {
                    m.remove("id");
                    m.remove("ok");
                }
                v
            }
        };
        let mut out = ToolResult::ok(String::new());
        match call.tool.as_str() {
            "slice" => {
                out.images.extend(agent::render_slices(&v, 1024));
                let data = if outlines { v.clone() } else { agent::without_outlines(&v) };
                out.text = format!("{}\n{data}", agent::slice_legend(&v));
            }
            "diff" => {
                if let Some(p) = agent::render_sections(&v["sections"], 1200) {
                    out.images.push(p);
                    out.text = "Picture: cuts through the centre of the changed region, normal to x, y and z (left to right; \
                                planes (y, z), (x, z), (x, y)), with v up, each at its own scale. Grey: in both states, green: added, red: removed.\n"
                        .into();
                }
                out.text.push_str(&agent::without_outlines(&v).to_string());
            }
            "get_sketch" | "new_sketch" | "sketch_edit" => {
                let sk = if call.tool == "get_sketch" { &v } else { &v["sketch"] };
                if let Some(p) = agent::render_sketch(sk, 720) {
                    out.images.push(p);
                    out.text = format!("{}\n", agent::sketch_legend(sk));
                }
                let data = if outlines { v.clone() } else { agent::without_profile_outlines(&v) };
                out.text.push_str(&data.to_string());
            }
            "validate" => {
                if let Some((picture, legend)) = agent::render_places(&v, 384) {
                    out.images.push(picture);
                    out.text = legend + "\n";
                }
                out.text.push_str(&agent::without_sections(&v).to_string());
            }
            "open_document" => out.text = format!("{v}\nThe window is loading the document's shapes now."),
            _ => out.text = v.to_string(),
        }
        self.answer_agent(ctx, call, entry, Status::Done, out);
    }

    fn answer_agent(&mut self, ctx: &egui::Context, call: Call, entry: usize, status: Status, mut result: ToolResult) {
        let note = self.agent_note.trim().to_string();
        if !note.is_empty() {
            result.text.push_str(&format!("\n\n[Note from the person watching in VibeCAD: {note}]"));
            self.note_sent = Some(note);
            self.agent_note.clear();
        }
        if let Some(e) = self.feed.get_mut(entry) {
            e.status = status;
            e.took = Some(e.started.elapsed());
            e.text = result.text.chars().take(6000).collect();
            e.images = result
                .images
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let img = egui::ColorImage::from_rgb([p.width, p.height], &p.rgb);
                    ctx.load_texture(format!("agent-{entry}-{i}"), img, egui::TextureOptions::LINEAR)
                })
                .collect();
        }
        call.answer(result);
    }

    fn feed_panel(&mut self, ui: &mut egui::Ui) {
        if self.agent_paused {
            ui.colored_label(Color32::from_rgb(214, 140, 40), "Paused: the agent's calls are refused (AGENTIC → Pause).");
        }
        if let Err(e) = &self.bridge {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        ui.label(egui::RichText::new("Note to the agent, sent with its next result:").small().weak());
        ui.add(egui::TextEdit::multiline(&mut self.agent_note).desired_rows(2).desired_width(f32::INFINITY).hint_text("e.g. the hole should go through the flange"));
        if let Some(n) = &self.note_sent {
            ui.label(egui::RichText::new(format!("sent: {n}")).small().weak());
        }
        ui.separator();
        if self.feed.is_empty() {
            ui.weak("No calls yet. Connect an agent: AGENTIC → Copy setup, then run the command in a terminal.");
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            for (i, e) in self.feed.iter().enumerate() {
                ui.horizontal(|ui| {
                    let (text, color) = match e.status {
                        Status::Running => ("…", ui.visuals().selection.bg_fill),
                        Status::Done => ("ok", Color32::from_rgb(40, 150, 80)),
                        Status::Failed => ("error", Color32::LIGHT_RED),
                        Status::Refused => ("paused", Color32::from_rgb(214, 140, 40)),
                    };
                    if e.status == Status::Running {
                        ui.spinner();
                    } else {
                        ui.label(egui::RichText::new(text).small().color(color));
                    }
                    ui.label(egui::RichText::new(format!("{:.1}s", e.at)).small().weak());
                    ui.strong(&e.tool);
                    if let Some(t) = e.took {
                        ui.label(egui::RichText::new(format!("{} ms", t.as_millis())).small().weak());
                    }
                });
                if !e.args.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(&e.args).monospace().small()).truncate()).on_hover_text(&e.args);
                }
                for tex in &e.images {
                    let w = ui.available_width().min(tex.size_vec2().x);
                    let img = egui::Image::from_texture(egui::load::SizedTexture::from_handle(tex)).max_width(w);
                    ui.add(img).on_hover_text("What the agent got: same scale in every tile; grey both states, green added, red removed");
                }
                if !e.text.is_empty() {
                    egui::CollapsingHeader::new(egui::RichText::new("result").small()).id_salt(("feed", i)).show(ui, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&e.text).monospace().small()).wrap());
                    });
                }
                ui.separator();
            }
        });
    }
}

/// The view's light background: plain white, as Fusion's default (its "Photo Booth" scene).
const BACKGROUND: [f64; 3] = [1.0, 1.0, 1.0];
/// Blueprint paper, a deep cyanotype blue.
const BLUEPRINT: [f64; 3] = [0.09, 0.25, 0.48];

/// The plane of the agent's `new_sketch` ({object, face} | {object} | {base}), as the worker
/// takes a reference ({obj, sub} | {base}).
fn agent_plane(p: &Value) -> Result<Value, String> {
    if let Some(b) = p["base"].as_str() {
        return Ok(json!({ "base": b }));
    }
    match p["object"].as_str() {
        Some(o) => Ok(json!({ "obj": o, "sub": p["face"].as_str().unwrap_or("") })),
        None => Err("plane: {base: \"XY\" | \"XZ\" | \"YZ\"}, or {object, face} for a flat face, or {object} for a construction plane".into()),
    }
}

/// An origin axis or an element as the agent gives it ({base} | {object, <element>} | {object}),
/// as the worker takes a reference ({base} | {obj, sub} | {obj}); `element` names the key.
fn agent_ref(p: &Value, element: &str) -> Result<Value, String> {
    if let Some(b) = p["base"].as_str() {
        return Ok(json!({ "base": b }));
    }
    match (p["object"].as_str(), p[element].as_str()) {
        (Some(o), Some(sub)) => Ok(json!({ "obj": o, "sub": sub })),
        (Some(o), None) => Ok(json!({ "obj": o })),
        (None, _) => Err(format!("give {{base}} or {{object, {element}}}")),
    }
}

/// The `changes` of the agent's `set_properties`.
fn agent_changes(a: &Value) -> Result<Vec<Value>, String> {
    match a["changes"].as_array() {
        Some(c) if !c.is_empty() => Ok(c.clone()),
        _ => Err("changes: give at least one {object, property, value or expression}".into()),
    }
}

/// One change as the agent gives it ({object, property, value | expression}), as the worker's
/// `set_props` takes it ({obj, prop, value | expression}).
fn worker_change(c: &Value) -> Result<Value, String> {
    let (Some(obj), Some(prop)) = (c["object"].as_str(), c["property"].as_str()) else {
        return Err(format!("a change needs object and property: {c}"));
    };
    match (c.get("value"), c.get("expression")) {
        (Some(v), None) => Ok(json!({ "obj": obj, "prop": prop, "value": v })),
        (None, Some(Value::String(e))) => Ok(json!({ "obj": obj, "prop": prop, "expression": e })),
        (None, Some(_)) => Err(format!("{obj}.{prop}: an expression is a string (\"\" clears it)")),
        _ => Err(format!("{obj}.{prop}: give either a value or an expression")),
    }
}

/// Whether an agent's call changes the document (a dry run does not).
fn changes_document(call: &Call) -> bool {
    let dry = call.args["dry_run"].as_bool() == Some(true);
    match call.tool.as_str() {
        "new_sketch" | "extrude" | "revolve" | "loft" | "sweep" | "primitive" | "undo" | "redo" => true,
        "sketch_edit" | "set_property" | "set_properties" | "run_script" => !dry,
        _ => false,
    }
}

fn start_worker(ctx: &egui::Context) -> Worker {
    let ctx = ctx.clone();
    Worker::start(move || ctx.request_repaint())
}

/// Save dialogs on Linux do not add the extension of the chosen filter.
fn with_default_extension(p: PathBuf, ext: &str) -> PathBuf {
    if p.extension().is_some() { p } else { p.with_extension(ext) }
}

enum TreeAction {
    Select(String),
    /// Make the component active, or leave it when it is.
    Activate(String),
    /// Make these objects visible.
    Show(Vec<String>),
    Visible(String, bool),
    EditSketch(String),
}

impl App {
    /// The settings as they are now, for the profile.
    fn settings(&self) -> Settings {
        Settings {
            navigation: self.navigation,
            show_edges: self.show_edges,
            edge_width: self.edge_width,
            palette: self.palette,
            studio_light: self.studio_light,
            blueprint: self.blueprint,
            show_grid: self.show_grid,
            show_log: self.show_log,
            show_check: self.validation.show,
            ortho: self.camera.ortho,
            tab: self.tab,
            window_size: self.window_size,
            maximized: self.maximized,
            scan_display: self.scans.display,
            show_project: self.show_project,
        }
    }

    /// A FreeCAD tab's only words: the last error, over the bottom of the view; a click on it
    /// lets it go.
    fn attached_status(&mut self, ctx: &egui::Context) {
        let (Some(view), Some(error)) = (self.view_rect, self.error.clone()) else { return };
        egui::Area::new(egui::Id::unique("attached-error"))
            .fixed_pos(view.left_bottom() + egui::vec2(10.0, -34.0))
            .show(ctx, |ui| {
                let text = egui::RichText::new(error).color(egui::Color32::from_rgb(255, 120, 110));
                let r = egui::Frame::popup(ui.style()).show(ui, |ui| ui.add(egui::Label::new(text).sense(egui::Sense::click())));
                if r.inner.clicked() {
                    self.error = None;
                }
            });
    }

    /// Follow the window's size and keep the settings.
    fn keep_settings(&mut self, ctx: &egui::Context) {
        let (maximized, inner) = ctx.input(|i| (i.viewport().maximized, i.viewport().inner_rect));
        if let Some(m) = maximized {
            self.maximized = m;
        }
        // Minimized windows report a tiny or empty size; keep the last real one.
        if let Some(r) = inner.filter(|r| !self.maximized && r.width() >= 200.0 && r.height() >= 200.0) {
            self.window_size = [r.width().round(), r.height().round()];
        }
        let (wait, problem) = self.profile.keep(self.settings(), Instant::now());
        if let Some(w) = wait {
            ctx.request_repaint_after(w);
        }
        if problem.is_some() {
            self.error = problem;
        }
    }
}

impl eframe::App for App {
    /// The self-test's keys and pointer, given to egui as the window's own input.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(tab) = self.attached.as_mut() {
            tab.pull(ctx, &self.worker.events, raw);
        }
        if let Some(t) = self.selftest.as_mut() {
            if t.inject.focus {
                raw.focused = true;
            }
            raw.events.append(&mut t.inject.events);
        }
    }

    fn on_exit(&mut self) {
        self.profile.keep(self.settings(), Instant::now());
        if let Some(e) = self.profile.flush() {
            eprintln!("{e}");
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && self.selftest.is_none() && !self.may_discard() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.handle_events(&ctx);
        self.poll_scans();
        if self.attached.is_some() {
            egui::CentralPanel::no_frame().show(ui, |ui| self.viewport(ui));
            self.attached_status(&ctx);
            if self.busy() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            if let Some(tab) = self.attached.as_mut() {
                tab.after_pass(&ctx);
            }
            return;
        }
        self.agent_calls(&ctx);
        self.project_tick();
        self.take_added();
        self.reload_if_changed_on_disk();
        self.shortcuts(&ctx);
        self.open_dropped(&ctx);
        egui::Panel::top("ribbon").show(ui, |ui| self.ribbon(ui));
        egui::Panel::bottom("status").resizable(false).show(ui, |ui| self.status_panel(ui));
        self.project_screen_tick();
        if self.home.shown {
            egui::CentralPanel::default().show(ui, |ui| self.home_page(ui));
            self.drop_hint(&ctx);
            self.keep_settings(&ctx);
            if self.busy() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            return;
        }
        if !self.tree.history.is_empty() {
            egui::Panel::bottom("timeline").resizable(false).show(ui, |ui| self.timeline_panel(ui));
        }
        if self.project.is_some() && self.show_project {
            egui::Panel::left("project").resizable(true).default_size(250.0).min_size(180.0).show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.project_panel(ui));
            });
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.viewport(ui));
        self.keep_thumbnail(&ctx);
        self.overlays(&ctx);
        self.drop_hint(&ctx);
        self.keep_settings(&ctx);
        if self.selftest.is_some() {
            self.selftest_step(&ctx);
            ctx.request_repaint();
        }
        if self.busy() || !self.agent_jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: &str, children: &[&str]) -> Node {
        Node { label: String::new(), kind: kind.into(), children: children.iter().map(|c| c.to_string()).collect(), visible: true, error: false, plane: None, tip: None, scan: None }
    }

    #[test]
    fn the_timeline_holds_what_bodies_are_built_from_in_order() {
        let mut t = Tree { roots: vec!["Part".into(), "Box".into()], ..Default::default() };
        for (name, kind, children) in [
            ("Part", "App::Part", &["Body", "Body001"][..]),
            ("Body", BODY, &["Pad", "Pocket"]),
            ("Pad", "PartDesign::Pad", &["Sketch"]),
            ("Sketch", "Sketcher::SketchObject", &[]),
            ("Pocket", "PartDesign::Pocket", &["Sketch001"]),
            ("Sketch001", "Sketcher::SketchObject", &[]),
            ("Body001", BODY, &["Fillet"]),
            ("Fillet", "PartDesign::Fillet", &[]),
            ("Box", "Part::Box", &[]),
        ] {
            t.nodes.insert(name.into(), node(kind, children));
        }
        t.build_history();
        assert_eq!(t.history, ["Sketch", "Pad", "Sketch001", "Pocket", "Fillet"]);
        assert_eq!(t.owner["Pocket"], "Body");
        assert_eq!(t.owner["Fillet"], "Body001");
        assert!(!t.owner.contains_key("Box") && !t.owner.contains_key("Body"));
    }

    #[test]
    fn a_selection_is_found_in_the_tree_through_its_groups_or_its_body() {
        let mut t = Tree { roots: vec!["Assembly".into()], ..Default::default() };
        for (name, kind, children) in [
            ("Assembly", "App::Part", &["Sub", "Body"][..]),
            ("Sub", "App::Part", &["Link"]),
            ("Link", "App::Link", &[]),
            ("Body", BODY, &["Pad"]),
            ("Pad", "PartDesign::Pad", &[]),
        ] {
            t.nodes.insert(name.into(), node(kind, children));
        }
        t.build_history();
        assert_eq!(t.row_path("Link").unwrap(), ["Assembly", "Sub", "Link"]);
        // A feature has no row of its own: its body's is shown.
        assert_eq!(t.row_path("Pad").unwrap(), ["Assembly", "Body"]);
        assert!(t.row_path("Gone").is_none());
    }

    #[test]
    fn a_click_selects_the_outermost_component_inside_the_active_one() {
        let mut t = Tree { roots: vec!["Nodes".into(), "Body".into()], ..Default::default() };
        for (name, kind, children) in [
            ("Nodes", "App::DocumentObjectGroup", &["Gantry"][..]),
            ("Gantry", "App::Part", &["Plate", "Carriage"]),
            ("Plate", "Part::Feature", &[]),
            ("Carriage", "App::Part", &["Shuttle", "Bearings"]),
            ("Shuttle", "Part::Feature", &[]),
            ("Bearings", "App::DocumentObjectGroup", &["Bearing"]),
            ("Bearing", "Part::Feature", &[]),
            ("Body", BODY, &["Pad"]),
            ("Pad", "PartDesign::Pad", &[]),
        ] {
            t.nodes.insert(name.into(), node(kind, children));
        }
        t.build_history();
        // A folder is not a component: the gantry is the outermost one.
        assert_eq!(t.component_for("Bearing", None).as_deref(), Some("Gantry"));
        assert_eq!(t.component_for("Bearing", Some("Gantry")).as_deref(), Some("Carriage"));
        // Inside the carriage nothing holds it but folders: the part itself is picked.
        assert_eq!(t.component_for("Bearing", Some("Carriage")), None);
        assert_eq!(t.component_for("Plate", Some("Gantry")), None);
        // Outside the active component the outermost one is picked.
        assert_eq!(t.component_for("Shuttle", Some("Other")).as_deref(), Some("Gantry"));
        // A part outside every component keeps its faces.
        assert_eq!(t.component_for("Pad", None), None);
        assert_eq!(t.parent_component("Carriage").as_deref(), Some("Gantry"));
        assert_eq!(t.parent_component("Gantry"), None);
        t.nodes.get_mut("Bearings").unwrap().visible = false;
        assert!(t.hidden_components().is_empty(), "a hidden folder inside a component stays hidden");
        t.nodes.get_mut("Carriage").unwrap().visible = false;
        t.nodes.get_mut("Nodes").unwrap().visible = false;
        assert_eq!(t.hidden_components(), ["Carriage", "Nodes"]);
        let mut all = t.descendants("Carriage");
        all.sort_unstable();
        assert_eq!(all, ["Bearing", "Bearings", "Carriage", "Shuttle"]);
    }
}
