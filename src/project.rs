//! VibeCAD projects: a folder with a metafile `<name>.vibecad` at its root, versioned with git.
//!
//! The repository is driven through libgit2 (the `git2` crate), so no git program has to be
//! installed. A project is either a repository of its own or a folder inside a larger one; then
//! every path of the project sits under the folder's place in the repository (its prefix), and
//! the paths this module hands out are always relative to the project folder, with '/'.
//!
//! FreeCAD documents are zip archives, so nothing is ever merged inside a file: a merge takes
//! each file whole from one side or the other.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};
use git2::build::CheckoutBuilder;
use git2::{
    Branch, BranchType, Commit, ErrorCode, Index, IndexEntry, IndexTime, ObjectType, Oid, Repository, Signature,
    Sort, Status, StatusOptions, Tree,
};

/// The extension of a project's metafile.
pub const EXTENSION: &str = "vibecad";

/// How many folders above a document `find_for` looks for a metafile.
const FIND_LEVELS: usize = 12;

/// The lines a project's `.gitattributes` holds: FreeCAD documents are never diffed or merged as
/// text, and never have their line endings converted.
const GITATTRIBUTES: &[&str] = &["*.FCStd binary", "*.fcstd binary", "*.FCSTD binary"];

/// The lines a project's `.gitignore` holds: the backups FreeCAD writes next to a document.
const GITIGNORE: &[&str] = &["*.FCBak", "*.FCStd[0-9]", "*.fcstd[0-9]"];

/// The mode git gives an ordinary file.
const FILE_MODE: u32 = 0o100644;

/// The contents of a project's metafile.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Meta {
    /// Format version, 1.
    pub vibecad_project: u32,
    pub name: String,
    /// The document opened with the project: a path relative to the project folder, with '/'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

/// How a project file stands against the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Clean,
    Modified,
    New,
    Deleted,
}

/// One file of the project.
#[derive(Clone, Debug)]
pub struct FileEntry {
    /// The path relative to the project folder, with '/'.
    pub rel: String,
    pub status: FileStatus,
}

/// One commit of the project's history.
#[derive(Clone, Debug)]
pub struct CommitInfo {
    /// The full id, in hexadecimal.
    pub id: String,
    /// The first 7 hexadecimal digits of the id.
    pub short: String,
    /// The first line of the message.
    pub summary: String,
    pub message: String,
    pub author: String,
    /// Unix seconds.
    pub time: i64,
    pub parents: usize,
    /// The project files (relative to the project folder) changed against the first parent; every
    /// file for the first commit.
    pub files: Vec<String>,
}

/// One commit of the project's graph of branches.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphCommit {
    /// The full id, in hexadecimal.
    pub id: String,
    pub short: String,
    pub summary: String,
    pub author: String,
    /// Unix seconds.
    pub time: i64,
    /// The full ids of its parents, the first parent first.
    pub parents: Vec<String>,
    /// The project files changed against the first parent; every file for the first commit.
    pub files: Vec<String>,
    /// The id of the project folder's tree in the commit: commits that did not change the
    /// project share it. Empty when the project's folder was not there yet.
    pub tree: String,
}

/// Every local branch's commits, for drawing them side by side.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    /// Oldest first; a commit always comes after its parents.
    pub commits: Vec<GraphCommit>,
    /// Each branch's name and the full id of its last commit, by name.
    pub branches: Vec<(String, String)>,
    /// The branch the folder holds; None on a detached HEAD.
    pub current: Option<String>,
    /// HEAD's commit.
    pub head: Option<String>,
}

/// What merging another branch into the current one would do.
#[derive(Clone, Debug, PartialEq)]
pub enum MergePlan {
    /// Nothing of theirs is missing here.
    UpToDate,
    /// The current branch is an ancestor of theirs: it only moves forward.
    FastForward,
    /// A merge commit: the files changed only on their side since the two branches parted, and
    /// the files changed on both sides, for which the person picks one version each.
    Merge { theirs_only: Vec<String>, both: Vec<String> },
}

/// An open project.
pub struct Project {
    /// The metafile.
    pub file: PathBuf,
    /// The project folder: the metafile's folder.
    pub dir: PathBuf,
    pub meta: Meta,
    repo: Repository,
    /// The repository's working folder, canonical.
    workdir: PathBuf,
    /// The project folder's path inside the repository's working folder, with '/' and a trailing
    /// '/'; empty when the project folder is the working folder.
    prefix: String,
}

/// How a merge goes, worked out before anything is written.
enum Analysis<'r> {
    UpToDate,
    FastForward(Commit<'r>),
    /// The paths are repository paths, not project ones.
    Merge { ours: Commit<'r>, theirs: Commit<'r>, theirs_only: BTreeSet<String>, both: BTreeSet<String> },
}

impl Project {
    /// A new project in `folder` named `name`: writes `<name>.vibecad`, a `.gitattributes` that
    /// keeps FreeCAD documents binary, a `.gitignore` that leaves FreeCAD's backups out, and
    /// commits everything in the folder. With `own_repository` the project gets a repository of its
    /// own in the folder, even inside another repository's folder (which `open` then finds first);
    /// without it the project uses the repository the folder is in, and starts one only when there
    /// is none. The metafile's root is the first FreeCAD document found in the folder (shallowest
    /// first, then by name). Refuses when the folder already holds a project.
    pub fn create(folder: &Path, name: &str, own_repository: bool) -> Result<Project> {
        check_name(name)?;
        fs::create_dir_all(folder).with_context(|| format!("Could not create the folder {}", folder.display()))?;
        let dir = canonical(folder)?;
        if let Some(existing) = metafiles(&dir)?.first() {
            bail!("{} already holds the project {}", dir.display(), existing.display());
        }
        let meta = Meta { vibecad_project: 1, name: name.to_string(), root: first_document(&dir) };
        let file = dir.join(format!("{name}.{EXTENSION}"));
        write_meta(&file, &meta)?;
        write_git_files(&dir)?;
        let (project, _) = Project::attach(file, dir, meta, own_repository)?;
        project.commit(None, &format!("Create the project {name}"))?;
        Ok(project)
    }

    /// The working folder of the repository `folder` is inside (the folder need not exist yet);
    /// None when it is in none.
    pub fn enclosing_repository(folder: &Path) -> Option<PathBuf> {
        let folder = std::path::absolute(folder).ok()?;
        let existing = folder.ancestors().find(|path| path.is_dir())?;
        canonical(Repository::discover(existing).ok()?.workdir()?).ok()
    }

    /// Open the project of this metafile. Its repository is the one the project folder sits in (the
    /// folder may be inside a larger repository); when there is none, one is started in the
    /// project folder and everything in it is committed.
    pub fn open(file: &Path) -> Result<Project> {
        let file = canonical(file).with_context(|| format!("Could not find the project file {}", file.display()))?;
        let meta = read_meta(&file)?;
        let dir = file.parent().ok_or_else(|| anyhow!("{} has no folder", file.display()))?.to_path_buf();
        let (project, started) = Project::attach(file, dir, meta, false)?;
        if started {
            write_git_files(&project.dir)?;
            project.commit(None, &format!("Start keeping versions of the project {}", project.meta.name))?;
        }
        Ok(project)
    }

    /// The metafile of the project a document belongs to: the nearest folder above `doc` (up to 12
    /// levels) holding a `*.vibecad` file; the first by name when there are several.
    pub fn find_for(doc: &Path) -> Option<PathBuf> {
        let doc = std::path::absolute(doc).ok()?;
        doc.ancestors().skip(1).take(FIND_LEVELS).find_map(|dir| metafiles(dir).ok()?.into_iter().next())
    }

    /// The absolute path of a project file.
    pub fn abs(&self, rel: &str) -> PathBuf {
        rel.split('/').filter(|part| !part.is_empty()).fold(self.dir.clone(), |path, part| path.join(part))
    }

