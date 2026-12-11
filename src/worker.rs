//! The FreeCAD worker: a headless `freecadcmd` running `worker/vibecad_worker.py`, reached over a
//! localhost socket. One thread owns the socket; the UI never blocks. Requests are written as
//! they come, so one can reach the worker while a scene streams (and end that stream, or, for
//! `tree` and `props`, be answered between its frames); replies are matched to requests by id,
//! a scene's partial frames before its reply. The worker tessellates in processes of its own.
//!
//! The script is written to a fresh private directory for each run, and the worker must greet
//! with a random token passed in its environment, so another local user can neither swap the
//! script nor pose as the worker on the listening port.
//!
//! Attached (`vibecad --attach`, a view in a FreeCAD tab), the window starts no FreeCAD: the
//! FreeCAD that started it connects to the port it announces and serves its own open document,
//! greeting with the token it gave the window. That FreeCAD also sends events of its own (a
//! frame with "event" and no id): "changed" after an edit made in it, and "input", the mouse
//! and keys of the tab that shows this window's frames (see `Frames`).

use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::scene::{MeshBatch, SceneData, parse_boxes, parse_meshes};

const WORKER_SCRIPT: &str = include_str!("../worker/vibecad_worker.py");
const LOG_LINES: usize = 400;
const MAX_HEADER: usize = 256 << 20;
const MAX_PAYLOAD: usize = 2 << 30;

/// What a reply carries back to the UI.
pub enum Body {
    Json(Value),
}

pub struct Reply {
    pub id: u64,
    pub result: Result<Body, String>,
}

/// How far a scene stream is, in faces of the distinct shapes.
#[derive(Clone, Debug)]
pub struct Progress {
    pub done_faces: u64,
    pub total_faces: u64,
    /// The part being tessellated now.
    pub obj: Option<String>,
}

/// A frame of a scene stream, decoded on the worker thread.
pub enum Part {
    Boxes(Box<SceneData>),
    Meshes(Box<MeshBatch>, Progress),
    Progress(Progress),
    /// How far FreeCAD got reading a document: objects restored of the ones its file lists.
    Opening { done: u64, total: u64 },
}

pub enum Event {
    Ready { freecad: String },
    /// Something the worker tells unasked: "changed", the document was edited in FreeCAD.
    Notice(String),
    /// The mouse and keys of the FreeCAD tab this window is drawn in: its "events".
    Input(Value),
    /// Part of the answer to request `id`; its `Reply` follows.
    Stream { id: u64, part: Result<Part, String> },
    Reply(Reply),
    Died(String),
}

/// What goes to the worker: a request, or (attached) a frame of the view for FreeCAD's tab.
enum Outgoing {
    Request(u64, Value),
    Frame(Value, Vec<u8>),
}

/// Sends the view's frames to the FreeCAD this window is a tab of, from any thread. A frame
/// that finds two still on their way is dropped: the next one shows the view as it is then.
#[derive(Clone)]
pub struct Frames {
    tx: Sender<Outgoing>,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

impl Frames {
    /// One frame, `width` x `height` RGBA pixels, rows top first. False when it was dropped.
    pub fn send(&self, width: usize, height: usize, rgba: Vec<u8>) -> bool {
        if self.in_flight.load(Ordering::SeqCst) >= 2 {
            return false;
        }
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let header = json!({ "frame": true, "width": width, "height": height });
        if self.tx.send(Outgoing::Frame(header, rgba)).is_err() {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
    }
}

pub struct Worker {
    tx: Sender<Outgoing>,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    pub events: Receiver<Event>,
    next_id: u64,
    pub log: Arc<Mutex<VecDeque<String>>>,
    child: Arc<Mutex<Option<Child>>>,
}

/// Where the worker comes from.
enum Source {
    /// A headless FreeCAD this window starts.
    Spawn,
    /// A FreeCAD that started this window, connecting to `listener` with `token`.
    Attach { listener: TcpListener, token: String },
}

impl Worker {
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_source(Source::Spawn, repaint)
    }

