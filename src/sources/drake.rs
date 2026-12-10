//! Drake Scans (drakecomic.net): a Next.js site. Its pages carry their
//! data in the React Server Components payload (`self.__next_f.push(...)`
//! scripts), so listings, a series' chapters and a chapter's images are read
//! from the JSON objects in there.
//!
//! Coin-locked chapters are left out. Chapters whose images the site marks
//! as protected are not read: the reader is told to open them on the site.

use std::time::Duration;

use serde_json::Value;

use super::util::{changed, chapter_number, parse_date, size_of};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, absolute, encode};

const BASE: &str = "https://drakecomic.net";
const NAME: &str = "Drake Scans";
/// Series pages list chapters 100 at a time; a series with more than this
/// many pages of them is cut off rather than fetched forever.
const MAX_CHAPTER_PAGES: u32 = 30;

pub struct Drake {
    http: Http,
}

impl Drake {
    pub fn new() -> Self {
        Self { http: Http::new(Duration::from_millis(300)) }
    }

    fn get(&self, path: &str) -> NetResult<String> {
        self.http.text(&absolute(BASE, path), &[("Referer", &format!("{BASE}/"))])
    }

    fn list(&self, path: &str) -> NetResult<Listing> {
        let html = self.get(path)?;
        parse_list(&html).ok_or_else(|| changed(NAME, "series list"))
    }
}

/// The page's Server Components payload: every `self.__next_f.push([1, "…"])`
/// string, joined.
pub fn flight(html: &str) -> String {
    const PUSH: &str = "self.__next_f.push(";
    let mut out = String::new();
    let mut rest = html;
    while let Some(at) = rest.find(PUSH) {
        rest = &rest[at + PUSH.len()..];
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if let Some(Ok(Value::Array(a))) = stream.next()
            && a.first().and_then(Value::as_i64) == Some(1)
            && let Some(s) = a.get(1).and_then(Value::as_str)
        {
            out.push_str(s);
        }
    }
    out
}

/// Every JSON value that starts where `marker` has its first `{` or `[`.
fn values_at(flight: &str, marker: &str) -> Vec<Value> {
    let Some(open) = marker.find(['{', '[']) else { return Vec::new() };
    flight
        .match_indices(marker)
        .filter_map(|(at, _)| serde_json::Deserializer::from_str(&flight[at + open..]).into_iter::<Value>().next()?.ok())
        .collect()
}