    /// The path relative to the project folder, with '/'; None when it is outside the folder.
    pub fn rel(&self, path: &Path) -> Option<String> {
        // The part that exists is made canonical (Windows: the real case of each name); the rest,
        // a file not saved yet, is kept as given.
        let path = std::path::absolute(path).ok()?;
        let existing = path.ancestors().find(|folder| folder.exists())?;
        let path = canonical(existing).ok()?.join(path.strip_prefix(existing).ok()?);
        let rel = slash_path(path.strip_prefix(&self.dir).ok()?)?;
        (!rel.is_empty()).then_some(rel)
    }

    /// Change the document opened with the project and write the metafile; the change is committed
    /// with the next commit.
    pub fn set_root(&mut self, rel: Option<&str>) -> Result<()> {
        self.meta.root = rel.map(str::to_string);
        write_meta(&self.file, &self.meta)
    }

    /// Documents from outside copied into the repository (see project_add.rs): each source
    /// file's copy, both absolute; the copies that are gone are left out. Kept in the
    /// repository's git folder: it is about files of this computer, never committed.
    pub fn copies(&self) -> BTreeMap<String, PathBuf> {
        let read = || -> Option<BTreeMap<String, String>> { serde_json::from_slice(&fs::read(self.copies_file()).ok()?).ok() };
        read()
            .unwrap_or_default()
            .into_iter()
            .map(|(source, copy)| (source, copy.split('/').fold(self.workdir.clone(), |p, part| p.join(part))))
            .filter(|(_, copy)| copy.is_file())
            .collect()
    }

