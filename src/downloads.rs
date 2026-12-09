//! Downloaded online chapters, for reading offline.
//!
//! Chapters go to the download folder (Settings › Downloads; by default
//! `<data dir>/downloads`) as `<source>/<series>/<chapter>`: a folder of page
//! images or a `.cbz` (a ZIP of them, with a `ComicInfo.xml` other comic
//! readers understand). Either way `chapter.json` goes with the pages: the
//! library path, page URLs and page sizes. Pages are saved as the reader
//! would show them (a scrambled site's pages put back together). A chapter is
//! built in a hidden `.vertika-partial` folder and only moved into place when
//! complete, so an unfinished download is never read.
//!
//! Older versions saved chapters as `<data dir>/downloads/<source>/<hash of
//! key>` with the pages as the site sent them; those are still found and
//! read (`ManifestPage::plain` is false for them).
//!
//! Downloads run one chapter at a time on a background thread, a few pages
//! in parallel, independent of the page cache (whose size limit never
//! removes a download).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::cache;
use crate::sources;

/// How new downloads are saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    /// A folder of page images.
    #[default]
    Folder,
    /// A `.cbz` file (a ZIP of the pages), which most comic readers open.
    Cbz,
}

const MANIFEST: &str = "chapter.json";
/// Pages fetched at once within a chapter.
const PARALLEL: usize = 3;
const ATTEMPTS: u32 = 3;

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    /// The chapter's library path (`vertika://…`).
    pub path: String,
    pub pages: Vec<ManifestPage>,
}

#[derive(Serialize, Deserialize)]
pub struct ManifestPage {
    pub file: String,
    pub url: String,
    pub width: u32,
    pub height: u32,
    /// Saved as shown (unscrambled already); older downloads kept the
    /// site's bytes and are put back together when read.
    #[serde(default)]
    pub plain: bool,
}

struct Config {
    folder: Option<PathBuf>,
    format: Format,
}

static CONFIG: Mutex<Config> = Mutex::new(Config { folder: None, format: Format::Folder });

/// Where each downloaded chapter is: its library path → its folder or `.cbz`.
static INDEX: std::sync::LazyLock<Mutex<HashMap<String, PathBuf>>> = std::sync::LazyLock::new(Mutex::default);

/// The hidden folder (under the download folder) chapters are built in.
const PARTIAL: &str = ".vertika-partial";

/// Where downloads go when no folder is chosen.
pub fn default_root() -> PathBuf {
    crate::library::data_dir().join("downloads")
}

/// The download folder new chapters go to.
pub fn root() -> PathBuf {
    CONFIG.lock().unwrap().folder.clone().unwrap_or_else(default_root)
}

/// The file listing every download folder chosen so far.
fn folders_file() -> PathBuf {
    crate::library::data_dir().join("download-folders.json")
}

