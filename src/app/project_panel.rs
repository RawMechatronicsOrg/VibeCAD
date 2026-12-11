//! The project: a folder with a `.vibecad` metafile, versioned with git under the hood (see
//! project.rs). Its panel on the left shows the branch, the project's files and the branch's
//! history; saving a document of the project commits it to the branch.
//!
//! A branch is a variant of the design. Switching branches puts that variant's files in the
//! folder and opens the document again. An older version opens as a read-only copy, or is
//! compared with the open document body by body, with the worker's `diff`. The agent's edits go
//! to a branch of their own, which the person merges back when they want them.
//!
//! Git works on the window's thread, between frames: switching and merging wait until FreeCAD
//! has finished what it was asked (a save still writing would land on the other branch).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText};
use serde_json::{Value, json};

use super::{App, Pending};
use crate::agent;
use crate::project::{self, CommitInfo, FileEntry, FileStatus, MergePlan, Project};

/// How many commits of the branch the panel lists.
const HISTORY: usize = 200;
/// How often the panel reads the files' state again: other programs change them too.
const REREAD: Duration = Duration::from_secs(3);
/// Older versions written for opening or comparing are removed after this long.
const KEEP_VERSIONS: Duration = Duration::from_secs(7 * 86_400);
/// A folder with more files or bytes than this is made a project only after asking.
const LARGE_FOLDER: (usize, u64) = (2_000, 2 << 30);

pub struct ProjectView {
    pub project: Project,
    files: Vec<FileEntry>,
    history: Vec<CommitInfo>,
    /// The commit the history was read at: it is read again only when HEAD moves.
    head: Option<String>,
    branches: Vec<String>,
    branch: Option<String>,
    read_at: Option<Instant>,
    /// Typed in the panel: a new branch's name, the message of a commit of every change.
    new_branch: String,
    message: String,
    merge: Option<MergeDialog>,
    /// The agent's edits go to a branch of their own.
    agent_branch: bool,
    /// The agent's branch made in this session, and the branch it started from.
    agent_base: Option<(String, String)>,
    /// The agent changed the document since the last commit.
    agent_edits: bool,
    /// The open document is an older version's read-only copy: its short id and summary.
    version: Option<(String, String)>,
    /// The version being opened, until the worker answers.
    pub(super) opening_version: Option<(String, String)>,
    compare: Option<Compare>,
    /// What waits for the agent's work to be saved on its branch (see `save_agent_work_first`).
    queued: Option<Do>,
    /// The commit clicked in the history, which shows its buttons.
    selected: Option<String>,
}

/// Merging another branch into this one, while the person picks a version of each file both
/// changed.
struct MergeDialog {
    theirs: String,
    /// The branch it merges into, as it was when the dialog opened.
    ours: Option<String>,
    theirs_only: Vec<String>,
    /// A file changed on both branches, and whether their version is taken.
    both: Vec<(String, bool)>,
}

/// The open document compared with an older version.
struct Compare {
    /// The version's short id and summary.
    label: String,
    /// The worker request whose reply is awaited: reading the version, then the diff. Replies
    /// to another (a comparison closed or replaced) are dropped.
    request: Option<u64>,
    /// The worker's `diff` reply, once it is back.
    result: Option<Value>,
    picture: Option<egui::TextureHandle>,
}

enum Do {
    Open(String),
    /// Pick documents to add to the project.
    AddFiles,
    SetRoot(String),
    Switch(String),
    NewBranch(String),
    Merge(String),
    /// Go back to the base branch and merge the agent's branch into it.
    MergeBack { agent: String, base: String },
    FinishMerge,
    CancelMerge,
    CommitAll(String),
    OpenVersion(usize),
    Compare(usize),
    Select(String),
}

impl ProjectView {
    fn new(project: Project) -> Self {
        ProjectView {
            project,
            files: Vec::new(),
            history: Vec::new(),
            head: None,
            branches: Vec::new(),
            branch: None,
            read_at: None,
            new_branch: String::new(),
            message: String::new(),
            merge: None,
            agent_branch: true,
            agent_base: None,
            agent_edits: false,
            version: None,
            opening_version: None,
            compare: None,
            queued: None,
            selected: None,
        }
    }

    /// Read the branch and the files from git again, and the history when HEAD moved.
    fn read(&mut self) -> Result<(), String> {
        self.read_at = Some(Instant::now());
        self.branch = self.project.branch();
        self.branches = self.project.branches().map_err(|e| format!("{e:#}"))?;
        self.files = self.project.files().map_err(|e| format!("{e:#}"))?;
        let head = self.project.head_id();
        if head != self.head || self.history.is_empty() {
            self.history = self.project.history(HISTORY).map_err(|e| format!("{e:#}"))?;
            self.head = head;
        }
        Ok(())
    }

    fn dirty(&self) -> usize {
        self.files.iter().filter(|f| f.status != FileStatus::Clean).count()
    }
}

/// Whether the path names a project's metafile.
pub fn is_project_file(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(project::EXTENSION))
}

fn is_document(rel: &str) -> bool {
    rel.rsplit('.').next().is_some_and(|e| e.eq_ignore_ascii_case("fcstd"))
}

/// Where older versions are written for opening (see `Project::version_dir`).
fn versions_root() -> PathBuf {
    std::env::temp_dir().join("vibecad-versions")
}

/// Whether a path is in an older version's copy, which is never written to.
pub fn in_version_copy(p: &Path) -> bool {
    p.starts_with(versions_root())
}

/// The short id of the version a copy's path is in: `<versions>/<full id>/...`.
fn version_of_copy(p: &Path) -> Option<String> {
    let id = p.strip_prefix(versions_root()).ok()?.components().next()?.as_os_str().to_string_lossy().into_owned();
    Some(id.chars().take(7).collect())
}

/// Documents being added to a project (see `add_to_project`).
pub(super) struct Adding {
    project: PathBuf,
    picked: usize,
    rx: std::sync::mpsc::Receiver<Result<crate::project_add::Added, String>>,
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
        if cfg!(windows) { p.to_string_lossy().to_lowercase() } else { p.to_string_lossy().into_owned() }
    };
    norm(a) == norm(b)
}