/// The number right after `key` (e.g. `"totalPages":`), first occurrence.
fn number_after(flight: &str, key: &str) -> Option<u32> {
    let at = flight.find(key)? + key.len();
    let digits: String = flight[at..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn series_key(slug: &str) -> String {
    format!("/series/comic/{slug}")
}

fn site_url(u: &str) -> String {
    absolute(BASE, u)
}

/// Novels are listed with the comics but have no images.
fn is_novel(s: &Value) -> bool {
    s["type"].as_str().is_some_and(|t| t.to_ascii_uppercase().contains("NOVEL"))
}

fn series_info(s: &Value) -> Option<SeriesInfo> {
    if is_novel(s) {
        return None;
    }
    let slug = s["urlSlug"].as_str().or_else(|| s["slug"].as_str())?;
    Some(SeriesInfo {
        key: series_key(slug),
        title: s["title"].as_str()?.trim().to_owned(),
        cover: s["coverImage"].as_str().filter(|c| !c.is_empty()).map(site_url),
        description: s["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).map(str::to_owned),
        genres: s["genres"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|g| g["name"].as_str().or_else(|| g["genre"]["name"].as_str()))
            .map(str::to_owned)
            .collect(),
        status: s["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
    })
}

/// A listing or search page. None when the page has no listing at all (the
/// site changed); an empty listing when it has one with nothing in it.
pub fn parse_list(html: &str) -> Option<Listing> {
    let flight = flight(html);
    let snapshot = values_at(&flight, "\"initialSnapshot\":{").into_iter().next()?;
    let mut seen = std::collections::HashSet::new();
    // Series objects (ids are "drake-s-…" for older series, random for
    // newer ones); chapter and genre objects lack a urlSlug.
    let series = values_at(&flight, "{\"id\":\"")
        .iter()
        .filter(|v| v.get("urlSlug").is_some())
        .filter_map(series_info)
        .filter(|s| seen.insert(s.key.clone()))
        .collect();
    Some(Listing { series, has_next: snapshot["hasMore"].as_bool() == Some(true) })
}

/// "Chapter 12", "Chapter 12 - Title" or the site's own "Chapter …" title.
fn chapter_title(number: &str, title: Option<&str>) -> String {
    let plain = format!("Chapter {number}");
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        None => plain,
        Some(t) if t == number || t.eq_ignore_ascii_case(&plain) => plain,
        Some(t) if t.to_ascii_lowercase().starts_with("chapter") => t.to_owned(),
        Some(t) => format!("{plain} - {t}"),
    }
}

/// One page of a series' chapters: the series, its readable chapters (as
/// (number, chapter)) and how many pages of chapters there are.
pub fn parse_series_page(slug: &str, html: &str) -> Option<(SeriesInfo, Vec<(f64, ChapterInfo)>, u32)> {
    let flight = flight(html);
    let series = values_at(&flight, "\"series\":{\"id\":\"").iter().find_map(series_info)?;
    // The series' own list is the one whose chapters say how they're read
    // (similar series carry short chapter lists without that).
    let list = values_at(&flight, "\"chapters\":[{")
        .into_iter()
        .find(|l| l[0].get("contentFormat").is_some())
        .unwrap_or(Value::Array(Vec::new()));
    let chapters = list
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|c| c["isLocked"].as_bool() != Some(true) && c["hasAccess"].as_bool() != Some(false))
        .filter(|c| c["contentFormat"].as_str().is_none_or(|f| f == "IMAGES"))
        .filter_map(|c| {
            let number = chapter_number(&c["number"])?;
            let order = number.parse().unwrap_or(f64::MAX);
            Some((
                order,
                ChapterInfo {
                    key: format!("{}/chapter/{number}", series_key(slug)),
                    title: chapter_title(&number, c["title"].as_str()),
                    date: c["publishedAt"].as_str().and_then(parse_date),
                },
            ))
        })
        .collect();
    let pages = number_after(&flight, "\"totalPages\":").unwrap_or(1).max(1);
    Some((series, chapters, pages))
}

/// Why a chapter can't be read here, if the site locks or protects it.
fn unreadable(flight: &str) -> Option<&'static str> {
    if flight.contains("\"isUnlocked\":false") {
        return Some("this chapter is locked (it costs coins on the site)");
    }
    let config = values_at(flight, "\"protectionConfig\":{").into_iter().next()?;
    let on = |k: &str| config[k].as_bool() == Some(true);
    ["isProtected", "useTileEncryption", "useImageScramble", "useFragmentProtection", "useCanvasRendering"]
        .into_iter()
        .any(on)
        .then_some("the site protects this chapter's images; read it on drakecomic.net")
}

/// A chapter's images, in reading order.
pub fn parse_pages(html: &str) -> NetResult<Vec<PageRef>> {
    let flight = flight(html);
    if let Some(why) = unreadable(&flight) {
        return Err(NetError::Other(format!("{NAME}: {why}")));
    }
    let list = values_at(&flight, "\"pages\":[{").into_iter().next().ok_or_else(|| changed(NAME, "chapter pages"))?;
    let mut pages: Vec<(i64, PageRef)> = list
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|p| p["kind"].as_str().is_none_or(|k| k == "CONTENT") && p["isRedacted"].as_bool() != Some(true))
        .enumerate()
        .filter_map(|(i, p)| {
            let url = p["imageUrl"].as_str().filter(|u| !u.is_empty())?;
            Some((p["pageNumber"].as_i64().unwrap_or(i as i64), PageRef { url: site_url(url), size: size_of(p) }))
        })
        .collect();
    pages.sort_by_key(|(n, _)| *n);
    if pages.is_empty() {
        return Err(changed(NAME, "chapter pages"));
    }
    Ok(pages.into_iter().map(|(_, p)| p).collect())
}