/// Every download folder chosen so far: chapters downloaded to one stay
/// there, and are still found after the folder is changed.
fn chosen_folders() -> Vec<PathBuf> {
    fs::read(folders_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn remember_folder(folder: &Path) {
    let mut all = chosen_folders();
    if !all.iter().any(|f| f == folder) {
        all.push(folder.to_owned());
        if let Ok(json) = serde_json::to_vec_pretty(&all) {
            let _ = fs::write(folders_file(), json);
        }
    }
}

/// The folders downloads are looked for in: the chosen one, the default and
/// every one chosen before.
fn roots() -> Vec<PathBuf> {
    let mut out = vec![root(), default_root()];
    for f in chosen_folders() {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out.dedup();
    out
}

/// Where a downloaded chapter is.
pub enum Stored {
    Folder(PathBuf),
    Cbz(PathBuf),
}

/// A downloaded chapter's manifest, if it is fully downloaded.
pub fn manifest(path: &str) -> Option<(Stored, Manifest)> {
    let norm = path.replace('\\', "/");
    let loc = INDEX.lock().unwrap().get(&norm)?.clone();
    let (stored, m): (Stored, Manifest) = if is_cbz(&loc) {
        let m = serde_json::from_slice(&read_zip_entry(&loc, MANIFEST)?).ok()?;
        (Stored::Cbz(loc), m)
    } else {
        let m = serde_json::from_slice(&fs::read(loc.join(MANIFEST)).ok()?).ok()?;
        (Stored::Folder(loc), m)
    };
    let safe_pages = m.pages.iter().all(|p| {
        let mut comps = Path::new(&p.file).components();
        matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
    });
    (safe_pages && m.path == norm).then_some((stored, m))
}

fn is_cbz(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
}

fn read_zip_entry(zip: &Path, name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(fs::File::open(zip).ok()?)).ok()?;
    let mut entry = archive.by_name(name).ok()?;
    let mut out = Vec::new();
    entry.read_to_end(&mut out).ok()?;
    Some(out)
}

/// Deletes a downloaded chapter's folder or file, and the series and
/// source folders above it once they're empty.
fn delete(loc: &Path) {
    if is_cbz(loc) {
        let _ = fs::remove_file(loc);
    } else {
        // The manifest first, so a folder that can't be removed whole isn't
        // found as a download again.
        let _ = fs::remove_file(loc.join(MANIFEST));
        let _ = fs::remove_dir_all(loc);
    }
    let roots = roots();
    let mut dir = loc.parent();
    for _ in 0..2 {
        match dir {
            Some(d) if !roots.iter().any(|r| r == d) => {
                if fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
            _ => break,
        }
    }
}

#[derive(Deserialize)]
struct ManifestPathOnly {
    path: String,
}

/// Every downloaded chapter under the download folders: library path and
/// where it is.
fn scan() -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                match fs::read(p.join(MANIFEST)) {
                    Ok(bytes) => {
                        if let Ok(m) = serde_json::from_slice::<ManifestPathOnly>(&bytes) {
                            out.push((m.path, p));
                        }
                    }
                    Err(_) if depth > 0 => walk(&p, depth - 1, out),
                    Err(_) => {}
                }
            } else if is_cbz(&p)
                && let Some(bytes) = read_zip_entry(&p, MANIFEST)
                && let Ok(m) = serde_json::from_slice::<ManifestPathOnly>(&bytes)
            {
                out.push((m.path, p));
            }
        }
    }
    let mut out = Vec::new();
    for root in roots() {
        // <source>/<series>/<chapter>, or <source>/<hash> from before.
        walk(&root, 3, &mut out);
    }
    out
}

/// Takes in what a scan found.
fn record_found(state: &(Mutex<State>, Condvar), found: Vec<(String, PathBuf)>) {
    let mut index = INDEX.lock().unwrap();
    let mut s = state.0.lock().unwrap();
    let s = &mut *s;
    s.version += 1;
    s.done_version += 1;
    for (path, loc) in found {
        index.entry(path.clone()).or_insert(loc);
        s.done.insert(path);
    }
    s.queue.retain(|p| !s.done.contains(p));
    s.queued.retain(|p| !s.done.contains(p));
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    None,
    Queued,
    /// Pages done, of how many (0 while the page list loads).
    Active(usize, usize),
    Done,
    Failed(String),
}

#[derive(Default)]
struct State {
    queue: VecDeque<String>,
    queued: HashSet<String>,
    active: Option<(String, usize, usize)>,
    /// Set to stop the active download.
    cancel: bool,
    done: HashSet<String>,
    failed: HashMap<String, String>,
    /// No new chapter starts while set (the running one finishes).
    paused: bool,
    /// Bumped on every change, so a `Snapshot` is only rebuilt when needed.
    version: u64,
    /// Bumped when `done` changes (what's downloaded, not progress).
    done_version: u64,
}

/// Everything the downloads screen shows.
#[derive(Default)]
pub struct Snapshot {
    /// The chapter downloading now, pages done and total.
    pub active: Option<(String, usize, usize)>,
    pub queue: Vec<String>,
    /// Failed chapters and why.
    pub failed: Vec<(String, String)>,
    pub done: Vec<String>,
}

/// The last `snapshot` and the state version it was made at.
type CachedSnapshot = Arc<Mutex<Option<(u64, Arc<Snapshot>)>>>;

