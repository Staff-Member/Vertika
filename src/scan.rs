//! Finds series and chapters on disk.
//!
//! A *chapter* is a folder that directly contains images, or a comic archive
//! file. A *series* is the folder that holds chapters. This covers
//! `Library/Series/Chapter`, deeper layouts such as Suwayomi's
//! `downloads/mangas/Source/Series/Chapter`, and loose archives.

use std::fs;
use std::path::{Path, PathBuf};

use crate::source::{is_archive, is_image, natural_cmp};

/// How many folder levels below a library folder are searched.
const MAX_DEPTH: usize = 6;

#[derive(Clone, Debug)]
pub struct ScannedChapter {
    pub path: PathBuf,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct ScannedSeries {
    pub path: PathBuf,
    pub title: String,
    pub chapters: Vec<ScannedChapter>,
    /// Genres from the series' own metadata (see `genres_of`).
    pub genres: Vec<String>,
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

fn title_of(p: &Path) -> String {
    if p.is_file() {
        p.file_stem().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
    } else {
        name_of(p)
    }
}

/// True for cover metadata files (`cover.jpg`, `folder.png`, etc.) that sit
/// inside series folders (e.g. Mihon/Suwayomi local libraries) and should not
/// make a series folder look like a leaf chapter.
fn is_cover_image(name: &str) -> bool {
    let Some((stem, _)) = name.rsplit_once('.') else { return false };
    stem.eq_ignore_ascii_case("cover") || stem.eq_ignore_ascii_case("folder")
}

/// An entry's file type, following a symbolic link (or junction) to what it
/// points at, as `scan_series` does through `Path::is_dir`; a broken one is
/// `None`. Folder depth stays capped by `walk`, so a link loop ends.
fn entry_kind(e: &fs::DirEntry) -> Option<fs::FileType> {
    let ft = e.file_type().ok()?;
    if ft.is_symlink() { fs::metadata(e.path()).ok().map(|m| m.file_type()) } else { Some(ft) }
}

/// True when the folder directly contains at least one page image (ignoring
/// `cover.*`/`folder.*` when the folder also contains subdirectories or archives).
pub fn has_images(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else { return false };
    let mut any_image = false;
    let mut non_cover_image = false;
    let mut has_children = false;
    for e in rd.filter_map(|e| e.ok()) {
        let Some(ft) = entry_kind(&e) else { continue };
        let name = e.file_name();
        let name = name.to_string_lossy();
        if ft.is_dir() {
            has_children = true;
        } else if ft.is_file() {
            if is_archive(&name) {
                has_children = true;
            } else if is_image(&name) {
                any_image = true;
                if !is_cover_image(&name) {
                    non_cover_image = true;
                }
            }
        }
    }
    if has_children { non_cover_image } else { any_image }
}

/// Scans a library folder for series.
pub fn scan_root(root: &Path) -> Vec<ScannedSeries> {
    let mut out = Vec::new();
    if has_images(root) {
        // The library folder is itself a chapter: treat its parent as the series.
        if let Some(parent) = root.parent() {
            out.extend(scan_series(parent));
        }
        return out;
    }
    let mut visited = std::collections::HashSet::new();
    visited.insert(fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()));
    walk(root, 0, &mut visited, &mut out);
    out.sort_by(|a, b| natural_cmp(&a.title, &b.title));
    out
}

fn walk(dir: &Path, depth: usize, visited: &mut std::collections::HashSet<PathBuf>, out: &mut Vec<ScannedSeries>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut chapters = Vec::new();
    let mut subdirs = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        let Some(ft) = entry_kind(&e) else { continue };
        if ft.is_dir() {
            let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !visited.insert(canon) {
                continue;
            }
            if has_images(&path) {
                chapters.push(path);
            } else {
                subdirs.push(path);
            }
        } else if ft.is_file() && is_archive(&e.file_name().to_string_lossy()) {
            chapters.push(path);
        }
    }
    if !chapters.is_empty() {
        out.push(series_from(dir, chapters));
    }
    if depth < MAX_DEPTH {
        for d in subdirs {
            walk(&d, depth + 1, visited, out);
        }
    }
}

fn series_from(dir: &Path, mut chapters: Vec<PathBuf>) -> ScannedSeries {
    chapters.sort_by(|a, b| natural_cmp(&name_of(a), &name_of(b)));
    ScannedSeries {
        path: dir.to_path_buf(),
        title: name_of(dir),
        genres: genres_of(dir, chapters.first().map(PathBuf::as_path)),
        chapters: chapters.into_iter().map(|p| ScannedChapter { title: title_of(&p), path: p }).collect(),
    }
}

