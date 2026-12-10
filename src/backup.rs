//! Import of a Suwayomi / Mihon backup (`.tachibk`): the library's online
//! series with their chapters' read marks, page progress and history.
//!
//! The file is a gzipped protobuf (Mihon's `Backup` message). Only the few
//! fields used here are decoded, with a small hand-written reader, so no
//! protobuf library or schema is needed. Series from sources Vertika doesn't
//! have (and local ones) are skipped and counted.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use rusqlite::{Connection, params};

use crate::db;
use crate::sources::path_for;

/// One protobuf field: number and value.
enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut r = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        r |= u64::from(x & 0x7f) << shift;
        if x < 0x80 {
            return Some(r);
        }
    }
    None
}

/// The fields of one message, in order (`None` if it is malformed).
fn fields(b: &[u8]) -> Option<Vec<(u64, Value<'_>)>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let key = varint(b, &mut i)?;
        let v = match key & 7 {
            0 => Value::Int(varint(b, &mut i)?),
            1 => {
                let end = i.checked_add(8)?;
                let slice = b.get(i..end)?;
                i = end;
                Value::Int(u64::from_le_bytes(slice.try_into().ok()?))
            }
            2 => {
                let n = usize::try_from(varint(b, &mut i)?).ok()?;
                let end = i.checked_add(n)?;
                let slice = b.get(i..end)?;
                i = end;
                Value::Bytes(slice)
            }
            5 => {
                let end = i.checked_add(4)?;
                let slice = b.get(i..end)?;
                i = end;
                Value::Fixed32(u32::from_le_bytes(slice.try_into().ok()?))
            }
            _ => return None,
        };
        out.push((key >> 3, v));
    }
    Some(out)
}

#[derive(Default)]
struct Msg<'a> {
    ints: HashMap<u64, u64>,
    fixed: HashMap<u64, u32>,
    bytes: HashMap<u64, Vec<&'a [u8]>>,
}

impl<'a> Msg<'a> {
    fn parse(b: &'a [u8]) -> Option<Self> {
        let mut m = Msg::default();
        for (n, v) in fields(b)? {
            match v {
                Value::Int(x) => {
                    m.ints.insert(n, x);
                }
                Value::Fixed32(x) => {
                    m.fixed.insert(n, x);
                }
                Value::Bytes(x) => m.bytes.entry(n).or_default().push(x),
            }
        }
        Some(m)
    }

    fn str(&self, n: u64) -> Option<String> {
        self.bytes.get(&n)?.first().map(|b| String::from_utf8_lossy(b).into_owned())
    }

    fn all(&self, n: u64) -> &[&'a [u8]] {
        self.bytes.get(&n).map_or(&[], |v| v.as_slice())
    }

    fn int(&self, n: u64) -> Option<u64> {
        self.ints.get(&n).copied()
    }
}

/// Vertika's source id for a Suwayomi source name.
fn source_id(name: &str) -> Option<&'static str> {
    Some(match name {
        "Asura Scans" => "asura",
        "Drake Scans" => "drake",
        "Flame Comics" => "flame",
        "TCB Scans" => "tcb",
        "QiScans" => "qiscans",
        "StoneScape" => "stonescape",
        "Thunder Scans" => "thunder",
        "Vortex Scans" => "vortex",
        "Webtoons.com" | "Webtoons" => "webtoons",
        "Kodoku Studio" | "Kodoku" => "kodoku",
        n if n.starts_with("ManhuaPlus") => "manhuaplus",
        _ => return None,
    })
}

/// Turns a Keiyoushi series URL into the key Vertika's adapter uses.
fn series_key(source: &str, url: &str) -> String {
    let url = url.trim();
    match source {
        // "absolute-domination#394" -> "/series/absolute-domination"
        "vortex" => format!("/series/{}", url.split('#').next().unwrap_or(url).trim_matches('/')),
        // "4190634673-eleceed" -> "/series/4190634673-eleceed"
        "qiscans" if !url.starts_with('/') && !url.starts_with("series/") => format!("/series/{url}"),
        // "/comics/title/" -> "/comics/title"
        "thunder" => format!("/{}", url.trim_matches('/')),
        // The old WordPress site's "/manga/title/" (or the new site's
        // "/series/comic/title") -> "/series/comic/title"
        "drake" => format!("/series/comic/{}", url.trim_matches('/').rsplit('/').next().unwrap_or(url)),
        _ if url.starts_with('/') => url.to_owned(),
        _ => format!("/{url}"),
    }
}

