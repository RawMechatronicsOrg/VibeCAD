//! The documents opened lately, for the home screen (see `app/home.rs`), and their pictures.
//!
//! The list is `recent.json` beside the settings (see profile.rs). A document's picture is the
//! 3D view as it was when the document was last opened or saved here, kept as a PNG in the
//! per-user cache folder; a document never seen here shows the thumbnail FreeCAD's GUI stores
//! inside the FCStd, when it has one.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Entries past this many are dropped, oldest first; pinned ones stay.
const KEEP: usize = 40;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    /// When it was last opened or saved here, in seconds since 1970.
    pub opened: u64,
    #[serde(default)]
    pub pinned: bool,
    /// The project the document belongs to, by name, when it had one then.
    #[serde(default)]
    pub project: Option<String>,
}

impl Entry {
    /// A project's metafile rather than a document.
    pub fn is_project(&self) -> bool {
        self.path.extension().is_some_and(|e| e.eq_ignore_ascii_case(crate::project::EXTENSION))
    }

    /// The project's name, or the document's file name without its extension.
    pub fn name(&self) -> String {
        if self.is_project()
            && let Some(name) = &self.project
        {
            return name.clone();
        }
        self.path.file_stem().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    pub fn folder(&self) -> String {
        self.path.parent().map(|p| p.display().to_string()).unwrap_or_default()
    }
}

/// The list, newest first, and the file it is kept in.
pub struct Recent {
    /// `None`: kept for this run only (the self-test, or no config folder).
    file: Option<PathBuf>,
    pub entries: Vec<Entry>,
}

impl Recent {
    /// The user's list; a problem reading it is text for the status line, and the list is then
    /// empty (a file that is not JSON is set aside rather than written over).
    pub fn load() -> (Recent, Option<String>) {
        match crate::profile::config_dir() {
            Some(dir) => Recent::load_from(&dir.join("recent.json")),
            None => (Recent::off(), None),
        }
    }

    pub fn load_from(file: &Path) -> (Recent, Option<String>) {
        let (entries, problem) = match std::fs::read_to_string(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Err(e) => (Vec::new(), Some(format!("could not read {}: {e}", file.display()))),
            Ok(text) => match serde_json::from_str::<Vec<Entry>>(&text) {
                Ok(v) => (v, None),
                Err(e) => {
                    let bad = file.with_extension("json.bad");
                    let _ = std::fs::rename(file, &bad);
                    (Vec::new(), Some(format!("{} is not a list of recent documents ({e}); set aside as {}", file.display(), bad.display())))
                }
            },
        };
        (Recent { file: Some(file.to_owned()), entries }, problem)
    }

    pub fn off() -> Recent {
        Recent { file: None, entries: Vec::new() }
    }

    /// The document was opened or saved now: it goes to the top. Returns a write error.
    pub fn touch(&mut self, path: &Path, project: Option<String>) -> Option<String> {
        self.reread();
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let pinned = self.take(&path).is_some_and(|e| e.pinned);
        self.entries.insert(0, Entry { path, opened: now(), pinned, project });
        let mut unpinned = 0;
        let (kept, dropped): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries).into_iter().partition(|e| {
            unpinned += usize::from(!e.pinned);
            e.pinned || unpinned <= KEEP
        });
        self.entries = kept;
        for e in dropped {
            if let Some(t) = thumbnail_file(&e.path) {
                let _ = std::fs::remove_file(t);
            }
        }
        self.save()
    }

    /// Another VibeCAD window may have changed the list since it was read: start from the file,
    /// so that a change here does not drop that window's.
    fn reread(&mut self) {
        let Some(file) = &self.file else { return };
        if let Ok(entries) = std::fs::read_to_string(file).map_err(|_| ()).and_then(|t| serde_json::from_str(&t).map_err(|_| ())) {
            self.entries = entries;
        }
    }

