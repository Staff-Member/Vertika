//! The library database (SQLite).
//!
//! Only metadata lives here: library folders, series, chapters, reading
//! progress, categories and settings. Page images stay in their original
//! folders and archives, untouched.
//!
//! Local series and chapters are identified by their path. When files
//! disappear (a drive is unplugged, a folder moved) their rows are flagged
//! `missing` instead of deleted, so progress comes back with the files.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::scan::ScannedSeries;

const SCHEMA_VERSION: i32 = 12;

const SCHEMA: &str = "
CREATE TABLE roots (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE
);
CREATE TABLE series (
    id INTEGER PRIMARY KEY,
    root_id INTEGER REFERENCES roots(id) ON DELETE SET NULL,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    missing INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE chapters (
    id INTEGER PRIMARY KEY,
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    sort_index INTEGER NOT NULL,
    page_count INTEGER,
    read INTEGER NOT NULL DEFAULT 0,
    bookmarked INTEGER NOT NULL DEFAULT 0,
    -- Reading position as (page, fraction through that page): independent
    -- of window size, reader width and display scale.
    progress_page INTEGER NOT NULL DEFAULT 0,
    progress_frac REAL NOT NULL DEFAULT 0,
    last_read_at INTEGER,
    missing INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX chapters_by_series ON chapters(series_id, sort_index);
CREATE INDEX chapters_by_recent ON chapters(last_read_at);
CREATE TABLE categories (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    sort INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE series_categories (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    PRIMARY KEY (series_id, category_id)
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// Version 2: online series (source, cover URL, description) and series that
/// were only browsed, not added (`in_library = 0`), which keep their progress.
const MIGRATE_V2: &str = "
ALTER TABLE series ADD COLUMN source TEXT;
ALTER TABLE series ADD COLUMN cover_url TEXT;
ALTER TABLE series ADD COLUMN description TEXT;
ALTER TABLE series ADD COLUMN in_library INTEGER NOT NULL DEFAULT 1;
";

/// Version 3: when a chapter first appeared in an already known series, for
/// sorting the library by latest update (NULL for a series' first listing).
const MIGRATE_V3: &str = "
ALTER TABLE chapters ADD COLUMN added_at INTEGER;
";

/// Version 4: each series' genres, as its source or its files give them
/// (kept current on every refresh and scan), for browsing the library by
/// category.
const MIGRATE_V4: &str = "
CREATE TABLE series_genres (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    genre TEXT NOT NULL,
    PRIMARY KEY (series_id, genre)
);
";

/// Version 5: when a series was removed from the library. Reading done
/// before then no longer shows in the history (reading it again does).
/// Local series are never just browsed, so the ones already out of the
/// library were removed.
const MIGRATE_V5: &str = "
ALTER TABLE series ADD COLUMN removed_at INTEGER;
UPDATE series SET removed_at = strftime('%s', 'now') WHERE in_library = 0 AND source IS NULL;
";

/// Version 6: when a series was taken out of the history ("Remove from
/// history"); reading done before then no longer shows (reading it again
/// does).
const MIGRATE_V6: &str = "
ALTER TABLE series ADD COLUMN history_cleared_at INTEGER;
";

/// Version 7: each series' chapters by when they were read, so the history
/// finds each series' latest chapter without scanning the series per row,
/// and chapters by when they were found, for the updates feed and its count.
const MIGRATE_V7: &str = "
CREATE INDEX chapters_by_series_read ON chapters(series_id, last_read_at);
CREATE INDEX chapters_by_added ON chapters(added_at);
";

/// Version 8: user-set custom cover art for a series, overriding the site's
/// or first chapter's cover.
const MIGRATE_V8: &str = "
ALTER TABLE series ADD COLUMN custom_cover TEXT;
";

/// Version 9: upload/release date reported by the chapter's source.
const MIGRATE_V9: &str = "
ALTER TABLE chapters ADD COLUMN date TEXT;
";

/// Version 10: a series' status as the user set it, overriding the site's.
const MIGRATE_V10: &str = "
ALTER TABLE series ADD COLUMN status TEXT;
";

/// Version 11: a series' status as its site reports it.
const MIGRATE_V11: &str = "
ALTER TABLE series ADD COLUMN site_status TEXT;
";

/// Version 12: indexes on hot WHERE / JOIN / CASCADE columns.
const MIGRATE_V12: &str = "
CREATE INDEX IF NOT EXISTS series_by_root ON series(root_id);
CREATE INDEX IF NOT EXISTS series_categories_by_cat ON series_categories(category_id, series_id);
CREATE INDEX IF NOT EXISTS series_in_library ON series(in_library, missing, title COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS chapters_active_by_series ON chapters(series_id, sort_index, read, last_read_at, added_at) WHERE missing = 0;
CREATE INDEX IF NOT EXISTS chapters_active_by_series_read ON chapters(series_id, last_read_at) WHERE missing = 0 AND last_read_at IS NOT NULL;
";

/// Where a series stands: as its site reports it, or as the user set it.
/// Unknown counts as ongoing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SeriesStatus {
    Ongoing,
    Completed,
    Hiatus,
    Cancelled,
}

impl SeriesStatus {
    pub const ALL: [SeriesStatus; 4] = [SeriesStatus::Ongoing, SeriesStatus::Completed, SeriesStatus::Hiatus, SeriesStatus::Cancelled];

    fn key(self) -> &'static str {
        match self {
            SeriesStatus::Ongoing => "ongoing",
            SeriesStatus::Completed => "completed",
            SeriesStatus::Hiatus => "hiatus",
            SeriesStatus::Cancelled => "cancelled",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    pub fn name(self) -> &'static str {
        match self {
            SeriesStatus::Ongoing => "Ongoing",
            SeriesStatus::Completed => "Completed",
            SeriesStatus::Hiatus => "Hiatus",
            SeriesStatus::Cancelled => "Cancelled",
        }
    }

    /// Completed, hiatus and cancelled get a band across the cover.
    pub fn banner(self) -> bool {
        self != SeriesStatus::Ongoing
    }

    /// A site's word for it ("Ongoing", "MASS_RELEASED", "on-hold",
    /// "Dropped", "axed"...), or none for one it doesn't recognise.
    pub fn from_site(text: &str) -> Option<Self> {
        let t = text.trim().to_ascii_lowercase().replace(['_', '-'], " ");
        let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
        let word = |words: &[&str]| t.split(|c: char| !c.is_alphanumeric()).any(|w| words.contains(&w));
        if has(&["hiatus", "on hold", "paused"]) {
            Some(SeriesStatus::Hiatus)
        } else if has(&["dropped", "cancel", "discontinued"]) || word(&["axed"]) {
            Some(SeriesStatus::Cancelled)
        } else if has(&["season end", "new season"]) {
            // Between seasons: it carries on.
            Some(SeriesStatus::Ongoing)
        } else if word(&["completed", "complete", "finished", "end", "ended"]) {
            Some(SeriesStatus::Completed)
        } else if has(&["ongoing", "on going", "mass released", "releasing", "publishing", "every"]) || word(&["up"]) {
            Some(SeriesStatus::Ongoing)
        } else {
            None
        }
    }
}

/// A status's name, unknown being ongoing.
pub fn status_name(status: Option<SeriesStatus>) -> &'static str {
    status.unwrap_or(SeriesStatus::Ongoing).name()
}


pub type Id = i64;

#[derive(Clone, Debug, Default)]
pub struct SeriesRow {
    pub id: Id,
    pub title: String,
    pub path: PathBuf,
    pub chapters: u32,
    pub unread: u32,
    pub last_read_at: Option<i64>,
    /// When a chapter was last added (else when the series was added).
    pub updated_at: i64,
    /// First chapter, used for the cover.
    pub first_chapter: Option<PathBuf>,
    /// Online source id (`None` for local folders).
    pub source: Option<String>,
    pub cover_url: Option<String>,
    pub description: Option<String>,
    pub in_library: bool,
    pub custom_cover: Option<String>,
    /// The status as the user set it (none: as the site says).
    pub status: Option<SeriesStatus>,
    /// The status as the series' site reports it (none: not reported).
    pub site_status: Option<SeriesStatus>,
}

impl SeriesRow {
    /// The status shown: the user's, else the site's (unknown: none,
    /// which shows as ongoing).
    pub fn shown_status(&self) -> Option<SeriesStatus> {
        self.status.or(self.site_status)
    }
}

#[derive(Clone, Debug)]
pub struct ChapterRow {
    pub id: Id,
    pub series_id: Id,
    pub title: String,
    pub path: PathBuf,
    pub page_count: Option<u32>,
    pub read: bool,
    pub bookmarked: bool,
    pub progress: (usize, f64),
    pub last_read_at: Option<i64>,
    pub date: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RecentRow {
    pub chapter: ChapterRow,
    pub series_title: String,
}

/// A chapter found by a library update, for the Updates tab.
#[derive(Clone, Debug)]
pub struct UpdateRow {
    pub chapter: ChapterRow,
    pub series_title: String,
    pub added_at: i64,
    /// The local date it was found ("2026-10-22"), for grouping by day.
    pub day: String,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Category {
    pub id: Id,
    pub name: String,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Swaps stored cover URLs for better ones (`upgrade` returns the URL
/// unchanged when it has nothing better), for series added before a source
/// learned to ask for full-size covers.
pub fn upgrade_cover_urls(conn: &Connection, upgrade: impl Fn(&str) -> String) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare("SELECT id, cover_url FROM series WHERE cover_url LIKE '%x%'")?;
    let rows: Vec<(Id, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, url) in rows {
        let better = upgrade(&url);
        if better != url {
            conn.execute("UPDATE series SET cover_url = ?1 WHERE id = ?2", rusqlite::params![better, id])?;
        }
    }
    Ok(())
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn.transaction()?;
    if version < 1 {
        tx.execute_batch(SCHEMA)?;
    }
    if version < 2 {
        tx.execute_batch(MIGRATE_V2)?;
    }
    if version < 3 {
        tx.execute_batch(MIGRATE_V3)?;
    }
    if version < 4 {
        tx.execute_batch(MIGRATE_V4)?;
    }
    if version < 5 {
        tx.execute_batch(MIGRATE_V5)?;
    }
    if version < 6 {
        tx.execute_batch(MIGRATE_V6)?;
    }
    if version < 7 {
        tx.execute_batch(MIGRATE_V7)?;
    }
    if version < 8 {
        tx.execute_batch(MIGRATE_V8)?;
    }
    if version < 9 {
        tx.execute_batch(MIGRATE_V9)?;
    }
    if version < 10 {
        tx.execute_batch(MIGRATE_V10)?;
    }
    if version < 11 {
        tx.execute_batch(MIGRATE_V11)?;
    }
    if version < 12 {
        tx.execute_batch(MIGRATE_V12)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()
}

fn chapter_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChapterRow> {
    Ok(ChapterRow {
        id: r.get("id")?,
        series_id: r.get("series_id")?,
        title: r.get("title")?,
        path: PathBuf::from(r.get::<_, String>("path")?),
        page_count: r.get("page_count")?,
        read: r.get("read")?,
        bookmarked: r.get("bookmarked")?,
        progress: (r.get::<_, i64>("progress_page")?.max(0) as usize, r.get("progress_frac")?),
        last_read_at: r.get("last_read_at")?,
        date: r.get("date")?,
    })
}

const CHAPTER_COLS: &str = "c.id, c.series_id, c.title, c.path, c.page_count, c.read, \
    c.bookmarked, c.progress_page, c.progress_frac, c.last_read_at, c.date";

// ------------------------------------------------------------------ roots

pub fn roots(conn: &Connection) -> rusqlite::Result<Vec<(Id, PathBuf)>> {
    let mut st = conn.prepare("SELECT id, path FROM roots ORDER BY path")?;
    st.query_map([], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?))))?.collect()
}

pub fn add_root(conn: &Connection, path: &Path) -> rusqlite::Result<Id> {
    conn.execute("INSERT OR IGNORE INTO roots(path) VALUES (?1)", [path_str(path)])?;
    conn.query_row("SELECT id FROM roots WHERE path = ?1", [path_str(path)], |r| r.get(0))
}

/// Removes a library folder and its series (progress included). Files are
/// never touched.
pub fn remove_root(conn: &mut Connection, id: Id) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM series WHERE root_id = ?1", [id])?;
    tx.execute("DELETE FROM roots WHERE id = ?1", [id])?;
    tx.commit()
}

/// Series that were opened directly (not found under a library folder).
pub fn loose_series_paths(conn: &Connection) -> rusqlite::Result<Vec<PathBuf>> {
    let mut st = conn.prepare("SELECT path FROM series WHERE root_id IS NULL AND source IS NULL")?;
    st.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect()
}

// ------------------------------------------------------------------- scan

/// Records the result of scanning one library folder (`root_id`) or loose
/// series (`None`). Series and chapters not seen this time are flagged missing.
pub fn apply_scan(
    conn: &mut Connection,
    root_id: Option<Id>,
    scanned: &[ScannedSeries],
    covered: &[PathBuf],
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let now = now();
    // Everything under the scanned area starts as missing, then is revived.
    match root_id {
        Some(root) => {
            tx.execute("UPDATE series SET missing = 1 WHERE root_id = ?1", [root])?;
            tx.execute(
                "UPDATE chapters SET missing = 1 WHERE series_id IN (SELECT id FROM series WHERE root_id = ?1)",
                [root],
            )?;
        }
        None => {
            for p in covered {
                tx.execute("UPDATE series SET missing = 1 WHERE path = ?1", [path_str(p)])?;
                tx.execute(
                    "UPDATE chapters SET missing = 1 WHERE series_id IN (SELECT id FROM series WHERE path = ?1)",
                    [path_str(p)],
                )?;
            }
        }
    }
    for s in scanned {
        let series_id = upsert_series(&tx, root_id, &s.path, &s.title, now)?;
        // Only what the files say: a series without metadata keeps nothing.
        set_genres(&tx, series_id, &s.genres)?;
        for (i, c) in s.chapters.iter().enumerate() {
            upsert_chapter(&tx, series_id, &c.path, &c.title, i as i64, None, None)?;
        }
    }
    tx.commit()
}

fn upsert_series(tx: &Transaction<'_>, root_id: Option<Id>, path: &Path, title: &str, now: i64) -> rusqlite::Result<Id> {
    tx.execute(
        "INSERT INTO series(root_id, path, title, added_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(path) DO UPDATE SET
             title = excluded.title,
             missing = 0,
             root_id = COALESCE(excluded.root_id, series.root_id)",
        params![root_id, path_str(path), title, now],
    )?;
    tx.query_row("SELECT id FROM series WHERE path = ?1", [path_str(path)], |r| r.get(0))
}

/// Inserts or revives a chapter; `added` is stamped only on a new one.
/// Returns its id and whether it is new.
fn upsert_chapter(
    tx: &Transaction<'_>,
    series_id: Id,
    path: &Path,
    title: &str,
    sort: i64,
    added: Option<i64>,
    date: Option<&str>,
) -> rusqlite::Result<(Id, bool)> {
    let mut find = tx.prepare_cached("SELECT id FROM chapters WHERE path = ?1")?;
    let existing: Option<Id> = find.query_row([path_str(path)], |r| r.get(0)).optional()?;
    let mut upsert = tx.prepare_cached(
        "INSERT INTO chapters(series_id, path, title, sort_index, added_at, date) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET
             series_id = excluded.series_id,
             title = excluded.title,
             sort_index = excluded.sort_index,
             date = COALESCE(excluded.date, chapters.date),
             missing = 0",
    )?;
    upsert.execute(params![series_id, path_str(path), title, sort, added, date])?;
    match existing {
        Some(id) => Ok((id, false)),
        None => Ok((tx.last_insert_rowid(), true)),
    }
}

// ---------------------------------------------------------------- queries

const SERIES_SELECT: &str = "SELECT s.id, s.title, s.path,
        COUNT(c.id) AS chapters,
        COALESCE(SUM(c.read = 0), 0) AS unread,
        MAX(c.last_read_at) AS last_read_at,
        COALESCE(MAX(c.added_at), s.added_at) AS updated_at,
        (SELECT path FROM chapters f WHERE f.series_id = s.id AND f.missing = 0
            ORDER BY f.sort_index LIMIT 1) AS first_chapter,
        s.source, s.cover_url, s.description, s.in_library, s.custom_cover, s.status, s.site_status
     FROM series s LEFT JOIN chapters c ON c.series_id = s.id AND c.missing = 0";

fn series_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SeriesRow> {
    Ok(SeriesRow {
        id: r.get(0)?,
        title: r.get(1)?,
        path: PathBuf::from(r.get::<_, String>(2)?),
        chapters: r.get(3)?,
        unread: r.get(4)?,
        last_read_at: r.get(5)?,
        updated_at: r.get(6)?,
        first_chapter: r.get::<_, Option<String>>(7)?.map(PathBuf::from),
        source: r.get(8)?,
        cover_url: r.get(9)?,
        description: r.get(10)?,
        in_library: r.get(11)?,
        custom_cover: r.get(12)?,
        status: r.get::<_, Option<String>>(13)?.as_deref().and_then(SeriesStatus::from_key),
        site_status: r.get::<_, Option<String>>(14)?.as_deref().and_then(SeriesStatus::from_key),
    })
}

/// Series in the library (optionally one category's), by title.
pub fn list_series(conn: &Connection, category: Option<Id>) -> rusqlite::Result<Vec<SeriesRow>> {
    let sql = format!(
        "{SERIES_SELECT}
         WHERE s.missing = 0 AND s.in_library = 1 {}
         GROUP BY s.id
         ORDER BY s.title COLLATE NOCASE",
        if category.is_some() {
            "AND s.id IN (SELECT series_id FROM series_categories WHERE category_id = ?1)"
        } else {
            "AND ?1 IS NULL"
        }
    );
    let mut st = conn.prepare(&sql)?;
    st.query_map([category], series_row)?.collect()
}

/// Any series, including online ones that were only browsed.
pub fn series(conn: &Connection, id: Id) -> rusqlite::Result<Option<SeriesRow>> {
    conn.query_row(&format!("{SERIES_SELECT} WHERE s.id = ?1 GROUP BY s.id"), [id], series_row)
        .optional()
}

pub fn series_by_path(conn: &Connection, path: &str) -> rusqlite::Result<Option<Id>> {
    conn.query_row("SELECT id FROM series WHERE path = ?1", [path], |r| r.get(0)).optional()
}

/// Records an online series and its current chapter list (chapters no
/// longer listed are flagged missing, keeping their progress). A new series
/// starts outside the library. Returns its id and how many chapters are new
/// (none on a series' first listing).
pub fn upsert_online(
    conn: &mut Connection,
    source: &str,
    d: &crate::sources::SeriesDetails,
) -> rusqlite::Result<(Id, usize)> {
    use crate::sources::path_for;
    let tx = conn.transaction()?;
    let path = path_for(source, &d.series.key);
    tx.execute(
        "INSERT INTO series(path, title, added_at, source, cover_url, description, in_library)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
         ON CONFLICT(path) DO UPDATE SET
             title = excluded.title,
             cover_url = COALESCE(excluded.cover_url, series.cover_url),
             description = COALESCE(excluded.description, series.description),
             source = excluded.source,
             missing = 0",
        params![path, d.series.title, now(), source, d.series.cover, d.series.description],
    )?;
    let id: Id = tx.query_row("SELECT id FROM series WHERE path = ?1", [&path], |r| r.get(0))?;
    // A site that doesn't report a status (or a page where it wasn't found)
    // leaves the one known.
    if let Some(status) = d.series.status {
        tx.execute("UPDATE series SET site_status = ?1 WHERE id = ?2", params![status.key(), id])?;
    }
    // A source that lists no genres (or a site change) leaves the old ones.
    if !d.series.genres.is_empty() {
        set_genres(&tx, id, &d.series.genres)?;
    }
    let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM chapters WHERE series_id = ?1)", [id], |r| r.get(0))?;
    let added = known.then(now);
    tx.execute("UPDATE chapters SET missing = 1 WHERE series_id = ?1", [id])?;
    let mut new = 0;
    for (i, c) in d.chapters.iter().enumerate() {
        let (_, is_new) = upsert_chapter(&tx, id, Path::new(&path_for(source, &c.key)), &c.title, i as i64, added, c.date.as_deref())?;
        new += usize::from(is_new && added.is_some());
    }
    tx.commit()?;
    Ok((id, new))
}

/// Paths of the chapters (not missing) of the library's series from
/// `source`, for the library update to see what it already has.
pub fn library_chapter_paths(conn: &Connection, source: &str) -> rusqlite::Result<std::collections::HashSet<String>> {
    let prefix = crate::sources::path_for(source, "");
    let mut st = conn.prepare(
        "SELECT c.path FROM chapters c JOIN series s ON s.id = c.series_id
         WHERE s.in_library = 1 AND c.missing = 0 AND substr(s.path, 1, length(?1)) = ?1",
    )?;
    st.query_map([prefix], |r| r.get(0))?.collect()
}

/// Paths of the online series in the library, for checking for new chapters.
/// Completed series (by the user's status, else the site's) are left out;
/// their page's "Check for new chapters" still checks them.
pub fn online_library(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT path FROM series
         WHERE in_library = 1 AND missing = 0 AND source IS NOT NULL
           AND COALESCE(status, site_status, '') <> 'completed'
         ORDER BY title COLLATE NOCASE",
    )?;
    st.query_map([], |r| r.get(0))?.collect()
}

/// Adds a series to the library or removes it (which also takes it out of
/// the history, until it is read again).

/// Sets or clears a series' user-chosen custom cover.
pub fn set_custom_cover(conn: &Connection, id: Id, custom_cover: Option<&str>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE series SET custom_cover = ?1 WHERE id = ?2",
        params![custom_cover, id],
    )?;
    Ok(())
}

