//! A project on the home screen: its branches side by side, left to right, each commit a card
//! with a picture of the model as that commit has it, and for the commit picked, the parts it
//! changed, with what it added in green and what it removed in red.
//!
//! The model is the project's main document (its metafile's root). A picture is made in steps,
//! one commit at a time: the commit's files are written out (`Project::version_dir`, on a thread
//! of its own), the worker reads the document from there beside the open one and sends coarse
//! meshes (`version_meshes`), and those are drawn on the CPU (minirender.rs) on another thread.
//! Commit pictures are kept in the cache folder by commit: a commit never changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextWrapMode, pos2, vec2};
use serde_json::{Value, json};

use super::{App, Pending};
use crate::minirender::{self, Mesh};
use crate::project::{Graph, GraphCommit, Project};
use crate::recent;

/// Commit pictures and part pictures, in pixels (16:10), sharp at twice the screen's density.
const PICTURE: (usize, usize) = (304, 190);
const COLUMN: f32 = 172.0;
const LANE: f32 = 176.0;
const CARD_W: f32 = 152.0;
const CARD_PICTURE_H: f32 = 95.0;
const CARD_H: f32 = CARD_PICTURE_H + 40.0;
/// Commits drawn at most, newest kept.
const LIMIT: usize = 300;
const LANE_COLORS: [Color32; 6] = [
    Color32::from_rgb(0, 110, 210),
    Color32::from_rgb(230, 130, 20),
    Color32::from_rgb(40, 150, 80),
    Color32::from_rgb(160, 80, 190),
    Color32::from_rgb(200, 60, 90),
    Color32::from_rgb(20, 150, 160),
];

/// Where each commit is drawn: its lane (one per branch, the current one on top) and its column
/// (its place in time, oldest left).
#[derive(Debug, Default, PartialEq)]
pub struct Layout {
    pub lane: HashMap<String, usize>,
    pub column: HashMap<String, usize>,
    /// Each lane's branch; empty for commits of no branch left (a deleted branch merged in).
    pub lanes: Vec<String>,
}

/// Lanes: the current branch first, then main or master, then the others by name. A branch's
/// lane holds the commits on its first-parent line that no lane above holds, so a branch shows
/// from where it left the one it was made from.
pub fn layout(g: &Graph) -> Layout {
    let mut out = Layout::default();
    let parents: HashMap<&str, &GraphCommit> = g.commits.iter().map(|c| (c.id.as_str(), c)).collect();
    for (i, c) in g.commits.iter().enumerate() {
        out.column.insert(c.id.clone(), i);
    }
    let rank = |name: &str| (Some(name) != g.current.as_deref(), !matches!(name, "main" | "master"), name.to_string());
    let mut branches: Vec<&(String, String)> = g.branches.iter().collect();
    branches.sort_by_key(|(name, _)| rank(name));
    let mut starts: Vec<(String, String)> = branches.into_iter().cloned().collect();
    // Commits of no branch (a detached HEAD, or below a deleted branch's merge): a lane each.
    if let Some(head) = &g.head {
        starts.push((String::new(), head.clone()));
    }
    for c in g.commits.iter().rev() {
        starts.push((String::new(), c.id.clone()));
    }
    for (name, tip) in starts {
        let lane = out.lanes.len();
        let mut at = Some(tip.as_str());
        let mut took = false;
        while let Some(id) = at {
            let Some(c) = parents.get(id) else { break };
            if out.lane.contains_key(id) {
                break;
            }
            out.lane.insert(id.to_string(), lane);
            took = true;
            at = c.parents.first().map(String::as_str);
        }
        if took {
            out.lanes.push(name);
        }
    }
    out
}

enum Picture {
    Loading,
    Ready(egui::TextureHandle),
    Failed(String),
}

/// A part a commit changed, drawn with what it added and removed.
struct PartChange {
    label: String,
    change: String,
    delta_volume: Option<f64>,
    error: Option<String>,
    picture: Option<egui::TextureHandle>,
}

enum Changes {
    Loading,
    Ready(Vec<PartChange>),
    /// The commit before had no main document: everything in this one is new.
    AllNew,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// The picture of a commit.
    Picture(String),
    /// What a commit changed against its first parent.
    Diff(String),
}

impl Job {
    fn commit(&self) -> &str {
        match self {
            Job::Picture(c) | Job::Diff(c) => c,
        }
    }
}

enum Stage {
    /// The commit's files are being written out.
    Writing(Job),
    /// The worker reads the version: its reply's request id.
    Reading(Job, u64),
    /// The meshes are being drawn.
    Drawing,
}

/// The files written for a job: the version's main document and, for a diff, its first
/// parent's; `all_new` when the parent had no main document.
struct Written {
    doc: PathBuf,
    before: Option<PathBuf>,
    all_new: bool,
}

/// A changed part as drawn: label, change, change of volume, error, picture.
type DrawnPart = (String, String, Option<f64>, Option<String>, Option<Vec<u8>>);