    pub fn set_pinned(&mut self, path: &Path, pinned: bool) -> Option<String> {
        self.reread();
        for e in self.entries.iter_mut().filter(|e| same_file(&e.path, path)) {
            e.pinned = pinned;
        }
        self.save()
    }

    /// Off the list; the document itself is left alone.
    pub fn remove(&mut self, path: &Path) -> Option<String> {
        self.reread();
        self.take(path);
        if let Some(t) = thumbnail_file(path) {
            let _ = std::fs::remove_file(t);
        }
        self.save()
    }

    fn take(&mut self, path: &Path) -> Option<Entry> {
        let i = self.entries.iter().position(|e| same_file(&e.path, path))?;
        Some(self.entries.remove(i))
    }

    fn save(&self) -> Option<String> {
        let file = self.file.as_ref()?;
        crate::profile::write_atomically(file, &self.entries).err().map(|e| format!("could not keep the recent documents in {}: {e}", file.display()))
    }
}

/// Windows file names ignore case.
fn same_file(a: &Path, b: &Path) -> bool {
    if cfg!(windows) { a.as_os_str().eq_ignore_ascii_case(b.as_os_str()) } else { a == b }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "just now", "5 min ago", "3 h ago", "yesterday", "4 days ago", or the date.
pub fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        86400..172800 => "yesterday".into(),
        _ if s < 30 * 86400 => format!("{} days ago", s / 86400),
        _ => {
            let (y, m, d) = civil_date(then / 86400);
            format!("{y}-{m:02}-{d:02}")
        }
    }
}

/// Year, month and day of a day counted from 1970-01-01 (H. Hinnant's algorithm).
fn civil_date(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

// ---- pictures ------------------------------------------------------------------------

/// The pictures' size in pixels: 16:10, sharp on a card at twice the screen's density.
pub const THUMB: (usize, usize) = (384, 240);

fn thumbnail_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("VIBECAD_CACHE_DIR") {
        return Some(PathBuf::from(d).join("thumbnails"));
    }
    crate::cloud::cache_dir()?.parent()?.parent().map(|d| d.join("thumbnails"))
}

/// Where a document's picture is kept: named after its path.
pub fn thumbnail_file(doc: &Path) -> Option<PathBuf> {
    let key = std::path::absolute(doc).unwrap_or_else(|_| doc.to_owned());
    let mut key = key.to_string_lossy().into_owned();
    if cfg!(windows) {
        key = key.to_lowercase();
    }
    picture_file(&key)
}

/// The key of the picture of a project's main document `root` at a commit (see
/// app/project_home.rs).
pub fn commit_picture_key(project_file: &Path, commit: &str, root: &str) -> String {
    format!("{}#{commit}#{root}", project_file.display())
}

/// Where a picture named by `key` is kept: a document's path, or a project's commit (see
/// app/project_home.rs).
pub fn picture_file(key: &str) -> Option<PathBuf> {
    // FNV-1a: stable between runs and Rust versions, unlike the standard library's hasher.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Some(thumbnail_dir()?.join(format!("{hash:016x}.png")))
}

/// A frame (RGBA rows, top first) at 16:10, scaled down to `THUMB`, as RGB: framed around
/// `content` (pixels: left, top, right, bottom), what the model covers, with a margin, so that
/// a small model in a large view still fills the card; the frame's middle without it.
pub fn shrink(w: usize, h: usize, rgba: &[u8], content: Option<[f32; 4]>) -> Option<Vec<u8>> {
    let (tw, th) = THUMB;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    let (x0, y0, cw, ch) = framed(w, h, content, tw as f64 / th as f64);
    let mut out = Vec::with_capacity(tw * th * 3);
    // Each output pixel is the mean of the source pixels it covers: no shimmering edges.
    for ty in 0..th {
        let (sy0, sy1) = (y0 + ty * ch / th, (y0 + (ty + 1) * ch / th).max(y0 + ty * ch / th + 1).min(h));
        for tx in 0..tw {
            let (sx0, sx1) = (x0 + tx * cw / tw, (x0 + (tx + 1) * cw / tw).max(x0 + tx * cw / tw + 1).min(w));
            let mut sum = [0u32; 3];
            for y in sy0..sy1 {
                for x in sx0..sx1 {
                    let p = (y * w + x) * 4;
                    for c in 0..3 {
                        sum[c] += u32::from(rgba[p + c]);
                    }
                }
            }
            let n = ((sy1 - sy0) * (sx1 - sx0)).max(1) as u32;
            out.extend(sum.map(|s| (s / n) as u8));
        }
    }
    Some(out)
}