fn chapter_key(url: &str) -> String {
    if url.starts_with('/') { url.to_owned() } else { format!("/{url}") }
}

pub struct ImportResult {
    pub series: usize,
    pub chapters: usize,
    pub read: usize,
    /// Series skipped, by source name.
    pub skipped: Vec<(String, usize)>,
}

impl ImportResult {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Imported {} series ({} chapters, {} read).",
            self.series, self.chapters, self.read
        );
        if !self.skipped.is_empty() {
            let list: Vec<String> = self.skipped.iter().map(|(n, c)| format!("{n} ({c})")).collect();
            s.push_str(&format!(" Skipped sources Vertika doesn't have: {}.", list.join(", ")));
        }
        s
    }
}

/// Cap decompressed backup size so a corrupt or malicious gzip cannot OOM.
const MAX_BACKUP_BYTES: u64 = 256 * 1024 * 1024;

pub fn import_file(conn: &mut Connection, path: &Path) -> Result<ImportResult, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut data = Vec::new();
    if raw.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(&raw[..])
            .take(MAX_BACKUP_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("not a readable backup ({e})"))?;
        if data.len() as u64 > MAX_BACKUP_BYTES {
            return Err("backup is too large".into());
        }
    } else {
        if raw.len() as u64 > MAX_BACKUP_BYTES {
            return Err("backup is too large".into());
        }
        data = raw;
    }
    import(conn, &data)
}