/// What the threads hand back.
enum Done {
    Written(Job, Result<Written, String>),
    Picture(String, Vec<u8>),
    Parts(String, Vec<DrawnPart>),
    /// The drawing thread failed.
    NotDrawn(Job, String),
}

/// A job's files are written under the temporary folder, in a folder of its own that goes when
/// the job is done: a long history must not leave a copy of the project per commit behind.
const SCRATCH_PREFIX: &str = "vibecad-history-";

/// A job lost this many times (FreeCAD stopped while reading it) is not tried again: it may be
/// what stops FreeCAD.
const MAX_LOST: u8 = 2;

pub struct ProjectScreen {
    pub file: PathBuf,
    project: Project,
    graph: Graph,
    layout: Layout,
    /// The commit picked, and whether the graph was scrolled to it.
    selected: Option<String>,
    scroll_to: Option<String>,
    /// Pictures by the project's tree in the commit: commits that left the project as it was
    /// share theirs.
    pictures: HashMap<String, Picture>,
    /// Trees whose kept picture was looked for in the cache folder.
    looked: std::collections::HashSet<String>,
    changes: HashMap<String, Changes>,
    stage: Option<Stage>,
    /// The written files of the job being written, once they are out.
    ready: Option<Written>,
    /// The folder of the job under way.
    scratch: Option<PathBuf>,
    /// How many times each job was lost to FreeCAD stopping.
    lost: HashMap<String, u8>,
    /// Whether FreeCAD ran in the last frame.
    freecad: bool,
    /// The commits shown in the last frame, newest first: their pictures are made first.
    visible: Vec<String>,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    ctx: egui::Context,
    /// When HEAD was last looked at: a save here commits, and the graph follows.
    checked: std::time::Instant,
}

