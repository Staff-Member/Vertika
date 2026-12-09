//! Updates for Vertika itself, from the GitHub releases of its public
//! repository (no account or token needed).
//!
//! Updating downloads the new installer and runs it silently
//! (`/S /AUTOUPDATE`), and Vertika quits; the installer replaces the program
//! and starts it again. A portable copy gets the new zip in Downloads instead.
//!
//! With automatic installs on, the daily check downloads a new version by
//! itself and keeps it waiting ("staged"): it installs when Vertika quits
//! (without starting again), or else first thing at the next start, never
//! while it's open.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use ureq::Agent;
use ureq::config::RedirectAuthHeaders;

pub const REPO: &str = "Staff-Member/Vertika";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    /// The API address that serves the file.
    pub url: String,
    pub size: u64,
    /// The SHA-256 GitHub reports for the file (lowercase hex). A download
    /// that doesn't match it is never kept or run.
    pub sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub setup: Option<Asset>,
    pub portable: Option<Asset>,
}

#[derive(Clone, Debug, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    /// Bytes downloaded, of how many.
    Downloading(u64, u64),
    /// The downloaded installer (or zip, for a portable copy).
    Ready(PathBuf),
    /// Downloaded by itself: installs when Vertika quits (the version).
    Staged(String),
    Failed(String),
}

/// Checks for and downloads new versions in the background.
#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    ctx: egui::Context,
    /// Download and install new versions without asking (the setting).
    pub auto_install: Arc<AtomicBool>,
    /// The download going on is an automatic one (shown nowhere).
    staging: Arc<AtomicBool>,
    /// The "ready, installs when you quit" card was put away.
    pub notice_hidden: Arc<AtomicBool>,
}

fn api_base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("VERTIKA_UPDATE_API") {
        return v;
    }
    "https://api.github.com".into()
}

fn safe_filename(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut comps = std::path::Path::new(name).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

/// Whether version `a` is newer than `b` ("0.10.1" > "0.9.3"; a leading
/// "v" and anything after a "-" are ignored).
pub fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v').split('-').next().unwrap_or("").split('.').map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(a), parts(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Whether this copy is portable (keeps its data next to the exe).
pub fn portable() -> bool {
    crate::library::portable_dir().is_some()
}

fn agent() -> Agent {
    Agent::config_builder()
        .user_agent(format!("Vertika/{VERSION}"))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(600)))
        .http_status_as_error(false)
        // Nothing that authenticates ever follows a download's redirect.
        .redirect_auth_headers(RedirectAuthHeaders::Never)
        .build()
        .into()
}

/// The latest release, from the GitHub API.
fn latest() -> Result<Release, String> {
    let api = api_base();
    let url = format!("{api}/repos/{REPO}/releases/latest");
    let mut resp = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| format!("can't reach GitHub: {e}"))?;
    match resp.status().as_u16() {
        200 => {}
        403 | 429 => return Err("GitHub is limiting checks for now: try again in an hour".into()),
        404 => return Err("no release found on GitHub".into()),
        s => return Err(format!("GitHub answered HTTP {s}")),
    }
    let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    parse_release(&text).ok_or_else(|| "GitHub's answer wasn't understood".into())
}

pub fn parse_release(json: &str) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let asset = |suffix: &str| {
        v["assets"].as_array()?.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            (safe_filename(name) && name.ends_with(suffix)).then(|| Asset {
                name: name.to_owned(),
                url: a["url"].as_str().unwrap_or_default().to_owned(),
                size: a["size"].as_u64().unwrap_or(0),
                sha256: a["digest"]
                    .as_str()
                    .and_then(|d| d.strip_prefix("sha256:"))
                    .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_ascii_lowercase),
            })
        })
    };
    Some(Release {
        version: v["tag_name"].as_str()?.trim_start_matches('v').to_owned(),
        page: v["html_url"].as_str().unwrap_or_default().to_owned(),
        setup: asset("-setup.exe"),
        portable: asset("-portable.zip"),
    })
}

