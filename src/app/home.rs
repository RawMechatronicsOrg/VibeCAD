//! The home screen: what the window shows before a document is open, and whenever HOME is
//! picked. Buttons for a new document, opening one and making a project; the documents opened
//! lately as cards with their pictures (see recent.rs): projects apart from documents of their
//! own, newest first, pinned ones first. A project's card shows its history in the main area
//! (see project_home.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, TextWrapMode, pos2, vec2};

use super::App;
use super::project_home::{ProjectAction, ProjectScreen};
use crate::recent::{self, Entry, Recent};

/// Cards are at least this wide; a row's cards grow to fill it.
const CARD_MIN: f32 = 220.0;
const CARD_MAX: f32 = 300.0;
const CARD_GAP: f32 = 16.0;
/// Under the picture: the name, when, and where.
const CARD_TEXT: f32 = 58.0;
const SIDEBAR: f32 = 248.0;
/// The primary actions' blue, readable with white text in both themes.
pub(super) const ACCENT: Color32 = Color32::from_rgb(0, 110, 210);

enum Picture {
    Loading,
    Ready(egui::TextureHandle),
    /// Neither kept here nor in the file.
    None,
}

type Loaded = (PathBuf, Option<(usize, usize, Vec<u8>)>);

pub struct Home {
    pub shown: bool,
    pub recent: Recent,
    /// The project the main area shows instead of the list (see project_home.rs).
    pub project: Option<ProjectScreen>,
    search: String,
    pictures: HashMap<PathBuf, Picture>,
    /// Whether each document's file is there, looked at when the screen is shown.
    exists: HashMap<PathBuf, bool>,
    /// Pictures are read and decoded on a thread of their own: a large FCStd on a slow disk
    /// must not hold up a frame.
    to_loader: mpsc::Sender<PathBuf>,
    from_loader: mpsc::Receiver<Loaded>,
    ctx: egui::Context,
}

/// What a click on the home screen asks the app to do.
pub enum HomeAction {
    New,
    Open,
    NewProject,
    /// Back to the open document.
    Back,
    OpenRecent(PathBuf),
    /// A project's card: its history in the main area.
    ShowProject(PathBuf),
    Project(ProjectAction),
    Pin(PathBuf, bool),
    Remove(PathBuf),
    Reveal(PathBuf),
}

/// What the screen shows of the rest of the window.
pub struct HomeStatus {
    /// The open document's label, to go back to.
    pub doc: Option<String>,
    /// FreeCAD's version once it runs; `Err` when it stopped.
    pub freecad: Result<Option<String>, ()>,
    /// The agent bridge's port.
    pub agent: Option<u16>,
}

impl Home {
    pub fn new(ctx: &egui::Context, shown: bool, recent: Recent) -> Self {
        let (to_loader, jobs) = mpsc::channel::<PathBuf>();
        let (done, from_loader) = mpsc::channel();
        let c = ctx.clone();
        std::thread::Builder::new()
            .name("vibecad thumbnails".into())
            .spawn(move || {
                for doc in jobs {
                    let picture = recent::load_thumbnail(&doc);
                    if done.send((doc, picture)).is_err() {
                        return;
                    }
                    c.request_repaint();
                }
            })
            .ok();
        Home { shown, recent, project: None, search: String::new(), pictures: HashMap::new(), exists: HashMap::new(), to_loader, from_loader, ctx: ctx.clone() }
    }

    /// Shown again: files may have come or gone, and other programs may have saved pictures.
    pub fn show(&mut self) {
        self.shown = true;
        self.exists.clear();
        self.pictures.retain(|_, p| matches!(p, Picture::Ready(_)));
    }

    /// The view was kept as the document's picture: show it without reading it back.
    pub fn set_picture(&mut self, doc: &Path, rgb: &[u8]) {
        let (w, h) = recent::THUMB;
        let image = egui::ColorImage::from_rgb([w, h], rgb);
        let tex = self.ctx.load_texture(format!("home {}", doc.display()), image, egui::TextureOptions::LINEAR);
        self.pictures.insert(key(doc), Picture::Ready(tex));
    }