    /// A worker the FreeCAD that started this window will be: it connects to the returned
    /// address and greets with `token`.
    pub fn attach(token: String, repaint: impl Fn() + Send + Sync + 'static) -> Result<(Self, std::net::SocketAddr)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        Ok((Self::with_source(Source::Attach { listener, token }, repaint), addr))
    }

    fn with_source(source: Source, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx_req) = channel::<Outgoing>();
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let in_flight2 = in_flight.clone();
        let (tx_ev, events) = channel::<Event>();
        let log = Arc::new(Mutex::new(VecDeque::new()));
        let child = Arc::new(Mutex::new(None));
        let (log2, child2) = (log.clone(), child.clone());
        let repaint = Arc::new(repaint);
        std::thread::Builder::new()
            .name("freecad-worker".into())
            .spawn(move || {
                let r = repaint.clone();
                let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| run(source, rx_req, &in_flight2, &tx_ev, &log2, &child2, &move || r())));
                let why = match outcome {
                    Ok(Ok(())) => "the worker stopped".to_string(),
                    Ok(Err(e)) => format!("{e:#}"),
                    Err(_) => "the worker thread panicked".to_string(),
                };
                if let Some(mut c) = child2.lock().unwrap().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                let _ = tx_ev.send(Event::Died(why));
                repaint();
            })
            .expect("spawn worker thread");
        Worker { tx, in_flight, events, next_id: 1, log, child }
    }

    /// Queue a request; the reply comes back as `Event::Reply` with the returned id.
    pub fn send(&mut self, cmd: &str, mut args: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        args["cmd"] = json!(cmd);
        args["id"] = json!(id);
        let _ = self.tx.send(Outgoing::Request(id, args));
        id
    }

    /// Where the view's frames go, attached to a FreeCAD tab.
    pub fn frames(&self) -> Frames {
        Frames { tx: self.tx.clone(), in_flight: self.in_flight.clone() }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The oldest FreeCAD the worker runs on: it uses the Python API of 26.3 (`moveGeometry`,
/// `SideType`, `getGlobalPlacementOf`, ...) and the `sys.monitoring` of its Python 3.13.
const OLDEST_FREECAD: (u32, u32) = (26, 3);

/// Whether a FreeCAD version ("26.3.0", "27.1") is at least `OLDEST_FREECAD`.
fn new_enough(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.trim().parse::<u32>());
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= OLDEST_FREECAD,
        _ => false,
    }
}

/// Whether a folder ("FreeCAD 26.3", "FreeCAD") may hold a FreeCAD the worker runs on: one
/// whose name gives an older version does not, so that it hides no newer install further on.
fn install_to_try(name: &str) -> bool {
    match name.strip_prefix("FreeCAD").map(str::trim) {
        None => false,
        Some(v) if v.starts_with(|c: char| c.is_ascii_digit()) => new_enough(v),
        Some(_) => true,
    }
}

/// Where FreeCAD's console is: `VIBECAD_FREECAD_CMD`, then the usual install places.
pub fn find_freecad() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("VIBECAD_FREECAD_CMD") {
        return Ok(PathBuf::from(p));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let mut roots = vec![PathBuf::from(r"C:\Program Files"), PathBuf::from(r"C:\Program Files (x86)")];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(Path::new(&local).join("Programs"));
        }
        for root in roots {
            if let Ok(entries) = std::fs::read_dir(&root) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(install_to_try))
                    .collect();
                dirs.sort();
                dirs.reverse(); // newest version first
                candidates.extend(dirs.into_iter().map(|d| d.join("bin").join("freecadcmd.exe")));
            }
        }
    } else if cfg!(target_os = "macos") {
        candidates.push("/Applications/FreeCAD.app/Contents/Resources/bin/freecadcmd".into());
    }
    for name in ["freecadcmd", "FreeCADCmd", "freecad-cmd", "freecad.cmd"] {
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                candidates.push(dir.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }));
            }
        }
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow!("FreeCAD's console (freecadcmd) not found; set VIBECAD_FREECAD_CMD to its path"))
}