impl Updater {
    pub fn new(ctx: &egui::Context) -> Self {
        // An update staged in an earlier run is still waiting.
        // Only the note is read here; the installer's checksum is verified
        // right before it runs.
        let state = staged_note().map_or(State::Idle, |(version, _, _)| State::Staged(version));
        // The token earlier versions kept, for when the repository was
        // private, isn't used any more.
        let _ = std::fs::remove_file(crate::library::data_dir().join("github-token"));
        Self {
            state: Arc::new(Mutex::new(state)),
            ctx: ctx.clone(),
            auto_install: Arc::new(AtomicBool::new(false)),
            staging: Arc::default(),
            notice_hidden: Arc::default(),
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap() = s;
        self.ctx.request_repaint();
    }

    /// Looks for a newer release in the background.
    pub fn check(&self) {
        let previous = self.state();
        if matches!(previous, State::Checking | State::Downloading(..) | State::Ready(_)) {
            return;
        }
        self.set(State::Checking);
        let this = self.clone();
        std::thread::spawn(move || this.run_check(previous, false));
    }

    /// Checks GitHub and sets the outcome. A staged update stays staged
    /// unless something newer than it is out; `quiet` (the daily check)
    /// keeps a failure to itself.
    fn run_check(&self, previous: State, quiet: bool) {
        let staged = match &previous {
            State::Staged(v) => Some(v.clone()),
            _ => None,
        };
        let restore = || match &staged {
            Some(v) => State::Staged(v.clone()),
            None if quiet => match &previous {
                State::Checking | State::Failed(_) => State::Idle,
                other => other.clone(),
            },
            None => State::Idle,
        };
        self.set(match latest() {
            Ok(r) if newer(&r.version, VERSION) => match &staged {
                Some(v) if !newer(&r.version, v) => State::Staged(v.clone()),
                _ => State::Available(r),
            },
            Ok(_) => staged.map_or(State::UpToDate, State::Staged),
            Err(_) if quiet || staged.is_some() => restore(),
            Err(e) => State::Failed(e),
        });
    }

    /// Checks once a day while `enabled` (the first time shortly after
    /// start, so it doesn't compete with starting up), quietly: nothing
    /// shows unless there is an update.
    pub fn watch(&self, enabled: Arc<AtomicBool>) {
        let this = self.clone();
        std::thread::Builder::new()
            .name("app updates".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(30));
                // Wakes every minute so turning the setting on takes effect
                // without waiting out a whole day.
                let mut last_check: Option<std::time::Instant> = None;
                loop {
                    let due = last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(24 * 3600));
                    let previous = this.state();
                    let idle = matches!(previous, State::Idle | State::UpToDate | State::Failed(_));
                    if due && enabled.load(Ordering::Relaxed) && idle {
                        last_check = Some(std::time::Instant::now());
                        this.set(State::Checking);
                        this.run_check(previous, true);
                        if let State::Available(r) = this.state()
                            && this.auto_install.load(Ordering::Relaxed)
                            && !portable()
                        {
                            this.fetch_and(&r, true);
                        }
                    }
                    std::thread::sleep(Duration::from_secs(60));
                }
            })
            .ok();
    }

    /// Downloads the release's installer (or zip, for a portable copy).
    pub fn download(&self, release: &Release) {
        self.fetch_and(release, false);
    }

    /// Downloads the release; `stage` keeps the installer for when Vertika
    /// quits instead of installing it now.
    fn fetch_and(&self, release: &Release, stage: bool) {
        let asset = if portable() { release.portable.clone() } else { release.setup.clone() };
        let Some(asset) = asset else {
            self.set(State::Failed("this release has no file for this kind of install".into()));
            return;
        };
        {
            let mut guard = self.state.lock().unwrap();
            if matches!(*guard, State::Downloading(..)) {
                return;
            }
            self.staging.store(stage, Ordering::Relaxed);
            *guard = State::Downloading(0, asset.size);
        }
        if !stage {
            self.ctx.request_repaint();
        }
        let this = self.clone();
        let version = release.version.clone();
        std::thread::spawn(move || {
            let mut last_paint = std::time::Instant::now();
            let result = fetch(&asset, |done| {
                *this.state.lock().unwrap() = State::Downloading(done, asset.size);
                if !stage && last_paint.elapsed() >= Duration::from_millis(100) {
                    last_paint = std::time::Instant::now();
                    this.ctx.request_repaint();
                }
            });
            this.staging.store(false, Ordering::Relaxed);
            this.set(match result {
                Ok((path, sha)) if stage => match save_staged(&version, &path, &sha) {
                    Ok(()) => State::Staged(version),
                    Err(e) => State::Failed(format!("couldn't keep the update for later: {e}")),
                },
                Ok((path, _)) => State::Ready(path),
                Err(e) if stage => {
                    crate::app::trace(format_args!("automatic update download failed: {e}"));
                    State::Idle
                }
                Err(e) => State::Failed(format!("download failed: {e}")),
            });
        });
    }

    /// Whether the download going on is an automatic one.
    pub fn staging(&self) -> bool {
        self.staging.load(Ordering::Relaxed)
    }

    /// Installs the staged update now (Restart now): it's handed over as a
    /// ready one, which the app installs and quits for.
    pub fn install_staged_now(&self) {
        if let Some((_, path)) = staged() {
            self.set(State::Ready(path));
        }
    }

    /// Back to idle (after a failure was shown, or "Later").
    pub fn reset(&self) {
        self.set(State::Idle);
    }
}

