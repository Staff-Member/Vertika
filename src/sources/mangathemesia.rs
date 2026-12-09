//! Sites on the WordPress "MangaThemesia" theme (Thunder Scans): plain HTML,
//! with the page list in an inline `ts_reader.run({...})` script. Port of
//! Keiyoushi's `lib-multisrc/mangathemesia` (`MangaThemesiaAlt`) and
//! `en/thunderscans`.
//!
//! Series URLs carry a random numeric prefix that the site changes now and
//! then (`/comics/0086250808-some-title/`). Keys drop it, and the current URL
//! is looked up from listings or the site's A-Z list when needed.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use scraper::{ElementRef, Html};
use serde_json::Value;

use super::util::{changed, full_size, text};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, absolute, encode};

pub struct MangaThemesia {
    id: &'static str,
    name: &'static str,
    base: &'static str,
    /// The series directory, e.g. "/comics".
    dir: &'static str,
    http: Http,
    /// Permanent series key -> current URL path.
    urls: Mutex<HashMap<String, String>>,
    /// When the A-Z list (every series, one big page) was last fetched:
    /// not again within `AZ_COOLDOWN`, however many lookups miss it.
    az_fetched: Mutex<Option<std::time::Instant>>,
}

const AZ_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(10 * 60);

impl MangaThemesia {
    pub fn thunder() -> Self {
        Self {
            id: "thunder",
            name: "Thunder Scans",
            base: "https://en-thunderscans.com",
            dir: "/comics",
            http: Http::new(Duration::from_millis(300)),
            urls: Mutex::new(HashMap::new()),
            az_fetched: Mutex::new(None),
        }
    }

    fn get(&self, path: &str) -> NetResult<String> {
        self.http.text(&absolute(self.base, path), &[("Referer", &format!("{}/", self.base))])
    }

    fn list(&self, path: &str) -> NetResult<Listing> {
        let (listing, urls) = parse_list(self.base, self.dir, &self.get(path)?);
        self.urls.lock().unwrap().extend(urls);
        Ok(listing)
    }

    /// The series' current URL path.
    fn series_url(&self, key: &str) -> NetResult<String> {
        if let Some(u) = self.urls.lock().unwrap().get(key) {
            return Ok(u.clone());
        }
        if self.az_fresh() {
            // Not in a list fetched just now: the key itself may still work.
            return Ok(format!("{key}/"));
        }
        let all = parse_az_list(self.base, self.dir, &self.get(&format!("{}/list-mode/", self.dir))?);
        *self.az_fetched.lock().unwrap() = Some(std::time::Instant::now());
        let mut urls = self.urls.lock().unwrap();
        urls.extend(all);
        // Not listed: the key itself may still work.
        Ok(urls.get(key).cloned().unwrap_or_else(|| format!("{key}/")))
    }

    /// The A-Z list was fetched within `AZ_COOLDOWN`.
    fn az_fresh(&self) -> bool {
        self.az_fetched.lock().unwrap().is_some_and(|t| t.elapsed() < AZ_COOLDOWN)
    }
}

/// "/comics/0086250808-title/" -> "/comics/title".
pub fn permanent_key(path: &str) -> String {
    let path = path.trim_end_matches('/');
    let (dir, slug) = path.rsplit_once('/').unwrap_or(("", path));
    let slug = match slug.split_once('-') {
        Some((n, rest)) if n.len() >= 6 && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => slug,
    };
    format!("{dir}/{slug}")
}

fn path_of(base: &str, href: &str) -> String {
    crate::net::site_path(base, href)
}

fn img_src(img: ElementRef) -> Option<String> {
    let a = img.value();
    a.attr("data-lazy-src")
        .or(a.attr("data-src"))
        .or_else(|| a.attr("srcset").and_then(|s| s.split_whitespace().next()))
        .or(a.attr("src"))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("data:"))
        .map(str::to_owned)
}