fn ask(text: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title("VibeCAD")
        .set_description(text)
        .set_buttons(rfd::MessageButtons::YesNo)
        .set_level(rfd::MessageLevel::Warning)
        .show()
        == rfd::MessageDialogResult::Yes
}

fn short(id: &str) -> &str {
    &id[..7.min(id.len())]
}

impl App {
    /// Open a document, or a project and its root document.
    pub(super) fn open_path(&mut self, path: PathBuf) {
        // Picked from the home screen or dropped on the window before FreeCAD runs: it opens
        // once FreeCAD is ready.
        if self.freecad.is_none() && self.worker_error.is_none() && self.attached.is_none() {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            self.info = Some(format!("{name} opens once FreeCAD has started"));
            self.open_on_ready = Some(path);
            return;
        }
        if is_project_file(&path) {
            self.open_project(&path);
        } else {
            self.open(path);
        }
    }

    fn open_project(&mut self, file: &Path) {
        let project = match Project::open(file) {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(format!("cannot open the project {}: {e:#}", file.display()));
                return;
            }
        };
        let root = project.meta.root.as_deref().map(|r| project.abs(r));
        self.set_project(project);
        match root {
            Some(r) if r.is_file() => {
                if self.doc_path.as_deref() != Some(r.as_path()) {
                    self.open(r);
                }
            }
            Some(r) => self.info = Some(format!("the project's document {} is not in the folder", r.display())),
            None => self.info = Some("the project has no document yet: open one of its files, or save a document into its folder".into()),
        }
    }

    pub(super) fn set_project(&mut self, project: Project) {
        Project::prune_versions(KEEP_VERSIONS);
        let mut view = ProjectView::new(project);
        if let Err(e) = view.read() {
            self.error = Some(e);
        }
        self.project = Some(view);
        self.show_title();
    }

    /// FILE → New project: a folder becomes a project; what it holds is its first commit.
    pub(super) fn new_project_dialog(&mut self) {
        let start = self.doc_path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let mut dialog = rfd::FileDialog::new().set_title("Folder of the new project");
        if let Some(s) = start {
            dialog = dialog.set_directory(s);
        }
        let Some(folder) = dialog.pick_folder() else { return };
        let (files, bytes) = Project::survey(&folder, LARGE_FOLDER.0 + 1);
        if (files > LARGE_FOLDER.0 || bytes > LARGE_FOLDER.1)
            && !ask(&format!(
                "{} holds {}{files} files, {:.1} GB. All of them would be committed to the project's history. Make it a project?",
                folder.display(),
                if files > LARGE_FOLDER.0 { "more than " } else { "" },
                bytes as f64 / 1e9
            ))
        {
            return;
        }
        // A project in someone else's repository (a home folder kept in git) would move that
        // repository's branches: by default the project gets one of its own.
        let own = match Project::enclosing_repository(&folder) {
            None => true,
            Some(outer) => !ask(&format!(
                "{} is inside the git repository {}.\n\nKeep the project's versions in that repository? Its branches are then shared with everything else in it.\n\nNo starts a repository of the project's own in the folder.",
                folder.display(),
                outer.display()
            )),
        };
        let name = folder.file_name().map_or_else(|| "project".to_string(), |n| n.to_string_lossy().into_owned());
        match Project::create(&folder, &name, own) {
            Ok(p) => {
                let file = p.file.clone();
                self.info = Some(format!("made the project {} in {}", p.meta.name, folder.display()));
                drop(p);
                // The open document stays open when it is in the folder; else the root opens.
                if self.doc_path.as_deref().is_some_and(|d| d.starts_with(&folder)) {
                    if let Ok(p) = Project::open(&file) {
                        self.set_project(p);
                    }
                } else if self.may_discard() {
                    self.open_project(&file);
                }
            }
            Err(e) => self.error = Some(format!("cannot make a project in {}: {e:#}", folder.display())),
        }
    }

    /// A document was opened (not read again): follow it with the project it belongs to. A copy
    /// of an older version stays read-only however it was opened (a restart reopens it too).
    pub(super) fn project_follow(&mut self, path: &Path) {
        if in_version_copy(path) {
            if let Some(p) = self.project.as_mut() {
                p.version = p.opening_version.take().or_else(|| version_of_copy(path).map(|s| (s, String::new())));
                p.compare = None;
            }
            self.show_title();
            return;
        }
        if let Some(p) = self.project.as_mut() {
            p.version = None;
            p.opening_version = None;
            p.compare = None;
            p.agent_edits = false;
            if p.project.rel(path).is_some() {
                p.read_at = None;
                self.show_title();
                return;
            }
        }
        self.project = None;
        if let Some(file) = Project::find_for(path) {
            match Project::open(&file) {
                Ok(p) => self.set_project(p),
                Err(e) => self.error = Some(format!("cannot open the project {}: {e:#}", file.display())),
            }
        }
        self.show_title();
    }

    /// An open failed: a version being opened is not.
    pub(super) fn project_open_failed(&mut self) {
        if let Some(p) = self.project.as_mut() {
            p.opening_version = None;
        }
    }

    pub(super) fn show_title(&self) {
        let doc = self.doc_label.as_deref().unwrap_or("");
        let title = match &self.project {
            Some(p) => match &p.version {
                Some((short, _)) => format!("VibeCAD — {doc} · {} @ {short} (read-only)", p.project.meta.name),
                None => {
                    let branch = p.project.branch().unwrap_or_else(|| "detached".into());
                    format!("VibeCAD — {doc} · {} [{branch}]", p.project.meta.name)
                }
            },
            None => format!("VibeCAD — {doc}"),
        };
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
    }

    /// The open document is an older version's copy, which is not saved over.
    pub(super) fn viewing_version(&self) -> Option<String> {
        self.project.as_ref().and_then(|p| p.version.as_ref()).map(|(short, _)| short.clone())
    }

    /// The document was saved: it is no longer a version's copy if it went elsewhere, and in the
    /// project it is committed, with the steps made since the last save as the message.
    pub(super) fn commit_saved(&mut self, path: &Path, steps: &Value) {
        let Some(p) = self.project.as_mut() else { return };
        if p.version.is_some() && !in_version_copy(path) {
            p.version = None;
            p.compare = None;
            self.show_title();
        }
        let Some(p) = self.project.as_mut() else { return };
        p.read_at = None;
        let Some(rel) = p.project.rel(path) else { return };
        let steps: Vec<&str> = steps.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let mut message = commit_summary(&rel, &steps);
        if steps.len() > 1 {
            message.push_str("\n\n");
            for s in &steps {
                message.push_str(&format!("- {s}\n"));
            }
        }
        if std::mem::take(&mut p.agent_edits) {
            message = format!("{}\n\nEdited by the agent through VibeCAD's MCP server.\n", message.trim_end());
        }
        let mut paths = vec![rel];
        if let Some(meta) = p.project.rel(&p.project.file) {
            paths.push(meta);
        }
        match p.project.commit(Some(&paths), &message) {
            Ok(Some(id)) => {
                let branch = p.project.branch().unwrap_or_else(|| "detached HEAD".into());
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                self.info = Some(format!("saved {name}, committed {} on {branch}", short(&id)));
            }
            Ok(None) => {}
            Err(e) => self.error = Some(format!("saved, but the commit failed: {e:#}")),
        }
    }

    /// The agent changed the document. In a project its edits go to a branch of their own, made
    /// from the branch the person is on, unless the person had edits not saved when the agent
    /// started: those would end up on the agent's branch, so the agent stays on theirs.
    pub(super) fn agent_edited(&mut self, person_unsaved: bool) {
        let Some(p) = self.project.as_mut() else { return };
        p.agent_edits = true;
        if !p.agent_branch || p.version.is_some() {
            return;
        }
        let Some(base) = p.project.branch() else { return };
        if base.starts_with("agent/") {
            return;
        }
        if person_unsaved {
            self.info = Some(format!("the agent edits on {base}: your edits there were not saved yet"));
            return;
        }
        let stamp = stamp(now_secs());
        let mut made = Err(anyhow::anyhow!("no name was free"));
        for n in 1..10 {
            let name = if n == 1 { format!("agent/{stamp}") } else { format!("agent/{stamp}-{n}") };
            if p.branches.contains(&name) {
                continue;
            }
            made = p.project.create_branch(&name, true).map(|()| name);
            if made.is_ok() {
                break;
            }
        }
        match made {
            Ok(name) => {
                self.info = Some(format!("the agent's edits go to the branch {name}, made from {base}"));
                p.agent_base = Some((name, base));
                p.merge = None;
                p.read_at = None;
                self.show_title();
            }
            Err(e) => self.error = Some(format!("cannot make a branch for the agent, it edits on {base}: {e:#}")),
        }
    }

    /// For the agent's get_status.
    pub(super) fn project_status(&mut self) -> Value {
        self.project_tick();
        let Some(p) = &self.project else { return Value::Null };
        json!({
            "name": p.project.meta.name,
            "folder": p.project.dir.to_string_lossy(),
            "root": p.project.meta.root,
            "branch": p.branch,
            "uncommitted_files": p.files.iter().filter(|f| f.status != FileStatus::Clean).map(|f| &f.rel).collect::<Vec<_>>(),
            "last_commit": p.history.first().map(|c| json!({ "id": c.short, "summary": c.summary })),
            "read_only_version": p.version.as_ref().map(|(short, _)| short),
            "note": "Saving commits the document to the branch. The agent's edits go to a branch of their own (agent/...), which the person merges.",
        })
    }

    /// Ask which documents to add to the project, then add them.
    pub(super) fn pick_files_to_add(&mut self, project: PathBuf) {
        if let Some(files) = rfd::FileDialog::new().set_title("Add to the project").add_filter("FreeCAD document", &["FCStd", "fcstd", "FCSTD"]).pick_files() {
            self.add_to_project(project, files);
        }
    }

    /// Add documents to a project on a thread (see project_add.rs); `take_added` reports it.
    pub(super) fn add_to_project(&mut self, project: PathBuf, files: Vec<PathBuf>) {
        if self.adding.is_some() {
            self.info = Some("still adding the last files: try again when that is done".into());
            return;
        }
        if let Some(f) = files.iter().find(|f| !crate::project_add::addable(f)) {
            self.error = Some(format!("{} is not a FreeCAD document: only .FCStd files go into a project", f.display()));
            return;
        }
        // The copy is made of the file: what is not saved is not in it.
        let unsaved = self.modified && self.doc_path.as_ref().is_some_and(|d| files.iter().any(|f| same_path(f, d)));
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.ctx.clone();
        let (p, list) = (project.clone(), files.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::project_add::add_files(&p, &list).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        let names: Vec<String> = files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
        self.info = Some(format!(
            "adding {} to the project…{}",
            names.join(", "),
            if unsaved { " (as saved: the open document's unsaved changes are not in the copy)" } else { "" }
        ));
        self.adding = Some(Adding { project, picked: files.len(), rx });
    }

    /// Documents added to a project: say what happened, and show the project as it is now.
    pub(super) fn take_added(&mut self) {
        let Some(a) = &self.adding else { return };
        let result = match a.rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("adding stopped".into()),
        };
        let a = self.adding.take().expect("checked above");
        match result {
            Ok(added) => {
                self.info = Some(format!("Added to the project: {}", added.summary(a.picked)));
                if let Some(p) = self.project.as_mut().filter(|p| p.project.file == a.project) {
                    // The metafile may name a main document now.
                    if let Ok(fresh) = Project::open(&a.project) {
                        p.project = fresh;
                    }
                    p.read_at = None;
                }
            }
            Err(e) => self.error = Some(format!("could not add to the project: {e}")),
        }
    }

    /// Read the project's state again when something changed it, shown or not.
    pub(super) fn project_tick(&mut self) {
        if !self.busy()
            && self.agent_jobs.is_empty()
            && let Some(d) = self.project.as_mut().and_then(|p| p.queued.take())
        {
            if self.modified {
                self.error = Some("the agent's work could not be saved, so its branch was not left".into());
            } else {
                self.project_do(d);
            }
        }
        if let Some(p) = self.project.as_mut()
            && p.read_at.is_none()
            && let Err(e) = p.read()
        {
            self.error = Some(e);
        }
    }

    pub(super) fn project_panel(&mut self, ui: &mut egui::Ui) {
        if let Some(p) = self.project.as_mut()
            && p.read_at.is_none_or(|t| t.elapsed() >= REREAD)
            && let Err(e) = p.read()
        {
            self.error = Some(e);
        }
        ui.ctx().request_repaint_after(REREAD);
        let doc = self.doc_path.clone();
        let Some(p) = self.project.as_mut() else { return };
        let mut todo = Vec::new();
        ui.add_space(4.0);
        ui.label(RichText::new(&p.project.meta.name).strong().size(15.0)).on_hover_text(p.project.file.display().to_string());
        ui.label(RichText::new(p.project.dir.display().to_string()).small().weak());
        let repository = p.project.repository();
        if repository != p.project.dir {
            ui.label(RichText::new(format!("versions kept in the repository {}", repository.display())).small().weak())
                .on_hover_text("The project's folder is inside this git repository: branches, switching and merging are the whole repository's.");
        }
        if let Some((short, summary)) = &p.version {
            ui.add_space(4.0);
            ui.colored_label(Color32::from_rgb(214, 140, 40), format!("Version {short}, read-only {summary}"))
                .on_hover_text("An older version's copy. Save as keeps it under another name; a file of the project opens the branch again.");
        }
        ui.separator();
        branch_section(ui, p, &mut todo);
        ui.separator();
        files_section(ui, p, doc.as_deref(), &mut todo);
        ui.separator();
        history_section(ui, p, &mut todo);
        for d in todo {
            self.project_do(d);
        }
    }

    fn project_do(&mut self, d: Do) {
        let Some(p) = self.project.as_mut() else { return };
        match d {
            Do::AddFiles => {
                let file = p.project.file.clone();
                self.pick_files_to_add(file);
            }
            Do::Open(rel) => {
                let path = p.project.abs(&rel);
                if self.doc_path.as_deref() != Some(path.as_path()) && self.may_discard() {
                    self.open(path);
                }
            }
            Do::SetRoot(rel) => {
                if let Err(e) = p.project.set_root(Some(&rel)) {
                    self.error = Some(format!("{e:#}"));
                }
                p.read_at = None;
            }
            Do::Switch(name) => {
                if let Some(Do::Switch(name)) = self.save_agent_work_first(Do::Switch(name)) {
                    self.switch_branch(&name);
                }
            }
            Do::NewBranch(name) => {
                let name = name.trim().replace(' ', "-");
                match p.project.create_branch(&name, true) {
                    Ok(()) => {
                        p.new_branch.clear();
                        p.merge = None;
                        self.info = Some(format!("on the new branch {name}"));
                    }
                    Err(e) => self.error = Some(format!("cannot make the branch {name}: {e:#}")),
                }
                p.read_at = None;
                self.show_title();
            }
            Do::Merge(theirs) => self.start_merge(theirs, false),
            Do::MergeBack { agent, base } => {
                let Some(Do::MergeBack { agent, base }) = self.save_agent_work_first(Do::MergeBack { agent, base }) else { return };
                if self.switch_branch_quietly(&base) {
                    self.start_merge(agent, true);
                }
            }
            Do::CancelMerge => p.merge = None,
            Do::FinishMerge => self.finish_merge(),
            Do::CommitAll(message) => {
                if self.checkout_blocked() {
                    return;
                }
                let Some(p) = self.project.as_mut() else { return };
                let message = if message.trim().is_empty() { "Changes in the project's files".to_string() } else { message };
                match p.project.commit(None, &message) {
                    Ok(Some(id)) => {
                        p.message.clear();
                        self.info = Some(format!("committed {}", short(&id)));
                    }
                    Ok(None) => self.info = Some("nothing to commit".into()),
                    Err(e) => self.error = Some(format!("cannot commit: {e:#}")),
                }
                p.read_at = None;
            }
            Do::OpenVersion(i) => self.open_version(i),
            Do::Compare(i) => self.compare_version(i),
            Do::Select(id) => p.selected = if p.selected.as_ref() == Some(&id) { None } else { Some(id) },
        }
    }

    /// Leaving the agent's branch with its edits not saved would lose them: they are only in
    /// FreeCAD. Save them to the document's file first, which commits them on the agent's
    /// branch, and do `d` once that is done (`project_tick`). Gives `d` back when it may go now.
    fn save_agent_work_first(&mut self, d: Do) -> Option<Do> {
        let p = self.project.as_mut()?;
        let on_agent = p.project.branch().is_some_and(|b| b.starts_with("agent/"));
        let path = self.doc_path.clone().filter(|d| p.version.is_none() && p.project.rel(d).is_some());
        match path {
            Some(path) if on_agent && self.modified => {
                if self.checkout_blocked() {
                    return None;
                }
                let p = self.project.as_mut()?;
                p.queued = Some(d);
                self.info = Some("saving the agent's work on its branch first".into());
                self.save_to(path);
                None
            }
            _ => Some(d),
        }
    }

    /// Why git may not change the folder now: FreeCAD is still saving, loading or editing, or
    /// the agent waits for an answer. Its document would be read or written across the change.
    fn checkout_blocked(&mut self) -> bool {
        if self.busy() || !self.agent_jobs.is_empty() {
            self.error = Some("FreeCAD is still busy (saving, loading, editing or checking): try again in a moment".into());
            return true;
        }
        if self.adding.is_some() {
            self.error = Some("files are being added to the project: try again when that is done".into());
            return true;
        }
        false
    }

    /// Commit what is not committed, after asking; false when the person says no or it fails.
    fn commit_before(&mut self, what: &str) -> bool {
        let Some(p) = self.project.as_mut() else { return false };
        let dirty = match p.project.dirty() {
            Ok(d) => d,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                return false;
            }
        };
        if dirty.is_empty() {
            return true;
        }
        let names: Vec<&str> = dirty.iter().take(6).map(|f| f.rel.as_str()).collect();
        let more = if dirty.len() > 6 { format!(" and {} more", dirty.len() - 6) } else { String::new() };
        let branch = p.branch.clone().unwrap_or_else(|| "this branch".into());
        let text = format!("These files changed and are not committed: {}{more}.\n\nCommit them on {branch} before {what}?", names.join(", "));
        if !ask(&text) {
            return false;
        }
        p.read_at = None;
        match p.project.commit(None, &format!("Changes before {what}")) {
            Ok(_) => true,
            Err(e) => {
                self.error = Some(format!("cannot commit: {e:#}"));
                false
            }
        }
    }

    /// Unsaved edits in the window are lost by a checkout: ask, unless it shows a version's copy.
    fn may_leave(&self) -> bool {
        self.viewing_version().is_some() || self.may_discard()
    }

    pub(super) fn switch_branch(&mut self, name: &str) {
        if self.switch_branch_quietly(name) {
            self.info = Some(format!("on {name}"));
            self.reopen_after_checkout();
        }
    }

    /// Check out a branch, after the checks a checkout needs; the document is not read again.
    fn switch_branch_quietly(&mut self, name: &str) -> bool {
        if self.checkout_blocked() || !self.may_leave() || !self.commit_before(&format!("switching to {name}")) {
            return false;
        }
        let Some(p) = self.project.as_mut() else { return false };
        p.merge = None;
        p.read_at = None;
        if let Err(e) = p.project.switch(name) {
            self.error = Some(format!("cannot switch to {name}: {e:#}"));
            return false;
        }
        true
    }

    /// The folder holds another version of the files: read the document again, or the
    /// project's root when the document is not on this branch, or start an empty document so
    /// that nothing of the other branch stays open to be saved here.
    fn reopen_after_checkout(&mut self) {
        let Some(p) = self.project.as_mut() else { return };
        // The metafile may differ on this branch, or be missing from it.
        match Project::open(&p.project.file) {
            Ok(fresh) => p.project = fresh,
            Err(e) => self.error = Some(format!("this branch has no project file {}: {e:#}", p.project.file.display())),
        }
        let Some(p) = self.project.as_mut() else { return };
        p.read_at = None;
        let viewing = p.version.is_some();
        // Whatever opens next is the branch's file or a new document, never an older version.
        p.version = None;
        p.opening_version = None;
        p.compare = None;
        // Edits not saved were discarded by the checkout, the agent's among them.
        p.agent_edits = false;
        let root = p.project.meta.root.as_deref().map(|r| p.project.abs(r));
        self.modified = false;
        self.opened_at = Some(Instant::now());
        match self.doc_path.clone() {
            Some(path) if !viewing && path.is_file() => {
                self.request("open", json!({ "path": path.to_string_lossy(), "reload": true }), Pending::Reload(path));
            }
            // "reload" closes every document first, so links are read from this branch's files.
            _ => match root.filter(|r| r.is_file()) {
                Some(r) => {
                    self.request("open", json!({ "path": r.to_string_lossy(), "reload": true }), Pending::Open(r));
                }
                None => {
                    self.info = Some("the open document is not on this branch, and the project names no other: a new document is open".into());
                    self.request("new", json!({}), Pending::New);
                }
            },
        }
        self.show_title();
    }

    /// Merge `theirs` into the branch the folder holds. `checked_out`: a switch just happened,
    /// so the document is read again whatever the merge does.
    fn start_merge(&mut self, theirs: String, checked_out: bool) {
        if !checked_out && (self.checkout_blocked() || !self.may_leave() || !self.commit_before(&format!("merging {theirs}"))) {
            return;
        }
        let Some(p) = self.project.as_mut() else { return };
        match p.project.merge_plan(&theirs) {
            Ok(MergePlan::UpToDate) => {
                self.info = Some(format!("this branch already holds everything of {theirs}"));
                if checked_out {
                    self.reopen_after_checkout();
                }
            }
            Ok(MergePlan::FastForward) => self.merge_now(&theirs, &[]),
            Ok(MergePlan::Merge { both, .. }) if both.is_empty() => self.merge_now(&theirs, &[]),
            Ok(MergePlan::Merge { theirs_only, both }) => {
                // This branch's version is kept unless the person picks theirs.
                p.merge = Some(MergeDialog { ours: p.project.branch(), theirs, theirs_only, both: both.into_iter().map(|f| (f, false)).collect() });
                if checked_out {
                    self.reopen_after_checkout();
                }
            }
            Err(e) => {
                self.error = Some(format!("cannot merge {theirs}: {e:#}"));
                if checked_out {
                    self.reopen_after_checkout();
                }
            }
        }
    }

    fn finish_merge(&mut self) {
        if self.checkout_blocked() {
            return;
        }
        let Some(p) = self.project.as_mut() else { return };
        let Some(m) = p.merge.take() else { return };
        if p.project.branch() != m.ours {
            self.error = Some(format!("the branch changed since the merge of {} was started: start it again", m.theirs));
            return;
        }
        // Edits made while the dialog was open would be lost by the checkout.
        if !self.may_leave() || !self.commit_before(&format!("merging {}", m.theirs)) {
            if let Some(p) = self.project.as_mut() {
                p.merge = Some(m);
            }
            return;
        }
        let take: Vec<String> = m.both.into_iter().filter(|(_, t)| *t).map(|(f, _)| f).collect();
        self.merge_now(&m.theirs, &take);
    }

    fn merge_now(&mut self, theirs: &str, take_theirs: &[String]) {
        let Some(p) = self.project.as_mut() else { return };
        match p.project.merge(theirs, take_theirs) {
            Ok(id) => {
                let ours = p.project.branch().unwrap_or_default();
                self.info = Some(format!("merged {theirs} into {ours}: {}", short(&id)));
                if p.agent_base.as_ref().is_some_and(|(a, _)| a == theirs) {
                    p.agent_base = None;
                }
            }
            Err(e) => self.error = Some(format!("cannot merge {theirs}: {e:#}")),
        }
        // A failed merge may have checked out part of the files; read them as they are.
        self.reopen_after_checkout();
    }

    /// Open an older version's copy of the open document (or of the project's root), read-only.
    fn open_version(&mut self, i: usize) {
        let Some((path, short, summary)) = self.version_file(i) else { return };
        if !self.may_discard() {
            return;
        }
        if let Some(p) = self.project.as_mut() {
            p.opening_version = Some((short, summary));
        }
        self.open(path);
    }

    /// Compare the open document with its version in commit `i`, body by body.
    fn compare_version(&mut self, i: usize) {
        let Some((path, short, summary)) = self.version_file(i) else { return };
        let label = format!("{short} · {summary}");
        let request = self.request("load_version", json!({ "path": path.to_string_lossy(), "label": short }), Pending::LoadVersion(label.clone()));
        if request.is_none() {
            return; // FreeCAD is not running: `request` said so
        }
        if let Some(p) = self.project.as_mut() {
            p.compare = Some(Compare { label, request, result: None, picture: None });
        }
    }

    /// The open document's file (else the project's root) as commit `i` of the history has it.
    fn version_file(&mut self, i: usize) -> Option<(PathBuf, String, String)> {
        let c = self.project.as_ref()?.history.get(i)?.clone();
        match self.version_of(&c.id) {
            Ok(path) => Some((path, c.short, c.summary)),
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    /// The open document's file as a commit has it (the project's root when no document is
    /// open): `rev` is an id, a branch or any git revision ("HEAD", "main~2").
    pub(super) fn version_of(&self, rev: &str) -> Result<PathBuf, String> {
        let p = self.project.as_ref().ok_or("the document is not in a project: there are no commits to compare with")?;
        if p.version.is_some() {
            return Err("the open document is already an older version's copy".into());
        }
        let rel = match self.doc_path.as_deref() {
            Some(d) => p.project.rel(d).ok_or_else(|| format!("{} is not in the project's folder", d.display()))?,
            None if self.doc_label.is_some() => return Err("the open document has no file in the project yet: save it there first".into()),
            None => p.project.meta.root.clone().ok_or("open a document of the project first")?,
        };
        let dir = p.project.version_dir(rev).map_err(|e| format!("cannot read version {rev}: {e:#}"))?;
        let path = dir.join(&rel);
        if !path.is_file() {
            return Err(format!("{rel} is not in version {rev}"));
        }
        Ok(path)
    }

    /// The worker read the version: compare the document as it is now with it.
    pub(super) fn on_version_loaded(&mut self, id: u64, label: String, v: &Value) {
        let Some(state) = v["state"].as_str() else { return };
        if !self.project.as_ref().and_then(|p| p.compare.as_ref()).is_some_and(|c| c.request == Some(id)) {
            return; // closed, or replaced by another comparison
        }
        let request = self.request("diff", json!({ "before": state, "state": "current" }), Pending::Compare(label));
        if let Some(c) = self.project.as_mut().and_then(|p| p.compare.as_mut()) {
            c.request = request;
        }
    }

    pub(super) fn on_compared(&mut self, id: u64, label: String, v: Value) {
        if !self.project.as_ref().and_then(|p| p.compare.as_ref()).is_some_and(|c| c.request == Some(id)) {
            return;
        }
        let picture = agent::render_sections(&v["sections"], 900).map(|p| {
            let img = egui::ColorImage::from_rgb([p.width, p.height], &p.rgb);
            self.ctx.load_texture("compare", img, egui::TextureOptions::LINEAR)
        });
        if let Some(p) = self.project.as_mut() {
            p.compare = Some(Compare { label, request: None, result: Some(v), picture });
        }
    }

    pub(super) fn compare_failed(&mut self, id: u64) {
        if let Some(p) = self.project.as_mut()
            && p.compare.as_ref().is_some_and(|c| c.request == Some(id))
        {
            p.compare = None;
        }
    }

    /// FreeCAD was restarted: no reply to a comparison or a queued step will come.
    pub(super) fn project_restarted(&mut self) {
        if let Some(p) = self.project.as_mut() {
            p.compare = None;
            p.queued = None;
        }
    }

    pub(super) fn comparing(&self) -> bool {
        self.project.as_ref().is_some_and(|p| p.compare.is_some())
    }

    /// The comparison with an older version, as an overlay over the view.
    pub(super) fn compare_panel(&mut self, ui: &mut egui::Ui) {
        let Some(c) = self.project.as_ref().and_then(|p| p.compare.as_ref()) else { return };
        let mut close = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Now against {}", c.label)).small());
            if ui.small_button("Close").clicked() {
                close = true;
            }
        });
        match &c.result {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("reading the version and comparing…");
                });
            }
            Some(v) => {
                let bodies = v["bodies"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let changed: Vec<&Value> = bodies.iter().filter(|b| b["change"] != "unchanged").collect();
                if changed.is_empty() {
                    ui.label("Every body is the same as in that version.");
                }
                egui::Grid::new("compare").num_columns(3).striped(true).show(ui, |ui| {
                    for b in &changed {
                        ui.label(b["label"].as_str().unwrap_or(""));
                        let change = b["change"].as_str().unwrap_or("");
                        let color = match change {
                            "created" => Color32::from_rgb(40, 150, 80),
                            "removed" => Color32::LIGHT_RED,
                            _ => ui.visuals().text_color(),
                        };
                        ui.colored_label(color, change);
                        match b["delta_volume"].as_f64() {
                            Some(d) => ui.label(format!("{d:+.1} mm3")),
                            None => ui.weak(b["error"].as_str().unwrap_or("")),
                        };
                        ui.end_row();
                    }
                });
                let same = bodies.len() - changed.len();
                if same > 0 {
                    ui.weak(format!("{same} bodies unchanged"));
                }
                if let Some(t) = &c.picture {
                    let w = ui.available_width().min(t.size_vec2().x);
                    ui.add(egui::Image::from_texture(egui::load::SizedTexture::from_handle(t)).max_width(w))
                        .on_hover_text("Cuts through the changed region along x, y and z. Grey: in both, green: added since that version, red: removed since.");
                }
            }
        }
        if close && let Some(p) = self.project.as_mut() {
            p.compare = None;
        }
    }
}

