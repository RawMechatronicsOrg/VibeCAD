//! FreeCAD documents from elsewhere added to a project, so that the project holds everything
//! they need and nothing breaks later.
//!
//! What goes wrong when a document is simply copied into a project's folder: its links to other
//! documents (an assembly's parts) still point where it came from, so the project depends on
//! files git does not keep, and on another computer or branch the parts are missing; a second
//! assembly of the same parts copies them again, and the two copies drift apart; a name already
//! taken is overwritten. So a document is added with every document it links to that is not in
//! the project yet: the copies keep their places relative to each other and link to each other.
//! A document copied before is not copied again (its copy may have been edited in the project
//! since): what links to it links to that copy. A taken name gets " (2)". Colours are kept. The
//! source files are only read. A document of the project that linked outside is saved again to
//! link to the copies. Then everything is committed in one commit.
//!
//! The copying runs in a FreeCAD of its own (the worker script's "copy" role), so the window's
//! open document and its undo are never touched. It takes a few seconds: call it on a thread.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::json;

use crate::project::Project;

/// The longest a copy may take: FreeCAD opening documents whose recompute never ends is stopped.
const COPY_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// What adding did, with paths relative to the project folder.
#[derive(Debug, Default)]
pub struct Added {
    /// The documents copied in.
    pub copied: Vec<String>,
    /// Documents copied before, which the new ones link to.
    pub reused: Vec<String>,
    /// Documents picked that were in the project already.
    pub kept: Vec<String>,
    /// Documents of the project saved again to link to the copies.
    pub relinked: Vec<String>,
    /// The commit made; None when nothing changed.
    pub commit: Option<String>,
    /// The project's main document was set to the first one added: it had none.
    pub root: Option<String>,
}