/// The rectangle of `aspect` (x, y, width, height) around `content` and a margin, inside the
/// frame.
fn framed(w: usize, h: usize, content: Option<[f32; 4]>, aspect: f64) -> (usize, usize, usize, usize) {
    let full = [0.0, 0.0, w as f32, h as f32];
    let [l, t, r, b] = content.filter(|c| c.iter().all(|v| v.is_finite()) && c[2] > c[0] && c[3] > c[1]).unwrap_or(full).map(f64::from);
    let margin = if content.is_some() { 0.08 * (r - l).max(b - t) } else { 0.0 };
    let (mut cw, mut ch) = (r - l + 2.0 * margin, b - t + 2.0 * margin);
    let (cx, cy) = ((l + r) / 2.0, (t + b) / 2.0);
    // Widen or heighten to the aspect, then shrink to fit in the frame, keeping the aspect.
    if cw / ch < aspect {
        cw = ch * aspect;
    } else {
        ch = cw / aspect;
    }
    let fit = (w as f64 / cw).min(h as f64 / ch).min(1.0);
    let (cw, ch) = (((cw * fit) as usize).clamp(1, w), ((ch * fit) as usize).clamp(1, h));
    let x = (cx - cw as f64 / 2.0).clamp(0.0, (w - cw) as f64) as usize;
    let y = (cy - ch as f64 / 2.0).clamp(0.0, (h - ch) as f64) as usize;
    (x, y, cw, ch)
}

/// Keep a frame of the view (RGBA rows, top first), framed around `content` (see `shrink`), as
/// the document's picture; it is written
/// on a thread of its own. Returns the picture, RGB at `THUMB`.
pub fn keep_thumbnail(doc: &Path, w: usize, h: usize, rgba: &[u8], content: Option<[f32; 4]>) -> Option<Vec<u8>> {
    let rgb = shrink(w, h, rgba, content)?;
    let file = thumbnail_file(doc)?;
    let copy = rgb.clone();
    std::thread::spawn(move || write_picture(&file, THUMB.0, THUMB.1, copy));
    Some(rgb)
}