fn branch_section(ui: &mut egui::Ui, p: &mut ProjectView, todo: &mut Vec<Do>) {
    let current = p.branch.clone();
    // Every branch: the one the folder holds is lit; a click on another switches to it.
    egui::CollapsingHeader::new(RichText::new(format!("Branches ({})", p.branches.len())).strong())
        .id_salt("project-branches")
        .default_open(true)
        .show(ui, |ui| {
            for b in &p.branches {
                let here = current.as_ref() == Some(b);
                ui.horizontal(|ui| {
                    let tip = if here {
                        "The branch the folder holds now; saving commits to it"
                    } else {
                        "Switch to this branch: its files go in the folder and the document opens again"
                    };
                    let r = ui.selectable_label(here, b.as_str()).on_hover_text(tip);
                    if r.clicked() && !here {
                        todo.push(Do::Switch(b.clone()));
                    }
                    if !here
                        && ui
                            .small_button("Merge here")
                            .on_hover_text(format!("Merge {b} into {}", current.as_deref().unwrap_or("this branch")))
                            .clicked()
                    {
                        todo.push(Do::Merge(b.clone()));
                    }
                });
            }
        });
    ui.horizontal(|ui| {
        let field = egui::TextEdit::singleline(&mut p.new_branch).hint_text("new branch").desired_width(ui.available_width() - 60.0);
        let r = ui.add(field);
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ok = !p.new_branch.trim().is_empty();
        if (ui.add_enabled(ok, egui::Button::new("Make")).on_hover_text("A new branch from this one; the work goes on there").clicked() || enter) && ok {
            todo.push(Do::NewBranch(p.new_branch.clone()));
        }
    });
    if let Some((agent_branch, base)) = &p.agent_base
        && current.as_ref() == Some(agent_branch)
    {
        ui.add_space(4.0);
        ui.colored_label(ui.visuals().selection.bg_fill, format!("The agent's edits go to this branch, made from {base}."));
        ui.horizontal(|ui| {
            if ui.button(format!("Merge into {base}")).on_hover_text(format!("Go to {base} and take the agent's work there")).clicked() {
                todo.push(Do::MergeBack { agent: agent_branch.clone(), base: base.clone() });
            }
            if ui.button(format!("Back to {base}")).on_hover_text("Leave the agent's work on its branch").clicked() {
                todo.push(Do::Switch(base.clone()));
            }
        });
    }
    ui.checkbox(&mut p.agent_branch, "Agent edits on a branch of their own")
        .on_hover_text("When the agent changes the document, VibeCAD makes a branch agent/<time> from this one; you merge it when you want its work.");
    if let Some(m) = p.merge.as_mut() {
        ui.add_space(4.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!("Merge {}", m.theirs));
            if !m.theirs_only.is_empty() {
                ui.label(RichText::new(format!("{} files come from {}: {}", m.theirs_only.len(), m.theirs, m.theirs_only.join(", "))).small());
            }
            ui.label(RichText::new("Changed on both branches: pick a version of each.").small());
            for (file, take) in &mut m.both {
                ui.label(file.as_str());
                ui.horizontal(|ui| {
                    ui.radio_value(take, false, "this branch's");
                    ui.radio_value(take, true, format!("{}'s", m.theirs));
                });
            }
            ui.horizontal(|ui| {
                if ui.button("Merge").clicked() {
                    todo.push(Do::FinishMerge);
                }
                if ui.button("Cancel").clicked() {
                    todo.push(Do::CancelMerge);
                }
            });
        });
    }
}