/// Sets a series' status as the user chose it (none: as the site says).
pub fn set_status(conn: &Connection, id: Id, status: Option<SeriesStatus>) -> rusqlite::Result<()> {
    conn.execute("UPDATE series SET status = ?1 WHERE id = ?2", params![status.map(SeriesStatus::key), id])?;
    Ok(())
}

pub fn set_in_library(conn: &Connection, id: Id, in_library: bool) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE series SET in_library = ?2, removed_at = CASE WHEN ?2 THEN NULL ELSE ?3 END WHERE id = ?1",
        params![id, in_library, now()],
    )?;
    Ok(())
}

/// Whether the chapter's series was removed from the library, or from the
/// history, after the chapter was last read (so it isn't offered to
/// continue).
pub fn removed_since_read(conn: &Connection, chapter: &ChapterRow) -> bool {
    conn.query_row(
        "SELECT 1 FROM series WHERE id = ?1 AND ((in_library = 0 AND removed_at >= ?2) OR history_cleared_at >= ?2)",
        params![chapter.series_id, chapter.last_read_at.unwrap_or(0)],
        |_| Ok(()),
    )
    .is_ok()
}

/// Takes a series out of the history and Continue reading, until it is
/// read again. Progress is kept.
pub fn clear_history(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("UPDATE series SET history_cleared_at = ?2 WHERE id = ?1", params![id, now()])?;
    Ok(())
}