    fn picture(&mut self, doc: &Path) -> Option<&egui::TextureHandle> {
        let k = key(doc);
        if !self.pictures.contains_key(&k) {
            self.pictures.insert(k.clone(), Picture::Loading);
            let _ = self.to_loader.send(doc.to_owned());
        }
        match self.pictures.get(&k) {
            Some(Picture::Ready(t)) => Some(t),
            _ => None,
        }
    }

    fn take_loaded(&mut self) {
        while let Ok((doc, picture)) = self.from_loader.try_recv() {
            let k = key(&doc);
            // A picture set since the request was made is newer than the one read.
            if !matches!(self.pictures.get(&k), Some(Picture::Loading)) {
                continue;
            }
            let p = match picture {
                Some((w, h, rgba)) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    Picture::Ready(self.ctx.load_texture(format!("home {}", doc.display()), image, egui::TextureOptions::LINEAR))
                }
                None => Picture::None,
            };
            self.pictures.insert(k, p);
        }
    }

    fn exists(&mut self, doc: &Path) -> bool {
        *self.exists.entry(key(doc)).or_insert_with(|| doc.is_file())
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, status: &HomeStatus) -> Vec<HomeAction> {
        self.take_loaded();
        let mut out = Vec::new();
        let full = ui.available_rect_before_wrap();
        let side = Rect::from_min_max(full.min, pos2(full.left() + SIDEBAR, full.bottom()));
        let main = Rect::from_min_max(pos2(side.right(), full.top()), full.max);
        let v = ui.visuals().clone();
        ui.painter().rect_filled(side, 0.0, v.faint_bg_color);
        ui.painter().line_segment([side.right_top(), side.right_bottom()], v.widgets.noninteractive.bg_stroke);
        ui.scope_builder(egui::UiBuilder::new().max_rect(side.shrink2(vec2(20.0, 24.0))), |ui| self.sidebar(ui, status, &mut out));
        ui.scope_builder(egui::UiBuilder::new().max_rect(main.shrink2(vec2(32.0, 24.0))), |ui| match self.project.as_mut() {
            Some(project) => out.extend(project.ui(ui).into_iter().map(HomeAction::Project)),
            None => self.recent_list(ui, &mut out),
        });
        ui.allocate_rect(full, Sense::hover());
        out
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, status: &HomeStatus, out: &mut Vec<HomeAction>) {
        ui.label(RichText::new("VibeCAD").size(26.0).strong());
        ui.label(RichText::new(concat!("version ", env!("CARGO_PKG_VERSION"))).small().weak());
        ui.add_space(24.0);
        let w = ui.available_width();
        let new = egui::Button::new(RichText::new("+  New design").size(15.0).strong().color(Color32::WHITE)).fill(ACCENT).corner_radius(6.0);
        if ui.add_sized(vec2(w, 38.0), new).on_hover_text("An empty document (Ctrl+N)").clicked() {
            out.push(HomeAction::New);
        }
        ui.add_space(6.0);
        let plain = |ui: &mut egui::Ui, text: &str, hint: &str| ui.add_sized(vec2(w, 32.0), egui::Button::new(text).corner_radius(6.0)).on_hover_text(hint).clicked();
        if plain(ui, "Open…", "A FreeCAD document or a VibeCAD project (Ctrl+O)") {
            out.push(HomeAction::Open);
        }
        ui.add_space(6.0);
        if plain(ui, "New project…", "Make a folder a project: its files are versioned with git, saving commits, branches are variants of the design") {
            out.push(HomeAction::NewProject);
        }
        if let Some(doc) = &status.doc {
            ui.add_space(18.0);
            if plain(ui, &format!("Back to {doc}"), "The open document (Esc)") {
                out.push(HomeAction::Back);
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            match &status.freecad {
                Err(()) => {
                    ui.colored_label(Color32::LIGHT_RED, RichText::new("FreeCAD stopped: FILE → Restart").small());
                }
                Ok(None) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("starting FreeCAD…").small().weak());
                    });
                }
                Ok(Some(v)) => {
                    ui.label(RichText::new(format!("FreeCAD {v}")).small().weak());
                }
            }
            if let Some(port) = status.agent {
                ui.label(RichText::new(format!("agent bridge on 127.0.0.1:{port}")).small().weak());
            }
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new("Drop an FCStd or a .vibecad project anywhere in the window to open it.").small().weak()).wrap());
        });
    }

    fn recent_list(&mut self, ui: &mut egui::Ui, out: &mut Vec<HomeAction>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Recent").size(22.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.recent.entries.is_empty() {
                    let edit = egui::TextEdit::singleline(&mut self.search).hint_text("Search recent").desired_width(220.0);
                    let r = ui.add(edit);
                    if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
                        r.request_focus();
                    }
                    // Enter opens the first match.
                    if r.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && let Some(e) = self.matching().next()
                    {
                        out.push(open_action(e));
                    }
                }
            });
        });
        ui.add_space(12.0);
        if self.recent.entries.is_empty() {
            empty_state(ui, out);
            return;
        }
        let entries: Vec<Entry> = self.matching().cloned().collect();
        if entries.is_empty() {
            ui.label(RichText::new(format!("Nothing opened lately is called “{}”.", self.search.trim())).weak());
            return;
        }
        let now = recent::now();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Projects, then documents of their own; pinned ones first in each.
            let (mut projects, mut files): (Vec<_>, Vec<_>) = entries.into_iter().partition(Entry::is_project);
            projects.sort_by_key(|e| !e.pinned);
            files.sort_by_key(|e| !e.pinned);
            for (title, group) in [("PROJECTS", projects), ("FILES", files)] {
                if group.is_empty() {
                    continue;
                }
                ui.label(RichText::new(title).small().strong().weak());
                ui.add_space(6.0);
                let width = card_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(CARD_GAP, CARD_GAP);
                    for e in &group {
                        self.card(ui, e, width, now, out);
                    }
                });
                ui.add_space(20.0);
            }
        });
    }

    fn matching(&self) -> impl Iterator<Item = &Entry> {
        let words: Vec<String> = self.search.split_whitespace().map(str::to_lowercase).collect();
        self.recent.entries.iter().filter(move |e| {
            let hay = format!("{} {}", e.path.display(), e.project.as_deref().unwrap_or("")).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
    }

    fn card(&mut self, ui: &mut egui::Ui, e: &Entry, width: f32, now: u64, out: &mut Vec<HomeAction>) {
        let there = self.exists(&e.path);
        let picture_h = (width * recent::THUMB.1 as f32 / recent::THUMB.0 as f32).round();
        let (rect, resp) = ui.allocate_exact_size(vec2(width, picture_h + CARD_TEXT), Sense::click());
        // Screen readers (and UI tests) know the card by the document's name.
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, e.name()));
        if !ui.is_rect_visible(rect) {
            return;
        }
        let v = ui.visuals().clone();
        let accent = ACCENT;
        let hot = resp.hovered() || resp.has_focus() || resp.context_menu_opened();
        let p = ui.painter();
        let radius = CornerRadius::same(8);
        p.rect(rect, radius, v.extreme_bg_color, if hot { Stroke::new(2.0, accent) } else { v.widgets.noninteractive.bg_stroke }, StrokeKind::Inside);
        let pic = Rect::from_min_size(rect.min, vec2(rect.width(), picture_h)).shrink(1.0);
        let top = CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
        match self.picture(&e.path).cloned() {
            Some(tex) => {
                let tint = if there { Color32::WHITE } else { Color32::from_white_alpha(90) };
                // Whole, never stretched: FreeCAD's own thumbnails are square, the cards are not.
                let fitted = contain(tex.aspect_ratio(), pic);
                let radius = if fitted == pic { top } else { CornerRadius::ZERO };
                egui::Image::from_texture(egui::load::SizedTexture::from_handle(&tex)).corner_radius(radius).tint(tint).paint_at(ui, fitted);
            }
            None => {
                ui.painter().rect_filled(pic, top, v.faint_bg_color);
                paint_part_glyph(ui.painter(), pic.center(), 26.0, v.weak_text_color());
            }
        }
        let p = ui.painter();
        p.line_segment([pic.left_bottom(), pic.right_bottom()], v.widgets.noninteractive.bg_stroke);
        // The badges over the picture's top corners.
        let label = if e.is_project() { Some("Project".to_string()) } else { e.project.as_ref().map(|p| format!("Project · {p}")) };
        if let Some(label) = &label {
            badge(ui, pic.left_top() + vec2(8.0, 8.0), label, accent);
        }
        if !there {
            badge(ui, pic.left_top() + vec2(8.0, if label.is_some() { 32.0 } else { 8.0 }), "not found", Color32::from_rgb(190, 60, 50));
        }
        // The pin: always shown on a pinned card, on the others while the pointer is over it.
        let pin = Rect::from_center_size(pic.right_top() + vec2(-18.0, 18.0), vec2(26.0, 26.0));
        let pin_resp = ui.interact(pin, resp.id.with("pin"), Sense::click());
        if e.pinned || hot || pin_resp.hovered() {
            let p = ui.painter();
            p.circle_filled(pin.center(), 12.0, Color32::from_black_alpha(if pin_resp.hovered() { 150 } else { 100 }));
            paint_pin(p, pin.center(), if e.pinned { Color32::from_rgb(255, 200, 70) } else { Color32::WHITE });
        }
        let pin_resp = pin_resp.on_hover_text(if e.pinned { "Unpin" } else { "Pin to the top" });
        let text_w = rect.width() - 24.0;
        let line = |text: RichText, y: f32, color: Color32| {
            let g = egui::WidgetText::from(text).into_galley(ui, Some(TextWrapMode::Truncate), text_w, egui::TextStyle::Body);
            ui.painter().galley(pos2(rect.left() + 12.0, y), g, color);
        };
        let name_color = if there { v.strong_text_color() } else { v.weak_text_color() };
        line(RichText::new(e.name()).strong(), pic.bottom() + 9.0, name_color);
        line(RichText::new(recent::ago(e.opened, now)).small(), pic.bottom() + 29.0, v.weak_text_color());
        line(RichText::new(e.folder()).small(), pic.bottom() + 43.0, v.weak_text_color());

        if pin_resp.clicked() {
            out.push(HomeAction::Pin(e.path.clone(), !e.pinned));
        } else if resp.clicked() {
            out.push(open_action(e));
        }
        let resp = resp.on_hover_text(e.path.display().to_string());
        resp.context_menu(|ui| {
            if ui.add_enabled(there, egui::Button::new(if e.is_project() { "History" } else { "Open" })).clicked() {
                out.push(open_action(e));
                ui.close();
            }
            if e.is_project() && ui.add_enabled(there, egui::Button::new("Open the project")).clicked() {
                out.push(HomeAction::OpenRecent(e.path.clone()));
                ui.close();
            }
            if ui.button(if e.pinned { "Unpin" } else { "Pin to the top" }).clicked() {
                out.push(HomeAction::Pin(e.path.clone(), !e.pinned));
                ui.close();
            }
            if ui.add_enabled(there, egui::Button::new(reveal_label())).clicked() {
                out.push(HomeAction::Reveal(e.path.clone()));
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                ui.ctx().copy_text(e.path.display().to_string());
                ui.close();
            }
            ui.separator();
            if ui.button("Remove from the list").on_hover_text("The file itself stays where it is").clicked() {
                out.push(HomeAction::Remove(e.path.clone()));
                ui.close();
            }
        });
    }
}

