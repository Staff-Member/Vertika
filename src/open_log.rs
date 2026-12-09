//! The chapter-open log: for each of the last `KEEP` chapter openings, a
//! timeline of where the time went, kept in open-log.txt in the data folder
//! (newest first).
//!
//! An opening's `Recorder` is current on the thread that opens the chapter
//! and is carried into the threads that help it (size probes, the first
//! page's download, the decode workers through `Chapter::log`, the UI
//! thread through the app), so each of them adds its own lines: network
//! requests with their pacing, waiting for an answer and downloading;
//! cache hits; decodes; uploads; slow UI frames; up to the first screen of
//! pages being drawn.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Openings kept in the log.
const KEEP: usize = 50;

/// Whether openings are written to the log (Settings › Advanced ›
/// Diagnostic logs; off by default).
pub static ENABLED: AtomicBool = AtomicBool::new(false);

/// Lines kept for one opening (a chapter of hundreds of pages could
/// otherwise log every size probe).
const MAX_LINES: usize = 400;

pub struct Recorder {
    started: Instant,
    wall: SystemTime,
    what: String,
    lines: Mutex<Vec<Line>>,
    dropped: std::sync::atomic::AtomicUsize,
    done: AtomicBool,
}

struct Line {
    at: Duration,
    took: Option<Duration>,
    thread: String,
    text: String,
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Recorder>>> = const { RefCell::new(None) };
}

impl Recorder {
    /// Starts recording an opening; `what` heads its entry.
    pub fn start(what: String) -> Arc<Recorder> {
        Arc::new(Recorder {
            started: Instant::now(),
            wall: SystemTime::now(),
            what,
            lines: Mutex::new(Vec::new()),
            dropped: Default::default(),
            done: AtomicBool::new(false),
        })
    }

    /// Still recording (not finished yet).
    pub fn live(&self) -> bool {
        !self.done.load(Ordering::Relaxed)
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Makes this the current recorder of this thread until the guard goes.
    pub fn enter(self: &Arc<Self>) -> Entered {
        let previous = CURRENT.with(|c| c.replace(Some(self.clone())));
        Entered { previous }
    }

    /// A line for something that happened now.
    pub fn note(&self, text: impl Into<String>) {
        self.add(Instant::now(), None, text.into());
    }

    /// A line for a step that began at `from` and has just ended.
    pub fn took(&self, from: Instant, text: impl Into<String>) {
        self.add(from, Some(from.elapsed()), text.into());
    }

    fn add(&self, at: Instant, took: Option<Duration>, text: String) {
        if !self.live() {
            return;
        }
        let mut lines = self.lines.lock().unwrap();
        if lines.len() >= MAX_LINES {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let thread = std::thread::current().name().unwrap_or("helper").to_owned();
        lines.push(Line { at: at.saturating_duration_since(self.started), took, thread, text });
    }

    /// Ends the recording with how it went, and adds it to the log.
    pub fn finish(&self, outcome: &str) {
        if self.done.swap(true, Ordering::Relaxed) {
            return;
        }
        let entry = self.entry(outcome);
        crate::app::trace(format_args!("chapter open: {} · {outcome}, {} ms", self.what, self.elapsed().as_millis()));
        if !ENABLED.load(Ordering::Relaxed) {
            return;
        }
        std::thread::Builder::new()
            .name("open log".into())
            .spawn(move || save(entry))
            .ok();
    }

    /// This opening's entry in the log.
    fn entry(&self, outcome: &str) -> String {
        let mut lines = std::mem::take(&mut *self.lines.lock().unwrap());
        lines.sort_by_key(|l| l.at);
        let mut out = String::new();
        let _ = writeln!(out, "=== {} · {} · {} ms · {outcome}", utc(self.wall), self.what, self.elapsed().as_millis());
        let _ = writeln!(out, "  start ms  took ms  thread        step");
        for l in &lines {
            let took = l.took.map_or_else(|| "·".to_owned(), |d| format!("{:.0}", d.as_secs_f64() * 1000.0));
            let _ = writeln!(out, "{:>10.0} {:>8}  {:<13} {}", l.at.as_secs_f64() * 1000.0, took, l.thread, l.text);
        }
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            let _ = writeln!(out, "  ({dropped} more lines left out)");
        }
        out
    }
}

pub struct Entered {
    previous: Option<Arc<Recorder>>,
}

impl Drop for Entered {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|c| *c.borrow_mut() = previous);
    }
}

