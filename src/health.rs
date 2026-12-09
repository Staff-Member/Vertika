//! Noticing when a source's site has changed so its adapter needs updating.
//!
//! Adapters report a page they no longer understand (see
//! `sources::util::changed`); the library shows a banner for it, and a
//! report can be saved: what failed, where, and the page the site actually
//! sent, ready for whoever updates the adapter.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::db;
use crate::sources;

/// Saved report folders kept under `<data dir>/reports` (oldest go first).
const MAX_SAVED_REPORTS: usize = 30;

/// Most of a page is enough to see what changed; keeps reports small.
const MAX_SNAPSHOT: usize = 2 << 20;

#[derive(Clone, Debug)]
pub struct Breakage {
    /// The source's display name, as adapters report it.
    pub source: String,
    pub error: String,
    /// The last page fetched on the failing request's thread, and its URL.
    /// Wrapped in `Arc` and truncated on capture so `current()` never clones
    /// megabytes of HTML on every UI frame.
    pub page: Option<std::sync::Arc<(String, String)>>,
    pub at: i64,
}

static BROKEN: Mutex<Vec<Breakage>> = Mutex::new(Vec::new());

/// Records a breakage (the newest per source is kept).
pub fn record(source: &str, error: &str) {
    let page = crate::net::last_response().map(|(url, mut body)| {
        if body.len() > MAX_SNAPSHOT {
            let end = (0..=MAX_SNAPSHOT).rev().find(|i| body.is_char_boundary(*i)).unwrap_or(0);
            body.truncate(end);
        }
        std::sync::Arc::new((url, body))
    });
    let mut broken = BROKEN.lock().unwrap();
    broken.retain(|b| b.source != source);
    broken.push(Breakage { source: source.to_owned(), error: error.to_owned(), page, at: db::now() });
}

/// Clears any recorded breakage for `source`.
///
/// Matches against either the source's display name (e.g. "Asura Scans") or its
/// short id (e.g. "asura"), case-insensitively.
pub fn resolve(source: &str) {
    let s_clean = source.trim();
    if s_clean.is_empty() {
        return;
    }
    let target_names: Vec<String> = sources::all()
        .iter()
        .filter(|s| s.name().eq_ignore_ascii_case(s_clean) || s.id().eq_ignore_ascii_case(s_clean))
        .map(|s| s.name().to_string())
        .collect();

    let mut broken = BROKEN.lock().unwrap();
    broken.retain(|b| {
        let matches = b.source.eq_ignore_ascii_case(s_clean)
            || target_names.iter().any(|n| n.eq_ignore_ascii_case(&b.source));
        !matches
    });
}

pub fn current() -> Vec<Breakage> {
    BROKEN.lock().unwrap().clone()
}

/// The adapter's source file, for the report.
fn adapter_file(id: &str) -> &'static str {
    match id {
        "tcb" => "src/sources/tcb.rs",
        "flame" => "src/sources/flame.rs",
        "asura" => "src/sources/asura.rs",
        "qiscans" => "src/sources/ezmanhwa.rs",
        "stonescape" => "src/sources/stonescape.rs",
        "thunder" => "src/sources/mangathemesia.rs",
        "vortex" => "src/sources/iken.rs",
        "manhuaplus" => "src/sources/liliana.rs",
        "webtoons" => "src/sources/webtoons.rs",
        "kodoku" => "src/sources/kodoku.rs",
        _ => "src/sources/",
    }
}