impl Source for Drake {
    fn id(&self) -> &'static str {
        "drake"
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        self.list(&format!("/series?sort=popular&page={page}"))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(&format!("/series?q={}&page={page}", encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let slug = key.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let (series, mut chapters, total) =
            parse_series_page(slug, &self.get(key)?).ok_or_else(|| changed(NAME, "series"))?;
        for page in 2..=total.min(MAX_CHAPTER_PAGES) {
            let html = self.get(&format!("{key}?page={page}"))?;
            let (_, more, _) = parse_series_page(slug, &html).ok_or_else(|| changed(NAME, "series"))?;
            chapters.extend(more);
        }
        chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
        chapters.dedup_by(|a, b| a.1.key == b.1.key);
        Ok(SeriesDetails { series, chapters: chapters.into_iter().map(|(_, c)| c).collect() })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        parse_pages(&self.get(chapter_key)?)
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", &format!("{BASE}/"))], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::util::fixture;

    #[test]
    fn popular_lists_series_with_covers() {
        let l = parse_list(&fixture("drake-popular.html")).unwrap();
        assert_eq!(l.series.len(), 24);
        assert!(l.has_next);
        let s = &l.series[0];
        assert!(s.key.starts_with("/series/comic/"), "{}", s.key);
        assert!(!s.title.is_empty());
        assert!(s.cover.as_deref().is_some_and(|c| c.starts_with("https://drakecomic.net/uploads/series/")));
        let keys: std::collections::HashSet<_> = l.series.iter().map(|s| &s.key).collect();
        assert_eq!(keys.len(), l.series.len());
    }

    #[test]
    fn search_finds_the_query() {
        let l = parse_list(&fixture("drake-search.html")).unwrap();
        // Older ("drake-s-…") and newer (random id) series both count.
        assert_eq!(l.series.len(), 6);
        assert!(!l.has_next);
        assert!(l.series.iter().any(|s| s.key == "/series/comic/maxed-strength-necromancer"));
    }

    #[test]
    fn series_page_skips_locked_chapters() {
        let (s, chapters, pages) = parse_series_page("maxed-strength-necromancer", &fixture("drake-series.html")).unwrap();
        assert_eq!(s.title, "Maxed Strength Necromancer");
        assert_eq!(s.key, "/series/comic/maxed-strength-necromancer");
        assert_eq!(s.status, Some(crate::db::SeriesStatus::Ongoing));
        assert!(s.genres.contains(&"Action".to_owned()));
        assert!(s.description.as_deref().is_some_and(|d| d.starts_with("Qiao Yu")));
        assert_eq!(pages, 2);
        let last = &chapters.last().unwrap().1;
        // 156 and 157 cost coins.
        assert_eq!(last.key, "/series/comic/maxed-strength-necromancer/chapter/155");
        assert_eq!(last.title, "Chapter 155");
        assert_eq!(last.date.as_deref(), Some("2026-11-25"));
        assert!(chapters.iter().all(|(n, _)| (101.0..=155.0).contains(n)));
    }

    #[test]
    fn chapter_pages_in_order() {
        let p = parse_pages(&fixture("drake-chapter.html")).unwrap();
        assert_eq!(p.len(), 21);
        assert!(p[0].url.starts_with("https://drakecomic.net/uploads/series/maxed-strength-necromancer/0155/p-"));
        assert_eq!(p[0].size, Some((800, 10000)));
    }

    #[test]
    fn protected_or_locked_chapters_are_not_read() {
        let html = fixture("drake-chapter.html");
        let protected = html.replace("\\\"useTileEncryption\\\":false", "\\\"useTileEncryption\\\":true");
        assert_ne!(protected, html, "fixture changed shape");
        assert!(parse_pages(&protected).unwrap_err().to_string().contains("drakecomic.net"));
        let locked = html.replace("\\\"isUnlocked\\\":true", "\\\"isUnlocked\\\":false");
        assert_ne!(locked, html, "fixture changed shape");
        assert!(parse_pages(&locked).unwrap_err().to_string().contains("locked"));
    }

    #[test]
    fn chapter_titles() {
        assert_eq!(chapter_title("12", Some("12")), "Chapter 12");
        assert_eq!(chapter_title("12", Some("Chapter 12")), "Chapter 12");
        assert_eq!(chapter_title("12.5", None), "Chapter 12.5");
        assert_eq!(chapter_title("40", Some("The Return")), "Chapter 40 - The Return");
        assert_eq!(chapter_title("1", Some("Chapter 1: Prologue")), "Chapter 1: Prologue");
    }
}