/// What clicking an entry does: a project shows its history, a document opens.
fn open_action(e: &Entry) -> HomeAction {
    if e.is_project() { HomeAction::ShowProject(e.path.clone()) } else { HomeAction::OpenRecent(e.path.clone()) }
}

fn empty_state(ui: &mut egui::Ui, out: &mut Vec<HomeAction>) {
    ui.add_space(60.0);
    ui.vertical_centered(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(90.0, 90.0), Sense::hover());
        paint_part_glyph(ui.painter(), r.center(), 40.0, ui.visuals().weak_text_color());
        ui.add_space(12.0);
        ui.label(RichText::new("Nothing opened yet").size(18.0).strong());
        ui.label(RichText::new("Documents you open or save show up here, with a picture of the model.").weak());
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            // Centred by hand: a row in a centred column starts at its left.
            ui.add_space((ui.available_width() - 250.0).max(0.0) / 2.0);
            if ui.add_sized(vec2(120.0, 30.0), egui::Button::new("New design")).clicked() {
                out.push(HomeAction::New);
            }
            if ui.add_sized(vec2(120.0, 30.0), egui::Button::new("Open…")).clicked() {
                out.push(HomeAction::Open);
            }
        });
    });
}

/// The width of each card that fills a row of `available` points.
fn card_width(available: f32) -> f32 {
    let columns = ((available + CARD_GAP) / (CARD_MIN + CARD_GAP)).floor().max(1.0);
    ((available - CARD_GAP * (columns - 1.0)) / columns).clamp(CARD_MIN.min(available), CARD_MAX).floor()
}