fn files_section(ui: &mut egui::Ui, p: &mut ProjectView, doc: Option<&Path>, todo: &mut Vec<Do>) {
    let open_rel = doc.and_then(|d| p.project.rel(d));
    let root = p.project.meta.root.clone();
    egui::CollapsingHeader::new(RichText::new("Files").strong()).default_open(true).show(ui, |ui| {
        if ui
            .button("Add files…")
            .on_hover_text("Copy FreeCAD documents into the project, with the documents they link to, and commit them")
            .clicked()
        {
            todo.push(Do::AddFiles);
        }
        if p.files.is_empty() {
            ui.weak("The folder is empty.");
        }
        for f in &p.files {
            ui.horizontal(|ui| {
                let (mark, color, about) = match f.status {
                    FileStatus::Clean => (" ", ui.visuals().weak_text_color(), "committed"),
                    FileStatus::Modified => ("M", Color32::from_rgb(214, 140, 40), "changed since the last commit"),
                    FileStatus::New => ("+", Color32::from_rgb(40, 150, 80), "new: not committed yet"),
                    FileStatus::Deleted => ("D", Color32::LIGHT_RED, "deleted since the last commit"),
                };
                ui.add_sized([12.0, 16.0], egui::Label::new(RichText::new(mark).monospace().color(color))).on_hover_text(about);
                let is_root = root.as_deref() == Some(f.rel.as_str());
                if !is_document(&f.rel) || f.status == FileStatus::Deleted {
                    ui.add(egui::Label::new(RichText::new(&f.rel).weak()).truncate());
                    return;
                }
                // The name, and for the project's document a word saying so, smaller and greyed.
                let body = egui::TextStyle::Body.resolve(ui.style());
                let mut name = egui::text::LayoutJob::default();
                name.append(&f.rel, 0.0, egui::TextFormat::simple(body.clone(), ui.visuals().text_color()));
                if is_root {
                    let small = egui::FontId::new(body.size * 0.8, body.family);
                    name.append("opens first", 6.0, egui::TextFormat::simple(small, ui.visuals().weak_text_color()));
                }
                let open = open_rel.as_deref() == Some(f.rel.as_str());
                let tip = if is_root { "The project's document, opened with the project. Click to open." } else { "Click to open; right-click to make it the project's document." };
                let r = ui.add(egui::Button::selectable(open, name).truncate()).on_hover_text(tip);
                if r.clicked() {
                    todo.push(Do::Open(f.rel.clone()));
                }
                r.context_menu(|ui| {
                    if ui.button("Open").clicked() {
                        todo.push(Do::Open(f.rel.clone()));
                        ui.close();
                    }
                    if ui.add_enabled(!is_root, egui::Button::new("Open first with the project")).clicked() {
                        todo.push(Do::SetRoot(f.rel.clone()));
                        ui.close();
                    }
                });
            });
        }
        let dirty = p.dirty();
        if dirty > 0 {
            ui.add_space(4.0);
            ui.label(RichText::new(format!("{dirty} changes not committed")).small());
            ui.horizontal(|ui| {
                let field = egui::TextEdit::singleline(&mut p.message).hint_text("what changed").desired_width(ui.available_width() - 70.0);
                ui.add(field);
                if ui.button("Commit").on_hover_text("Commit every change in the project's folder").clicked() {
                    todo.push(Do::CommitAll(p.message.clone()));
                }
            });
        }
    });
}