/// Puts a removed local series back in the library; true if it was removed.
pub fn readd_local(conn: &Connection, id: Id) -> rusqlite::Result<bool> {
    let n = conn.execute("UPDATE series SET in_library = 1, removed_at = NULL WHERE id = ?1 AND source IS NULL AND in_library = 0", [id])?;
    Ok(n > 0)
}

pub fn chapters(conn: &Connection, series_id: Id) -> rusqlite::Result<Vec<ChapterRow>> {
    let mut st = conn.prepare(&format!(
        "SELECT {CHAPTER_COLS} FROM chapters c
         WHERE c.series_id = ?1 AND c.missing = 0 ORDER BY c.sort_index"
    ))?;
    st.query_map([series_id], chapter_row)?.collect()
}

pub fn chapter(conn: &Connection, id: Id) -> rusqlite::Result<Option<ChapterRow>> {
    conn.query_row(&format!("SELECT {CHAPTER_COLS} FROM chapters c WHERE c.id = ?1"), [id], chapter_row)
        .optional()
}

/// (series title, chapter title) for chapter paths, for the downloads screen.
/// Paths per `IN (...)` query: well under SQLite's parameter limit.
const PATHS_PER_QUERY: usize = 400;

/// `?1, ?2, ... ?n`.
fn placeholders(n: usize) -> String {
    (1..=n).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ")
}