/// An RGB picture written as a PNG, whole or not at all.
pub fn write_picture(file: &Path, width: usize, height: usize, rgb: Vec<u8>) {
    let png = crate::agent::Picture { width, height, rgb }.png();
    if png.is_empty() {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("png.tmp");
    if std::fs::write(&tmp, png).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

/// A picture kept in a file, as RGBA.
pub fn read_picture(file: &Path) -> Option<(usize, usize, Vec<u8>)> {
    decode_png(&std::fs::read(file).ok()?)
}

/// No picture is kept for the document, or the file was written after it.
pub fn thumbnail_stale(doc: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    match (thumbnail_file(doc).as_deref().and_then(modified), modified(doc)) {
        (Some(kept), Some(file)) => kept < file,
        _ => true,
    }
}

/// A document's picture as RGBA: the one kept here, else the one in the FCStd.
pub fn load_thumbnail(doc: &Path) -> Option<(usize, usize, Vec<u8>)> {
    // A project shows its main document; else the picture of its last commit, made when its
    // history was shown.
    // Only read: opening the project would start a repository for a folder that has none.
    if doc.extension().is_some_and(|e| e.eq_ignore_ascii_case(crate::project::EXTENSION)) {
        let meta: crate::project::Meta = serde_json::from_slice(&std::fs::read(doc).ok()?).ok()?;
        let root = meta.root?;
        let dir = doc.parent()?;
        return load_thumbnail(&root.split('/').fold(dir.to_owned(), |p, part| p.join(part))).or_else(|| {
            let file = crate::project::canonical_path(doc)?;
            let tree = crate::project::head_tree(&file)?;
            read_picture(&picture_file(&commit_picture_key(&file, &tree, &root))?)
        });
    }
    let png = thumbnail_file(doc).and_then(|f| std::fs::read(f).ok()).or_else(|| fcstd_thumbnail(doc))?;
    decode_png(&png)
}

fn decode_png(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let px = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => px.to_vec(),
        png::ColorType::Rgb => px.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::Grayscale => px.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => px.as_chunks::<2>().0.iter().flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Indexed => return None, // expanded by normalize_to_color8
    };
    (rgba.len() == w * h * 4).then_some((w, h, rgba))
}

/// `thumbnails/Thumbnail.png` from an FCStd (a zip), which FreeCAD's GUI writes on saving.
/// Only the zip's directory and that one entry are read, however large the document.
pub fn fcstd_thumbnail(path: &Path) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    const NAME: &[u8] = b"thumbnails/Thumbnail.png";
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // The end-of-directory record is in the last 22 bytes plus a comment of up to 64 KiB.
    let tail_len = len.min(22 + 65_535);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let eocd = (0..tail.len().saturating_sub(21)).rev().find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])?;
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as usize;
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64;
    let (dir_size, dir_at) = (u32_at(&tail, eocd + 12), u32_at(&tail, eocd + 16));
    if dir_size > 16 << 20 || dir_at + dir_size > len {
        return None;
    }
    f.seek(SeekFrom::Start(dir_at)).ok()?;
    let mut dir = vec![0; dir_size as usize];
    f.read_exact(&mut dir).ok()?;
    let mut i = 0;
    while i + 46 <= dir.len() && dir[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
        let (method, packed, size) = (u16_at(&dir, i + 10), u32_at(&dir, i + 20), u32_at(&dir, i + 24));
        let (name_len, extra_len, comment_len) = (u16_at(&dir, i + 28), u16_at(&dir, i + 30), u16_at(&dir, i + 32));
        let local = u32_at(&dir, i + 42);
        let name = dir.get(i + 46..i + 46 + name_len)?;
        if name == NAME {
            if packed > 32 << 20 || size > 32 << 20 {
                return None;
            }
            let mut header = [0; 30];
            f.seek(SeekFrom::Start(local)).ok()?;
            f.read_exact(&mut header).ok()?;
            if header[..4] != [0x50, 0x4b, 0x03, 0x04] {
                return None;
            }
            let skip = 30 + u16_at(&header, 26) + u16_at(&header, 28);
            f.seek(SeekFrom::Start(local + skip as u64)).ok()?;
            let mut data = vec![0; packed as usize];
            f.read_exact(&mut data).ok()?;
            return match method {
                0 => Some(data),
                8 => miniz_oxide::inflate::decompress_to_vec_with_limit(&data, size as usize).ok(),
                _ => None,
            };
        }
        i += 46 + name_len + extra_len + comment_len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vibecad-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_last_opened_comes_first_once_and_pins_survive_the_limit() {
        let dir = temp("order");
        let (mut r, problem) = Recent::load_from(&dir.join("recent.json"));
        assert!(problem.is_none() && r.entries.is_empty());
        let doc = |i: usize| dir.join(format!("d{i}.FCStd"));
        r.touch(&doc(0), None);
        r.set_pinned(&doc(0), true);
        for i in 1..=KEEP + 5 {
            r.touch(&doc(i), None);
        }
        r.touch(&doc(3), Some("P".into()));
        assert_eq!(r.entries.len(), KEEP + 1, "the limit, and the pinned one beyond it");
        assert_eq!(r.entries[0].path, doc(3));
        assert_eq!(r.entries[0].project.as_deref(), Some("P"));
        assert_eq!(r.entries.iter().filter(|e| e.path == doc(3)).count(), 1);
        assert!(r.entries.iter().any(|e| e.path == doc(0) && e.pinned));
        let (back, _) = Recent::load_from(&dir.join("recent.json"));
        assert_eq!(back.entries, r.entries);
        r.remove(&doc(3));
        assert!(r.entries.iter().all(|e| e.path != doc(3)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn times_read_as_people_say_them() {
        let now = 1_765_000_000;
        assert_eq!(ago(now - 5, now), "just now");
        assert_eq!(ago(now - 600, now), "10 min ago");
        assert_eq!(ago(now - 7200, now), "2 h ago");
        assert_eq!(ago(now - 90_000, now), "yesterday");
        assert_eq!(ago(now - 5 * 86400, now), "5 days ago");
        assert_eq!(ago(0, now), "1970-01-01");
        assert_eq!(civil_date(20_434), (2025, 12, 12));
    }

    #[test]
    fn a_frame_shrinks_to_the_card_around_the_model() {
        // 400x200 of white with a black 40x20 block where the model is.
        let (w, h) = (400, 200);
        let block = |x: usize, y: usize| (180..220).contains(&x) && (90..110).contains(&y);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| if block(i % w, i / w) { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect();
        let model = Some([180.0, 90.0, 220.0, 110.0]);
        let (x, y, cw, ch) = framed(w, h, model, 1.6);
        assert!(x < 180 && y < 90 && x + cw > 220 && y + ch > 110, "{x} {y} {cw} {ch}");
        assert!(cw < 80 && (cw as f64 / ch as f64 - 1.6).abs() < 0.05, "{cw} {ch}");
        let rgb = shrink(w, h, &rgba, model).unwrap();
        assert_eq!(rgb.len(), THUMB.0 * THUMB.1 * 3);
        let mid = (THUMB.1 / 2 * THUMB.0 + THUMB.0 / 2) * 3;
        assert_eq!(&rgb[mid..mid + 3], &[0, 0, 0]);
        assert_eq!(&rgb[..3], &[255, 255, 255]);
        // No model, or one larger than the view: the frame's middle.
        assert_eq!(framed(w, h, None, 1.6), (40, 0, 320, 200));
        assert_eq!(framed(w, h, Some([-500.0, -500.0, 900.0, 700.0]), 1.6), (40, 0, 320, 200));
    }

    #[test]
    fn a_kept_picture_reads_back() {
        let picture = crate::agent::Picture { width: 4, height: 2, rgb: [10, 20, 30].repeat(8) };
        let (w, h, rgba) = decode_png(&picture.png()).unwrap();
        assert_eq!((w, h), (4, 2));
        assert_eq!(&rgba[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn the_thumbnail_comes_out_of_a_zip() {
        // A zip of two stored entries, the second the thumbnail, as FreeCAD lays them out.
        let png = b"not really a png".to_vec();
        let mut zip = Vec::new();
        let mut central = Vec::new();
        for (name, data) in [(&b"Document.xml"[..], &b"<x/>"[..]), (b"thumbnails/Thumbnail.png", &png)] {
            let at = zip.len() as u32;
            zip.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip.extend_from_slice(&[0, 0]);
            zip.extend_from_slice(name);
            zip.extend_from_slice(data);
            central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 12]);
            central.extend_from_slice(&at.to_le_bytes());
            central.extend_from_slice(name);
        }
        let dir_at = zip.len() as u32;
        zip.extend_from_slice(&central);
        zip.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 2, 0, 2, 0]);
        zip.extend_from_slice(&(central.len() as u32).to_le_bytes());
        zip.extend_from_slice(&dir_at.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        let dir = temp("zip");
        let file = dir.join("a.FCStd");
        std::fs::write(&file, zip).unwrap();
        assert_eq!(fcstd_thumbnail(&file), Some(png));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