impl Drop for ProjectScreen {
    fn drop(&mut self) {
        if let Some(dir) = self.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// What a click on the project screen asks the app to do.
pub enum ProjectAction {
    /// Back to the list of projects and files.
    Leave,
    /// Open the project: its folder's main document.
    Open,
    /// Open a commit's version of the main document, read-only.
    OpenVersion(String),
    /// Pick documents to add to the project.
    AddFiles,
}

/// The first seven characters of a commit id.
fn short(id: &str) -> &str {
    &id[..7.min(id.len())]
}

impl ProjectScreen {
    pub fn open(file: &Path, ctx: &egui::Context) -> Result<Self, String> {
        let project = Project::open(file).map_err(|e| format!("cannot open the project {}: {e:#}", file.display()))?;
        let graph = project.graph(LIMIT).map_err(|e| format!("cannot read the history of {}: {e:#}", file.display()))?;
        let layout = layout(&graph);
        let (tx, rx) = mpsc::channel();
        let selected = graph.head.clone();
        prune_scratch();
        Ok(ProjectScreen {
            file: project.file.clone(),
            project,
            scroll_to: selected.clone(),
            selected,
            graph,
            layout,
            pictures: HashMap::new(),
            looked: Default::default(),
            changes: HashMap::new(),
            stage: None,
            ready: None,
            scratch: None,
            lost: HashMap::new(),
            freecad: false,
            visible: Vec::new(),
            tx,
            rx,
            ctx: ctx.clone(),
            checked: std::time::Instant::now(),
        })
    }

    pub fn name(&self) -> &str {
        &self.project.meta.name
    }

    /// The project's tree in a commit: the key of its picture.
    fn tree_of(&self, commit: &str) -> String {
        self.graph.commits.iter().find(|c| c.id == commit).map_or_else(|| commit.to_string(), |c| c.tree.clone())
    }

    /// A commit's picture is kept in the cache folder under this key.
    fn picture_key(&self, tree: &str) -> String {
        recent::commit_picture_key(&self.file, tree, self.project.meta.root.as_deref().unwrap_or(""))
    }

    fn picture(&self, commit: &str) -> Option<&Picture> {
        self.pictures.get(&self.tree_of(commit))
    }

    /// Read the history again when HEAD moved: a save here, a commit or a switch elsewhere.
    fn follow_head(&mut self) {
        if self.checked.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        self.checked = std::time::Instant::now();
        if self.project.head_id() == self.graph.head {
            return;
        }
        if let Ok(fresh) = Project::open(&self.file)
            && let Ok(graph) = fresh.graph(LIMIT)
        {
            // The commit picked stays picked, unless it was the newest: then the new one is.
            let keep = self.selected.as_ref().filter(|s| self.graph.head.as_ref() != Some(*s) && graph.commits.iter().any(|c| &c.id == *s)).cloned();
            if fresh.meta.root != self.project.meta.root {
                // Another main document: what was made of the old one does not stand.
                self.pictures.retain(|_, p| matches!(p, Picture::Loading));
                self.changes.retain(|_, c| matches!(c, Changes::Loading));
                self.looked.clear();
            }
            self.layout = layout(&graph);
            self.selected = keep.or_else(|| graph.head.clone());
            self.scroll_to = self.selected.clone();
            self.graph = graph;
            self.project = fresh;
        }
    }

    // ---- the pictures' steps ---------------------------------------------------------

    /// The pictures of the commits in view that were kept from an earlier visit: no FreeCAD needed.
    fn load_kept(&mut self) {
        let visible = std::mem::take(&mut self.visible);
        for id in &visible {
            let tree = self.tree_of(id);
            if self.pictures.contains_key(&tree) || !self.looked.insert(tree.clone()) {
                continue;
            }
            if let Some((w, h, rgba)) = recent::picture_file(&self.picture_key(&tree)).and_then(|f| recent::read_picture(&f)) {
                let tex = self.ctx.load_texture(format!("commit {tree}"), egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba), egui::TextureOptions::LINEAR);
                self.pictures.insert(tree, Picture::Ready(tex));
            }
        }
        self.visible = visible;
    }

    /// The next thing to make: the picked commit's changes first, then the pictures of the
    /// commits in view, newest first.
    fn wanted(&self) -> Option<Job> {
        if let Some(s) = &self.selected
            && !self.changes.contains_key(s)
        {
            return Some(Job::Diff(s.clone()));
        }
        self.visible.iter().find(|id| !self.pictures.contains_key(&self.tree_of(id))).map(|id| Job::Picture(id.clone()))
    }

    /// Start the next step when nothing is under way. `worker_ready`: FreeCAD runs.
    pub fn tick(&mut self, worker_ready: bool) {
        self.freecad = worker_ready;
        self.take_done();
        self.follow_head();
        self.load_kept();
        if self.stage.is_some() || !worker_ready {
            return;
        }
        let Some(job) = self.wanted() else { return };
        let Some(root) = self.project.meta.root.clone() else {
            let why = "the project names no main document: open one of its files and save it as the project's".to_string();
            self.fail(&job, why);
            return;
        };
        let parent = match &job {
            Job::Diff(c) => self.graph.commits.iter().find(|x| &x.id == c).and_then(|x| x.parents.first().cloned()),
            Job::Picture(_) => None,
        };
        if matches!(job, Job::Diff(_)) && parent.is_none() {
            self.changes.insert(job.commit().to_string(), Changes::AllNew);
            return; // the first commit: everything in it is new
        }
        match &job {
            Job::Picture(c) => {
                let tree = self.tree_of(c);
                self.pictures.insert(tree, Picture::Loading);
            }
            Job::Diff(c) => {
                self.changes.insert(c.clone(), Changes::Loading);
            }
        }
        let scratch = std::env::temp_dir().join(format!("{SCRATCH_PREFIX}{}-{}", std::process::id(), crate::worker::random_hex(1)));
        self.scratch = Some(scratch.clone());
        let (file, tx, ctx) = (self.file.clone(), self.tx.clone(), self.ctx.clone());
        self.ready = None;
        self.stage = Some(Stage::Writing(job.clone()));
        std::thread::spawn(move || {
            let written = (|| -> Result<Written, String> {
                let project = Project::open(&file).map_err(|e| format!("{e:#}"))?;
                let doc = scratch.join("version").join(&root);
                project.write_version(job.commit(), &scratch.join("version")).map_err(|e| format!("{e:#}"))?;
                if !doc.is_file() {
                    return Err(format!("{root} is not in version {}", short(job.commit())));
                }
                let mut out = Written { doc, before: None, all_new: false };
                if let Some(p) = &parent {
                    let before = scratch.join("parent").join(&root);
                    // A parent without the main document (the commit that added it): all new.
                    match project.write_version(p, &scratch.join("parent")) {
                        Ok(()) if before.is_file() => out.before = Some(before),
                        _ => out.all_new = true,
                    }
                }
                Ok(out)
            })();
            let _ = tx.send(Done::Written(job, written));
            ctx.request_repaint();
        });
    }

    /// The version's files are out and the worker is free: what to ask it.
    pub fn take_request(&mut self) -> Option<(Job, Value)> {
        self.take_done();
        let Some(Stage::Writing(job)) = &self.stage else { return None };
        let job = job.clone();
        let written = self.ready.take()?;
        let mut args = json!({ "path": written.doc.to_string_lossy() });
        if let Some(b) = written.before {
            args["before"] = json!(b.to_string_lossy());
        }
        Some((job, args))
    }

    pub fn asked(&mut self, job: Job, request: Option<u64>) {
        match request {
            Some(id) => self.stage = Some(Stage::Reading(job, id)),
            None => self.finish(&job, Err("FreeCAD is not running".into())),
        }
    }

    /// The request the screen waits for, so that a FreeCAD restart can be noticed.
    pub fn waiting_on(&self) -> Option<u64> {
        match &self.stage {
            Some(Stage::Reading(_, id)) => Some(*id),
            _ => None,
        }
    }

    /// The worker's request was lost (FreeCAD stopped or restarted): tried again later, unless
    /// it was lost before, as it may be what stops FreeCAD.
    pub fn lost(&mut self) {
        let Some(Stage::Reading(job, _)) = self.stage.take() else { return };
        self.clear_scratch();
        let key = format!("{job:?}");
        let n = self.lost.entry(key).or_insert(0);
        *n += 1;
        if *n >= MAX_LOST {
            self.fail(&job, "FreeCAD stopped while reading this version".into());
            return;
        }
        match job {
            Job::Picture(c) => {
                let tree = self.tree_of(&c);
                self.pictures.remove(&tree);
            }
            Job::Diff(c) => {
                self.changes.remove(&c);
            }
        }
    }

    /// The worker's meshes: draw them on a thread.
    pub fn meshes(&mut self, job: Job, v: Value) {
        self.clear_scratch();
        self.stage = Some(Stage::Drawing);
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let tree = self.tree_of(job.commit());
        let key = self.picture_key(&tree);
        std::thread::spawn(move || {
            let drawn = std::panic::catch_unwind(|| draw_job(&job, &v, &tree, &key));
            let _ = tx.send(drawn.unwrap_or_else(|_| Done::NotDrawn(job, "the picture could not be drawn".into())));
            ctx.request_repaint();
        });
    }

    /// The worker could not read the version.
    pub fn failed(&mut self, job: Job, why: String) {
        self.finish(&job, Err(why));
    }

    /// The job is over: its folder goes, and a failure is shown.
    fn finish(&mut self, job: &Job, result: Result<(), String>) {
        self.stage = None;
        self.clear_scratch();
        if let Err(why) = result {
            self.fail(job, why);
        }
    }

    fn clear_scratch(&mut self) {
        if let Some(dir) = self.scratch.take() {
            // The worker closed the version's documents before replying.
            std::thread::spawn(move || {
                let _ = std::fs::remove_dir_all(dir);
            });
        }
    }

    fn fail(&mut self, job: &Job, why: String) {
        match job {
            Job::Picture(c) => {
                let tree = self.tree_of(c);
                self.pictures.insert(tree, Picture::Failed(why));
            }
            Job::Diff(c) => {
                self.changes.insert(c.clone(), Changes::Failed(why));
            }
        }
    }

    fn take_done(&mut self) {
        while let Ok(done) = self.rx.try_recv() {
            match done {
                Done::Written(job, Ok(written)) => {
                    if !matches!(&self.stage, Some(Stage::Writing(j)) if *j == job) {
                        continue;
                    }
                    if written.all_new {
                        self.finish(&job, Ok(()));
                        self.changes.insert(job.commit().to_string(), Changes::AllNew);
                    } else {
                        self.ready = Some(written);
                    }
                }
                Done::Written(job, Err(why)) => self.finish(&job, Err(why)),
                Done::NotDrawn(job, why) => self.finish(&job, Err(why)),
                Done::Picture(tree, rgb) => {
                    self.stage = None;
                    let tex = self.texture(&format!("commit {tree}"), &rgb);
                    self.pictures.insert(tree, Picture::Ready(tex));
                }
                Done::Parts(commit, parts) => {
                    self.stage = None;
                    let parts = parts
                        .into_iter()
                        .enumerate()
                        .map(|(i, (label, change, delta_volume, error, rgb))| {
                            let picture = rgb.map(|rgb| self.texture(&format!("change {commit} {i}"), &rgb));
                            PartChange { label, change, delta_volume, error, picture }
                        })
                        .collect();
                    self.changes.insert(commit, Changes::Ready(parts));
                }
            }
        }
    }

    fn texture(&self, name: &str, rgb: &[u8]) -> egui::TextureHandle {
        self.ctx.load_texture(name, egui::ColorImage::from_rgb([PICTURE.0, PICTURE.1], rgb), egui::TextureOptions::LINEAR)
    }

    // ---- drawing ---------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<ProjectAction> {
        let mut out = Vec::new();
        let accent = super::home::ACCENT;
        ui.horizontal(|ui| {
            if ui.button("‹ Recent").on_hover_text("Back to the projects and files opened lately").clicked() {
                out.push(ProjectAction::Leave);
            }
            ui.add_space(8.0);
            ui.label(RichText::new(self.name()).size(22.0).strong());
            if let Some(b) = &self.graph.current {
                ui.label(RichText::new(format!("on {b}")).weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let open = egui::Button::new(RichText::new("Open project").strong().color(Color32::WHITE)).fill(accent).corner_radius(6.0);
                if ui.add_sized(vec2(130.0, 30.0), open).on_hover_text("Open the project's main document, as its folder holds it").clicked() {
                    out.push(ProjectAction::Open);
                }
                if ui.add_sized(vec2(110.0, 30.0), egui::Button::new("Add files…").corner_radius(6.0))
                    .on_hover_text("Copy FreeCAD documents into the project, with the documents they link to, and commit them. Or drop them here.")
                    .clicked()
                {
                    out.push(ProjectAction::AddFiles);
                }
                ui.label(RichText::new(self.project.dir.display().to_string()).small().weak());
            });
        });
        ui.add_space(6.0);
        if self.graph.commits.is_empty() {
            ui.label(RichText::new("No commits yet: save a document into the project's folder.").weak());
            return out;
        }
        let details_h = (ui.available_height() * 0.45).clamp(220.0, 330.0);
        let graph_h = (ui.available_height() - details_h - 12.0).max(LANE + 40.0);
        egui::Frame::new().fill(ui.visuals().faint_bg_color).corner_radius(8.0).show(ui, |ui| {
            ui.set_height(graph_h);
            ui.set_width(ui.available_width());
            self.graph_ui(ui);
        });
        ui.add_space(10.0);
        self.details_ui(ui, &mut out);
        out
    }