/// This thread's recorder, while it's recording.
pub fn current() -> Option<Arc<Recorder>> {
    CURRENT.with(|c| c.borrow().clone()).filter(|r| r.live())
}

/// Whether this thread is recording an opening (to skip building lines
/// nobody keeps).
pub fn active() -> bool {
    CURRENT.with(|c| c.borrow().as_ref().is_some_and(|r| r.live()))
}

/// A line on this thread's recorder, if any.
pub fn note(text: impl FnOnce() -> String) {
    if let Some(r) = current() {
        r.note(text());
    }
}

/// A line for a step from `from` to now on this thread's recorder, if any.
pub fn took(from: Instant, text: impl FnOnce() -> String) {
    if let Some(r) = current() {
        r.took(from, text());
    }
}

pub fn file() -> PathBuf {
    crate::library::data_dir().join("open-log.txt")
}

const HEADER: &str = "Vertika chapter-open log: the last openings, newest first. Times are in ms from the click \
    (start) and how long each step took (took); · marks a moment rather than a step. Threads: main is the \
    window, open is the chapter being opened, decode-N decode pages, probe reads page sizes, first page \
    downloads the page shown first.\n";

/// Puts `entry` at the top of the log file, keeping `KEEP` entries.
fn save(entry: String) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _turn = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file();
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut entries = vec![entry];
    entries.extend(split_entries(&old).into_iter().take(KEEP - 1).map(str::to_owned));
    let mut text = String::from(HEADER);
    for e in &entries {
        text.push('\n');
        text.push_str(e.trim_end());
        text.push('\n');
    }
    let tmp = path.with_extension("part");
    if std::fs::write(&tmp, text).is_err() || std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The entries of a log file's text (each starting at its "===" line).
fn split_entries(text: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = text.match_indices("\n=== ").map(|(i, _)| i + 1).collect();
    if text.starts_with("=== ") {
        starts.insert(0, 0);
    }
    starts.iter().enumerate().map(|(k, &s)| &text[s..starts.get(k + 1).copied().unwrap_or(text.len())]).collect()
}

/// "2026-10-29 01:02:03 UTC".
fn utc(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// "12.3 kB" / "1.4 MB".
pub fn size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} kB", bytes as f64 / 1024.0)
    }
}

/// A URL shortened for the log: host and path, the middle cut out when long.
pub fn short_url(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let chars: Vec<char> = rest.chars().collect();
    if chars.len() <= 90 {
        rest.to_owned()
    } else {
        let head: String = chars[..50].iter().collect();
        let tail: String = chars[chars.len() - 35..].iter().collect();
        format!("{head}…{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_entries() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_235_723);
        assert_eq!(utc(t), "2026-10-29 01:02:03 UTC");
        assert_eq!(utc(SystemTime::UNIX_EPOCH), "1970-01-01 00:00:00 UTC");
        let text = format!("{HEADER}\n=== a\n1\n\n=== b\n2\n");
        assert_eq!(split_entries(&text), ["=== a\n1\n\n", "=== b\n2\n"]);
        assert!(split_entries(HEADER).is_empty());
    }

    #[test]
    fn records_lines_from_threads_that_enter() {
        let r = Recorder::start("test".into());
        {
            let _in = r.enter();
            note(|| "on this thread".into());
            let r2 = current().unwrap();
            std::thread::Builder::new()
                .name("helper-x".into())
                .spawn(move || {
                    let _in = r2.enter();
                    took(Instant::now(), || "on a helper".into());
                })
                .unwrap()
                .join()
                .unwrap();
        }
        // Not entered any more: nothing is added.
        note(|| "lost".into());
        assert!(!active());
        let entry = r.entry("done");
        assert!(entry.contains("on this thread"));
        assert!(entry.contains("helper-x"));
        assert!(!entry.contains("lost"));
        assert_eq!(short_url("https://a.b/c"), "a.b/c");
    }
}