pub fn chapter_labels(conn: &Connection, paths: &[String]) -> rusqlite::Result<Vec<(String, String, String)>> {
    // A few queries for the whole list instead of one per path.
    let mut out = Vec::new();
    for chunk in paths.chunks(PATHS_PER_QUERY) {
        let mut st = conn.prepare_cached(&format!(
            "SELECT c.path, s.title, c.title FROM chapters c JOIN series s ON s.id = c.series_id WHERE c.path IN ({})",
            placeholders(chunk.len())
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(chunk), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

pub fn chapter_by_path(conn: &Connection, path: &Path) -> rusqlite::Result<Option<ChapterRow>> {
    conn.query_row(
        &format!("SELECT {CHAPTER_COLS} FROM chapters c WHERE c.path = ?1"),
        [path_str(path)],
        chapter_row,
    )
    .optional()
}

/// The most recently read chapter of each series, newest first.
pub fn recent(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<RecentRow>> {
    let mut st = conn.prepare(&format!(
        // Each series' latest reading time once (an index lookup per
        // series), then deduplicated to one chapter per series when
        // timestamps tie within the same second.
        "SELECT {CHAPTER_COLS}, s.title AS series_title
         FROM (SELECT series_id, MAX(last_read_at) AS latest FROM chapters
               WHERE missing = 0 AND last_read_at IS NOT NULL GROUP BY series_id) r
         JOIN series s ON s.id = r.series_id
         JOIN chapters c ON c.id = (
             SELECT c2.id FROM chapters c2
             WHERE c2.series_id = r.series_id AND c2.last_read_at = r.latest AND c2.missing = 0
             ORDER BY c2.sort_index DESC, c2.id DESC LIMIT 1
         )
         WHERE s.missing = 0
           AND (s.in_library = 1 OR s.removed_at IS NULL OR c.last_read_at > s.removed_at)
           AND (s.history_cleared_at IS NULL OR c.last_read_at > s.history_cleared_at)
         ORDER BY c.last_read_at DESC, c.sort_index DESC LIMIT ?1"
    ))?;
    st.query_map([limit as i64], |r| {
        Ok(RecentRow { chapter: chapter_row(r)?, series_title: r.get("series_title")? })
    })?
    .collect()
}

/// Chapters that library updates found, newest first (library series only).
pub fn updates(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<UpdateRow>> {
    let mut st = conn.prepare(&format!(
        // The newest `limit` by the added_at index, then put in order:
        // sorting by title as well made SQLite sort every chapter.
        "SELECT * FROM (
             SELECT {CHAPTER_COLS}, s.title AS series_title, c.added_at, c.sort_index,
                    date(c.added_at, 'unixepoch', 'localtime') AS day
             FROM chapters c JOIN series s ON s.id = c.series_id
             WHERE c.added_at IS NOT NULL AND c.missing = 0 AND s.missing = 0 AND s.in_library = 1
             ORDER BY c.added_at DESC LIMIT ?1)
         ORDER BY added_at DESC, series_title COLLATE NOCASE, sort_index DESC"
    ))?;
    st.query_map([limit as i64], |r| {
        Ok(UpdateRow {
            chapter: chapter_row(r)?,
            series_title: r.get("series_title")?,
            added_at: r.get("added_at")?,
            day: r.get("day")?,
        })
    })?
    .collect()
}

/// Paths of unread online chapters found at or after `since`, in reading
/// order, optionally only for series in a category.
pub fn found_since(conn: &Connection, since: i64, category: Option<Id>) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT c.path FROM chapters c JOIN series s ON s.id = c.series_id
         WHERE c.added_at >= ?1 AND c.read = 0 AND c.missing = 0 AND s.missing = 0 AND s.in_library = 1
           AND s.source IS NOT NULL
           AND (?2 IS NULL OR EXISTS (SELECT 1 FROM series_categories sc
                                      WHERE sc.series_id = s.id AND sc.category_id = ?2))
         ORDER BY s.title COLLATE NOCASE, c.sort_index",
    )?;
    st.query_map(params![since, category], |r| r.get(0))?.collect()
}

/// Unread chapters found after `since` (the Updates tab's badge).
pub fn unread_updates_since(conn: &Connection, since: i64) -> rusqlite::Result<u32> {
    conn.query_row(
        "SELECT COUNT(*) FROM chapters c JOIN series s ON s.id = c.series_id
         WHERE c.added_at > ?1 AND c.read = 0 AND c.missing = 0 AND s.missing = 0 AND s.in_library = 1",
        [since],
        |r| r.get(0),
    )
}

/// Today's and yesterday's local dates, in the format of `UpdateRow::day`.
pub fn today_and_yesterday(conn: &Connection) -> (String, String) {
    conn.query_row("SELECT date('now', 'localtime'), date('now', 'localtime', '-1 day')", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .unwrap_or_default()
}

/// The chapter after (or before) `id` in its series.
pub fn neighbour(conn: &Connection, id: Id, next: bool) -> rusqlite::Result<Option<ChapterRow>> {
    let sql = format!(
        "SELECT {CHAPTER_COLS} FROM chapters c, chapters cur
         WHERE cur.id = ?1 AND c.series_id = cur.series_id AND c.missing = 0
           AND c.sort_index {} cur.sort_index
         ORDER BY c.sort_index {} LIMIT 1",
        if next { ">" } else { "<" },
        if next { "ASC" } else { "DESC" }
    );
    conn.query_row(&sql, [id], chapter_row).optional()
}

// ---------------------------------------------------------------- updates

pub fn save_progress(conn: &Connection, id: Id, (page, frac): (usize, f64), page_count: usize) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chapters SET progress_page = ?2, progress_frac = ?3, page_count = ?4, last_read_at = ?5
         WHERE id = ?1",
        params![id, page as i64, frac, page_count as i64, now()],
    )?;
    Ok(())
}

pub fn set_read(conn: &Connection, ids: &[Id], read: bool) -> rusqlite::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let sql = if read {
        "UPDATE chapters SET read = 1 WHERE id = ?1"
    } else {
        // Marking unread also resets saved progress and history timestamp so
        // the chapter is no longer treated as in-progress by Continue/History.
        "UPDATE chapters SET read = 0, progress_page = 0, progress_frac = 0.0, last_read_at = NULL WHERE id = ?1"
    };
    conn.execute_batch("SAVEPOINT set_read")?;
    let res = (|| {
        let mut st = conn.prepare_cached(sql)?;
        for id in ids {
            st.execute([id])?;
        }
        Ok(())
    })();
    match res {
        Ok(()) => conn.execute_batch("RELEASE SAVEPOINT set_read"),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO SAVEPOINT set_read; RELEASE SAVEPOINT set_read");
            Err(e)
        }
    }
}