fn push_log(log: &Mutex<VecDeque<String>>, line: String) {
    let mut l = log.lock().unwrap();
    if l.len() >= LOG_LINES {
        l.pop_front();
    }
    l.push_back(line);
}

pub(crate) fn random_hex(words: usize) -> String {
    let mut out = String::new();
    for i in 0..words {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(Instant::now().elapsed().as_nanos() ^ std::process::id() as u128 ^ i as u128);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// A new directory only this user can enter; fails rather than reuse an existing path.
fn private_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("vibecad-{}-{}", std::process::id(), random_hex(1)));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Run the worker script once in a FreeCAD of its own, in `role` (see the end of the script),
/// with `env`, and wait for it to end, at most `limit`: then it is stopped. Its output goes
/// nowhere: the role writes its answer to a file it was given.
pub fn run_role(role: &str, env: &[(&str, &std::ffi::OsStr)], limit: Duration) -> Result<()> {
    let exe = find_freecad()?;
    let dir = private_dir()?;
    let script = dir.join("vibecad_worker.py");
    let result = (|| {
        std::fs::write(&script, WORKER_SCRIPT)?;
        let mut cmd = Command::new(&exe);
        cmd.arg(&script).env("VIBECAD_ROLE", role).env("VIBECAD_FREECAD_CMD", &exe).env_remove("VIBECAD_ADDR");
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                bail!("FreeCAD took longer than {} s and was stopped", limit.as_secs());
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if !status.success() {
            bail!("FreeCAD ended with {status}");
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Start a headless FreeCAD on the worker script, told to connect to the returned listener
/// with the returned token; the script's private directory goes once it has connected.
fn spawn_freecad(
    log: &Arc<Mutex<VecDeque<String>>>,
    child_slot: &Arc<Mutex<Option<Child>>>,
) -> Result<(TcpListener, String, PathBuf, PathBuf)> {
    let exe = find_freecad()?;
    let dir = private_dir()?;
    let script = dir.join("vibecad_worker.py");
    std::fs::OpenOptions::new().write(true).create_new(true).open(&script)?.write_all(WORKER_SCRIPT.as_bytes())?;
    let token = random_hex(2);

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    push_log(log, format!("starting {} {}", exe.display(), script.display()));
    let mut child = Command::new(&exe)
        .arg(&script)
        // The worker starts its tessellators with the same FreeCAD.
        .env("VIBECAD_FREECAD_CMD", &exe)
        .env("VIBECAD_ADDR", addr.to_string())
        .env("VIBECAD_TOKEN", &token)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", exe.display()))?;
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
                 child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)].into_iter().flatten() {
        let log = log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(|l| l.ok()) {
                // FreeCAD's progress bars rewrite one line with \r; keep what is readable.
                let line = line.rsplit('\r').next().unwrap_or("").trim_end().to_string();
                if !line.trim().is_empty() {
                    push_log(&log, line);
                }
            }
        });
    }
    *child_slot.lock().unwrap() = Some(child);

    Ok((listener, token, dir, exe))
}

fn run(
    source: Source,
    requests: Receiver<Outgoing>,
    in_flight: &Arc<std::sync::atomic::AtomicUsize>,
    events: &Sender<Event>,
    log: &Arc<Mutex<VecDeque<String>>>,
    child_slot: &Arc<Mutex<Option<Child>>>,
    repaint: &dyn Fn(),
) -> Result<()> {
    let (listener, token, script_dir, whose) = match source {
        Source::Spawn => {
            let (listener, token, dir, exe) = spawn_freecad(log, child_slot)?;
            (listener, token, Some(dir), exe.display().to_string())
        }
        Source::Attach { listener, token } => (listener, token, None, "the FreeCAD this view is in".to_string()),
    };
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut sock = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(c) = child_slot.lock().unwrap().as_mut()
                    && let Ok(Some(status)) = c.try_wait()
                {
                    bail!("FreeCAD exited before connecting ({status}); see the log");
                }
                if Instant::now() > deadline {
                    bail!("FreeCAD did not connect within 90 s");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    };
    drop(listener);
    sock.set_nonblocking(false)?;
    sock.set_nodelay(true)?;
    sock.set_read_timeout(Some(Duration::from_secs(30)))?;
    let (hello, _) = recv_frame(&mut sock)?;
    let hello: Value = serde_json::from_slice(&hello).context("worker greeting")?;
    if hello["token"].as_str() != Some(token.as_str()) {
        bail!("a process that is not our FreeCAD worker connected; refusing it");
    }
    sock.set_read_timeout(None)?;
    // FreeCAD has read the script by now.
    if let Some(dir) = script_dir {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let freecad = hello["freecad"].as_str().unwrap_or("?").to_string();
    if !new_enough(&freecad) {
        bail!(
            "{whose} is FreeCAD {freecad}; VibeCAD needs FreeCAD {}.{} or newer: install it, or set VIBECAD_FREECAD_CMD \
             to its freecadcmd",
            OLDEST_FREECAD.0,
            OLDEST_FREECAD.1
        );
    }
    push_log(log, format!("worker ready: FreeCAD {freecad}, Python {}", hello["python"].as_str().unwrap_or("?")));
    let _ = events.send(Event::Ready { freecad });
    repaint();

    // Requests written and not yet answered, oldest first: the worker answers in that order,
    // except for the reads it answers while a scene streams. A thread of its own writes each
    // request the moment it is made, so it reaches the worker even while a long scene sends
    // nothing; it notes the id here before the request goes out, so every reply finds its id.
    let waiting = Arc::new(Mutex::new(VecDeque::<u64>::new()));
    let window_gone = Arc::new(AtomicBool::new(false));
    {
        let (waiting, window_gone, in_flight, mut out) = (waiting.clone(), window_gone.clone(), in_flight.clone(), sock.try_clone()?);
        std::thread::Builder::new().name("freecad-requests".into()).spawn(move || {
            for out_going in requests {
                let sent = match out_going {
                    Outgoing::Request(id, req) => {
                        waiting.lock().unwrap().push_back(id);
                        send_frame(&mut out, &req, &[])
                    }
                    Outgoing::Frame(header, rgba) => {
                        let sent = send_frame(&mut out, &header, &rgba);
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        sent
                    }
                };
                if sent.is_err() {
                    return; // the worker is gone; the reader finds out by itself
                }
            }
            // The window dropped the worker: wake the reader, which stops quietly.
            window_gone.store(true, Ordering::SeqCst);
            let _ = out.shutdown(std::net::Shutdown::Both);
        })?;
    }
    loop {
        let (raw, payload) = match recv_frame(&mut sock) {
            Ok(frame) => frame,
            Err(_) if window_gone.load(Ordering::SeqCst) => break,
            Err(e) => return Err(e.context("worker connection lost")),
        };
        // Without its id a reply cannot be matched any more: give up on this worker.
        let header = serde_json::from_slice::<Value>(&raw).context("unreadable reply from the worker")?;
        if let Some(name) = header["event"].as_str() {
            let event = if name == "input" { Event::Input(header["events"].clone()) } else { Event::Notice(name.to_string()) };
            if events.send(event).is_err() {
                break;
            }
            repaint();
            continue;
        }
        let id = {
            let mut waiting = waiting.lock().unwrap();
            let Some(at) = waiting.iter().position(|w| header["id"].as_u64() == Some(*w)) else {
                bail!("worker replied to request {}, which is not waiting", header["id"]);
            };
            let id = waiting[at];
            if header["partial"].as_bool() != Some(true) {
                waiting.remove(at);
            }
            id
        };
        let event = if header["partial"].as_bool() == Some(true) {
            Event::Stream { id, part: decode_part(&header, &payload) }
        } else {
            let result = if header["ok"].as_bool() == Some(true) {
                Ok(Body::Json(header))
            } else {
                if let Some(t) = header["trace"].as_str() {
                    push_log(log, t.trim_end().to_string());
                }
                Err(header["error"].as_str().unwrap_or("unknown error").to_string())
            };
            Event::Reply(Reply { id, result })
        };
        if events.send(event).is_err() {
            break;
        }
        repaint();
    }
    Ok(())
}

/// A scene stream frame, decoded here so the UI thread only uploads.
fn decode_part(header: &Value, payload: &[u8]) -> Result<Part, String> {
    let progress = |p: &Value| Progress {
        done_faces: p["done_faces"].as_u64().unwrap_or(0),
        total_faces: p["total_faces"].as_u64().unwrap_or(0),
        obj: p["obj"].as_str().map(str::to_string),
    };
    let decoded = std::panic::catch_unwind(|| match header["stream"].as_str() {
        Some("boxes") => parse_boxes(header).map(|s| Part::Boxes(Box::new(s))),
        Some("meshes") => parse_meshes(header, payload).map(|b| Part::Meshes(Box::new(b), progress(&header["progress"]))),
        Some("progress") => Ok(Part::Progress(progress(&header["progress"]))),
        Some("opening") => Ok(Part::Opening {
            done: header["opening"]["done"].as_u64().unwrap_or(0),
            total: header["opening"]["total"].as_u64().unwrap_or(0),
        }),
        other => Err(anyhow!("unknown stream frame {other:?}")),
    });
    decoded.map_err(|_| "decoding the scene panicked".to_string()).and_then(|r| r.map_err(|e| format!("{e:#}")))
}

fn send_frame(sock: &mut TcpStream, header: &Value, payload: &[u8]) -> Result<()> {
    let h = serde_json::to_vec(header)?;
    let mut buf = Vec::with_capacity(h.len() + 8);
    buf.extend_from_slice(&(h.len() as u32).to_le_bytes());
    buf.extend_from_slice(&h);
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    sock.write_all(&buf)?;
    sock.write_all(payload)?;
    Ok(())
}

/// One frame as raw header bytes and payload; parsing the header is the caller's business.
fn recv_frame(sock: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut len = [0u8; 4];
    sock.read_exact(&mut len)?;
    let hl = u32::from_le_bytes(len) as usize;
    if hl > MAX_HEADER {
        bail!("reply header of {hl} bytes is too large");
    }
    let mut h = vec![0u8; hl];
    sock.read_exact(&mut h)?;
    sock.read_exact(&mut len)?;
    let pl = u32::from_le_bytes(len) as usize;
    if pl > MAX_PAYLOAD {
        bail!("reply payload of {pl} bytes is too large");
    }
    let mut payload = vec![0u8; pl];
    sock.read_exact(&mut payload)?;
    Ok((h, payload))
}

#[cfg(test)]
mod tests {
    use super::{install_to_try, new_enough};

    #[test]
    fn install_folders() {
        for n in ["FreeCAD 26.3", "FreeCAD 27.1", "FreeCAD", "FreeCAD weekly"] {
            assert!(install_to_try(n), "{n}");
        }
        for n in ["FreeCAD 1.0", "FreeCAD 1.1", "Blender"] {
            assert!(!install_to_try(n), "{n}");
        }
    }

    #[test]
    fn freecad_versions() {
        for v in ["26.3.0", "26.3", "26.10.1", "27.1.0"] {
            assert!(new_enough(v), "{v}");
        }
        for v in ["1.0.2", "1.1.4", "26.2.9", "?", ""] {
            assert!(!new_enough(v), "{v}");
        }
    }
}