fn history_section(ui: &mut egui::Ui, p: &ProjectView, todo: &mut Vec<Do>) {
    let title = format!("History · {}", p.branch.as_deref().unwrap_or("detached"));
    egui::CollapsingHeader::new(RichText::new(title).strong()).default_open(true).show(ui, |ui| {
        if p.history.is_empty() {
            ui.weak("No commits yet: saving a document commits it.");
            return;
        }
        ui.label(RichText::new("Click a version to compare it or open it; double-click opens it.").small().weak());
        let now = now_secs();
        for (i, c) in p.history.iter().enumerate() {
            let mut tip = format!("{}\n\n{} · {} · {} UTC", c.message.trim(), c.short, c.author, stamp(c.time));
            if !c.files.is_empty() {
                tip.push_str(&format!("\nFiles: {}", c.files.join(", ")));
            }
            let selected = p.selected.as_ref() == Some(&c.id);
            let r = ui.add(egui::Button::selectable(selected, c.summary.as_str()).truncate()).on_hover_text(tip);
            let merge = if c.parents > 1 { "merge · " } else { "" };
            ui.label(RichText::new(format!("{merge}{} · {} · {}", c.short, ago(now - c.time), c.author)).small().weak());
            if r.double_clicked() {
                todo.push(Do::OpenVersion(i));
            } else if r.clicked() {
                todo.push(Do::Select(c.id.clone()));
            }
            if selected {
                ui.horizontal(|ui| {
                    if ui.small_button("Compare").on_hover_text("Compare the open document with this version, body by body").clicked() {
                        todo.push(Do::Compare(i));
                    }
                    if ui.small_button("Open read-only").on_hover_text("Open this version's copy of the document").clicked() {
                        todo.push(Do::OpenVersion(i));
                    }
                });
            }
            r.context_menu(|ui| {
                if ui.button("Compare with the open document").clicked() {
                    todo.push(Do::Compare(i));
                    ui.close();
                }
                if ui.button("Open this version (read-only)").clicked() {
                    todo.push(Do::OpenVersion(i));
                    ui.close();
                }
            });
            ui.add_space(2.0);
        }
    });
}