/// A listing page, plus the current URL of each series on it.
pub fn parse_list(base: &str, dir: &str, html: &str) -> (Listing, Vec<(String, String)>) {
    let doc = Html::parse_document(html);
    let (a_sel, title_sel, img_sel) = (crate::css!("a[href]"), crate::css!(".bigor .tt, h3 a"), crate::css!("img"));
    let mut urls = Vec::new();
    let series = doc
        .select(crate::css!("div.listupd .bs .bsx"))
        .filter_map(|card| {
            let a = card.select(a_sel).next()?;
            let path = path_of(base, a.value().attr("href")?);
            if !path.starts_with(dir) {
                return None;
            }
            let key = permanent_key(&path);
            let title = card
                .select(title_sel)
                .next()
                .map(text)
                .filter(|t| !t.is_empty())
                .or_else(|| a.value().attr("title").map(str::to_owned))?;
            urls.push((key.clone(), path));
            Some(SeriesInfo {
                key,
                title,
                cover: card.select(img_sel).next().and_then(img_src).map(|s| full_size(&absolute(base, &s))),
                description: None,
                genres: Vec::new(),
                status: None,
            })
        })
        .collect();
    let has_next = doc.select(crate::css!("a.next.page-numbers, .hpage a.r")).next().is_some();
    (Listing { series, has_next }, urls)
}

/// The site's A-Z list: permanent key -> current URL path of every series.
pub fn parse_az_list(base: &str, dir: &str, html: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    doc.select(crate::css!("div.soralist ul li a.series"))
        .filter_map(|a| {
            let path = path_of(base, a.value().attr("href")?);
            path.starts_with(dir).then(|| (permanent_key(&path), path))
        })
        .collect()
}

pub fn parse_series(base: &str, key: &str, html: &str) -> Option<SeriesDetails> {
    let doc = Html::parse_document(html);
    let title = doc.select(crate::css!("h1.entry-title")).next().map(text)?;
    let cover = doc.select(crate::css!(".thumb img")).next().and_then(img_src).map(|s| full_size(&absolute(base, &s)));
    let description = doc
        .select(crate::css!(".entry-content[itemprop=description]"))
        .next()
        .map(|e| {
            let paragraphs: Vec<String> = e.select(crate::css!("p")).map(text).filter(|p| !p.is_empty()).collect();
            if paragraphs.is_empty() { text(e) } else { paragraphs.join("\n") }
        })
        .filter(|d| !d.is_empty());
    let locked = crate::css!("a[data-bs-target='#lockedChapterModal']");
    let (a_sel, num_sel, date_sel) = (crate::css!("a"), crate::css!(".chapternum"), crate::css!(".chapterdate"));
    let mut chapters: Vec<ChapterInfo> = doc
        .select(crate::css!("div.eplister ul li"))
        .filter(|li| li.select(locked).next().is_none())
        .filter_map(|li| {
            let a = li.select(a_sel).next()?;
            let href = a.value().attr("href").filter(|h| !h.is_empty() && !h.starts_with('#'))?;
            let title = li.select(num_sel).next().map(text).filter(|t| !t.is_empty()).unwrap_or_else(|| text(a));
            let date = li.select(date_sel).next().map(text).as_deref().and_then(super::util::parse_date);
            Some(ChapterInfo { key: path_of(base, href), title, date })
        })
        .collect();
    // Newest first on the site.
    chapters.reverse();
    let genres = doc.select(crate::css!(".mgen a, .seriestugenre a")).map(text).filter(|g| !g.is_empty()).collect();
    // The series' own status comes first (related series' cards repeat it
    // further down); the theme's older layouts put it in an info table.
    let status = doc
        .select(crate::css!("div.status i, .tsinfo .imptdt i, .infotable td:last-child"))
        .map(text)
        .find_map(|t| crate::db::SeriesStatus::from_site(&t));
    Some(SeriesDetails { series: SeriesInfo { key: key.to_owned(), title, cover, description, genres, status }, chapters })
}

pub fn parse_pages(base: &str, html: &str) -> Vec<String> {
    if let Some(start) = html.find("ts_reader.run(")
        && let Some(Ok(v)) =
            serde_json::Deserializer::from_str(&html[start + "ts_reader.run(".len()..]).into_iter::<Value>().next()
    {
        let sources = v["sources"].as_array().map(|a| a.as_slice()).unwrap_or_default();
        let default = v["defaultSource"].as_str();
        let chosen = sources.iter().find(|s| s["source"].as_str() == default).or(sources.first());
        if let Some(images) = chosen.and_then(|s| s["images"].as_array()) {
            let urls: Vec<String> = images.iter().filter_map(|i| i.as_str()).map(|u| absolute(base, u.trim())).collect();
            if !urls.is_empty() {
                return urls;
            }
        }
    }
    let doc = Html::parse_document(html);
    doc.select(crate::css!("div#readerarea img"))
        .filter_map(img_src)
        .filter(|s| !s.ends_with("readerarea.svg"))
        .map(|s| absolute(base, &s))
        .collect()
}