/// A handle to the download queue (clones share it).
#[derive(Clone)]
pub struct Downloads {
    state: Arc<(Mutex<State>, Condvar)>,
    snapshot: CachedSnapshot,
}

impl Downloads {
    pub fn start(ctx: &egui::Context) -> Self {
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        {
            // Listing what's downloaded reads every manifest: off the UI thread.
            let state = state.clone();
            let ctx = ctx.clone();
            let _ = thread::Builder::new().name("downloads".into()).spawn(move || {
                crate::net::background_thread();
                record_found(&state, scan());
                ctx.request_repaint();
                worker(&state, &ctx);
            });
        }
        Self { state, snapshot: Arc::default() }
    }

    /// Follows the settings: where new downloads go and how they're saved.
    /// A new folder is searched for chapters already in it.
    pub fn configure(&self, folder: Option<PathBuf>, format: Format, ctx: &egui::Context) {
        let moved = {
            let mut c = CONFIG.lock().unwrap();
            c.format = format;
            let moved = c.folder != folder;
            c.folder = folder.clone();
            moved
        };
        if moved {
            if let Some(f) = &folder {
                remember_folder(f);
            }
            let state = self.state.clone();
            let ctx = ctx.clone();
            let _ = thread::Builder::new().name("downloads scan".into()).spawn(move || {
                record_found(&state, scan());
                ctx.request_repaint();
            });
        }
    }

    pub fn status(&self, path: &str) -> Status {
        status_in(&self.state.0.lock().unwrap(), path)
    }

    /// `status` of many chapters under one lock (a series' whole list,
    /// every frame).
    pub fn statuses<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Vec<Status> {
        let s = self.state.0.lock().unwrap();
        paths.into_iter().map(|p| status_in(&s, p)).collect()
    }

    /// Queues chapters (in the order given) that aren't downloaded or queued.
    pub fn enqueue(&self, paths: impl IntoIterator<Item = String>) {
        let mut s = self.state.0.lock().unwrap();
        s.version += 1;
        for p in paths {
            let p = p.replace('\\', "/");
            let active = !s.cancel && s.active.as_ref().is_some_and(|a| a.0 == p);
            if !s.done.contains(&p) && !active && s.queued.insert(p.clone()) {
                s.failed.remove(&p);
                s.queue.push_back(p);
            }
        }
        self.state.1.notify_all();
    }

    /// Cancels queued or running downloads and deletes finished ones.
    pub fn remove(&self, paths: &[String]) {
        let mut dirs_to_delete = Vec::new();
        {
            let mut s = self.state.0.lock().unwrap();
            s.version += 1;
            for p in paths {
                let norm = p.replace('\\', "/");
                if s.queued.remove(&norm) || s.queued.remove(p) {
                    s.queue.retain(|q| q != p && q != &norm);
                }
                s.failed.remove(p);
                s.failed.remove(&norm);
                if s.active.as_ref().is_some_and(|a| a.0 == *p || a.0 == norm) {
                    s.cancel = true;
                }
                if s.done.remove(p) || s.done.remove(&norm) {
                    s.done_version += 1;
                    if let Some(loc) = INDEX.lock().unwrap().remove(&norm) {
                        dirs_to_delete.push(loc);
                    }
                }
            }
            self.state.1.notify_all();
        }
        if !dirs_to_delete.is_empty() {
            let _ = thread::Builder::new().name("delete downloads".into()).spawn(move || {
                for loc in dirs_to_delete {
                    delete(&loc);
                }
            });
        }
    }

    /// Stops everything queued or running (finished downloads stay).
    pub fn cancel_all(&self) {
        let mut s = self.state.0.lock().unwrap();
        s.version += 1;
        s.queue.clear();
        s.queued.clear();
        if s.active.is_some() {
            s.cancel = true;
        }
        self.state.1.notify_all();
    }