pub fn import(conn: &mut Connection, data: &[u8]) -> Result<ImportResult, String> {
    let bad = || "not a Suwayomi / Mihon backup".to_owned();
    let backup = Msg::parse(data).ok_or_else(bad)?;
    // BackupSource: name = 1, id = 2.
    let names: HashMap<u64, String> = backup
        .all(101)
        .iter()
        .filter_map(|b| {
            let m = Msg::parse(b)?;
            Some((m.int(2)?, m.str(1)?))
        })
        .collect();
    if backup.all(1).is_empty() {
        return Err(bad());
    }
    let mut result = ImportResult { series: 0, chapters: 0, read: 0, skipped: Vec::new() };
    let mut skipped: HashMap<String, usize> = HashMap::new();
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for manga in backup.all(1) {
        let Some(m) = Msg::parse(manga) else { continue };
        let name = m.int(1).and_then(|id| names.get(&id)).cloned().unwrap_or_else(|| "Local".into());
        let (Some(source), Some(url), Some(title)) = (source_id(&name), m.str(2), m.str(3)) else {
            *skipped.entry(name).or_default() += 1;
            continue;
        };
        let series_path = path_for(source, &series_key(source, &url));
        // BackupManga: favorite = 100 (true when absent), thumbnail = 9,
        // description = 6, date added = 13 (ms).
        let in_library = m.int(100).is_none_or(|f| f != 0);
        let cover = m.str(9).map(|c| c.trim_end_matches('#').to_owned()).filter(|c| !c.is_empty());
        let added = m.int(13).map(|raw| raw as i64).filter(|ms| *ms > 0).map_or_else(db::now, |ms| ms / 1000);
        // Prepared once for the whole import (`prepare_cached`), not per series.
        tx.prepare_cached(
            "INSERT INTO series(path, title, added_at, source, cover_url, description, in_library)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
                 in_library = MAX(series.in_library, excluded.in_library),
                 missing = 0,
                 removed_at = CASE WHEN MAX(series.in_library, excluded.in_library) = 1 THEN NULL ELSE series.removed_at END,
                 cover_url = COALESCE(series.cover_url, excluded.cover_url),
                 description = COALESCE(series.description, excluded.description)",
        )
        .and_then(|mut st| st.execute(params![series_path, title, added, source, cover, m.str(6), in_library]))
        .map_err(|e| e.to_string())?;
        let series_id: db::Id = tx
            .prepare_cached("SELECT id FROM series WHERE path = ?1")
            .and_then(|mut st| st.query_row([&series_path], |r| r.get(0)))
            .map_err(|e| e.to_string())?;
        // BackupHistory: url = 1, last read = 2 (ms).
        let history: HashMap<String, i64> = m
            .all(104)
            .iter()
            .filter_map(|b| {
                let h = Msg::parse(b)?;
                let ms = h.int(2)? as i64;
                (ms > 0).then_some((h.str(1)?, ms / 1000))
            })
            .collect();
        // BackupChapter: url = 1, name = 2, read = 4, bookmark = 5,
        // last page read = 6, number = 9 (float), source order = 10 (0 = newest).
        let mut chapters: Vec<(u64, f32, Msg)> = m
            .all(16)
            .iter()
            .filter_map(|b| Msg::parse(b))
            .map(|c| (c.int(10).unwrap_or(0), c.fixed.get(&9).map_or(0.0, |f| f32::from_bits(*f)), c))
            .collect();
        // Oldest first.
        chapters.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)));
        for (i, (_, _, c)) in chapters.iter().enumerate() {
            let (Some(url), Some(name)) = (c.str(1), c.str(2)) else { continue };
            let path = path_for(source, &chapter_key(&url));
            let read = c.int(4).unwrap_or(0) != 0;
            let page = c.int(6).unwrap_or(0) as i64;
            let last = history.get(&url).copied();
            // Date fetched = 7, else date uploaded = 8 (ms): when it appeared.
            let added = c.int(7).or(c.int(8)).map(|raw| raw as i64).filter(|ms| *ms > 0).map(|ms| ms / 1000);
            tx.prepare_cached(
                "INSERT INTO chapters(series_id, path, title, sort_index, read, bookmarked, progress_page, last_read_at, added_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(path) DO UPDATE SET
                     read = MAX(chapters.read, excluded.read),
                     bookmarked = MAX(chapters.bookmarked, excluded.bookmarked),
                     -- The position goes with whichever reading is newer, so
                     -- a newer read time never comes with an older page.
                     progress_page = CASE WHEN COALESCE(excluded.last_read_at, 0) > COALESCE(chapters.last_read_at, 0)
                                            OR (chapters.last_read_at IS NULL AND chapters.progress_page = 0 AND excluded.progress_page > 0)
                                          THEN excluded.progress_page ELSE chapters.progress_page END,
                     progress_frac = CASE WHEN COALESCE(excluded.last_read_at, 0) > COALESCE(chapters.last_read_at, 0)
                                            OR (chapters.last_read_at IS NULL AND chapters.progress_page = 0 AND excluded.progress_page > 0)
                                          THEN 0.0 ELSE chapters.progress_frac END,
                     last_read_at = MAX(COALESCE(chapters.last_read_at, 0), COALESCE(excluded.last_read_at, 0)),
                     added_at = COALESCE(chapters.added_at, excluded.added_at),
                     missing = 0",
            )
            .and_then(|mut st| {
                st.execute(params![series_id, path, name.trim(), i as i64, read, c.int(5).unwrap_or(0) != 0, page, last, added])
            })
            .map_err(|e| e.to_string())?;
            result.chapters += 1;
            result.read += usize::from(read);
        }
        result.series += 1;
    }
    // The MAX above turns "never read" into 0: put the NULL back.
    tx.execute("UPDATE chapters SET last_read_at = NULL WHERE last_read_at = 0", [])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    result.skipped = skipped.into_iter().collect();
    result.skipped.sort();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_keys() {
        assert_eq!(series_key("vortex", "absolute-domination#394"), "/series/absolute-domination");
        assert_eq!(series_key("qiscans", "4190634673-eleceed"), "/series/4190634673-eleceed");
        assert_eq!(series_key("thunder", "/comics/some-title/"), "/comics/some-title");
        assert_eq!(series_key("drake", "/manga/beast-evolution/"), "/series/comic/beast-evolution");
        assert_eq!(series_key("drake", "/series/comic/beast-evolution"), "/series/comic/beast-evolution");
        assert_eq!(series_key("asura", "/series/overgeared"), "/series/overgeared");
        assert_eq!(chapter_key("series/x/chapters/chapter-1"), "/series/x/chapters/chapter-1");
        assert_eq!(source_id("ManhuaPlus (Unoriginal)"), Some("manhuaplus"));
    }

    /// A tiny hand-built backup: one source, one series, two chapters.
    #[test]
    fn imports() {
        fn field(n: u64, bytes: &[u8]) -> Vec<u8> {
            let mut v = vec![(n << 3 | 2) as u8];
            if n >= 16 {
                v = vec![((n << 3 | 2) as u8) | 0x80, (n >> 4) as u8];
            }
            v.push(bytes.len() as u8);
            v.extend_from_slice(bytes);
            v
        }
        fn int(n: u64, x: u8) -> Vec<u8> {
            if n >= 16 { vec![((n << 3) as u8) | 0x80, (n >> 4) as u8, x] } else { vec![(n << 3) as u8, x] }
        }
        let ch1 = [field(1, b"/series/1/aaa"), field(2, b"Chapter 1"), int(4, 1), int(10, 1)].concat();
        let ch2 = [field(1, b"/series/1/bbb"), field(2, b"Chapter 2"), int(6, 3), int(10, 0)].concat();
        let hist = [field(1, b"/series/1/bbb"), vec![2 << 3, 0xe8, 0x07]].concat(); // 1000 ms
        let manga = [int(1, 7), field(2, b"/series/1"), field(3, b"Test"), field(16, &ch2), field(16, &ch1), field(104, &hist)].concat();
        let source = [field(1, b"Flame Comics"), int(2, 7)].concat();
        let backup = [field(1, &manga), field(101, &source)].concat();

        let mut conn = db::open(Path::new(":memory:")).unwrap();
        let r = import(&mut conn, &backup).unwrap();
        assert_eq!((r.series, r.chapters, r.read), (1, 2, 1));
        let id = db::series_by_path(&conn, "vertika://flame/series/1").unwrap().unwrap();
        let ch = db::chapters(&conn, id).unwrap();
        assert_eq!(ch[0].title, "Chapter 1");
        assert!(ch[0].read && ch[0].last_read_at.is_none());
        assert_eq!(ch[1].progress.0, 3);
        assert_eq!(ch[1].last_read_at, Some(1));
    }
}