/// What opening takes: a FreeCAD document or a VibeCAD project.
fn openable(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("fcstd") || e.eq_ignore_ascii_case("vibecad"))
}

/// The map's key: Windows file names ignore case.
fn key(doc: &Path) -> PathBuf {
    let doc = std::path::absolute(doc).unwrap_or_else(|_| doc.to_owned());
    if cfg!(windows) { PathBuf::from(doc.to_string_lossy().to_lowercase()) } else { doc }
}

/// The largest rectangle of aspect `picture` centred in `r`.
fn contain(picture: f32, r: Rect) -> Rect {
    if picture.is_nan() || picture <= 0.0 || (picture - r.aspect_ratio()).abs() < 0.01 {
        return r;
    }
    let size = if picture > r.aspect_ratio() { vec2(r.width(), r.width() / picture) } else { vec2(r.height() * picture, r.height()) };
    Rect::from_center_size(r.center(), size)
}

fn reveal_label() -> &'static str {
    if cfg!(windows) {
        "Show in Explorer"
    } else if cfg!(target_os = "macos") {
        "Show in Finder"
    } else {
        "Open the folder"
    }
}

/// Show the file in the system's file manager, selected where it can be.
pub fn reveal(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // explorer takes "/select,<path>" as one argument, quoted its own way.
        Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn()?;
    }
    #[cfg(target_os = "macos")]
    Command::new("open").arg("-R").arg(path).spawn()?;
    #[cfg(not(any(windows, target_os = "macos")))]
    Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn()?;
    Ok(())
}