/// Copies a chapter's read state, bookmark and reading position onto
/// another chapter (moving a series to another source).
pub fn copy_chapter_state(conn: &Connection, from: Id, to: Id) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chapters SET read = f.read, bookmarked = f.bookmarked, progress_page = f.progress_page,
             progress_frac = f.progress_frac, last_read_at = f.last_read_at
         FROM (SELECT * FROM chapters WHERE id = ?1) AS f
         WHERE chapters.id = ?2",
        params![from, to],
    )?;
    Ok(())
}

pub fn set_bookmarked(conn: &Connection, id: Id, bookmarked: bool) -> rusqlite::Result<()> {
    conn.execute("UPDATE chapters SET bookmarked = ?2 WHERE id = ?1", params![id, bookmarked])?;
    Ok(())
}

/// Removes a series from the library (files are never touched).
#[allow(dead_code)]
pub fn remove_series(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM series WHERE id = ?1", [id])?;
    Ok(())
}

// ------------------------------------------------------------- categories

pub fn categories(conn: &Connection) -> rusqlite::Result<Vec<Category>> {
    let mut st = conn.prepare("SELECT id, name FROM categories ORDER BY sort, name COLLATE NOCASE")?;
    st.query_map([], |r| Ok(Category { id: r.get(0)?, name: r.get(1)? }))?.collect()
}

/// A category of the user's own (Suwayomi backups bring theirs too).
pub fn add_category(conn: &Connection, name: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO categories(name, sort) VALUES (?1, (SELECT COALESCE(MAX(sort), 0) + 1 FROM categories))",
        [name],
    )?;
    Ok(())
}

pub fn remove_category(conn: &Connection, id: Id) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM categories WHERE id = ?1", [id])?;
    Ok(())
}