    /// Note copies made: (source file, its copy in the repository's folder).
    pub fn remember_copies(&self, made: &[(PathBuf, PathBuf)]) -> Result<()> {
        let mut all: BTreeMap<String, String> =
            fs::read(self.copies_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        for (source, copy) in made {
            let copy = canonical(copy)?;
            let Ok(rel) = copy.strip_prefix(&self.workdir) else { continue };
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            all.insert(source.to_string_lossy().into_owned(), rel);
        }
        let file = self.copies_file();
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = file.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&all)?)?;
        fs::rename(&tmp, &file)?;
        Ok(())
    }

    fn copies_file(&self) -> PathBuf {
        self.repo.path().join("vibecad").join("copies.json")
    }

    /// The working folder of the project's repository: the project folder, or a folder above it.
    pub fn repository(&self) -> PathBuf {
        self.workdir.clone()
    }

    /// The id of HEAD's commit; None before the first commit. Cheap: a reference lookup.
    pub fn head_id(&self) -> Option<String> {
        self.repo.refname_to_id("HEAD").ok().map(|id| id.to_string())
    }

    /// The current branch; None on a detached HEAD.
    pub fn branch(&self) -> Option<String> {
        let head = self.repo.find_reference("HEAD").ok()?;
        head.symbolic_target().ok()??.strip_prefix("refs/heads/").map(str::to_string)
    }

    /// The local branches, sorted by name.
    pub fn branches(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for branch in self.repo.branches(Some(BranchType::Local))? {
            if let Some(name) = branch?.0.name()? {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Every file of the project: the committed ones and the new ones, sorted by path. Ignored
    /// files are left out; committed files deleted since are listed as deleted.
    pub fn files(&self) -> Result<Vec<FileEntry>> {
        self.entries(true)
    }

    /// The files with changes that are not committed.
    pub fn dirty(&self) -> Result<Vec<FileEntry>> {
        self.entries(false)
    }

    /// The current branch's commits, newest first, at most `limit`. In a larger repository the
    /// commits that touch nothing in the project folder are listed too.
    pub fn history(&self, limit: usize) -> Result<Vec<CommitInfo>> {
        if self.head_commit()?.is_none() {
            return Ok(Vec::new());
        }
        let mut walk = self.repo.revwalk()?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        walk.push_head()?;
        walk.take(limit).map(|id| self.commit_info(&self.repo.find_commit(id?)?)).collect()
    }

    /// The commits of every local branch, at most the newest `limit`.
    pub fn graph(&self, limit: usize) -> Result<Graph> {
        let mut graph = Graph { current: self.branch(), head: self.head_id(), ..Graph::default() };
        let mut walk = self.repo.revwalk()?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        for branch in self.repo.branches(Some(BranchType::Local))? {
            let (branch, _) = branch?;
            let (Some(name), Some(tip)) = (branch.name()?.map(str::to_string), branch.get().target()) else { continue };
            walk.push(tip)?;
            graph.branches.push((name, tip.to_string()));
        }
        graph.branches.sort();
        if let Ok(head) = self.repo.refname_to_id("HEAD") {
            walk.push(head)?; // a detached HEAD's commits too
        }
        for id in walk.take(limit) {
            let commit = self.repo.find_commit(id?)?;
            // A shallow clone's oldest commit names a parent that is not there: as the first.
            let parent_tree = commit.parent(0).ok().and_then(|p| p.tree().ok());
            let changed = self.changed(parent_tree.as_ref(), &commit.tree()?)?;
            let tree = self.project_tree(&commit)?.map(|t| t.id().to_string()).unwrap_or_default();
            graph.commits.push(GraphCommit {
                id: commit.id().to_string(),
                short: short_id(commit.id()),
                summary: commit.summary().ok().flatten().unwrap_or_default().to_string(),
                author: commit.author().name().unwrap_or_default().to_string(),
                time: commit.time().seconds(),
                parents: commit.parent_ids().map(|p| p.to_string()).collect(),
                files: changed.iter().filter_map(|path| self.project_rel(path)).collect(),
                tree,
            });
        }
        graph.commits.reverse();
        Ok(graph)
    }

    /// Commit on HEAD, which may have no commit yet. `paths` are the project files to commit;
    /// None commits every change in the project (new, modified and deleted files). Ok(None) when
    /// nothing changed. The author is the one in the repository's git settings, else VibeCAD.
    pub fn commit(&self, paths: Option<&[String]>, message: &str) -> Result<Option<String>> {
        let rels = match paths {
            Some(paths) => paths.to_vec(),
            None => self.dirty()?.into_iter().map(|file| file.rel).collect(),
        };
        let head = self.head_commit()?;
        // The tree is built in an index of its own, so whatever else is staged in the repository's
        // index (by git itself, outside the project) stays out of this commit.
        let mut index = Index::new()?;
        if let Some(head) = &head {
            index.read_tree(&head.tree()?)?;
        }
        for rel in &rels {
            let path = self.repo_path(rel);
            let file = self.abs(rel);
            if file.is_file() {
                let id = self.repo.blob_path(&file).with_context(|| format!("Could not read {}", file.display()))?;
                let mode = index.get_path(Path::new(&path), 0).map_or(FILE_MODE, |entry| entry.mode);
                index.add(&index_entry(&path, id, mode))?;
            } else {
                index.remove_path(Path::new(&path))?;
            }
        }
        let tree_id = index.write_tree_to(&self.repo)?;
        let unchanged = match &head {
            Some(head) => head.tree_id() == tree_id,
            None => index.is_empty(),
        };
        let id = if unchanged {
            None
        } else {
            let tree = self.repo.find_tree(tree_id)?;
            let signature = self.signature()?;
            let parents: Vec<&Commit> = head.iter().collect();
            Some(self.repo.commit(Some("HEAD"), &signature, &signature, message, &tree, &parents)?.to_string())
        };
        // Also when nothing changed: an index that differs from HEAD for files equal to it would
        // otherwise keep them dirty for good. A commit that was made stands even when this fails
        // (another program holding the index, say); the files then look changed until it works.
        if let Err(error) = self.stage(&rels) {
            eprintln!("vibecad: could not update the git index of {}: {error:#}", self.dir.display());
        }
        Ok(id)
    }

    /// A new branch at HEAD; with `switch` HEAD moves to it (the files stay as they are: the tree is
    /// the same).
    pub fn create_branch(&self, name: &str, switch: bool) -> Result<()> {
        if !Branch::name_is_valid(name)? {
            bail!("\"{name}\" cannot be the name of a branch");
        }
        if self.repo.find_branch(name, BranchType::Local).is_ok() {
            bail!("There is already a branch named {name}");
        }
        let head = self.head_commit()?.ok_or_else(|| anyhow!("The project has no commit yet to start a branch from"))?;
        self.repo.branch(name, &head, false)?;
        if switch {
            self.repo.set_head(&format!("refs/heads/{name}"))?;
        }
        Ok(())
    }

    /// Check out a local branch: the project's files become the branch's, and files the branch
    /// does not have are removed. Refuses when the project has changes that are not committed.
    pub fn switch(&self, name: &str) -> Result<()> {
        let branch =
            self.repo.find_branch(name, BranchType::Local).map_err(|_| anyhow!("There is no branch named {name}"))?;
        if self.branch().as_deref() == Some(name) {
            return Ok(());
        }
        self.refuse_dirty(&format!("switching to the branch {name}"))?;
        let target = branch.get().peel_to_commit()?;
        self.checkout(&target)?;
        self.repo.set_head(&format!("refs/heads/{name}"))?;
        Ok(())
    }

    /// Remove the folders `version_dir` wrote that were last changed longer ago than `older_than`.
    /// Errors are ignored: a folder that cannot be removed now is tried again next time.
    pub fn prune_versions(older_than: Duration) {
        prune_versions_in(&std::env::temp_dir().join("vibecad-versions"), older_than);
    }

    /// How many files, and how many bytes, `create` would commit from `folder`, counting no
    /// further than `limit` files. Skips what `create` skips when looking for documents.
    pub fn survey(folder: &Path, limit: usize) -> (usize, u64) {
        let (mut files, mut bytes) = (0, 0);
        if limit > 0 {
            walk_files(folder, "", &mut |_, meta| {
                files += 1;
                bytes += meta.len();
                files < limit
            });
        }
        (files, bytes)
    }

    /// The project's files as they were in `commit` (an id or any git revision), written to a
    /// folder of their own under the temporary folder (`vibecad-versions/<full id>/`, with the
    /// project's place in a larger repository below it), keeping the layout so relative links
    /// between documents resolve. The folder is reused when it is already there: it only appears
    /// once it is complete. Returns the project folder's counterpart.
    pub fn version_dir(&self, commit: &str) -> Result<PathBuf> {
        let commit = self.find_commit(commit)?;
        let id = commit.id().to_string();
        let versions = std::env::temp_dir().join("vibecad-versions");
        let target = self.prefix.split('/').filter(|part| !part.is_empty()).fold(versions.join(&id), |p, s| p.join(s));
        if target.is_dir() {
            // Used again: it is not pruned as old while it is used (see `prune_versions_in`).
            touch_dir(&versions.join(&id));
            return Ok(target);
        }
        let tree = self
            .project_tree(&commit)?
            .ok_or_else(|| anyhow!("The project did not exist yet in the version {}", &id[..7]))?;
        // Of this call alone: two threads may write the same version at once.
        let staging = versions.join(format!("{id}.partial-{}-{}", std::process::id(), crate::worker::random_hex(1)));
        if staging.exists() {
            remove_version(&staging)?;
        }
        fs::create_dir_all(&staging).with_context(|| format!("Could not create the folder {}", staging.display()))?;
        self.write_tree(&tree, &staging)?;
        fs::create_dir_all(target.parent().unwrap_or(&versions))?;
        match fs::rename(&staging, &target) {
            Ok(()) => Ok(target),
            // Another window wrote the same version meanwhile.
            Err(_) if target.is_dir() => {
                let _ = remove_version(&staging);
                Ok(target)
            }
            Err(error) => Err(error).with_context(|| format!("Could not move the version to {}", target.display())),
        }
    }

    /// The project's files as they were in `commit`, written into the folder `dir` (made if need
    /// be), which stands for the project's folder. For a reader that removes it when done.
    pub fn write_version(&self, commit: &str, dir: &Path) -> Result<()> {
        let commit = self.find_commit(commit)?;
        let tree = self
            .project_tree(&commit)?
            .ok_or_else(|| anyhow!("The project did not exist yet in the version {}", short_id(commit.id())))?;
        fs::create_dir_all(dir).with_context(|| format!("Could not create the folder {}", dir.display()))?;
        self.write_tree(&tree, dir)
    }

    /// What merging the branch (or any git revision) `theirs` into the current branch would do.
    pub fn merge_plan(&self, theirs: &str) -> Result<MergePlan> {
        Ok(match self.analyse(theirs)? {
            Analysis::UpToDate => MergePlan::UpToDate,
            Analysis::FastForward(_) => MergePlan::FastForward,
            Analysis::Merge { theirs_only, both, .. } => MergePlan::Merge {
                theirs_only: theirs_only.iter().filter_map(|path| self.project_rel(path)).collect(),
                both: both.iter().filter_map(|path| self.project_rel(path)).collect(),
            },
        })
    }

    /// Merge the branch `theirs` into the current branch: a fast-forward when possible, else a
    /// merge commit with both parents whose files are ours, except those changed only on their
    /// side, and those changed on both sides that are listed in `take_theirs`, which are theirs.
    /// Refuses when the project has changes that are not committed. The project's files become
    /// the merged ones. Returns the id of the new HEAD.
    pub fn merge(&self, theirs: &str, take_theirs: &[String]) -> Result<String> {
        self.refuse_dirty(&format!("merging {theirs}"))?;
        match self.analyse(theirs)? {
            Analysis::UpToDate => Ok(self.head_commit()?.map(|head| head.id().to_string()).unwrap_or_default()),
            Analysis::FastForward(target) => {
                self.checkout(&target)?;
                self.move_head(target.id(), &format!("Fast-forward to {theirs}"))?;
                Ok(target.id().to_string())
            }
            Analysis::Merge { ours, theirs: their_commit, theirs_only, both } => {
                let picked = both.into_iter().filter(|path| self.project_rel(path).is_some_and(|rel| take_theirs.contains(&rel)));
                let their_tree = their_commit.tree()?;
                let mut index = Index::new()?;
                index.read_tree(&ours.tree()?)?;
                for path in theirs_only.into_iter().chain(picked) {
                    match their_tree.get_path(Path::new(&path)) {
                        Ok(entry) => index.add(&index_entry(&path, entry.id(), entry.filemode() as u32))?,
                        Err(_) => index.remove_path(Path::new(&path))?,
                    }
                }
                let tree = self.repo.find_tree(index.write_tree_to(&self.repo)?)?;
                let ours_name = self.branch().unwrap_or_else(|| short_id(ours.id()));
                let message = format!("Merge {theirs} into {ours_name}");
                let signature = self.signature()?;
                let id = self.repo.commit(None, &signature, &signature, &message, &tree, &[&ours, &their_commit])?;
                // The files are updated while HEAD still names our commit, which tells the
                // checkout what the working folder holds now.
                self.checkout(&self.repo.find_commit(id)?)?;
                self.move_head(id, &message)?;
                Ok(id.to_string())
            }
        }
    }

    /// The project around its repository: the one in the project folder itself with
    /// `own_repository`, else the nearest one the folder is in; one is started in the project folder
    /// when there is none. True when the repository was started here.
    fn attach(file: PathBuf, dir: PathBuf, meta: Meta, own_repository: bool) -> Result<(Project, bool)> {
        let found = if own_repository { Repository::open(&dir) } else { Repository::discover(&dir) };
        let (repo, started) = match found {
            Ok(repo) => (repo, false),
            Err(error) if error.code() == ErrorCode::NotFound => {
                // The first branch is git's init.defaultBranch when the person set one, else main.
                let configured = git2::Config::open_default().and_then(|c| c.get_string("init.defaultBranch")).ok();
                let mut options = git2::RepositoryInitOptions::new();
                options.initial_head(configured.as_deref().unwrap_or("main"));
                let repo = Repository::init_opts(&dir, &options)
                    .with_context(|| format!("Could not start keeping versions in {}", dir.display()))?;
                (repo, true)
            }
            Err(error) => return Err(error).with_context(|| format!("Could not open the versions of {}", dir.display())),
        };
        let workdir = repo
            .workdir()
            .ok_or_else(|| anyhow!("{} is inside a git repository that has no working folder", dir.display()))?;
        let workdir = canonical(workdir)?;
        let inner = dir.strip_prefix(&workdir).map_err(|_| {
            anyhow!("{} is not inside the folder of its repository, {}", dir.display(), workdir.display())
        })?;
        let mut prefix = slash_path(inner).ok_or_else(|| anyhow!("{} has a name git cannot store", dir.display()))?;
        if !prefix.is_empty() {
            prefix.push('/');
        }
        Ok((Project { file, dir, meta, repo, workdir, prefix }, started))
    }

    /// The project's files with their statuses; the clean ones only with `clean`.
    fn entries(&self, clean: bool) -> Result<Vec<FileEntry>> {
        let mut options = StatusOptions::new();
        options.include_untracked(true).recurse_untracked_dirs(true).include_unmodified(clean).exclude_submodules(true);
        let folder = self.prefix.trim_end_matches('/');
        // A pathspec is a pattern: a folder name with pattern characters is filtered below instead.
        if !folder.is_empty() && !folder.contains(['*', '?', '[', '\\']) {
            options.pathspec(folder);
        }
        let statuses = self.repo.statuses(Some(&mut options))?;
        let mut files = Vec::new();
        for entry in statuses.iter() {
            let Some(rel) = entry.path().ok().filter(|path| !path.ends_with('/')).and_then(|path| self.project_rel(path))
            else {
                continue;
            };
            let Some(status) = file_status(entry.status(), self.abs(&rel).is_file()) else { continue };
            if clean || status != FileStatus::Clean {
                files.push(FileEntry { rel, status });
            }
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(files)
    }

    /// Fails, naming the files, when the project has changes that are not committed.
    fn refuse_dirty(&self, action: &str) -> Result<()> {
        let dirty = self.dirty()?;
        if dirty.is_empty() {
            return Ok(());
        }
        let names: Vec<&str> = dirty.iter().map(|file| file.rel.as_str()).collect();
        let (count, verb) = if names.len() == 1 { ("1 file".to_string(), "has") } else { (format!("{} files", names.len()), "have") };
        bail!("{count} {verb} changes that are not committed: {}. Commit them before {action}.", name_list(&names))
    }

    /// The commit HEAD names; None when HEAD has no commit yet.
    fn head_commit(&self) -> Result<Option<Commit<'_>>> {
        match self.repo.head() {
            Ok(head) => Ok(Some(head.peel_to_commit()?)),
            Err(error) if matches!(error.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The commit a git revision names.
    fn find_commit(&self, spec: &str) -> Result<Commit<'_>> {
        self.repo
            .revparse_single(spec)
            .and_then(|object| object.peel_to_commit())
            .map_err(|_| anyhow!("The project has no version or branch named {spec}"))
    }

    fn commit_info(&self, commit: &Commit) -> Result<CommitInfo> {
        let parent_tree = if commit.parent_count() > 0 { Some(commit.parent(0)?.tree()?) } else { None };
        let changed = self.changed(parent_tree.as_ref(), &commit.tree()?)?;
        Ok(CommitInfo {
            id: commit.id().to_string(),
            short: short_id(commit.id()),
            summary: commit.summary().ok().flatten().unwrap_or_default().to_string(),
            message: commit.message().unwrap_or_default().to_string(),
            author: commit.author().name().unwrap_or_default().to_string(),
            time: commit.time().seconds(),
            parents: commit.parent_count(),
            files: changed.iter().filter_map(|path| self.project_rel(path)).collect(),
        })
    }

    /// The repository paths that differ between two trees; every path of `new` when `old` is None.
    fn changed(&self, old: Option<&Tree>, new: &Tree) -> Result<BTreeSet<String>> {
        let diff = self.repo.diff_tree_to_tree(old, Some(new), None)?;
        Ok(diff
            .deltas()
            .filter_map(|delta| delta.new_file().path().or(delta.old_file().path()).and_then(slash_path))
            .collect())
    }

    /// The tree of the project folder in a commit; None when the folder was not there yet.
    fn project_tree(&self, commit: &Commit) -> Result<Option<Tree<'_>>> {
        let tree = commit.tree()?;
        let folder = self.prefix.trim_end_matches('/');
        if folder.is_empty() {
            return Ok(Some(self.repo.find_tree(tree.id())?));
        }
        match tree.get_path(Path::new(folder)) {
            Ok(entry) if entry.kind() == Some(ObjectType::Tree) => Ok(Some(self.repo.find_tree(entry.id())?)),
            _ => Ok(None),
        }
    }

    /// Write the files of a tree into a folder, exactly as committed.
    fn write_tree(&self, tree: &Tree, dir: &Path) -> Result<()> {
        for entry in tree.iter() {
            let Ok(name) = entry.name() else { continue };
            let path = dir.join(name);
            match entry.kind() {
                Some(ObjectType::Tree) => {
                    fs::create_dir_all(&path)?;
                    self.write_tree(&self.repo.find_tree(entry.id())?, &path)?;
                }
                Some(ObjectType::Blob) => {
                    let blob = self.repo.find_blob(entry.id())?;
                    fs::write(&path, blob.content()).with_context(|| format!("Could not write {}", path.display()))?;
                    // An old version is for looking at: nobody saves over it by mistake.
                    let mut permissions = fs::metadata(&path)?.permissions();
                    permissions.set_readonly(true);
                    fs::set_permissions(&path, permissions)?;
                }
                // Submodules: another repository's files.
                _ => {}
            }
        }
        Ok(())
    }

    /// What merging `theirs` would do, with the trees compared over the whole repository.
    fn analyse(&self, theirs: &str) -> Result<Analysis<'_>> {
        let ours = self.head_commit()?.ok_or_else(|| anyhow!("The project has no commit yet to merge into"))?;
        let their_commit = self.find_commit(theirs)?;
        if ours.id() == their_commit.id() || self.repo.graph_descendant_of(ours.id(), their_commit.id())? {
            return Ok(Analysis::UpToDate);
        }
        if self.repo.graph_descendant_of(their_commit.id(), ours.id())? {
            return Ok(Analysis::FastForward(their_commit));
        }
        let base = self
            .repo
            .merge_base(ours.id(), their_commit.id())
            .map_err(|_| anyhow!("{theirs} and the current branch have no history in common"))?;
        let base_tree = self.repo.find_commit(base)?.tree()?;
        let (our_tree, their_tree) = (ours.tree()?, their_commit.tree()?);
        let ours_changed = self.changed(Some(&base_tree), &our_tree)?;
        let mut theirs_only = BTreeSet::new();
        let mut both = BTreeSet::new();
        for path in self.changed(Some(&base_tree), &their_tree)? {
            if !ours_changed.contains(&path) {
                theirs_only.insert(path);
            } else if tree_file(&our_tree, &path) != tree_file(&their_tree, &path) {
                both.insert(path);
            }
        }
        let outside: Vec<&str> = both.iter().filter(|path| self.project_rel(path).is_none()).map(String::as_str).collect();
        if !outside.is_empty() {
            bail!("Both branches changed files outside the project folder: {}. Merge them with git.", name_list(&outside));
        }
        Ok(Analysis::Merge { ours, theirs: their_commit, theirs_only, both })
    }

    /// Make the working folder hold a commit's files, starting from HEAD's.
    fn checkout(&self, commit: &Commit) -> Result<()> {
        let mut options = CheckoutBuilder::new();
        options.safe();
        self.repo
            .checkout_tree(commit.as_object(), Some(&mut options))
            .context("Could not update the project's files")
    }

    /// Point the current branch (or a detached HEAD) at a commit.
    fn move_head(&self, id: Oid, message: &str) -> Result<()> {
        match self.branch() {
            Some(branch) => {
                self.repo.reference(&format!("refs/heads/{branch}"), id, true, message)?;
            }
            None => self.repo.set_head_detached(id)?,
        }
        Ok(())
    }

    /// Bring the repository's index in line with the working folder for these project files, as
    /// they were just committed.
    fn stage(&self, rels: &[String]) -> Result<()> {
        let mut index = self.repo.index()?;
        for rel in rels {
            let path = self.repo_path(rel);
            if self.abs(rel).is_file() {
                index.add_path(Path::new(&path))?;
            } else {
                index.remove_path(Path::new(&path))?;
            }
        }
        // The repository keeps one index in memory for all its users: when the file cannot be
        // written, that copy goes back to what the file holds, so the statuses stay true.
        if let Err(error) = index.write() {
            let _ = index.read(true);
            return Err(error.into());
        }
        Ok(())
    }

    fn signature(&self) -> Result<Signature<'static>> {
        match self.repo.signature() {
            Ok(signature) => Ok(signature),
            Err(_) => Ok(Signature::now("VibeCAD", "vibecad@localhost")?),
        }
    }

    /// The repository path of a project file.
    fn repo_path(&self, rel: &str) -> String {
        format!("{}{rel}", self.prefix)
    }

    /// The project path of a repository path; None when it is outside the project folder.
    fn project_rel(&self, path: &str) -> Option<String> {
        path.strip_prefix(&self.prefix).filter(|rel| !rel.is_empty()).map(str::to_string)
    }
}

/// The status of a file from git's flags, and whether the file is on disk now.
fn file_status(status: Status, on_disk: bool) -> Option<FileStatus> {
    let in_index_only = status.intersects(Status::INDEX_NEW);
    let untracked = status.intersects(Status::WT_NEW) && !status.intersects(Status::INDEX_DELETED);
    let committed = !in_index_only && !untracked;
    match (committed, on_disk) {
        (true, false) => Some(FileStatus::Deleted),
        (true, true) if status.is_empty() => Some(FileStatus::Clean),
        (true, true) => Some(FileStatus::Modified),
        (false, true) => Some(FileStatus::New),
        (false, false) => None,
    }
}

/// An index entry for a file whose contents are already in the repository.
fn index_entry(path: &str, id: Oid, mode: u32) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: 0,
        id,
        flags: 0,
        flags_extended: 0,
        path: path.as_bytes().to_vec(),
    }
}