fn badge(ui: &egui::Ui, at: egui::Pos2, text: &str, fill: Color32) {
    let g = egui::WidgetText::from(RichText::new(text).small().strong()).into_galley(ui, Some(TextWrapMode::Truncate), 150.0, egui::TextStyle::Small);
    let r = Rect::from_min_size(at, g.size() + vec2(12.0, 4.0));
    ui.painter().rect_filled(r, 4.0, fill);
    ui.painter().galley(r.min + vec2(6.0, 2.0), g, Color32::WHITE);
}

/// A cube seen from a corner: a document without a picture.
fn paint_part_glyph(p: &egui::Painter, c: egui::Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.5, color);
    let (dx, dy) = (r * 0.866, r * 0.5);
    let top = c + vec2(0.0, -r);
    let ring = [top, c + vec2(dx, -dy), c + vec2(dx, dy), c + vec2(0.0, r), c + vec2(-dx, dy), c + vec2(-dx, -dy)];
    p.add(egui::Shape::closed_line(ring.to_vec(), s));
    for corner in [ring[1], ring[3], ring[5]] {
        p.line_segment([c, corner], s);
    }
}

/// A push pin: a round head on a needle.
fn paint_pin(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    p.circle_filled(c + vec2(0.0, -3.0), 4.5, color);
    p.line_segment([c + vec2(0.0, 1.0), c + vec2(0.0, 8.0)], Stroke::new(1.8, color));
}