    /// The state for the downloads screens; rebuilt only after a change
    /// (it was copied every frame those screens were open).
    pub fn snapshot(&self) -> Arc<Snapshot> {
        let s = self.state.0.lock().unwrap();
        let mut cached = self.snapshot.lock().unwrap();
        if let Some((v, snap)) = &*cached
            && *v == s.version
        {
            return snap.clone();
        }
        let mut failed: Vec<(String, String)> = s.failed.iter().map(|(p, e)| (p.clone(), e.clone())).collect();
        failed.sort();
        let mut done: Vec<String> = s.done.iter().cloned().collect();
        done.sort();
        let snap = Arc::new(Snapshot {
            active: s.active.clone(),
            queue: s.queue.iter().cloned().collect(),
            failed,
            done,
        });
        *cached = Some((s.version, snap.clone()));
        snap
    }

    /// Changes whenever the set of downloaded chapters does.
    pub fn done_version(&self) -> u64 {
        self.state.0.lock().unwrap().done_version
    }

    /// Holds the queue (the chapter downloading now still finishes), or
    /// lets it go on.
    pub fn set_paused(&self, paused: bool) {
        let mut s = self.state.0.lock().unwrap();
        s.paused = paused;
        s.version += 1;
        self.state.1.notify_all();
    }

    pub fn paused(&self) -> bool {
        self.state.0.lock().unwrap().paused
    }

    /// Chapters waiting or downloading, and the running one's progress.
    pub fn pending(&self) -> (usize, Option<(usize, usize)>) {
        let s = self.state.0.lock().unwrap();
        let active = s.active.as_ref().map(|a| (a.1, a.2));
        (s.queue.len() + usize::from(active.is_some()), active)
    }
}

/// What's happening with a chapter's download, from a locked state.
fn status_in(s: &State, path: &str) -> Status {
    let norm;
    let path = if path.contains('\\') {
        norm = path.replace('\\', "/");
        norm.as_str()
    } else {
        path
    };
    if s.done.contains(path) {
        Status::Done
    } else if let Some((p, done, total)) = &s.active
        && p == path
        && !s.cancel
    {
        Status::Active(*done, *total)
    } else if s.queued.contains(path) {
        Status::Queued
    } else if let Some(e) = s.failed.get(path) {
        Status::Failed(e.clone())
    } else {
        Status::None
    }
}

fn worker(state: &(Mutex<State>, Condvar), ctx: &egui::Context) {
    loop {
        let path = {
            let mut s = state.0.lock().unwrap();
            loop {
                if !s.paused
                    && let Some(p) = s.queue.pop_front()
                {
                    s.queued.remove(&p);
                    s.version += 1;
                    if s.done.contains(&p) {
                        continue;
                    }
                    s.active = Some((p.clone(), 0, 0));
                    s.cancel = false;
                    break p;
                }
                s = state.1.wait(s).unwrap();
            }
        };
        ctx.request_repaint();
        let result = download(&path, state, ctx);
        let mut s = state.0.lock().unwrap();
        let cancelled = s.cancel;
        s.version += 1;
        s.active = None;
        s.cancel = false;
        let orphan = match result {
            Ok(loc) if !cancelled => {
                s.done_version += 1;
                INDEX.lock().unwrap().insert(path.clone(), loc);
                s.done.insert(path);
                None
            }
            Ok(loc) => Some(loc),
            Err(_) if cancelled => None,
            Err(e) => {
                s.failed.insert(path, e);
                None
            }
        };
        drop(s);
        if let Some(loc) = orphan {
            delete(&loc);
        }
        ctx.request_repaint();
    }
}

fn extension(bytes: &[u8]) -> &'static str {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Jpeg) => "jpg",
        Ok(image::ImageFormat::Gif) => "gif",
        Ok(image::ImageFormat::Bmp) => "bmp",
        _ if crate::codecs::is_avif(bytes) => "avif",
        _ if crate::codecs::is_jxl(bytes) => "jxl",
        _ => "webp",
    }
}