impl Added {
    /// A line for the person: what was added.
    pub fn summary(&self, picked: usize) -> String {
        let mut parts = Vec::new();
        if !self.copied.is_empty() {
            let named: Vec<&str> = self.copied.iter().take(3).map(String::as_str).collect();
            let more = self.copied.len().saturating_sub(3);
            parts.push(format!("copied {}{}", named.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
        }
        let linked = self.copied.len().saturating_sub(picked);
        if linked > 0 && self.copied.len() > 1 {
            parts.push(format!("{linked} of them because the others link to them"));
        }
        if !self.reused.is_empty() {
            parts.push(format!("linked to {} copied before", self.reused.join(", ")));
        }
        if !self.relinked.is_empty() {
            parts.push(format!("{} now links to the copies", self.relinked.join(", ")));
        }
        if !self.kept.is_empty() && self.copied.is_empty() {
            parts.push(format!("{} is in the project already", self.kept.join(", ")));
        }
        if let Some(root) = &self.root {
            parts.push(format!("{root} opens with the project"));
        }
        if parts.is_empty() { "nothing to add".into() } else { parts.join("; ") }
    }
}

#[derive(Deserialize, Default)]
struct Moved {
    from: String,
    to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Report {
    copied: Vec<Moved>,
    kept: Vec<String>,
    relinked: Vec<String>,
    reused: Vec<Moved>,
    error: Option<String>,
}

/// The files that can be added: FreeCAD documents.
pub fn addable(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("fcstd"))
}

/// Add documents to the project of `project_file` (see the top of the file), into its folder.
pub fn add_files(project_file: &Path, files: &[PathBuf]) -> Result<Added> {
    if files.is_empty() {
        bail!("No file to add");
    }
    if let Some(f) = files.iter().find(|f| !addable(f)) {
        bail!("{} is not a FreeCAD document (.FCStd)", f.display());
    }
    let mut project = Project::open(project_file)?;
    let job_dir = std::env::temp_dir().join(format!("vibecad-add-{}-{}", std::process::id(), crate::worker::random_hex(1)));
    std::fs::create_dir_all(&job_dir)?;
    let job = job_dir.join("job.json");
    let result = (|| -> Result<Report> {
        let known: serde_json::Map<String, serde_json::Value> =
            project.copies().into_iter().map(|(source, copy)| (source, json!(copy.to_string_lossy()))).collect();
        let request = json!({
            "files": files.iter().map(|f| std::path::absolute(f).unwrap_or_else(|_| f.clone()).to_string_lossy().into_owned()).collect::<Vec<_>>(),
            "project": project.dir.to_string_lossy(),
            "dest": project.dir.to_string_lossy(),
            "known": known,
        });
        std::fs::write(&job, serde_json::to_vec(&request)?)?;
        crate::worker::run_role("copy", &[("VIBECAD_JOB", job.as_os_str())], COPY_LIMIT)?;
        let out = job.with_file_name("job.json.out");
        let bytes = std::fs::read(&out).context("FreeCAD wrote no answer while copying")?;
        Ok(serde_json::from_slice(&bytes)?)
    })();
    let _ = std::fs::remove_dir_all(&job_dir);
    let report = result?;
    let made: Vec<(PathBuf, PathBuf)> = report.copied.iter().chain(&report.reused).map(|m| (PathBuf::from(&m.from), PathBuf::from(&m.to))).collect();
    // Remembered first, also when the copying failed partway: the copies are there, and a next
    // try links to them instead of copying again.
    if let Err(e) = project.remember_copies(&made) {
        eprintln!("vibecad: could not note the copies made in {}: {e:#}", project.dir.display());
    }
    if let Some(e) = report.error {
        let left: Vec<String> = report.copied.iter().map(|m| m.to.clone()).chain(report.relinked.iter().cloned()).collect();
        if left.is_empty() {
            bail!("{e}");
        }
        bail!("{e}. Already written into the project, not committed: {}", left.join(", "));
    }
    let rel = |p: &str| project.rel(Path::new(p));
    let mut added = Added {
        copied: report.copied.iter().filter_map(|m| rel(&m.to)).collect(),
        reused: report.reused.iter().filter_map(|m| rel(&m.to)).collect(),
        kept: report.kept.iter().filter_map(|p| rel(p)).collect(),
        relinked: report.relinked.iter().filter_map(|p| rel(p)).collect(),
        ..Added::default()
    };
    for list in [&mut added.copied, &mut added.reused, &mut added.kept, &mut added.relinked] {
        list.sort();
    }
    // Reused copies too: one whose commit failed the last time is committed now (a committed
    // one adds nothing).
    let mut paths: Vec<String> = added.copied.iter().chain(&added.relinked).chain(&added.reused).cloned().collect();
    // The picked ones that were in the folder already are committed as they are, if they are new.
    for f in files {
        if let Some(r) = project.rel(f)
            && added.kept.contains(&r)
        {
            paths.push(r);
        }
    }
    if project.meta.root.is_none() {
        // The first document picked (or its copy) opens with the project.
        let first = files.first().and_then(|f| {
            let f = std::path::absolute(f).ok()?;
            report
                .copied
                .iter()
                .chain(&report.reused)
                .find(|m| same_file(Path::new(&m.from), &f))
                .and_then(|m| rel(&m.to))
                .or_else(|| project.rel(&f))
        });
        if let Some(root) = first {
            project.set_root(Some(&root))?;
            paths.push(project.rel(&project.file.clone()).unwrap_or_default());
            added.root = Some(root);
        }
    }
    paths.retain(|p| !p.is_empty());
    paths.sort();
    paths.dedup();
    if !paths.is_empty() {
        let names: Vec<&str> = files.iter().filter_map(|f| f.file_name()?.to_str()).collect();
        let linked = added.copied.len().saturating_sub(files.len());
        let mut message = format!("Add {}", names.join(", "));
        if linked > 0 && added.copied.len() > files.len() {
            message.push_str(&format!(" with {linked} linked document{}", if linked == 1 { "" } else { "s" }));
        }
        added.commit = project.commit(Some(&paths), &message)?;
    }
    Ok(added)
}

fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        if cfg!(windows) { p.to_string_lossy().to_lowercase() } else { p.to_string_lossy().into_owned() }
    };
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_says_what_came_along() {
        let a = Added {
            copied: vec!["asm/b.FCStd".into(), "parts/a.FCStd".into()],
            reused: vec![],
            kept: vec![],
            relinked: vec![],
            commit: Some("x".into()),
            root: Some("asm/b.FCStd".into()),
        };
        let s = a.summary(1);
        assert!(s.contains("copied asm/b.FCStd, parts/a.FCStd"), "{s}");
        assert!(s.contains("1 of them because the others link to them"), "{s}");
        assert!(s.contains("asm/b.FCStd opens with the project"), "{s}");
        assert_eq!(Added::default().summary(1), "nothing to add");
    }