/// The first line of a save's commit: the file and the steps made since the last save.
fn commit_summary(rel: &str, steps: &[&str]) -> String {
    const SHOWN: usize = 4;
    if steps.is_empty() {
        return format!("Save {rel}");
    }
    let mut s = format!("{rel}: {}", steps.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", "));
    if steps.len() > SHOWN {
        s.push_str(&format!(" and {} more", steps.len() - SHOWN));
    }
    s
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// How long ago, in words.
fn ago(secs: i64) -> String {
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86_400 => "yesterday".into(),
        s => format!("{} days ago", s / 86_400),
    }
}

/// A Unix time as `YYYY-MM-DD-HHMMSS`, in UTC: a branch name's part, and a date for people.
fn stamp(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days to a civil date, after Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_summary_names_the_file_and_the_first_steps() {
        assert_eq!(commit_summary("parts/plate.FCStd", &[]), "Save parts/plate.FCStd");
        assert_eq!(commit_summary("a.FCStd", &["Sketch", "Extrude"]), "a.FCStd: Sketch, Extrude");
        assert_eq!(commit_summary("a.FCStd", &["1", "2", "3", "4", "5", "6"]), "a.FCStd: 1, 2, 3, 4 and 2 more");
    }

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(stamp(0), "1970-01-01-000000");
        assert_eq!(stamp(951_782_400), "2000-02-29-000000");
        assert_eq!(stamp(1_796_947_265), "2026-12-11-000105");
    }

    #[test]
    fn only_metafiles_open_as_projects() {
        assert!(is_project_file(Path::new("D:/x/frame.vibecad")));
        assert!(is_project_file(Path::new("frame.VIBECAD")));
        assert!(!is_project_file(Path::new("frame.FCStd")));
        assert!(is_document("parts/a.fcstd") && !is_document("notes.txt"));
    }

    #[test]
    fn a_version_copy_knows_its_commit() {
        let p = versions_root().join("0123456789abcdef").join("parts").join("a.FCStd");
        assert!(in_version_copy(&p));
        assert_eq!(version_of_copy(&p).as_deref(), Some("0123456"));
        assert!(!in_version_copy(Path::new("D:/work/a.FCStd")));
    }
}