#[cfg(test)]
mod real {
    /// `VERTIKA_BACKUP=<file> cargo test real_backup -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_backup() {
        let path = std::env::var("VERTIKA_BACKUP").unwrap();
        let mut conn = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        let r = super::import_file(&mut conn, std::path::Path::new(&path)).unwrap();
        println!("{}", r.summary());
        for s in crate::db::list_series(&conn, None).unwrap().iter().take(80) {
            let ch = crate::db::chapters(&conn, s.id).unwrap();
            let next = ch.iter().find(|c| !c.read).map(|c| c.title.as_str()).unwrap_or("-");
            println!("{:60} {:4} ch {:4} unread  next: {next}", s.path.display(), s.chapters, s.unread);
        }
    }
}

/// Imports a backup into a throwaway database, then fetches every imported
/// series from its site and reports how many of the backup's chapters the
/// adapter lists under the same key (so read marks carry over).
pub fn check(path: &Path) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut conn = match db::open(Path::new(":memory:")) {
        Ok(c) => c,
        Err(e) => return format!("database: {e}"),
    };
    match import_file(&mut conn, path) {
        Ok(r) => {
            let _ = writeln!(out, "{}", r.summary());
        }
        Err(e) => return format!("import failed: {e}"),
    }
    let all = db::list_series(&conn, None).unwrap_or_default();
    let (mut good, mut total) = (0, 0);
    for s in all {
        total += 1;
        let p = s.path.to_string_lossy().into_owned();
        let Some((source, key)) = crate::sources::parse_path(&p) else { continue };
        let imported: Vec<String> = db::chapters(&conn, s.id)
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.path.to_string_lossy().into_owned())
            .collect();
        match source.series(&key) {
            Err(e) => {
                let _ = writeln!(out, "FAIL {p}: {e}");
            }
            Ok(d) => {
                crate::health::resolve(source.name());
                let site: std::collections::HashSet<String> =
                    d.chapters.iter().map(|c| path_for(source.id(), &c.key)).collect();
                let matched = imported.iter().filter(|k| site.contains(*k)).count();
                let missing: Vec<&String> = imported.iter().filter(|k| !site.contains(*k)).take(2).collect();
                let mark = if matched * 10 >= imported.len() * 9 { "ok  " } else { "DIFF" };
                if mark == "ok  " {
                    good += 1;
                }
                let _ = writeln!(
                    out,
                    "{mark} {p}: {matched}/{} backup chapters found ({} on site){}",
                    imported.len(),
                    site.len(),
                    if missing.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; e.g. backup {:?} vs site {:?}",
                            missing,
                            d.chapters.iter().rev().take(2).map(|c| c.key.as_str()).collect::<Vec<_>>()
                        )
                    }
                );
            }
        }
    }
    let _ = writeln!(out, "{good}/{total} series match");
    out
}