    /// Run Python in FreeCAD's console.
    fn freecad(dir: &Path, code: &str) {
        let script = dir.join("make.py");
        std::fs::write(&script, format!("import FreeCAD\n{code}\n")).unwrap();
        let ok = std::process::Command::new(crate::worker::find_freecad().unwrap()).arg(&script).output().unwrap().status.success();
        assert!(ok, "FreeCAD ran {code}");
    }

    #[test]
    #[ignore = "needs FreeCAD"]
    fn an_assembly_comes_with_its_parts_and_a_second_one_links_to_them() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let root = std::env::temp_dir().join(format!("vibecad-add-test-{}-{nanos}", std::process::id()));
        // The project sits deeper than the sources: links kept relative to the sources' folders
        // would point outside it.
        let (src, folder) = (root.join("src"), root.join("deep").join("proj"));
        std::fs::create_dir_all(src.join("parts")).unwrap();
        std::fs::create_dir_all(src.join("asm")).unwrap();
        let py = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let (a, b, c) = (src.join("parts/a.FCStd"), src.join("asm/b.FCStd"), src.join("asm/c.FCStd"));
        freecad(
            &root,
            &format!(
                "da = FreeCAD.newDocument('A'); box = da.addObject('Part::Box', 'Box'); da.addObject('Part::Box', 'Spare')\n\
                 da.recompute(); da.saveAs('{}')\n\
                 for name, path in (('B', '{}'), ('C', '{}')):\n    d = FreeCAD.newDocument(name); d.saveAs(path)\n    \
                 l = d.addObject('App::Link', 'L'); l.LinkedObject = box; d.recompute(); d.save()",
                py(&a),
                py(&b),
                py(&c)
            ),
        );
        let project = Project::create(&folder, "Rig", true).unwrap();

        let first = add_files(&project.file, std::slice::from_ref(&b)).unwrap();
        assert_eq!(first.copied, ["asm/b.FCStd", "parts/a.FCStd"]);
        assert_eq!(first.root.as_deref(), Some("asm/b.FCStd"), "the first document opens with the project");
        assert!(first.commit.is_some());
        let project = Project::open(&project.file).unwrap();
        assert!(project.dirty().unwrap().is_empty(), "everything added is committed: {:?}", project.dirty().unwrap());
        assert_eq!(project.history(1).unwrap()[0].summary, "Add b.FCStd with 1 linked document");

        let second = add_files(&project.file, std::slice::from_ref(&c)).unwrap();
        assert_eq!(second.copied, ["asm/c.FCStd"]);
        assert_eq!(second.reused, ["parts/a.FCStd"], "the part is not copied twice");
        assert!(!folder.join("parts/a (2).FCStd").exists());

        // Both assemblies link to the project's part, not to the source.
        let report = root.join("links.txt");
        freecad(
            &root,
            &format!(
                "assert FreeCAD.openDocument('{0}/parts/a.FCStd').getObject('Spare'), 'the part is copied whole'\n\
                 out = []\nfor name in ('asm/b.FCStd', 'asm/c.FCStd'):\n    \
                 d = FreeCAD.openDocument('{0}/' + name)\n    out.append(d.getObject('L').LinkedObject.Document.FileName)\n\
                 open('{1}', 'w').write('\\n'.join(out))",
                py(&folder),
                py(&report)
            ),
        );
        let linked = std::fs::read_to_string(&report).unwrap();
        let part = std::fs::canonicalize(folder.join("parts/a.FCStd")).unwrap();
        for line in linked.lines() {
            assert_eq!(std::fs::canonicalize(line).unwrap(), part, "links to {line}");
        }
        assert_eq!(linked.lines().count(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_freecad_documents_are_added() {
        assert!(addable(Path::new("x/a.FCStd")));
        assert!(addable(Path::new("a.fcstd")));
        assert!(!addable(Path::new("a.step")));
        assert!(!addable(Path::new("p.vibecad")));
    }
}