/// The contents and mode of a file in a tree; None when the tree does not have it.
fn tree_file(tree: &Tree, path: &str) -> Option<(Oid, i32)> {
    tree.get_path(Path::new(path)).ok().map(|entry| (entry.id(), entry.filemode()))
}

fn short_id(id: Oid) -> String {
    id.to_string()[..7].to_string()
}

/// Names for a message: the first five, then how many more.
fn name_list(names: &[&str]) -> String {
    let shown = names.iter().take(5).copied().collect::<Vec<_>>().join(", ");
    match names.len() {
        0..=5 => shown,
        n => format!("{shown} and {} more", n - 5),
    }
}

/// A project name must be usable as a file name on every system.
fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("A project needs a name");
    }
    if name != name.trim() || name.ends_with('.') {
        bail!("A project name cannot start or end with a space, or end with a dot");
    }
    if let Some(bad) = name.chars().find(|c| c.is_control() || "<>:\"/\\|?*".contains(*c)) {
        bail!("A project name cannot contain the character {bad:?}");
    }
    Ok(())
}

/// The `*.vibecad` files of a folder, sorted by name.
fn metafiles(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION)) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// The first FreeCAD document in a folder: the shallowest, then the first by path.
fn first_document(dir: &Path) -> Option<String> {
    let mut documents = Vec::new();
    walk_files(dir, "", &mut |rel, _| {
        if Path::new(rel).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fcstd")) {
            documents.push(rel.to_string());
        }
        true
    });
    documents.into_iter().min_by(|a, b| (a.matches('/').count(), a).cmp(&(b.matches('/').count(), b)))
}