/// The report's text (Markdown).
pub fn report(b: &Breakage) -> String {
    let id = sources::all().iter().find(|s| s.name() == b.source).map_or("?", |s| s.id());
    let file = adapter_file(id);
    let url = b.page.as_ref().map_or("(none recorded)", |p| p.0.as_str());
    let snapshot = if b.page.is_some() {
        "The page the site sent is saved next to this report as `page.html`."
    } else {
        "No page was recorded for this failure."
    };
    format!(
        "# Vertika source needs an update: {name}\n\n\
         - Source id: `{id}` (adapter: `{file}`)\n\
         - Detected: {when} (unix time {at})\n\
         - Vertika: {version} ({commit})\n\
         - Error: {error}\n\
         - Last page fetched: {url}\n\n\
         {snapshot}\n\n\
         ## Task\n\n\
         In the Vertika source, update the {name} adapter \
         in `{file}` so it understands the site again. Use the saved page to see what changed, \
         and compare with the Keiyoushi extension for this site if it helps. Add the page as a \
         fixture under `tests/fixtures/` and a parser test for it, run `cargo test`, and build \
         the Windows exe. Keep the source id `{id}` and the existing series and chapter keys \
         unchanged, so libraries and reading progress keep working.\n",
        name = b.source,
        when = time_text(b.at),
        at = b.at,
        version = env!("CARGO_PKG_VERSION"),
        commit = option_env!("VERTIKA_COMMIT").unwrap_or("unknown commit"),
        error = b.error,
    )
}

/// Saves the report and page snapshot in a new folder under
/// `<data dir>/reports`; returns the folder and the report text.
pub fn save_report(b: &Breakage) -> std::io::Result<(PathBuf, String)> {
    let id = sources::all().iter().find(|s| s.name() == b.source).map_or("source", |s| s.id());
    let reports = crate::library::data_dir().join("reports");
    let dir = reports.join(format!("{id}-{}", b.at));
    std::fs::create_dir_all(&dir)?;
    prune_reports(&reports, &dir);
    let text = report(b);
    std::fs::write(dir.join("REPORT.md"), &text)?;
    if let Some(pair) = &b.page {
        let (_, body) = pair.as_ref();
        let end = (0..=body.len().min(MAX_SNAPSHOT)).rev().find(|i| body.is_char_boundary(*i)).unwrap_or(0);
        std::fs::write(dir.join("page.html"), &body[..end])?;
    }
    Ok((dir, text))
}

/// Deletes the oldest saved report folders beyond `MAX_SAVED_REPORTS`
/// (never `keep`, the one just made).
fn prune_reports(reports: &std::path::Path, keep: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(reports) else { return };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.path() != keep)
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
        .collect();
    if dirs.len() < MAX_SAVED_REPORTS {
        return;
    }
    dirs.sort_by_key(|(t, _)| *t);
    for (_, d) in dirs.iter().take(dirs.len() + 1 - MAX_SAVED_REPORTS) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// "2026-10-22 21:40 UTC".
fn time_text(t: i64) -> String {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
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
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", secs / 3600, secs % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_names_the_adapter() {
        assert_eq!(time_text(1_792_705_200), "2026-10-22 21:40 UTC");
        let b = Breakage {
            source: "ManhuaPlus".into(),
            error: "ManhuaPlus: chapter id not found (the site may have changed)".into(),
            page: Some(std::sync::Arc::new(("https://manhuaplus.org/manga/x/chapter-1".into(), "<html></html>".into()))),
            at: 1_792_705_200,
        };
        let r = report(&b);
        assert!(r.contains("`manhuaplus`"));
        assert!(r.contains("src/sources/liliana.rs"));
        assert!(r.contains("https://manhuaplus.org/manga/x/chapter-1"));
        assert!(r.contains("page.html"));
    }

    #[test]
    fn resolve_clears_broken_source() {
        record("Flame Comics", "Flame Comics: series list not found");
        assert!(current().iter().any(|b| b.source == "Flame Comics"));

        // Resolve by source display name
        resolve("Flame Comics");
        assert!(!current().iter().any(|b| b.source == "Flame Comics"));

        // Record again and resolve by source id
        record("Asura Scans", "Asura Scans: error");
        assert!(current().iter().any(|b| b.source == "Asura Scans"));
        resolve("asura");
        assert!(!current().iter().any(|b| b.source == "Asura Scans"));
    }
}