impl App {
    /// The home screen in the middle of the window, and what its clicks ask for.
    pub(super) fn home_page(&mut self, ui: &mut egui::Ui) {
        let status = HomeStatus {
            doc: self.doc_label.clone(),
            freecad: if self.worker_error.is_some() { Err(()) } else { Ok(self.freecad.clone()) },
            agent: self.bridge.as_ref().ok().map(|b| b.port),
        };
        for action in self.home.ui(ui, &status) {
            match action {
                HomeAction::New => self.new_document(),
                HomeAction::Open => self.open_dialog(),
                HomeAction::NewProject => self.new_project_dialog(),
                HomeAction::Back => self.home.shown = false,
                HomeAction::OpenRecent(path) => {
                    if path.is_file() {
                        if self.may_discard() {
                            self.open_path(path);
                        }
                    } else {
                        self.error = Some(format!("{} is not there any more: right-click its card to take it off the list", path.display()));
                    }
                }
                HomeAction::ShowProject(path) => {
                    if !path.is_file() {
                        self.error = Some(format!("{} is not there any more: right-click its card to take it off the list", path.display()));
                    } else {
                        match ProjectScreen::open(&path, ui.ctx()) {
                            Ok(screen) => {
                                // Opened from here: it goes to the top of the list.
                                if let Some(e) = self.home.recent.touch(&screen.file, Some(screen.name().to_string())) {
                                    self.error = Some(e);
                                }
                                self.home.project = Some(screen);
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
                HomeAction::Project(action) => self.project_action(action),
                HomeAction::Pin(path, on) => self.error = self.home.recent.set_pinned(&path, on).or(self.error.take()),
                HomeAction::Remove(path) => self.error = self.home.recent.remove(&path).or(self.error.take()),
                HomeAction::Reveal(path) => {
                    if let Err(e) = reveal(&path) {
                        self.error = Some(format!("could not show {}: {e}", path.display()));
                    }
                }
            }
        }
    }

    /// FILE → New, or the home screen's New design: an empty document, outside any project.
    pub(super) fn new_document(&mut self) {
        if !self.may_discard() {
            return;
        }
        if self.freecad.is_none() {
            self.info = Some("FreeCAD is still starting: try again in a moment".into());
            return;
        }
        if self.request("new", serde_json::json!({}), super::Pending::New).is_none() {
            return;
        }
        self.home.shown = false;
        self.project = None;
        // An empty document starts from a view of 100 mm around the origin, not the last
        // document's view.
        self.camera = crate::camera::Camera { ortho: self.camera.ortho, ..Default::default() };
        self.camera.fit(glam::Vec3::new(-50.0, -50.0, 0.0), glam::Vec3::new(50.0, 50.0, 50.0));
        self.ground = None;
    }

    /// Files dropped on the window: the first document or project among them opens.
    pub(super) fn open_dropped(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if dropped.is_empty() {
            return;
        }
        // Dropped on a project's history: FreeCAD documents go into the project.
        if self.home.shown
            && let Some(project) = self.home.project.as_ref().map(|p| p.file.clone())
        {
            let documents: Vec<PathBuf> = dropped.iter().filter(|p| crate::project_add::addable(p)).cloned().collect();
            if !documents.is_empty() {
                self.add_to_project(project, documents);
                return;
            }
        }
        match dropped.into_iter().find(|p| openable(p)) {
            Some(path) => {
                if self.may_discard() {
                    self.open_path(path);
                }
            }
            None => self.error = Some("only FreeCAD documents (.FCStd) and VibeCAD projects (.vibecad) open here; scans go in with SCAN → Import".into()),
        }
    }

    /// While files are dragged over the window: what letting go will do.
    pub(super) fn drop_hint(&self, ctx: &egui::Context) {
        let hovered: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.clone()).collect());
        if hovered.is_empty() {
            return;
        }
        let into = self.home.project.as_ref().filter(|_| self.home.shown).filter(|_| hovered.iter().any(|p| crate::project_add::addable(p)));
        let text = match hovered.iter().find(|p| openable(p)) {
            _ if into.is_some() => format!("Add to {}: copied with the documents they link to", into.map(|p| p.name()).unwrap_or_default()),
            Some(p) => format!("Open {}", p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())),
            None => "Only .FCStd documents and .vibecad projects open here".into(),
        };
        let screen = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop hint")));
        painter.rect(screen.shrink(8.0), 12.0, ACCENT.gamma_multiply(0.12), Stroke::new(2.0, ACCENT), StrokeKind::Inside);
        painter.text(screen.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(22.0), ctx.global_style().visuals.strong_text_color());
    }

    /// Once the view shows the document as it is, keep it as the document's picture.
    pub(super) fn keep_thumbnail(&mut self, ctx: &egui::Context) {
        let Some(t) = self.thumb.as_mut() else { return };
        if self.doc_path.as_deref() != Some(t.doc.as_path()) {
            self.thumb = None; // another document came in the meantime
            return;
        }
        if self.loading.is_none() && self.scene.is_none() {
            self.thumb = None; // the scene could not be read: nothing to picture
            return;
        }
        ctx.request_repaint();
        if self.loading.is_some() {
            return;
        }
        if t.frames > 0 {
            t.frames -= 1;
            return;
        }
        let Some(t) = self.thumb.take() else { return };
        let Some((w, h, rgba)) = self.renderer.read_color() else { return };
        // Where the model's box is in the frame: the picture is framed around it, not the grid.
        let content = self.model_box().map(|(lo, hi)| {
            let vp = self.camera.view_proj(w as f32 / h.max(1) as f32, self.drawn_box());
            let mut r = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for i in 0..8 {
                let corner = glam::Vec3::new([lo.x, hi.x][i & 1], [lo.y, hi.y][i >> 1 & 1], [lo.z, hi.z][i >> 2]);
                let q = vp.project_point3(corner);
                let (x, y) = ((q.x * 0.5 + 0.5) * w as f32, (0.5 - q.y * 0.5) * h as f32);
                r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
            }
            r
        });
        if let Some(rgb) = recent::keep_thumbnail(&t.doc, w as usize, h as usize, &rgba, content) {
            self.home.set_picture(&t.doc, &rgb);
            // A project's card shows its main document.
            if let Some(view) = &self.project
                && view.project.meta.root.as_deref().is_some_and(|root| view.project.rel(&t.doc).as_deref() == Some(root))
            {
                self.home.set_picture(&view.project.file, &rgb);
            }
        }
    }

    /// Whether a document's view is kept as its picture: not an older version's copy, not in
    /// the self-test.
    pub(super) fn wants_thumbnail(&self, path: &Path) -> bool {
        self.selftest.is_none() && self.attached.is_none() && !super::project_panel::in_version_copy(path)
    }

    /// A document was opened or saved: it goes to the top of the recent list.
    pub(super) fn remember_document(&mut self, path: &Path) {
        if self.attached.is_some() || super::project_panel::in_version_copy(path) {
            return;
        }
        // A document of the open project is listed as the project: the home screen keeps
        // projects and documents of their own apart.
        let result = match self.project.as_ref().filter(|p| p.project.rel(path).is_some()) {
            Some(p) => self.home.recent.touch(&p.project.file, Some(p.project.meta.name.clone())),
            None => self.home.recent.touch(path, None),
        };
        if let Some(e) = result {
            self.error = Some(e);
        }
    }
}