/// Visit the files under a folder with their paths relative to it ('/'), until `visit` returns
/// false; returns false when it did. Folders whose name starts with '.' are skipped, and so are
/// symbolic links and junctions, which may lead out of the folder or round in a circle. Folders
/// that cannot be read, and names that are not text, are skipped too.
fn walk_files(dir: &Path, rel: &str, visit: &mut dyn FnMut(&str, &fs::Metadata) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return true };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        let path = entry.path();
        // Not followed: a link or a junction is neither a folder nor a file here.
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let more = if meta.is_dir() {
            name.starts_with('.') || walk_files(&path, &format!("{rel}{name}/"), visit)
        } else if meta.is_file() {
            visit(&format!("{rel}{name}"), &meta)
        } else {
            true
        };
        if !more {
            return false;
        }
    }
    true
}

/// Remove the version folders in `versions` last changed longer ago than `older_than`.
fn prune_versions_in(versions: &Path, older_than: Duration) {
    let Ok(entries) = fs::read_dir(versions) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let age = meta.modified().ok().and_then(|time| SystemTime::now().duration_since(time).ok());
        if meta.is_dir() && age.is_some_and(|age| age >= older_than) {
            // Out of the way first, in one step: a removal that stops half way leaves no version
            // that `version_dir` would take for whole. A folder in use may refuse the rename.
            let Some(name) = path.file_name() else { continue };
            let doomed = versions.join(format!("{}.pruning-{}", name.to_string_lossy(), std::process::id()));
            if name.to_string_lossy().contains(".pruning-") {
                let _ = remove_version(&path);
            } else if fs::rename(&path, &doomed).is_ok() {
                let _ = remove_version(&doomed);
            }
        }
    }
}

/// Mark a folder as used now: making and removing an entry in it sets its modification time.
fn touch_dir(dir: &Path) {
    let mark = dir.join(format!(".used-{}", std::process::id()));
    if fs::write(&mark, b"").is_ok() {
        let _ = fs::remove_file(&mark);
    }
}

/// Remove a folder `version_dir` wrote, whose files are read-only.
fn remove_version(dir: &Path) -> std::io::Result<()> {
    make_writable(dir);
    fs::remove_dir_all(dir)
}

/// Clear the read-only flag of every file under a folder, without following links.
fn make_writable(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() {
            make_writable(&path);
        } else if meta.is_file() && meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            // The file is deleted right after: on Unix this makes it writable for everyone only
            // for that moment.
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(&path, permissions);
        }
    }
}

fn read_meta(file: &Path) -> Result<Meta> {
    let text = fs::read_to_string(file).with_context(|| format!("Could not read {}", file.display()))?;
    let meta: Meta =
        serde_json::from_str(&text).with_context(|| format!("{} is not a VibeCAD project file", file.display()))?;
    if meta.vibecad_project > 1 {
        bail!("{} was made by a newer VibeCAD", file.display());
    }
    Ok(meta)
}

fn write_meta(file: &Path, meta: &Meta) -> Result<()> {
    let text = serde_json::to_string_pretty(meta)? + "\n";
    fs::write(file, text).with_context(|| format!("Could not write {}", file.display()))
}

/// Add the project's lines to `.gitattributes` and `.gitignore`, keeping what they already hold.
fn write_git_files(dir: &Path) -> Result<()> {
    add_lines(&dir.join(".gitattributes"), GITATTRIBUTES)?;
    add_lines(&dir.join(".gitignore"), GITIGNORE)
}