/// Downloads a chapter into place; returns where it went.
fn download(path: &str, state: &(Mutex<State>, Condvar), ctx: &egui::Context) -> Result<PathBuf, String> {
    let cancelled = || state.0.lock().unwrap().cancel;
    let (source, key) = sources::parse_path(path).ok_or("unknown source")?;
    let (root, format) = {
        let c = CONFIG.lock().unwrap();
        (c.folder.clone().unwrap_or_else(default_root), c.format)
    };
    let dir = root.join(PARTIAL).join(cache::hash(path));
    let refs = source.pages(&key).map_err(|e| e.to_string())?;
    crate::health::resolve(source.name());
    if cancelled() {
        return Err("cancelled".into());
    }
    if refs.is_empty() {
        return Err("the chapter has no pages".into());
    }
    let total = refs.len();
    {
        let mut s = state.0.lock().unwrap();
        s.version += 1;
        if let Some(a) = s.active.as_mut() {
            a.2 = total;
        }
    }
    // A fresh folder: an earlier, unfinished attempt is started over.
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let pages: Mutex<Vec<Option<ManifestPage>>> = Mutex::new((0..total).map(|_| None).collect());
    let error: Mutex<Option<String>> = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..PARALLEL.min(total) {
            scope.spawn(|| {
                crate::net::background_thread();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= total || error.lock().unwrap().is_some() || cancelled() {
                        return;
                    }
                    let url = &refs[i].url;
                    let mut fetched = None;
                    for attempt in 0..ATTEMPTS {
                        if attempt > 0 {
                            let delay = Duration::from_secs(2 << attempt);
                            let deadline = std::time::Instant::now() + delay;
                            let mut s = state.0.lock().unwrap();
                            while !s.cancel && error.lock().unwrap().is_none() {
                                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                                    break;
                                };
                                let (guard, res) = state.1.wait_timeout(s, rem.min(Duration::from_millis(250))).unwrap();
                                s = guard;
                                if res.timed_out() && std::time::Instant::now() >= deadline {
                                    break;
                                }
                            }
                        }
                        if cancelled() || error.lock().unwrap().is_some() {
                            return;
                        }
                        match cache::get(url).map(Ok).unwrap_or_else(|| source.image(url, None)) {
                            Ok(b) => {
                                fetched = Some(Ok(b));
                                break;
                            }
                            Err(e) => fetched = Some(Err(e.to_string())),
                        }
                    }
                    let bytes = match fetched {
                        Some(Ok(b)) => b,
                        Some(Err(e)) => {
                            *error.lock().unwrap() = Some(format!("page {}: {e}", i + 1));
                            state.1.notify_all();
                            return;
                        }
                        None => return,
                    };
                    // A scrambled page is saved put back together (as PNG), so
                    // it reads right anywhere.
                    let bytes = if source.is_scrambled(url) {
                        match unscrambled(&*source, url, &bytes) {
                            Ok(b) => b,
                            Err(e) => {
                                *error.lock().unwrap() = Some(format!("page {}: {e}", i + 1));
                                state.1.notify_all();
                                return;
                            }
                        }
                    } else {
                        bytes
                    };
                    let Ok(size) = imagesize::blob_size(&bytes) else {
                        *error.lock().unwrap() = Some(format!("page {} is not an image", i + 1));
                        state.1.notify_all();
                        return;
                    };
                    let file = format!("{:04}.{}", i + 1, extension(&bytes));
                    if let Err(e) = fs::write(dir.join(&file), &bytes) {
                        *error.lock().unwrap() = Some(format!("saving page {}: {e}", i + 1));
                        state.1.notify_all();
                        return;
                    }
                    pages.lock().unwrap()[i] = Some(ManifestPage {
                        file,
                        url: url.clone(),
                        width: size.width as u32,
                        height: size.height as u32,
                        plain: true,
                    });
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    {
                        let mut s = state.0.lock().unwrap();
                        s.version += 1;
                        if let Some(a) = s.active.as_mut() {
                            a.1 = n;
                        }
                    }
                    ctx.request_repaint();
                }
            });
        }
    });
    let failed = error.into_inner().unwrap();
    if failed.is_some() || cancelled() {
        let _ = fs::remove_dir_all(&dir);
        return Err(failed.unwrap_or_else(|| "cancelled".into()));
    }
    let pages: Vec<ManifestPage> = pages.into_inner().unwrap().into_iter().collect::<Option<_>>().ok_or("a page is missing")?;
    let manifest = Manifest { path: path.replace('\\', "/"), pages };
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    let result = place(path, &*source, &key, &root, format, &dir, &manifest, &json);
    let _ = fs::remove_dir_all(&dir);
    result
}