    fn graph_ui(&mut self, ui: &mut egui::Ui) {
        let n = self.graph.commits.len();
        let size = vec2(n as f32 * COLUMN + 60.0, self.layout.lanes.len() as f32 * LANE + 10.0);
        let scroll_to = self.scroll_to.take();
        let mut area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt("project graph");
        if let Some(c) = scroll_to.as_ref().and_then(|c| self.layout.column.get(c)) {
            // The picked commit in view, towards the right where the newest are.
            area = area.horizontal_scroll_offset((*c as f32 * COLUMN - ui.available_width() + COLUMN * 2.0).max(0.0));
        }
        area.show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let clip = ui.clip_rect();
            let center = |id: &str| -> Option<Pos2> {
                let col = *self.layout.column.get(id)? as f32;
                let lane = *self.layout.lane.get(id)? as f32;
                Some(pos2(rect.left() + 30.0 + col * COLUMN + CARD_W / 2.0, rect.top() + 26.0 + lane * LANE + CARD_H / 2.0))
            };
            let color = |id: &str| LANE_COLORS[self.layout.lane.get(id).copied().unwrap_or(0) % LANE_COLORS.len()];
            let p = ui.painter().clone();
            // Lane names, at the start of each lane.
            for (i, name) in self.layout.lanes.iter().enumerate() {
                let first = self.graph.commits.iter().find(|c| self.layout.lane.get(&c.id) == Some(&i));
                if let (false, Some(c)) = (name.is_empty(), first.and_then(|c| center(&c.id))) {
                    let at = pos2(c.x - CARD_W / 2.0, c.y - CARD_H / 2.0 - 20.0);
                    p.text(at, egui::Align2::LEFT_TOP, name, egui::FontId::proportional(12.0), LANE_COLORS[i % LANE_COLORS.len()]);
                }
            }
            // The lines from each commit to its parents, under the cards.
            for c in &self.graph.commits {
                let Some(to) = center(&c.id) else { continue };
                for parent in &c.parents {
                    let Some(from) = center(parent) else { continue };
                    let stroke = Stroke::new(2.5, color(if self.layout.lane.get(parent) == self.layout.lane.get(&c.id) { &c.id } else { if c.parents.first() == Some(parent) { &c.id } else { parent } }));
                    if (from.y - to.y).abs() < 1.0 {
                        p.line_segment([from, to], stroke);
                    } else {
                        let mid = (from.x + to.x) / 2.0;
                        let curve = egui::epaint::CubicBezierShape::from_points_stroke([from, pos2(mid, from.y), pos2(mid, to.y), to], false, Color32::TRANSPARENT, stroke);
                        p.add(curve);
                    }
                }
            }
            let mut visible = Vec::new();
            let mut clicked = None;
            let tips: Vec<(String, String)> = self.graph.branches.clone();
            for c in self.graph.commits.iter().rev() {
                let Some(mid) = center(&c.id) else { continue };
                let card = Rect::from_center_size(mid, vec2(CARD_W, CARD_H));
                if !clip.intersects(card.expand(COLUMN)) {
                    continue;
                }
                visible.push(c.id.clone());
                let resp = ui.interact(card, ui.scope_id().with(("commit", &c.id)), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} {}", c.short, c.summary)));
                if resp.clicked() {
                    clicked = Some(c.id.clone());
                }
                let selected = self.selected.as_deref() == Some(c.id.as_str());
                let v = ui.visuals().clone();
                let lane_color = color(&c.id);
                let stroke = if selected { Stroke::new(2.5, super::home::ACCENT) } else if resp.hovered() { Stroke::new(1.5, lane_color) } else { v.widgets.noninteractive.bg_stroke };
                p.rect(card, 8.0, v.extreme_bg_color, stroke, StrokeKind::Inside);
                let pic = Rect::from_min_size(card.min, vec2(CARD_W, CARD_PICTURE_H)).shrink(1.0);
                let top = CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
                match self.picture(&c.id) {
                    Some(Picture::Ready(t)) => egui::Image::from_texture(egui::load::SizedTexture::from_handle(t)).corner_radius(top).paint_at(ui, pic),
                    Some(Picture::Failed(why)) => {
                        p.rect_filled(pic, top, v.faint_bg_color);
                        p.text(pic.center(), egui::Align2::CENTER_CENTER, "no picture", egui::FontId::proportional(11.0), v.weak_text_color());
                        let _ = ui.interact(pic, ui.scope_id().with(("why", &c.id)), Sense::hover()).on_hover_text(why);
                    }
                    _ => {
                        p.rect_filled(pic, top, v.faint_bg_color);
                        let t = ui.input(|i| i.time) as f32;
                        p.circle_stroke(pic.center(), 8.0, Stroke::new(2.0, v.weak_text_color().gamma_multiply(0.5 + 0.5 * (t * 3.0).sin().abs())));
                    }
                }
                p.line_segment([pic.left_bottom(), pic.right_bottom()], v.widgets.noninteractive.bg_stroke);
                let text = |s: RichText, y: f32, c: Color32| {
                    let g = egui::WidgetText::from(s).into_galley(ui, Some(TextWrapMode::Truncate), CARD_W - 16.0, egui::TextStyle::Small);
                    p.galley(pos2(card.left() + 8.0, y), g, c);
                };
                text(RichText::new(&c.summary).small().strong(), pic.bottom() + 5.0, v.strong_text_color());
                text(RichText::new(format!("{} · {}", c.short, recent::ago(c.time.max(0) as u64, recent::now()))).small(), pic.bottom() + 21.0, v.weak_text_color());
                // The branches whose last commit this is, over the card's top.
                let mut x = card.left() + 6.0;
                for (name, _) in tips.iter().filter(|(_, tip)| tip == &c.id) {
                    let current = self.graph.current.as_deref() == Some(name.as_str());
                    let g = egui::WidgetText::from(RichText::new(name.as_str()).small().strong()).into_galley(ui, Some(TextWrapMode::Truncate), CARD_W - 12.0, egui::TextStyle::Small);
                    let chip = Rect::from_min_size(pos2(x, card.top() + 6.0), g.size() + vec2(10.0, 4.0));
                    p.rect_filled(chip, 4.0, if current { super::home::ACCENT } else { lane_color });
                    p.galley(chip.min + vec2(5.0, 2.0), g, Color32::WHITE);
                    x = chip.right() + 4.0;
                }
            }
            if let Some(c) = clicked {
                self.selected = Some(c);
            }
            self.visible = visible;
        });
    }

    fn details_ui(&mut self, ui: &mut egui::Ui, out: &mut Vec<ProjectAction>) {
        let Some(c) = self.selected.as_ref().and_then(|s| self.graph.commits.iter().find(|c| &c.id == s)).cloned() else {
            ui.label(RichText::new("Pick a commit to see what it changed.").weak());
            return;
        };
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(PICTURE.0 as f32, PICTURE.1 as f32), Sense::hover());
            match self.picture(&c.id) {
                Some(Picture::Ready(t)) => egui::Image::from_texture(egui::load::SizedTexture::from_handle(t)).corner_radius(8).paint_at(ui, rect),
                _ => {
                    ui.painter().rect_filled(rect, 8.0, ui.visuals().faint_bg_color);
                }
            }
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.set_max_width(300.0);
                ui.label(RichText::new(&c.summary).size(16.0).strong());
                ui.label(RichText::new(format!("{} · {} · {}", c.author, recent::ago(c.time.max(0) as u64, recent::now()), c.short)).small().weak());
                ui.add_space(4.0);
                let files = if c.files.is_empty() { "no file of the project".to_string() } else { c.files.join(", ") };
                ui.add(egui::Label::new(RichText::new(format!("Files: {files}")).small()).wrap());
                ui.add_space(8.0);
                if ui.button("Open this version").on_hover_text("The main document as this commit has it, read-only").clicked() {
                    out.push(ProjectAction::OpenVersion(c.id.clone()));
                }
            });
            ui.add_space(14.0);
            ui.vertical(|ui| {
                let parent = c.parents.first().map(|p| short(p).to_string());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(match &parent {
                        Some(p) => format!("Parts changed since {p}"),
                        None => "The first version".into(),
                    }).strong());
                    swatch(ui, minirender::ADDED, "added");
                    swatch(ui, minirender::REMOVED, "removed");
                });
                match self.changes.get(&c.id) {
                    None if !self.freecad => {
                        ui.label(RichText::new("FreeCAD is not running: the comparison waits for it.").weak());
                    }
                    Some(Changes::AllNew) => {
                        ui.label(RichText::new("Every part is new here: the version before had no main document.").weak());
                    }
                    None | Some(Changes::Loading) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("comparing the two versions…").weak());
                        });
                    }
                    Some(Changes::Failed(why)) => {
                        ui.colored_label(Color32::LIGHT_RED, why);
                    }
                    Some(Changes::Ready(parts)) if parts.is_empty() => {
                        ui.label(RichText::new(if parent.is_some() { "No part of the main document changed shape." } else { "Every part is new here." }).weak());
                    }
                    Some(Changes::Ready(parts)) => {
                        egui::ScrollArea::horizontal().id_salt("changes").show(ui, |ui| {
                            ui.horizontal_top(|ui| {
                                for part in parts {
                                    part_card(ui, part);
                                }
                            });
                        });
                    }
                }
            });
        });
    }
}