impl Source for MangaThemesia {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn site(&self) -> &str {
        self.base
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        self.list(&format!("{}/?page={page}&order=popular", self.dir))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(&format!("{}/?title={}&page={page}", self.dir, encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let mut url = self.series_url(key)?;
        let html = match self.get(&url) {
            // The random prefix changed since it was looked up: look again
            // (unless the list was fetched moments ago: then it's just gone).
            Err(NetError::Status(404, u)) => {
                if self.az_fresh() {
                    return Err(NetError::Status(404, u));
                }
                self.urls.lock().unwrap().clear();
                url = self.series_url(key)?;
                self.get(&url)?
            }
            r => r?,
        };
        parse_series(self.base, key, &html).ok_or_else(|| changed(self.name, "series"))
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let pages = parse_pages(self.base, &self.get(chapter_key)?);
        if pages.is_empty() {
            return Err(NetError::Other(format!("{}: no pages found (the chapter may be locked)", self.name)));
        }
        Ok(pages.into_iter().map(|url| PageRef { url, size: None }).collect())
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", &format!("{}/", self.base))], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::fixture;
    use super::*;

    const BASE: &str = "https://en-thunderscans.com";

    #[test]
    fn strips_random_prefix() {
        assert_eq!(permanent_key("/comics/0086250808-i-got-the-weakest-class-dragon-tamer/"), "/comics/i-got-the-weakest-class-dragon-tamer");
        assert_eq!(permanent_key("/comics/solo-leveling/"), "/comics/solo-leveling");
        assert_eq!(permanent_key("/comics/86-eighty-six/"), "/comics/86-eighty-six");
    }

    #[test]
    fn parses_list() {
        let (l, urls) = parse_list(BASE, "/comics", &fixture("thunder-popular.html"));
        assert!(l.series.len() >= 20, "{}", l.series.len());
        assert!(l.has_next);
        let s = &l.series[0];
        assert_eq!(s.key, "/comics/i-got-the-weakest-class-dragon-tamer");
        assert_eq!(s.title, "I Got The Weakest Class, Dragon Tamer!?");
        assert_eq!(
            s.cover.as_deref(),
            Some("https://en-thunderscans.com/wp-content/uploads/2024/01/2024-06-14-06-20-02-1718389202359.jpg")
        );
        assert_eq!(full_size("https://x.org/a/b-c-2x.png"), "https://x.org/a/b-c-2x.png");
        assert_eq!(urls[0].1, "/comics/0086250808-i-got-the-weakest-class-dragon-tamer/");
        let (s, _) = parse_list(BASE, "/comics", &fixture("thunder-search.html"));
        assert!(s.series.iter().any(|s| s.title.contains("Weakest")));
    }

    #[test]
    fn parses_az_list() {
        let all = parse_az_list(BASE, "/comics", &fixture("thunder-list.html"));
        assert!(all.len() > 100, "{}", all.len());
        assert!(all.iter().any(|(k, u)| k == "/comics/i-got-the-weakest-class-dragon-tamer" && u.contains("0086250808")));
    }

    #[test]
    fn parses_series() {
        let d = parse_series(BASE, "/comics/x", &fixture("thunder-series.html")).unwrap();
        assert_eq!(d.series.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(d.series.title, "I Got The Weakest Class, Dragon Tamer!?");
        assert_eq!(d.series.genres, ["Action", "Adventure", "Fantasy", "superpower", "System"]);
        assert!(d.series.description.unwrap().starts_with("Combining reality"));
        assert!(d.series.cover.unwrap().ends_with(".jpg"));
        assert_eq!(d.chapters.len(), 298);
        assert_eq!(d.chapters[0].title, "Chapter 1");
        assert_eq!(d.chapters[0].key, "/1482765166-i-got-the-weakest-class-dragon-tamer-1/");
        assert_eq!(d.chapters[297].key, "/i-got-the-weakest-class-dragon-tamer-chapter-298/");
        assert_eq!(d.chapters[297].date.as_deref(), Some("2026-10-17"));
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(BASE, &fixture("thunder-chapter.html"));
        assert_eq!(p.len(), 7);
        assert!(p[0].starts_with("https://en-thunderscans.com/wp-content/uploads/manga/"));
    }
}