/// A scrambled page put back together, as PNG.
fn unscrambled(source: &dyn sources::Source, url: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = crate::codecs::load(bytes)?.to_rgba8();
    let img = source.unscramble(url, img);
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Moves a finished chapter from `partial` to its place under `root`, as a
/// folder or a `.cbz`; returns where it went.
#[allow(clippy::too_many_arguments)]
fn place(
    path: &str,
    source: &dyn sources::Source,
    key: &str,
    root: &Path,
    format: Format,
    partial: &Path,
    manifest: &Manifest,
    json: &[u8],
) -> Result<PathBuf, String> {
    let (series, chapter) = labels(path).unwrap_or_else(|| ("Unknown series".to_owned(), key.rsplit('/').next().unwrap_or(key).to_owned()));
    let base = root.join(file_name(source.name())).join(file_name(&series));
    fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    let target = free_target(&base, &file_name(&chapter), format, path);
    match format {
        Format::Folder => {
            fs::write(partial.join(MANIFEST), json).map_err(|e| e.to_string())?;
            if target.exists() {
                delete(&target);
            }
            fs::rename(partial, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        Format::Cbz => {
            let tmp = target.with_extension("cbz.part");
            let info = comic_info(path, &series, &chapter, manifest.pages.len());
            if let Err(e) = write_cbz(&tmp, partial, manifest, json, &info) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
            fs::rename(&tmp, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
    }
    Ok(target)
}

/// The series and chapter titles for a library path, from the library.
fn labels(path: &str) -> Option<(String, String)> {
    let conn = crate::db::open(&crate::library::data_dir().join("library.db")).ok()?;
    let (_, series, chapter) = crate::db::chapter_labels(&conn, &[path.to_owned()]).ok()?.into_iter().next()?;
    (!chapter.trim().is_empty()).then(|| (if series.trim().is_empty() { "Unknown series".to_owned() } else { series }, chapter))
}

/// A name that is safe as a Windows file or folder name.
fn file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { ' ' } else { c })
        .collect();
    let mut out = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > 100 {
        out = out.chars().take(100).collect();
    }
    let out = out.trim_end_matches(['.', ' ']).to_owned();
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    match () {
        _ if out.is_empty() => "_".to_owned(),
        _ if reserved => format!("{out}_"),
        _ => out,
    }
}

/// `base/<name>` (or `<name>.cbz`), or `<name> (2)` and so on when that is
/// taken by something else (another group's chapter of the same name).
fn free_target(base: &Path, name: &str, format: Format, path: &str) -> PathBuf {
    let ours = INDEX.lock().unwrap().get(&path.replace('\\', "/")).cloned();
    for n in 1.. {
        let stem = if n == 1 { name.to_owned() } else { format!("{name} ({n})") };
        let candidate = match format {
            Format::Folder => base.join(&stem),
            Format::Cbz => base.join(format!("{stem}.cbz")),
        };
        if !candidate.exists() || ours.as_ref() == Some(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `ComicInfo.xml`, the metadata comic readers look for in a `.cbz`.
fn comic_info(path: &str, series: &str, chapter: &str, pages: usize) -> String {
    let mut fields = vec![("Series", series.to_owned()), ("Title", chapter.to_owned())];
    if let Some(n) = crate::library::chapter_number(chapter) {
        fields.push(("Number", n));
    }
    if let Some(url) = sources::web_url(path) {
        fields.push(("Web", url));
    }
    fields.push(("PageCount", pages.to_string()));
    fields.push(("Notes", "Downloaded with Vertika".to_owned()));
    let body: String = fields.iter().map(|(k, v)| format!("  <{k}>{}</{k}>\n", xml_escape(v))).collect();
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">\n{body}</ComicInfo>\n")
}

/// Writes the pages (stored: they're compressed already), `ComicInfo.xml`
/// and the manifest into a `.cbz` at `to`.
fn write_cbz(to: &Path, partial: &Path, manifest: &Manifest, json: &[u8], info: &str) -> Result<(), String> {
    use std::io::Write;
    let file = fs::File::create(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let err = |e: &dyn std::fmt::Display| e.to_string();
    for p in &manifest.pages {
        let bytes = fs::read(partial.join(&p.file)).map_err(|e| err(&e))?;
        zip.start_file(p.file.as_str(), opts).map_err(|e| err(&e))?;
        zip.write_all(&bytes).map_err(|e| err(&e))?;
    }
    zip.start_file("ComicInfo.xml", opts).map_err(|e| err(&e))?;
    zip.write_all(info.as_bytes()).map_err(|e| err(&e))?;
    zip.start_file(MANIFEST, opts).map_err(|e| err(&e))?;
    zip.write_all(json).map_err(|e| err(&e))?;
    let mut inner = zip.finish().map_err(|e| err(&e))?;
    inner.flush().map_err(|e| err(&e))?;
    inner.into_inner().map_err(|e| e.to_string())?.sync_all().map_err(|e| err(&e))
}

/// Opens a downloaded chapter's files (in order) for reading.
pub fn files(dir: &Path, m: &Manifest) -> Vec<PathBuf> {
    m.pages.iter().map(|p| dir.join(&p.file)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe_on_windows() {
        assert_eq!(file_name("Chapter 12: The End?"), "Chapter 12 The End");
        assert_eq!(file_name("a/b\\c"), "a b c");
        assert_eq!(file_name("  ..  "), "_");
        assert_eq!(file_name("Vol. 3..."), "Vol. 3");
        assert_eq!(file_name("CON"), "CON_");
        assert_eq!(file_name("com1.txt"), "com1.txt_");
        assert_eq!(file_name("Comics"), "Comics");
        assert_eq!(file_name(&"x".repeat(300)).len(), 100);
    }

    #[test]
    fn cbz_holds_pages_comic_info_and_manifest() {
        let dir = std::env::temp_dir().join(format!("vertika-cbz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 3).write_to(&mut png, image::ImageFormat::Png).unwrap();
        fs::write(dir.join("0001.png"), png.get_ref()).unwrap();
        let m = Manifest {
            path: "vertika://flame/series/x/1".into(),
            pages: vec![ManifestPage { file: "0001.png".into(), url: "u".into(), width: 2, height: 3, plain: true }],
        };
        let json = serde_json::to_vec(&m).unwrap();
        let info = comic_info(&m.path, "A & B", "Chapter 1 <Start>", 1);
        assert!(info.contains("<Series>A &amp; B</Series>"));
        assert!(info.contains("<Title>Chapter 1 &lt;Start&gt;</Title>"));
        assert!(info.contains("<Number>1</Number>"));
        let cbz = dir.join("Chapter 1.cbz");
        write_cbz(&cbz, &dir, &m, &json, &info).unwrap();
        let back: Manifest = serde_json::from_slice(&read_zip_entry(&cbz, MANIFEST).unwrap()).unwrap();
        assert_eq!(back.path, m.path);
        assert!(back.pages[0].plain);
        assert!(read_zip_entry(&cbz, "ComicInfo.xml").is_some());
        assert_eq!(read_zip_entry(&cbz, "0001.png").unwrap(), png.into_inner());
        // A name that is taken by something else gets a number.
        assert_eq!(free_target(&dir, "Chapter 1", Format::Cbz, "vertika://flame/series/x/2"), dir.join("Chapter 1 (2).cbz"));
        assert_eq!(free_target(&dir, "Chapter 9", Format::Folder, "vertika://flame/series/x/2"), dir.join("Chapter 9"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_manifests_are_not_plain() {
        let m: Manifest = serde_json::from_str(r#"{"path":"p","pages":[{"file":"0001.jpg","url":"u","width":1,"height":1}]}"#).unwrap();
        assert!(!m.pages[0].plain);
    }
}