/// Draw a job's meshes: the commit's picture (kept in the cache folder under `key`), or its
/// changed parts.
fn draw_job(job: &Job, v: &Value, tree: &str, key: &str) -> Done {
    let bodies = v["bodies"].as_array().cloned().unwrap_or_default();
    match job {
        Job::Picture(_) => {
            let meshes: Vec<(Vec<f32>, Vec<u32>, [u8; 3])> =
                bodies.iter().map(|b| (floats(&b["mesh"]["points"]), indices(&b["mesh"]["triangles"]), minirender::part_color(b["body"].as_str().unwrap_or("")))).collect();
            let list: Vec<Mesh> = meshes.iter().map(|(p, t, c)| Mesh { points: p, triangles: t, color: *c, over: false }).collect();
            let rgb = minirender::draw(&list, PICTURE.0, PICTURE.1);
            // An empty picture is not kept: the next visit tries again.
            if !list.is_empty()
                && let Some(file) = recent::picture_file(key)
            {
                recent::write_picture(&file, PICTURE.0, PICTURE.1, rgb.clone());
            }
            Done::Picture(tree.to_string(), rgb)
        }
        Job::Diff(commit) => {
            let parts = bodies
                .iter()
                .map(|b| {
                    let (p, t) = (floats(&b["mesh"]["points"]), indices(&b["mesh"]["triangles"]));
                    let (pa, ta) = (floats(&b["added"]["points"]), indices(&b["added"]["triangles"]));
                    let (pr, tr) = (floats(&b["removed"]["points"]), indices(&b["removed"]["triangles"]));
                    let change = b["change"].as_str().unwrap_or("changed").to_string();
                    // A part made or deleted is all one colour; a changed one shows its shape
                    // now with the changes over it.
                    let base = match change.as_str() {
                        "created" => minirender::ADDED,
                        "removed" => minirender::REMOVED,
                        _ => minirender::PART,
                    };
                    let mut list = vec![Mesh { points: &p, triangles: &t, color: base, over: false }];
                    if change == "changed" {
                        list.push(Mesh { points: &pa, triangles: &ta, color: minirender::ADDED, over: true });
                        list.push(Mesh { points: &pr, triangles: &tr, color: minirender::REMOVED, over: true });
                    }
                    let picture = (!t.is_empty()).then(|| minirender::draw(&list, PICTURE.0, PICTURE.1));
                    (b["label"].as_str().unwrap_or("").to_string(), change, b["delta_volume"].as_f64(), b["error"].as_str().map(str::to_string), picture)
                })
                .collect();
            Done::Parts(commit.clone(), parts)
        }
    }
}

