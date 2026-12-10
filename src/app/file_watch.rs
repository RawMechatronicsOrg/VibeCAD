//! Tells when another program, FreeCAD itself most often, writes the document's file.
//!
//! A thread looks at the file's size and modification time once a second and wakes the window
//! only when they change, so an idle window is not repainted to poll. A change counts once the
//! file has looked the same for two looks in a row: FreeCAD may still be writing it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

const EVERY: Duration = Duration::from_secs(1);

type Stamp = (SystemTime, u64);

fn stamp(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

#[derive(Default)]
struct State {
    path: Option<PathBuf>,
    /// The file as the window last read or wrote it.
    known: Option<Stamp>,
    /// What the last look saw, to wait for the file to settle.
    seen: Option<Stamp>,
    changed: bool,
}

pub struct FileWatch {
    state: Arc<Mutex<State>>,
}

impl FileWatch {
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let weak = Arc::downgrade(&state);
        std::thread::Builder::new()
            .name("file-watch".into())
            .spawn(move || watch(weak, wake))
            .expect("cannot start the file watch thread");
        FileWatch { state }
    }

    /// From now on, report changes to `path` made after this call; `None` stops watching.
    pub fn watch(&self, path: Option<&Path>) {
        let mut s = self.state.lock().unwrap();
        s.known = path.and_then(stamp);
        s.seen = s.known;
        s.path = path.map(Path::to_path_buf);
        s.changed = false;
    }

    /// Whether the file changed since it was last read or written here; asking clears it.
    pub fn take_change(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().changed)
    }
}

fn watch(state: Weak<Mutex<State>>, wake: impl Fn()) {
    loop {
        std::thread::sleep(EVERY);
        let Some(state) = state.upgrade() else { return };
        let path = state.lock().unwrap().path.clone();
        let Some(path) = path else { continue };
        // Read outside the lock: on a network drive it can take a while.
        let now = stamp(&path);
        let mut s = state.lock().unwrap();
        if s.path.as_ref() != Some(&path) {
            continue; // another file was opened meanwhile
        }
        let settled = now.is_some() && now == s.seen;
        s.seen = now;
        if settled && now != s.known {
            s.known = now;
            s.changed = true;
            drop(s);
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewrite_by_another_program_is_reported_once_it_settles() {
        let dir = std::env::temp_dir().join(format!("vibecad-file-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.FCStd");
        std::fs::write(&file, b"one").unwrap();
        let w = FileWatch::start(|| {});
        w.watch(Some(&file));
        std::thread::sleep(EVERY * 3);
        assert!(!w.take_change(), "nothing changed yet");
        std::fs::write(&file, b"two, longer").unwrap();
        std::thread::sleep(EVERY * 3);
        assert!(w.take_change());
        assert!(!w.take_change(), "asking clears it");
        // The window's own save: watched again after it, so not reported.
        std::fs::write(&file, b"three, longer still").unwrap();
        w.watch(Some(&file));
        std::thread::sleep(EVERY * 3);
        assert!(!w.take_change());
        std::fs::remove_dir_all(&dir).ok();
    }
}