/// Append the lines a text file does not hold yet, creating it when needed.
fn add_lines(file: &Path, lines: &[&str]) -> Result<()> {
    let mut text = fs::read_to_string(file).unwrap_or_default();
    let missing: Vec<&str> = lines.iter().copied().filter(|line| !text.lines().any(|held| held.trim() == *line)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for line in missing {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(file, text).with_context(|| format!("Could not write {}", file.display()))
}

/// A path in its canonical form, without the `\\?\` that Windows' canonical paths start with.
/// A path as `Project::open` keeps its file: canonical, without Windows' `\\?\` prefix.
pub fn canonical_path(path: &Path) -> Option<PathBuf> {
    canonical(path).ok()
}

/// The id of the tree of the project folder holding the metafile `file` in its repository's
/// HEAD commit (what `GraphCommit::tree` holds), read without changing anything.
pub fn head_tree(file: &Path) -> Option<String> {
    let dir = file.parent()?;
    let repo = Repository::discover(dir).ok()?;
    let workdir = canonical(repo.workdir()?).ok()?;
    let tree = repo.head().ok()?.peel_to_commit().ok()?.tree().ok()?;
    let rel = dir.strip_prefix(&workdir).ok()?;
    if rel.as_os_str().is_empty() {
        return Some(tree.id().to_string());
    }
    let entry = tree.get_path(rel).ok()?;
    (entry.kind() == Some(ObjectType::Tree)).then(|| entry.id().to_string())
}

fn canonical(path: &Path) -> Result<PathBuf> {
    let path = fs::canonicalize(path).with_context(|| format!("Could not find {}", path.display()))?;
    Ok(match path.to_str() {
        Some(text) if text.starts_with(r"\\?\UNC\") => PathBuf::from(format!(r"\\{}", &text[8..])),
        Some(text) if text.starts_with(r"\\?\") && text[4..].chars().nth(1) == Some(':') => PathBuf::from(&text[4..]),
        _ => path,
    })
}

/// A relative path with '/' between its parts; None when it leaves its folder or is not text.
fn slash_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_str()?),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder under the temporary folder, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
            let dir = std::env::temp_dir().join(format!("vibecad-project-{name}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Bytes that stand in for a FreeCAD document: a zip header, a zero and a line ending, so any
    /// text conversion would show.
    fn document(text: &str) -> Vec<u8> {
        let mut bytes = b"PK\x03\x04\x00\r\n".to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, document(text)).unwrap();
    }

    fn read(path: &Path) -> Vec<u8> {
        fs::read(path).unwrap()
    }

    fn statuses(project: &Project) -> Vec<(String, FileStatus)> {
        project.files().unwrap().into_iter().map(|file| (file.rel, file.status)).collect()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    /// A project "Demo" with `a.FCStd` and `parts/b.FCStd`.
    fn demo(scratch: &Scratch) -> Project {
        write(&scratch.0.join("a.FCStd"), "a1");
        write(&scratch.0.join("parts/b.FCStd"), "b1");
        Project::create(&scratch.0, "Demo", false).unwrap()
    }

    #[test]
    fn create_commits_the_folder_and_refuses_a_second_project() {
        let scratch = Scratch::new("create");
        write(&scratch.0.join("parts/deep/z.FCStd"), "z");
        write(&scratch.0.join("a.FCStd1"), "backup");
        let project = demo(&scratch);
        assert_eq!(project.meta, Meta { vibecad_project: 1, name: "Demo".into(), root: Some("a.FCStd".into()) });
        assert_eq!(project.prefix, "", "the temporary folder is inside a repository");
        assert_eq!(project.file, project.dir.join("Demo.vibecad"));
        let clean = |rel: &str| (rel.to_string(), FileStatus::Clean);
        assert_eq!(
            statuses(&project),
            [".gitattributes", ".gitignore", "Demo.vibecad", "a.FCStd", "parts/b.FCStd", "parts/deep/z.FCStd"].map(clean)
        );
        assert!(fs::read_to_string(project.dir.join(".gitattributes")).unwrap().contains("*.FCStd binary"));
        let history = project.history(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].summary, "Create the project Demo");
        assert_eq!(history[0].parents, 0);
        assert_eq!(history[0].files.len(), 6);
        assert_eq!(history[0].short, history[0].id[..7]);
        assert!(project.branch().is_some());
        assert_eq!(project.branches().unwrap(), vec![project.branch().unwrap()]);
        let error = Project::create(&scratch.0, "Other", false).err().unwrap().to_string();
        assert!(error.contains("already holds the project"), "{error}");
        assert!(Project::create(&scratch.0.join("x"), "a/b", false).is_err());
    }

    #[test]
    fn statuses_and_commits_of_chosen_files_and_of_all() {
        let scratch = Scratch::new("commit");
        let project = demo(&scratch);
        write(&project.abs("a.FCStd"), "a2");
        write(&project.abs("c.FCStd"), "c1");
        fs::remove_file(project.abs("parts/b.FCStd")).unwrap();
        let dirty: Vec<_> = project.dirty().unwrap().into_iter().map(|file| (file.rel, file.status)).collect();
        assert_eq!(
            dirty,
            vec![
                ("a.FCStd".to_string(), FileStatus::Modified),
                ("c.FCStd".to_string(), FileStatus::New),
                ("parts/b.FCStd".to_string(), FileStatus::Deleted),
            ]
        );
        assert!(statuses(&project).contains(&("Demo.vibecad".to_string(), FileStatus::Clean)));

        let id = project.commit(Some(&strings(&["c.FCStd"])), "Add c").unwrap().unwrap();
        let rest: Vec<_> = project.dirty().unwrap().into_iter().map(|file| file.rel).collect();
        assert_eq!(rest, strings(&["a.FCStd", "parts/b.FCStd"]));
        let history = project.history(10).unwrap();
        assert_eq!((history[0].id.as_str(), history[0].files.clone()), (id.as_str(), strings(&["c.FCStd"])));

        project.commit(None, "The rest\n\nWith a body.").unwrap().unwrap();
        assert!(project.dirty().unwrap().is_empty());
        let history = project.history(10).unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].files, strings(&["a.FCStd", "parts/b.FCStd"]));
        assert_eq!(history[0].summary, "The rest");
        assert_eq!(history[0].message, "The rest\n\nWith a body.");
        assert_eq!(project.history(2).unwrap().len(), 2);
        assert_eq!(project.commit(None, "Nothing").unwrap(), None);
        assert_eq!(read(&project.abs("a.FCStd")), document("a2"));
    }

    #[test]
    fn line_endings_are_converted_only_in_text_files() {
        // Git for Windows sets core.autocrlf in its system settings, which libgit2 reads too.
        let scratch = Scratch::new("autocrlf");
        let project = demo(&scratch);
        project.repo.config().unwrap().set_bool("core.autocrlf", true).unwrap();
        fs::write(project.abs("notes.txt"), "one\r\ntwo\r\n").unwrap();
        write(&project.abs("a.FCStd"), "a2");
        let id = project.commit(None, "Notes").unwrap().unwrap();
        assert!(project.dirty().unwrap().is_empty());
        let version = project.version_dir(&id).unwrap();
        assert_eq!(fs::read(version.join("notes.txt")).unwrap(), b"one\ntwo\n");
        assert_eq!(read(&version.join("a.FCStd")), document("a2"));
        let _ = remove_version(&version);
    }

    #[test]
    fn set_root_writes_the_metafile() {
        let scratch = Scratch::new("root");
        let mut project = demo(&scratch);
        project.set_root(Some("parts/b.FCStd")).unwrap();
        assert_eq!(read_meta(&project.file).unwrap().root.as_deref(), Some("parts/b.FCStd"));
        assert_eq!(project.dirty().unwrap()[0].rel, "Demo.vibecad");
        let reopened = Project::open(&project.file).unwrap();
        assert_eq!(reopened.meta, project.meta);
    }

    #[test]
    fn branches_switch_their_files() {
        let scratch = Scratch::new("switch");
        let project = demo(&scratch);
        let main = project.branch().unwrap();
        project.create_branch("idea", true).unwrap();
        assert_eq!(project.branch().as_deref(), Some("idea"));
        assert!(project.create_branch("idea", false).is_err());
        assert!(project.create_branch("bad..name", false).is_err());
        write(&project.abs("a.FCStd"), "a-idea");
        write(&project.abs("only/idea.FCStd"), "new");
        project.commit(None, "Idea").unwrap().unwrap();
        assert_eq!(project.branches().unwrap(), { let mut b = strings(&["idea", &main]); b.sort(); b });

        project.switch(&main).unwrap();
        assert_eq!(project.branch().as_deref(), Some(main.as_str()));
        assert_eq!(read(&project.abs("a.FCStd")), document("a1"));
        assert!(!project.abs("only/idea.FCStd").exists());
        assert!(project.dirty().unwrap().is_empty());

        project.switch("idea").unwrap();
        assert_eq!(read(&project.abs("a.FCStd")), document("a-idea"));
        assert_eq!(read(&project.abs("only/idea.FCStd")), document("new"));

        write(&project.abs("a.FCStd"), "unsaved");
        let error = project.switch(&main).err().unwrap().to_string();
        assert!(error.contains("1 file has changes that are not committed: a.FCStd"), "{error}");
        assert_eq!(read(&project.abs("a.FCStd")), document("unsaved"));
        assert!(project.switch("nowhere").is_err());
    }

    #[test]
    fn the_graph_holds_every_branch_oldest_first() {
        let scratch = Scratch::new("graph");
        let project = demo(&scratch);
        let main = project.branch().unwrap();
        project.create_branch("idea", true).unwrap();
        write(&project.abs("a.FCStd"), "a-idea");
        let idea = project.commit(None, "Idea").unwrap().unwrap();
        project.switch(&main).unwrap();
        write(&project.abs("parts/b.FCStd"), "b2");
        let second = project.commit(None, "Second").unwrap().unwrap();

        let g = project.graph(100).unwrap();
        assert_eq!(g.current.as_deref(), Some(main.as_str()));
        assert_eq!(g.head.as_deref(), Some(second.as_str()));
        assert_eq!(g.branches, { let mut b = vec![("idea".to_string(), idea.clone()), (main.clone(), second.clone())]; b.sort(); b });
        assert_eq!(g.commits.len(), 3);
        let first = &g.commits[0];
        assert!(first.parents.is_empty());
        for c in &g.commits[1..] {
            assert_eq!(c.parents, std::slice::from_ref(&first.id));
        }
        let by_id = |id: &str| g.commits.iter().find(|c| c.id == id).unwrap();
        assert_eq!(by_id(&idea).files, ["a.FCStd"]);
        assert_eq!(by_id(&second).summary, "Second");
        assert_eq!(project.graph(2).unwrap().commits.len(), 2, "the newest within the limit");
    }

    #[test]
    fn version_dir_holds_an_old_version() {
        let scratch = Scratch::new("version");
        let project = demo(&scratch);
        let first = project.history(1).unwrap()[0].id.clone();
        write(&project.abs("a.FCStd"), "a2");
        fs::remove_file(project.abs("parts/b.FCStd")).unwrap();
        project.commit(None, "Second").unwrap().unwrap();

        let dir = project.version_dir(&first).unwrap();
        assert!(dir.ends_with(&first));
        assert_eq!(read(&dir.join("a.FCStd")), document("a1"));
        assert_eq!(read(&dir.join("parts").join("b.FCStd")), document("b1"));
        assert!(dir.join("Demo.vibecad").is_file());
        assert_eq!(project.version_dir(&first[..10]).unwrap(), dir);
        let head = project.version_dir("HEAD").unwrap();
        assert_eq!(read(&head.join("a.FCStd")), document("a2"));
        assert!(!head.join("parts").exists());
        assert!(project.version_dir("0123456789abcdef").is_err());
        assert!(fs::metadata(dir.join("parts").join("b.FCStd")).unwrap().permissions().readonly());
        assert!(fs::write(dir.join("a.FCStd"), "saved over").is_err());
        remove_version(&dir).unwrap();
        remove_version(&head).unwrap();
        assert!(!dir.exists() && !head.exists());
    }

    /// A project whose main branch changed `a`, and whose branch "other" changed `a` and `b` and
    /// added `n`.
    fn diverged(scratch: &Scratch) -> (Project, String) {
        let project = demo(scratch);
        let main = project.branch().unwrap();
        project.create_branch("other", true).unwrap();
        write(&project.abs("a.FCStd"), "a-other");
        write(&project.abs("parts/b.FCStd"), "b-other");
        write(&project.abs("n.FCStd"), "n-other");
        project.commit(None, "Other").unwrap().unwrap();
        project.switch(&main).unwrap();
        write(&project.abs("a.FCStd"), "a-main");
        project.commit(None, "Main").unwrap().unwrap();
        (project, main)
    }

    #[test]
    fn merge_keeps_ours_for_conflicts_unless_told() {
        let scratch = Scratch::new("merge-ours");
        let (project, main) = diverged(&scratch);
        assert_eq!(
            project.merge_plan("other").unwrap(),
            MergePlan::Merge { theirs_only: strings(&["n.FCStd", "parts/b.FCStd"]), both: strings(&["a.FCStd"]) }
        );
        let id = project.merge("other", &[]).unwrap();
        assert_eq!(read(&project.abs("a.FCStd")), document("a-main"));
        assert_eq!(read(&project.abs("parts/b.FCStd")), document("b-other"));
        assert_eq!(read(&project.abs("n.FCStd")), document("n-other"));
        assert!(project.dirty().unwrap().is_empty());
        let history = project.history(1).unwrap();
        assert_eq!((history[0].id.as_str(), history[0].parents), (id.as_str(), 2));
        assert_eq!(history[0].summary, format!("Merge other into {main}"));
        assert_eq!(project.merge_plan("other").unwrap(), MergePlan::UpToDate);
    }

    #[test]
    fn merge_takes_theirs_when_told() {
        let scratch = Scratch::new("merge-theirs");
        let (project, _) = diverged(&scratch);
        project.merge("other", &strings(&["a.FCStd"])).unwrap();
        assert_eq!(read(&project.abs("a.FCStd")), document("a-other"));
        assert_eq!(read(&project.abs("parts/b.FCStd")), document("b-other"));
        assert!(project.dirty().unwrap().is_empty());
    }

    #[test]
    fn merge_refuses_a_dirty_project_and_fast_forwards() {
        let scratch = Scratch::new("merge-ff");
        let project = demo(&scratch);
        let main = project.branch().unwrap();
        project.create_branch("ahead", true).unwrap();
        fs::remove_file(project.abs("parts/b.FCStd")).unwrap();
        write(&project.abs("a.FCStd"), "a-ahead");
        let ahead = project.commit(None, "Ahead").unwrap().unwrap();
        project.switch(&main).unwrap();
        assert_eq!(project.merge_plan(&main).unwrap(), MergePlan::UpToDate);
        assert_eq!(project.merge_plan("ahead").unwrap(), MergePlan::FastForward);

        write(&project.abs("c.FCStd"), "loose");
        let error = project.merge("ahead", &[]).err().unwrap().to_string();
        assert!(error.contains("c.FCStd"), "{error}");
        fs::remove_file(project.abs("c.FCStd")).unwrap();

        assert_eq!(project.merge("ahead", &[]).unwrap(), ahead);
        assert_eq!(project.branch().as_deref(), Some(main.as_str()));
        assert_eq!(read(&project.abs("a.FCStd")), document("a-ahead"));
        assert!(!project.abs("parts/b.FCStd").exists());
        assert!(project.dirty().unwrap().is_empty());
        project.switch("ahead").unwrap();
        assert_eq!(project.merge_plan(&main).unwrap(), MergePlan::UpToDate);
    }

    #[test]
    fn a_project_inside_a_larger_repository() {
        let scratch = Scratch::new("prefix");
        Repository::init(&scratch.0).unwrap();
        fs::write(scratch.0.join("readme.txt"), "outside\n").unwrap();
        let folder = scratch.0.join("cad").join("proj");
        write(&folder.join("a.FCStd"), "a1");
        let project = Project::create(&folder, "Inner", false).unwrap();
        assert_eq!(project.prefix, "cad/proj/");
        assert_eq!(
            statuses(&project).into_iter().map(|(rel, _)| rel).collect::<Vec<_>>(),
            strings(&[".gitattributes", ".gitignore", "Inner.vibecad", "a.FCStd"])
        );
        assert!(project.dirty().unwrap().is_empty(), "the file outside the project counts");
        assert_eq!(project.history(5).unwrap()[0].files.len(), 4);
        assert_eq!(project.rel(&folder.join("a.FCStd")).as_deref(), Some("a.FCStd"));
        assert_eq!(project.rel(&folder.join("sub").join("new.FCStd")).as_deref(), Some("sub/new.FCStd"));
        assert_eq!(project.rel(&folder.join("..").join("proj").join("a.FCStd")).as_deref(), Some("a.FCStd"));
        assert_eq!(project.rel(&folder), None);
        assert_eq!(project.rel(&folder.join("new.FCStd")).as_deref(), Some("new.FCStd"));
        assert_eq!(project.rel(&scratch.0.join("readme.txt")), None);
        assert_eq!(project.abs("a.FCStd"), project.dir.join("a.FCStd"));

        write(&project.abs("a.FCStd"), "a2");
        project.commit(None, "Change a").unwrap().unwrap();
        let history = project.history(5).unwrap();
        assert_eq!(history[0].files, strings(&["a.FCStd"]));
        let version = project.version_dir(&history[1].id).unwrap();
        assert!(version.ends_with(Path::new(&history[1].id).join("cad").join("proj")));
        assert_eq!(read(&version.join("a.FCStd")), document("a1"));
        let _ = remove_version(version.parent().unwrap().parent().unwrap());

        let reopened = Project::open(&project.file).unwrap();
        assert_eq!(reopened.prefix, "cad/proj/");
        assert_eq!(reopened.history(5).unwrap().len(), 2);
        let outer = canonical(&scratch.0).unwrap();
        assert_eq!(project.repository(), outer);
        assert_eq!(Project::enclosing_repository(&folder), Some(outer.clone()));
        assert_eq!(Project::enclosing_repository(&folder.join("not").join("yet")), Some(outer));
    }

    #[test]
    fn a_project_with_its_own_repository_inside_a_larger_one() {
        let scratch = Scratch::new("own");
        let outer = Repository::init(&scratch.0).unwrap();
        let folder = scratch.0.join("cad").join("proj");
        write(&folder.join("a.FCStd"), "a1");
        let project = Project::create(&folder, "Own", true).unwrap();
        assert_eq!(project.prefix, "");
        assert_eq!(project.repository(), project.dir);
        assert_eq!(Project::enclosing_repository(&folder), Some(project.dir.clone()));
        assert!(outer.head().is_err(), "the outer repository got a commit");
        project.create_branch("agent/try", true).unwrap();
        assert!(outer.head().is_err());
        let reopened = Project::open(&project.file).unwrap();
        assert_eq!((reopened.prefix.as_str(), reopened.branch().as_deref()), ("", Some("agent/try")));
        let lone = Scratch::new("own-none");
        assert_eq!(Project::enclosing_repository(&lone.0), None);
    }

    #[test]
    fn head_id_follows_commits() {
        let scratch = Scratch::new("head");
        let project = demo(&scratch);
        assert_eq!(project.head_id(), Some(project.history(1).unwrap()[0].id.clone()));
        write(&project.abs("a.FCStd"), "a2");
        let id = project.commit(None, "Second").unwrap();
        assert_eq!(project.head_id(), id);
    }

    #[test]
    fn commit_repairs_the_index_and_survives_a_locked_one() {
        let scratch = Scratch::new("index");
        let project = demo(&scratch);
        // Staged by someone else, then the file was put back: only the index differs from HEAD.
        write(&project.abs("a.FCStd"), "a-staged");
        let mut index = project.repo.index().unwrap();
        index.add_path(Path::new("a.FCStd")).unwrap();
        index.write().unwrap();
        write(&project.abs("a.FCStd"), "a1");
        assert_eq!(project.dirty().unwrap()[0].status, FileStatus::Modified);
        assert_eq!(project.commit(None, "Nothing").unwrap(), None);
        assert!(project.dirty().unwrap().is_empty());

        // Another program holds the index: the commit is still made.
        let lock = project.repo.path().join("index.lock");
        fs::write(&lock, "").unwrap();
        write(&project.abs("a.FCStd"), "a2");
        let id = project.commit(None, "Locked").unwrap();
        assert!(id.is_some());
        assert_eq!(project.head_id(), id);
        fs::remove_file(&lock).unwrap();
        assert_eq!(project.dirty().unwrap().len(), 1, "the index still holds the old a.FCStd");
        assert_eq!(project.commit(None, "Repair").unwrap(), None);
        assert!(project.dirty().unwrap().is_empty());
    }

    #[test]
    fn prune_removes_old_read_only_versions() {
        let scratch = Scratch::new("prune");
        for id in ["one", "two"] {
            let file = scratch.0.join(id).join("deep").join("a.FCStd");
            write(&file, id);
            let mut permissions = fs::metadata(&file).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&file, permissions).unwrap();
        }
        fs::write(scratch.0.join("note.txt"), "a file").unwrap();
        prune_versions_in(&scratch.0, Duration::from_secs(3600));
        assert!(scratch.0.join("one").is_dir() && scratch.0.join("two").is_dir());
        prune_versions_in(&scratch.0, Duration::ZERO);
        assert!(!scratch.0.join("one").exists() && !scratch.0.join("two").exists());
        assert!(scratch.0.join("note.txt").is_file());
    }

    #[test]
    fn survey_counts_files_and_bytes() {
        let scratch = Scratch::new("survey");
        fs::write(scratch.0.join("a.FCStd"), [0u8; 100]).unwrap();
        fs::create_dir_all(scratch.0.join("parts").join("deep")).unwrap();
        fs::write(scratch.0.join("parts").join("b.FCStd"), [0u8; 20]).unwrap();
        fs::write(scratch.0.join("parts").join("deep").join("c.txt"), [0u8; 3]).unwrap();
        fs::create_dir_all(scratch.0.join(".hidden")).unwrap();
        fs::write(scratch.0.join(".hidden").join("x"), [0u8; 1000]).unwrap();
        assert_eq!(Project::survey(&scratch.0, 100), (3, 123));
        assert_eq!(Project::survey(&scratch.0, 2).0, 2);
        assert_eq!(Project::survey(&scratch.0, 0), (0, 0));
        assert_eq!(Project::survey(&scratch.0.join("missing"), 10), (0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_not_followed() {
        let scratch = Scratch::new("junction");
        write(&scratch.0.join("a.FCStd"), "a");
        let outside = Scratch::new("junction-outside");
        write(&outside.0.join("far.FCStd"), "far");
        for (link, target) in [("loop", &scratch.0), ("away", &outside.0)] {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(scratch.0.join(link))
                .arg(target)
                .output()
                .unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        }
        assert_eq!(Project::survey(&scratch.0, 100).0, 1);
        assert_eq!(first_document(&scratch.0).as_deref(), Some("a.FCStd"));
        // Removing a junction removes the link, not the folder it leads to.
        for link in ["loop", "away"] {
            fs::remove_dir(scratch.0.join(link)).unwrap();
        }
        assert!(outside.0.join("far.FCStd").is_file());
    }

    #[test]
    fn open_starts_versions_for_a_folder_without_a_repository() {
        let scratch = Scratch::new("open");
        write(&scratch.0.join("a.FCStd"), "a1");
        let meta = Meta { vibecad_project: 1, name: "Loose".into(), root: Some("a.FCStd".into()) };
        let file = scratch.0.join("Loose.vibecad");
        write_meta(&file, &meta).unwrap();
        let project = Project::open(&file).unwrap();
        assert_eq!(project.meta, meta);
        assert!(project.dirty().unwrap().is_empty());
        assert_eq!(project.history(5).unwrap()[0].files, strings(&[".gitattributes", ".gitignore", "Loose.vibecad", "a.FCStd"]));
        fs::write(scratch.0.join("Bad.vibecad"), "not json").unwrap();
        let error = Project::open(&scratch.0.join("Bad.vibecad")).err().unwrap().to_string();
        assert!(error.contains("is not a VibeCAD project file"), "{error}");
    }

    #[test]
    fn find_for_looks_up_the_folders() {
        let scratch = Scratch::new("find");
        let project = demo(&scratch);
        let found = Project::find_for(&project.dir.join("parts").join("deep").join("x.FCStd")).unwrap();
        assert_eq!(canonical(&found).unwrap(), project.file);
        assert_eq!(Project::find_for(&project.abs("a.FCStd")).map(|f| canonical(&f).unwrap()), Some(project.file.clone()));
        let lone = Scratch::new("find-none");
        assert_eq!(Project::find_for(&lone.0.join("x.FCStd")), None);
    }
}