/// Remove job folders an earlier run left (it ended mid-job) once they are an hour old.
fn prune_scratch() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > std::time::Duration::from_secs(3600));
        if old && e.file_name().to_string_lossy().starts_with(SCRATCH_PREFIX) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn swatch(ui: &mut egui::Ui, c: [u8; 3], text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().rect_filled(r, 2.0, Color32::from_rgb(c[0], c[1], c[2]));
    ui.label(RichText::new(text).small().weak());
}

fn part_card(ui: &mut egui::Ui, part: &PartChange) {
    let w = PICTURE.0 as f32 * 0.75;
    ui.vertical(|ui| {
        ui.set_width(w);
        let (rect, _) = ui.allocate_exact_size(vec2(w, w * PICTURE.1 as f32 / PICTURE.0 as f32), Sense::hover());
        match &part.picture {
            Some(t) => egui::Image::from_texture(egui::load::SizedTexture::from_handle(t)).corner_radius(6).paint_at(ui, rect),
            None => {
                ui.painter().rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
            }
        }
        ui.painter().rect_stroke(rect, 6.0, ui.visuals().widgets.noninteractive.bg_stroke, StrokeKind::Inside);
        ui.add(egui::Label::new(RichText::new(&part.label).strong()).truncate());
        let what = match (part.change.as_str(), part.delta_volume) {
            ("created", _) => "new part".to_string(),
            ("removed", _) => "deleted".to_string(),
            (_, Some(d)) => format!("{d:+.1} mm³"),
            _ => "changed".to_string(),
        };
        ui.label(RichText::new(what).small().weak());
        if let Some(e) = &part.error {
            ui.label(RichText::new(e).small().color(Color32::LIGHT_RED));
        }
    });
}