/// How many library series each category holds.
pub fn category_counts(conn: &Connection) -> rusqlite::Result<std::collections::HashMap<Id, u32>> {
    let mut st = conn.prepare(
        "SELECT sc.category_id, COUNT(*) FROM series_categories sc
         JOIN series s ON s.id = sc.series_id
         WHERE s.in_library = 1 AND s.missing = 0
         GROUP BY sc.category_id",
    )?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

/// A genre as shown: words capitalised, spacing tidied ("slice of life" →
/// "Slice Of Life"), so the same genre from two sites is one category.
pub fn genre_name(raw: &str) -> String {
    raw.split(|c: char| c.is_whitespace() || c == '_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or(String::new(), |f| f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replaces a series' genres.
pub fn set_genres(conn: &Connection, series_id: Id, genres: &[String]) -> rusqlite::Result<()> {
    conn.execute_batch("SAVEPOINT set_genres")?;
    let res = (|| {
        conn.execute("DELETE FROM series_genres WHERE series_id = ?1", [series_id])?;
        let mut st = conn.prepare_cached("INSERT OR IGNORE INTO series_genres(series_id, genre) VALUES (?1, ?2)")?;
        for g in genres {
            let g = genre_name(g);
            if !g.is_empty() {
                st.execute(params![series_id, g])?;
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => conn.execute_batch("RELEASE SAVEPOINT set_genres"),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO SAVEPOINT set_genres; RELEASE SAVEPOINT set_genres");
            Err(e)
        }
    }
}

pub fn series_genres(conn: &Connection, series_id: Id) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare("SELECT genre FROM series_genres WHERE series_id = ?1 ORDER BY genre")?;
    st.query_map([series_id], |r| r.get(0))?.collect()
}

/// The library series of each genre.
pub fn genre_members(conn: &Connection) -> rusqlite::Result<std::collections::HashMap<String, Vec<Id>>> {
    let mut st = conn.prepare(
        "SELECT g.genre, g.series_id FROM series_genres g
         JOIN series s ON s.id = g.series_id
         WHERE s.in_library = 1 AND s.missing = 0",
    )?;
    let mut out: std::collections::HashMap<String, Vec<Id>> = Default::default();
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Id>(1)?)))? {
        let (g, id) = row?;
        out.entry(g).or_default().push(id);
    }
    Ok(out)
}

/// Which of these chapter paths' series are in the library: for "has
/// downloaded chapters".
pub fn series_of_paths(conn: &Connection, paths: &[String]) -> rusqlite::Result<std::collections::HashSet<Id>> {
    let mut out = std::collections::HashSet::new();
    for chunk in paths.chunks(PATHS_PER_QUERY) {
        let mut st = conn.prepare_cached(&format!(
            "SELECT DISTINCT series_id FROM chapters WHERE path IN ({})",
            placeholders(chunk.len())
        ))?;
        for id in st.query_map(rusqlite::params_from_iter(chunk), |r| r.get(0))? {
            out.insert(id?);
        }
    }
    Ok(out)
}

pub fn series_categories(conn: &Connection, series_id: Id) -> rusqlite::Result<Vec<Id>> {
    let mut st = conn.prepare("SELECT category_id FROM series_categories WHERE series_id = ?1")?;
    st.query_map([series_id], |r| r.get(0))?.collect()
}

pub fn set_series_category(conn: &Connection, series_id: Id, category_id: Id, member: bool) -> rusqlite::Result<()> {
    if member {
        conn.execute(
            "INSERT OR IGNORE INTO series_categories(series_id, category_id) VALUES (?1, ?2)",
            [series_id, category_id],
        )?;
    } else {
        conn.execute(
            "DELETE FROM series_categories WHERE series_id = ?1 AND category_id = ?2",
            [series_id, category_id],
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- backups

/// Writes a consistent copy of the whole database (library, progress,
/// categories and settings) to `dest`, which must not exist yet.
pub fn backup_to(conn: &Connection, dest: &Path) -> rusqlite::Result<()> {
    conn.execute("VACUUM INTO ?1", [path_str(dest)])?;
    Ok(())
}

/// Whether `path` is a Vertika library database this version can open.
pub fn check_backup(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("not a database ({e})"))?;
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|e| format!("not a database ({e})"))?;
    if version > SCHEMA_VERSION {
        return Err("made by a newer Vertika".into());
    }
    conn.query_row("SELECT COUNT(*) FROM series", [], |r| r.get::<_, i64>(0))
        .map_err(|_| "not a Vertika library".to_owned())?;
    Ok(())
}

// --------------------------------------------------------------- settings

pub fn get_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScannedChapter, ScannedSeries};

    fn mem() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut c).unwrap();
        c
    }

    fn series(path: &str, chapters: &[&str]) -> ScannedSeries {
        ScannedSeries {
            path: path.into(),
            title: path.rsplit('/').next().unwrap().into(),
            genres: Vec::new(),
            chapters: chapters
                .iter()
                .map(|c| ScannedChapter { path: format!("{path}/{c}").into(), title: (*c).into() })
                .collect(),
        }
    }

    #[test]
    fn scan_progress_and_missing_files() {
        let mut c = mem();
        let root = add_root(&c, Path::new("/lib")).unwrap();
        apply_scan(&mut c, Some(root), &[series("/lib/A", &["1", "2", "3"])], &[]).unwrap();
        let all = list_series(&c, None).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].chapters, all[0].unread), (3, 3));
        let chs = chapters(&c, all[0].id).unwrap();
        save_progress(&c, chs[1].id, (7, 0.25), 20).unwrap();
        set_read(&c, &[chs[0].id], true).unwrap();

        // Series disappears: hidden, not deleted.
        apply_scan(&mut c, Some(root), &[], &[]).unwrap();
        assert!(list_series(&c, None).unwrap().is_empty());

        // It comes back: progress is still there.
        apply_scan(&mut c, Some(root), &[series("/lib/A", &["1", "2", "3", "4"])], &[]).unwrap();
        let chs = chapters(&c, all[0].id).unwrap();
        assert_eq!(chs.len(), 4);
        assert_eq!(chs[1].progress, (7, 0.25));
        assert!(chs[0].read);
        assert_eq!(neighbour(&c, chs[1].id, true).unwrap().unwrap().id, chs[2].id);
        assert_eq!(neighbour(&c, chs[0].id, false).unwrap().map(|r| r.id), None);
        let recent = recent(&c, 10).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].chapter.id, chs[1].id);
        // Removing the series takes it out of the history, until it is
        // read again.
        set_in_library(&c, all[0].id, false).unwrap();
        assert!(super::recent(&c, 10).unwrap().is_empty());
        assert!(removed_since_read(&c, &chs[1]));
        c.execute("UPDATE series SET removed_at = removed_at - 10 WHERE id = ?1", [all[0].id]).unwrap();
        save_progress(&c, chs[1].id, (8, 0.0), 20).unwrap();
        assert_eq!(super::recent(&c, 10).unwrap().len(), 1);
        assert!(!removed_since_read(&c, &chapters(&c, all[0].id).unwrap()[1]));
        // "Remove from history" does the same, in the library or not.
        set_in_library(&c, all[0].id, true).unwrap();
        clear_history(&c, all[0].id).unwrap();
        assert!(super::recent(&c, 10).unwrap().is_empty());
        assert!(removed_since_read(&c, &chapters(&c, all[0].id).unwrap()[1]));
        assert_eq!(chapters(&c, all[0].id).unwrap()[1].progress.0, 8, "progress is kept");
        c.execute("UPDATE series SET history_cleared_at = history_cleared_at - 10 WHERE id = ?1", [all[0].id]).unwrap();
        save_progress(&c, chs[1].id, (9, 0.0), 20).unwrap();
        assert_eq!(super::recent(&c, 10).unwrap().len(), 1);

        // Marking a chapter unread clears its saved progress and last_read_at,
        // so it no longer appears as in-progress or in recent history.
        set_read(&c, &[chs[1].id], false).unwrap();
        let ch1 = &chapters(&c, all[0].id).unwrap()[1];
        assert!(!ch1.read);
        assert_eq!(ch1.progress, (0, 0.0));
        assert_eq!(ch1.last_read_at, None);
        assert!(super::recent(&c, 10).unwrap().is_empty());
    }

    #[test]
    fn categories_filter() {
        let mut c = mem();
        apply_scan(&mut c, None, &[series("/x/A", &["1"]), series("/x/B", &["1"])], &[]).unwrap();
        add_category(&c, "Reading").unwrap();
        let cat = categories(&c).unwrap()[0].id;
        let a = list_series(&c, None).unwrap()[0].id;
        set_series_category(&c, a, cat, true).unwrap();
        let filtered = list_series(&c, Some(cat)).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "A");
    }

    #[test]
    fn genres_merge_across_sources_and_follow_refreshes() {
        assert_eq!(genre_name("slice  of_life"), "Slice Of Life");
        assert_eq!(genre_name("ACTION"), "Action");
        let mut c = mem();
        apply_scan(&mut c, None, &[series("/m/A", &["1"]), series("/m/B", &["1"])], &[]).unwrap();
        let ids: Vec<Id> = list_series(&c, None).unwrap().iter().map(|s| s.id).collect();
        set_genres(&c, ids[0], &["action".into(), "Fantasy".into()]).unwrap();
        set_genres(&c, ids[1], &["Action".into()]).unwrap();
        let members = genre_members(&c).unwrap();
        assert_eq!(members["Action"].len(), 2);
        assert_eq!(members["Fantasy"], [ids[0]]);
        // A refresh replaces them; a series out of the library isn't counted.
        set_genres(&c, ids[0], &["Drama".into()]).unwrap();
        set_in_library(&c, ids[1], false).unwrap();
        let members = genre_members(&c).unwrap();
        assert!(!members.contains_key("Action"));
        assert_eq!(series_genres(&c, ids[0]).unwrap(), ["Drama"]);
    }


    #[test]
    fn status_round_trip() {
        let mut c = mem();
        apply_scan(&mut c, None, &[series("/a/A", &["1", "2"])], &[]).unwrap();
        let s = list_series(&c, None).unwrap()[0].clone();
        assert_eq!(s.status, None);
        for status in [Some(SeriesStatus::Hiatus), Some(SeriesStatus::Cancelled), None] {
            set_status(&c, s.id, status).unwrap();
            assert_eq!(super::series(&c, s.id).unwrap().unwrap().status, status);
        }
        assert_eq!(status_name(None), "Ongoing");
        assert_eq!(status_name(Some(SeriesStatus::Hiatus)), "Hiatus");
        for (text, want) in [
            ("Ongoing", Some(SeriesStatus::Ongoing)),
            ("MASS_RELEASED", Some(SeriesStatus::Ongoing)),
            ("UP EVERY SATURDAY", Some(SeriesStatus::Ongoing)),
            ("Completed", Some(SeriesStatus::Completed)),
            ("COMPLETED", Some(SeriesStatus::Completed)),
            ("hiatus", Some(SeriesStatus::Hiatus)),
            ("On-hold", Some(SeriesStatus::Hiatus)),
            ("Dropped", Some(SeriesStatus::Cancelled)),
            ("axed", Some(SeriesStatus::Cancelled)),
            ("Canceled", Some(SeriesStatus::Cancelled)),
            ("CANCELLED", Some(SeriesStatus::Cancelled)),
            ("Season End", Some(SeriesStatus::Ongoing)),
            ("END", Some(SeriesStatus::Completed)),
            ("Weekend special", None),
            ("Coming soon", None),
        ] {
            assert_eq!(SeriesStatus::from_site(text), want, "{text}");
        }
    }

    #[test]
    fn custom_cover_round_trip() {
        let mut c = mem();
        apply_scan(&mut c, None, &[series("/a/A", &["1", "2"])], &[]).unwrap();
        let s = list_series(&c, None).unwrap()[0].clone();
        assert_eq!(s.custom_cover, None);
        set_custom_cover(&c, s.id, Some("custom.jpg")).unwrap();
        let s = super::series(&c, s.id).unwrap().unwrap();
        assert_eq!(s.custom_cover.as_deref(), Some("custom.jpg"));
        set_custom_cover(&c, s.id, None).unwrap();
        let s = super::series(&c, s.id).unwrap().unwrap();
        assert_eq!(s.custom_cover, None);
    }

    #[test]
    fn settings_round_trip() {
        let c = mem();
        assert_eq!(get_setting(&c, "k").unwrap(), None);
        set_setting(&c, "k", "1").unwrap();
        set_setting(&c, "k", "2").unwrap();
        assert_eq!(get_setting(&c, "k").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn counts_new_online_chapters() {
        use crate::sources::{ChapterInfo, SeriesDetails, SeriesInfo};
        let mut c = mem();
        let details = |n: usize| SeriesDetails {
            series: SeriesInfo { key: "/series/a".into(), title: "A".into(), ..Default::default() },
            chapters: (1..=n).map(|i| ChapterInfo { key: format!("/series/a/{i}"), title: format!("Chapter {i}"), date: Some(format!("2026-10-{i:02}")) }).collect(),
        };
        // Opened from a listing, before its chapters are known: the first
        // ones to arrive aren't new.
        assert_eq!(upsert_online(&mut c, "flame", &details(0)).unwrap().1, 0);
        let (id, new) = upsert_online(&mut c, "flame", &details(3)).unwrap();
        assert_eq!(new, 0, "a first listing has nothing new");
        set_in_library(&c, id, true).unwrap();
        let first = super::series(&c, id).unwrap().unwrap().updated_at;
        assert_eq!(upsert_online(&mut c, "flame", &details(3)).unwrap(), (id, 0));
        assert_eq!(upsert_online(&mut c, "flame", &details(5)).unwrap(), (id, 2));
        let s = super::series(&c, id).unwrap().unwrap();
        assert_eq!((s.chapters, s.unread), (5, 5));
        assert!(s.updated_at >= first);
        assert_eq!(online_library(&c).unwrap(), vec!["vertika://flame/series/a".to_owned()]);
        // Completed series sit out library updates, unless the user says
        // otherwise.
        c.execute("UPDATE series SET site_status = 'completed' WHERE id = ?1", [id]).unwrap();
        assert!(online_library(&c).unwrap().is_empty());
        set_status(&c, id, Some(SeriesStatus::Ongoing)).unwrap();
        assert_eq!(online_library(&c).unwrap().len(), 1);
        set_status(&c, id, Some(SeriesStatus::Completed)).unwrap();
        assert!(online_library(&c).unwrap().is_empty());
        set_status(&c, id, None).unwrap();
        c.execute("UPDATE series SET site_status = NULL WHERE id = ?1", [id]).unwrap();
        let chs = super::chapters(&c, id).unwrap();
        assert_eq!(chs[0].date.as_deref(), Some("2026-10-01"));
        assert_eq!(chs[4].date.as_deref(), Some("2026-10-05"));
        let ups = updates(&c, 10).unwrap();
        assert_eq!(ups.iter().map(|u| u.chapter.title.as_str()).collect::<Vec<_>>(), ["Chapter 5", "Chapter 4"]);
        assert_eq!(ups[0].day.len(), 10);
        assert_eq!(unread_updates_since(&c, 0).unwrap(), 2);
        set_read(&c, &[ups[0].chapter.id], true).unwrap();
        assert_eq!(unread_updates_since(&c, 0).unwrap(), 1);
        assert_eq!(found_since(&c, 0, None).unwrap(), ["vertika://flame/series/a/4"]);
        add_category(&c, "Daily").unwrap();
        let cat = categories(&c).unwrap()[0].id;
        assert!(found_since(&c, 0, Some(cat)).unwrap().is_empty());
        set_series_category(&c, id, cat, true).unwrap();
        assert_eq!(found_since(&c, 0, Some(cat)).unwrap().len(), 1);
        set_in_library(&c, id, false).unwrap();
        assert!(updates(&c, 10).unwrap().is_empty());
    }

    #[test]
    fn copies_chapter_state() {
        let mut c = mem();
        apply_scan(&mut c, None, &[series("/a/A", &["1", "2"]), series("/b/B", &["1", "2"])], &[]).unwrap();
        let all = list_series(&c, None).unwrap();
        let (a, b) = (chapters(&c, all[0].id).unwrap(), chapters(&c, all[1].id).unwrap());
        set_read(&c, &[a[0].id], true).unwrap();
        save_progress(&c, a[1].id, (3, 0.5), 10).unwrap();
        copy_chapter_state(&c, a[0].id, b[0].id).unwrap();
        copy_chapter_state(&c, a[1].id, b[1].id).unwrap();
        let b = chapters(&c, all[1].id).unwrap();
        assert!(b[0].read && !b[1].read);
        assert_eq!(b[1].progress, (3, 0.5));
        assert!(b[1].last_read_at.is_some());
    }

    #[test]
    fn backup_copies_and_checks() {
        let dir = std::env::temp_dir().join(format!("vertika-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = open(&dir.join("library.db")).unwrap();
        add_category(&c, "Reading").unwrap();
        let dest = dir.join("copy.db");
        backup_to(&c, &dest).unwrap();
        check_backup(&dest).unwrap();
        assert_eq!(categories(&open(&dest).unwrap()).unwrap().len(), 1);
        std::fs::write(dir.join("junk.db"), b"hello").unwrap();
        assert!(check_backup(&dir.join("junk.db")).is_err());
        // Closed first: Windows won't delete a database that's still open.
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// `cargo test --release reload_queries -- --ignored --nocapture`: how
    /// long a library reload's queries take on a library of about 70 series.
    #[test]
    #[ignore]
    fn reload_queries() {
        let mut c = Connection::open_in_memory().unwrap();
        migrate(&mut c).unwrap();
        let tx = c.transaction().unwrap();
        for s in 0..270 {
            let in_lib = s < 70;
            tx.execute(
                "INSERT INTO series(path, title, added_at, source, in_library) VALUES (?1, ?2, 0, 'flame', ?3)",
                params![format!("vertika://flame/s/{s}"), format!("Series {s}"), in_lib],
            )
            .unwrap();
            let id = tx.last_insert_rowid();
            let n = if in_lib { 300 } else { 100 };
            for k in 0..n {
                tx.execute(
                    "INSERT INTO chapters(series_id, path, title, sort_index, read, last_read_at, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, format!("vertika://flame/s/{s}/{k}"), format!("Chapter {k}"), k, k < n / 2, (k < n / 2).then_some(1000 + k), (k % 3 == 0).then_some(500 + k)],
                )
                .unwrap();
            }
            for g in ["Action", "Fantasy", "Murim"] {
                tx.execute("INSERT INTO series_genres VALUES (?1, ?2)", params![id, g]).unwrap();
            }
        }
        tx.commit().unwrap();
        let time = |name: &str, f: &dyn Fn()| {
            let t = std::time::Instant::now();
            for _ in 0..5 {
                f();
            }
            println!("{name:24} {:7.2} ms", t.elapsed().as_secs_f64() * 1000.0 / 5.0);
        };
        time("list_series", &|| drop(list_series(&c, None).unwrap()));
        time("recent", &|| drop(recent(&c, 100).unwrap()));
        time("updates", &|| drop(updates(&c, 300).unwrap()));
        time("unread_updates_since", &|| { let _ = unread_updates_since(&c, 0).unwrap(); });
        time("unread (recent only)", &|| { let _ = unread_updates_since(&c, 790).unwrap(); });
        println!("{}", c.query_row("EXPLAIN QUERY PLAN SELECT c.id FROM chapters c JOIN series s ON s.id = c.series_id WHERE c.added_at IS NOT NULL AND c.missing = 0 AND s.missing = 0 AND s.in_library = 1 ORDER BY c.added_at DESC, s.title COLLATE NOCASE, c.sort_index DESC LIMIT 300", [], |r| r.get::<_, String>(3)).unwrap_or_default());
        time("categories", &|| drop(categories(&c).unwrap()));
        time("category_counts", &|| drop(category_counts(&c).unwrap()));
        time("genre_members", &|| drop(genre_members(&c).unwrap()));
    }
}