/// A local series' genres, from its own metadata: Mihon's `details.json`
/// in the series folder, else the first chapter's `ComicInfo.xml` (inside
/// a CBZ/ZIP, or in a chapter folder). Empty when there is none.
pub fn genres_of(dir: &Path, first_chapter: Option<&Path>) -> Vec<String> {
    if let Ok(text) = fs::read_to_string(dir.join("details.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
    {
        let genres: Vec<String> = match &v["genre"] {
            serde_json::Value::Array(a) => a.iter().filter_map(|g| g.as_str()).map(str::to_owned).collect(),
            serde_json::Value::String(s) => split_genres(s),
            _ => Vec::new(),
        };
        if !genres.is_empty() {
            return genres;
        }
    }
    let Some(chapter) = first_chapter else { return Vec::new() };
    let xml = if chapter.is_dir() {
        fs::read_to_string(chapter.join("ComicInfo.xml")).ok()
    } else {
        comic_info_in_zip(chapter)
    };
    xml.map(|x| comic_info_genres(&x)).unwrap_or_default()
}

fn comic_info_in_zip(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = fs::File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).ok()?;
    let index = (0..zip.len()).find(|&i| {
        zip.name_for_index(i).and_then(|n| n.ok()).is_some_and(|n| n.rsplit(['/', '\\']).next().unwrap_or(&n).eq_ignore_ascii_case("ComicInfo.xml"))
    })?;
    let mut entry = zip.by_index(index).ok()?;
    let mut text = String::new();
    entry.by_ref().take(1 << 20).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The genres in a ComicInfo.xml (`<Genre>Action, Fantasy</Genre>`).
pub fn comic_info_genres(xml: &str) -> Vec<String> {
    let Some(start) = xml.find("<Genre>").map(|i| i + "<Genre>".len()) else { return Vec::new() };
    let Some(len) = xml[start..].find("</Genre>") else { return Vec::new() };
    split_genres(&xml[start..start + len].replace("&amp;", "&"))
}

fn split_genres(s: &str) -> Vec<String> {
    s.split([',', ';']).map(str::trim).filter(|g| !g.is_empty()).map(str::to_owned).collect()
}

/// Scans a single series folder (its chapters only, no deeper series).
pub fn scan_series(dir: &Path) -> Option<ScannedSeries> {
    let rd = fs::read_dir(dir).ok()?;
    let chapters: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| if p.is_dir() { has_images(p) } else { is_archive(&p.to_string_lossy()) })
        .collect();
    (!chapters.is_empty()).then(|| series_from(dir, chapters))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn reads_genres_from_comic_info() {
        let xml = "<ComicInfo><Title>x</Title><Genre>Action, Slice of Life;Drama &amp; Romance</Genre></ComicInfo>";
        assert_eq!(comic_info_genres(xml), ["Action", "Slice of Life", "Drama & Romance"]);
        assert!(comic_info_genres("<ComicInfo/>").is_empty());
        let tmp = std::env::temp_dir().join(format!("vertika-genres-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        touch(&tmp.join("Ch 1/001.jpg"));
        fs::write(tmp.join("details.json"), r#"{"title":"T","genre":["Comedy","Isekai"]}"#).unwrap();
        assert_eq!(genres_of(&tmp, Some(&tmp.join("Ch 1"))), ["Comedy", "Isekai"]);
        fs::remove_file(tmp.join("details.json")).unwrap();
        fs::write(tmp.join("Ch 1/ComicInfo.xml"), xml).unwrap();
        assert_eq!(genres_of(&tmp, Some(&tmp.join("Ch 1"))).len(), 3);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn finds_nested_series_and_archives() {
        let tmp = std::env::temp_dir().join(format!("vertika-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        touch(&tmp.join("Series A/Chapter 10/001.jpg"));
        touch(&tmp.join("Series A/Chapter 2/001.jpg"));
        touch(&tmp.join("Series B/Ch 1.cbz"));
        touch(&tmp.join("Source/Series C/Chapter 1/01.png"));
        touch(&tmp.join("Empty/notes.txt"));
        let found = scan_root(&tmp);
        let titles: Vec<&str> = found.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Series A", "Series B", "Series C"]);
        let a: Vec<&str> = found[0].chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(a, ["Chapter 2", "Chapter 10"]);
        assert_eq!(found[1].chapters[0].title, "Ch 1");
        let _ = fs::remove_dir_all(&tmp);
    }
}