fn floats(v: &Value) -> Vec<f32> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_f64).map(|x| x as f32).collect()).unwrap_or_default()
}

fn indices(v: &Value) -> Vec<u32> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_u64).map(|x| x as u32).collect()).unwrap_or_default()
}

impl App {
    /// The project screen's steps that need the worker, and its clicks.
    pub(super) fn project_screen_tick(&mut self) {
        // Nothing is made while the screen is not shown: it would keep FreeCAD busy under the
        // person's own work.
        if !self.home.shown {
            return;
        }
        let ready = self.freecad.is_some() && self.worker_error.is_none();
        let Some(ps) = self.home.project.as_mut() else { return };
        // A FreeCAD restart drops the request the screen waits for.
        if let Some(id) = ps.waiting_on()
            && !self.pending.contains_key(&id)
        {
            ps.lost();
        }
        ps.tick(ready);
        if !ready {
            return;
        }
        let Some((job, args)) = ps.take_request() else { return };
        let request = self.request("version_meshes", args, Pending::Versions(job.clone()));
        if let Some(ps) = self.home.project.as_mut() {
            ps.asked(job, request);
        }
    }

    pub(super) fn project_action(&mut self, action: ProjectAction) {
        let Some(file) = self.home.project.as_ref().map(|p| p.file.clone()) else { return };
        match action {
            ProjectAction::Leave => self.home.project = None,
            ProjectAction::AddFiles => self.pick_files_to_add(file),
            ProjectAction::Open => {
                if self.may_discard() {
                    self.open_path(file);
                }
            }
            ProjectAction::OpenVersion(commit) => {
                if !self.may_discard() {
                    return;
                }
                let opened = Project::open(&file).map_err(|e| format!("{e:#}")).and_then(|p| {
                    let root = p.meta.root.clone().ok_or("the project names no main document")?;
                    let path = p.version_dir(&commit).map_err(|e| format!("{e:#}"))?.join(&root);
                    if !path.is_file() {
                        return Err(format!("{root} is not in version {}", short(&commit)));
                    }
                    Ok((p, path))
                });
                match opened {
                    Ok((p, path)) => {
                        let summary = self.home.project.as_ref().and_then(|s| s.graph.commits.iter().find(|c| c.id == commit)).map(|c| c.summary.clone()).unwrap_or_default();
                        self.set_project(p);
                        if let Some(view) = self.project.as_mut() {
                            view.opening_version = Some((short(&commit).to_string(), summary));
                        }
                        self.open(path);
                    }
                    Err(e) => self.error = Some(format!("cannot open version {}: {e}", short(&commit))),
                }
            }
        }
    }