fn updates_dir() -> PathBuf {
    let dir = crate::library::data_dir().join("updates");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Where a downloaded update goes: Downloads for a portable zip (it is
/// unpacked by hand), else Vertika's private `updates/` folder.
fn target(name: &str) -> Result<PathBuf, String> {
    if !safe_filename(name) {
        return Err("invalid update filename".into());
    }
    let downloads = std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")).filter(|d| d.is_dir());
    Ok(match downloads {
        Some(d) if name.ends_with(".zip") => d.join(name),
        _ => updates_dir().join(name),
    })
}

/// SHA-256 of a file, lowercase hex.
fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex(ctx.finish().as_ref()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Downloads `asset`, checked against GitHub's SHA-256; returns where it
/// went and its checksum.
fn fetch(asset: &Asset, mut progress: impl FnMut(u64)) -> Result<(PathBuf, String), String> {
    use std::io::{Read, Write};
    let Some(expected_sha) = asset.sha256.clone() else {
        return Err("GitHub gave no checksum for the file, so it can't be verified".into());
    };
    let expected_prefix = format!("{}/", api_base().trim_end_matches('/'));
    if !asset.url.starts_with(&expected_prefix) {
        return Err("the release points somewhere other than GitHub".into());
    }
    let path = target(&asset.name)?;
    let mut resp = agent()
        .get(&asset.url)
        .header("Accept", "application/octet-stream")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let part = path.with_extension(format!("part.{}", std::process::id()));
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let write_res = (|| -> Result<u64, String> {
        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut reader = resp.body_mut().with_config().limit(512 * 1024 * 1024).reader();
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            digest.update(&buf[..n]);
            done += n as u64;
            progress(done);
        }
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(done)
    })();
    let done = match write_res {
        Ok(done) => done,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    if asset.size > 0 && done != asset.size {
        let _ = std::fs::remove_file(&part);
        return Err(format!("got {done} of {} bytes", asset.size));
    }
    let got_sha = hex(digest.finish().as_ref());
    if got_sha != expected_sha {
        let _ = std::fs::remove_file(&part);
        return Err("the download doesn't match GitHub's checksum".into());
    }
    if let Err(e) = std::fs::rename(&part, &path) {
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    Ok((path, got_sha))
}

/// Starts the downloaded installer for a silent update (it restarts
/// Vertika when done). The caller quits right after.
pub fn run_installer(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new(path).args(["/S", "/AUTOUPDATE"]).spawn().map(|_| ())
}

/// Where a staged update is noted: its version, then the installer's path.
fn staged_file() -> PathBuf {
    crate::library::data_dir().join("pending-update")
}

/// Forgets the staged update (it's being installed another way).
pub fn forget_staged() {
    let _ = std::fs::remove_file(staged_file());
}

fn save_staged(version: &str, path: &std::path::Path, sha256: &str) -> std::io::Result<()> {
    let dir = crate::library::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let file = staged_file();
    let tmp = file.with_extension("part");
    std::fs::write(&tmp, format!("{version}\n{}\n{sha256}", path.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &file) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Removes leftover installer files from `updates/` other than `keep`.
fn prune_updates_dir(keep: Option<&std::path::Path>) {
    let Ok(rd) = std::fs::read_dir(updates_dir()) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        // Leave in-progress `.part.*` downloads alone unless stale.
        let is_part = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(".part."));
        if is_part {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if !old {
                continue;
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// The staged update as noted (version, installer, checksum), if it's newer
/// than this one and still inside Vertika's private updates directory. The
/// file itself isn't checked: see `staged`.
fn staged_note() -> Option<(String, PathBuf, String)> {
    let text = match std::fs::read_to_string(staged_file()) {
        Ok(t) => t,
        Err(_) => {
            prune_updates_dir(None);
            return None;
        }
    };
    let mut lines = text.lines();
    let (version, path, sha) = (lines.next()?.trim(), lines.next()?.trim(), lines.next().unwrap_or("").trim());
    let path = PathBuf::from(path);
    let in_updates = path.parent().is_some_and(|p| p == updates_dir());
    if newer(version, VERSION) && in_updates && sha.len() == 64 && path.is_file() {
        prune_updates_dir(Some(&path));
        Some((version.to_owned(), path, sha.to_ascii_lowercase()))
    } else {
        let _ = std::fs::remove_file(staged_file());
        prune_updates_dir(None);
        None
    }
}

/// The staged update (version and installer), only if the installer still
/// matches the checksum it was downloaded with. One that doesn't is deleted.
pub fn staged() -> Option<(String, PathBuf)> {
    let (version, path, sha) = staged_note()?;
    match sha256_file(&path) {
        Ok(got) if got == sha => Some((version, path)),
        Ok(_) => {
            let _ = std::fs::remove_file(&path);
            forget_staged();
            None
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            forget_staged();
            None
        }
        // Transient read error (e.g., AV scanner holding the installer):
        // skip for now without deleting the staged update.
        Err(_) => None,
    }
}

/// Vertika is quitting: installs a staged update, without starting Vertika
/// again afterwards.
pub fn install_staged_on_quit() {
    if !cfg!(windows) || portable() {
        return;
    }
    // Once per run: the tray's quit backstop and `on_exit` may both get here.
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some((_, path)) = staged() {
        let _ = std::process::Command::new(path).args(["/S", "/AUTOUPDATE", "/NOSTART"]).spawn();
    }
}

/// Vertika is starting with an update still staged (it never quit, or the
/// install at quit failed): installs it now, and the installer starts the
/// new version. True when Vertika should exit for it. Tried once only: the
/// note is removed first, so a failing installer can't keep Vertika from
/// starting.
pub fn install_staged_at_start() -> bool {
    if !cfg!(windows) || portable() {
        return false;
    }
    let Some((_, path)) = staged() else { return false };
    forget_staged();
    run_installer(&path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("v0.10.0", "0.9.3"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("0.2.0-beta", "0.2.0"));
    }

    #[test]
    fn reads_a_release() {
        let json = r#"{"tag_name":"v0.3.0","html_url":"https://github.com/x/releases/tag/v0.3.0","body":"Notes",
            "assets":[{"name":"Vertika-0.3.0-portable.zip","url":"https://api.github.com/a/1","size":10},
                      {"name":"Vertika-0.3.0-setup.exe","url":"https://api.github.com/a/2","size":20}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.version, "0.3.0");
        assert_eq!(r.setup.unwrap().url, "https://api.github.com/a/2");
        assert_eq!(r.portable.unwrap().size, 10);
    }
}