    /// The worker's reply to the project screen.
    pub(super) fn on_versions(&mut self, id: u64, job: Job, v: Result<Value, String>) {
        let Some(ps) = self.home.project.as_mut() else { return };
        if ps.waiting_on() != Some(id) {
            return; // the screen was left, or another project opened
        }
        match v {
            Ok(v) => ps.meshes(job, v),
            Err(e) => ps.failed(job, e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(id: &str, parents: &[&str]) -> GraphCommit {
        GraphCommit {
            id: id.into(),
            short: id.into(),
            summary: String::new(),
            author: String::new(),
            time: 0,
            parents: parents.iter().map(|p| p.to_string()).collect(),
            files: Vec::new(),
            tree: format!("tree of {id}"),
        }
    }

    #[test]
    fn the_current_branch_lies_on_top_and_a_branch_starts_where_it_left() {
        // a - b - c - m (main, current)      x - y (idea, left b; merged into main at m)
        //      \- x - y -/                   z (old, from a, never merged)
        let g = Graph {
            commits: vec![commit("a", &[]), commit("b", &["a"]), commit("z", &["a"]), commit("x", &["b"]), commit("c", &["b"]), commit("y", &["x"]), commit("m", &["c", "y"])],
            branches: vec![("idea".into(), "y".into()), ("main".into(), "m".into()), ("old".into(), "z".into())],
            current: Some("main".into()),
            head: Some("m".into()),
        };
        let l = layout(&g);
        assert_eq!(l.lanes, ["main", "idea", "old"]);
        for id in ["a", "b", "c", "m"] {
            assert_eq!(l.lane[id], 0, "{id}");
        }
        assert_eq!((l.lane["x"], l.lane["y"], l.lane["z"]), (1, 1, 2));
        assert_eq!(l.column["a"], 0);
        assert_eq!(l.column["m"], 6);
    }

    #[test]
    fn a_branch_with_nothing_of_its_own_takes_no_lane() {
        let g = Graph {
            commits: vec![commit("a", &[]), commit("b", &["a"])],
            branches: vec![("main".into(), "b".into()), ("done".into(), "a".into())],
            current: Some("main".into()),
            head: Some("b".into()),
        };
        assert_eq!(layout(&g).lanes, ["main"]);
    }
}
