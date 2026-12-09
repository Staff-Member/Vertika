//! StoneScape (stonescape.xyz): a JSON API on the site itself. Port of
//! Keiyoushi's `en/stonescape`.

use std::time::Duration;

use serde_json::Value;

use super::util::{changed, json, names, num, size_of, str_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, encode};

const BASE: &str = "https://stonescape.xyz";

pub struct StoneScape {
    http: Http,
}

impl StoneScape {
    pub fn new() -> Self {
        Self { http: Http::new(Duration::from_millis(300)) }
    }

    fn get(&self, path: &str) -> NetResult<Value> {
        json("StoneScape", &self.http.text(&format!("{BASE}/api{path}"), &[("Referer", "https://stonescape.xyz/")])?)
    }

    fn list(&self, path: &str) -> NetResult<Listing> {
        parse_list(&self.get(path)?).ok_or_else(|| changed("StoneScape", "series list"))
    }
}

/// Relative URLs on the site are made absolute.
fn site_url(u: &str) -> String {
    // Also right for `//cdn...` and paths without a leading slash.
    crate::net::absolute(BASE, u)
}

fn series_info(s: &Value) -> Option<SeriesInfo> {
    Some(SeriesInfo {
        key: format!("/series/{}", s["slug"].as_str()?),
        title: s["title"].as_str()?.trim().to_owned(),
        cover: s["coverUrl"].as_str().filter(|c| !c.is_empty()).map(site_url),
        description: s["description"].as_str().map(strip_html),
        genres: names(&s["genres"]),
        status: s["publicationStatus"].as_str().and_then(crate::db::SeriesStatus::from_site),
    })
}

pub fn parse_list(v: &Value) -> Option<Listing> {
    let data = v["data"].as_array()?;
    let p = &v["pagination"];
    Some(Listing {
        series: data.iter().filter_map(series_info).collect(),
        has_next: num(&p["page"]).unwrap_or(1) < num(&p["totalPages"]).unwrap_or(1),
    })
}

/// "12.0" -> "12".
fn format_number(s: &str) -> String {
    s.parse::<f64>().map_or_else(|_| s.to_owned(), |n| format!("{n}"))
}

/// Chapters, oldest first (the site lists newest first).
pub fn parse_chapters(slug: &str, v: &Value) -> Vec<ChapterInfo> {
    let mut out: Vec<(f64, ChapterInfo)> = v["chapters"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|c| c["locked"].as_bool() != Some(true))
        .filter_map(|c| {
            let id = str_of(&c["chapterId"])?;
            let number = format_number(&str_of(&c["chapterNumber"])?);
            let mut title = format!("Chapter {number}");
            if let Some(t) = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                title = format!("{title} - {t}");
            }
            let date = c["publishedAt"]
                .as_str()
                .or_else(|| c["createdAt"].as_str())
                .and_then(super::util::parse_date);
            let order = number.parse().unwrap_or(f64::MAX);
            Some((order, ChapterInfo { key: format!("/series/{slug}/ch-{number}#{id}"), title, date }))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, c)| c).collect()
}

pub fn parse_pages(v: &Value) -> Vec<PageRef> {
    let list = v["pages"].as_array().filter(|a| !a.is_empty()).or(v["images"].as_array());
    let mut pages: Vec<(i64, PageRef)> = list
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let n = num(&p["pageNumber"]).filter(|n| *n > 0).unwrap_or(i as i64 + 1);
            Some((n, PageRef { url: site_url(p["url"].as_str()?), size: size_of(p) }))
        })
        .collect();
    pages.sort_by_key(|(n, _)| *n);
    pages.into_iter().map(|(_, p)| p).collect()
}

impl Source for StoneScape {
    fn id(&self) -> &'static str {
        "stonescape"
    }

    fn name(&self) -> &'static str {
        "StoneScape"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        self.list(&format!("/series/popular?page={page}&period=week&contentType=manhwa&limit=24"))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(&format!("/series?page={page}&limit=24&contentType=manhwa&search={}", encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let slug = key.trim_start_matches("/series/");
        let details = self.get(&format!("/series/by-slug/{slug}"))?;
        let series = series_info(&details).ok_or_else(|| changed("StoneScape", "series"))?;
        let chapters = self.get(&format!("/series/by-slug/{slug}/chapters"))?;
        Ok(SeriesDetails {
            series: SeriesInfo { key: key.to_owned(), ..series },
            chapters: parse_chapters(slug, &chapters),
        })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let id = chapter_key.rsplit_once('#').map(|(_, id)| id).ok_or_else(|| changed("StoneScape", "chapter id"))?;
        let v = self.get(&format!("/chapters/{id}/pages"))?;
        let pages = parse_pages(&v);
        if pages.is_empty() {
            // A list that came back empty is a chapter with nothing to read
            // (locked, or not uploaded yet), not a change in the site.
            if v["pages"].is_array() || v["images"].is_array() {
                return Err(NetError::Other(format!("StoneScape: chapter {chapter_key} has no pages")));
            }
            return Err(changed("StoneScape", "chapter pages"));
        }
        Ok(pages)
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", "https://stonescape.xyz/")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::fixture_json;
    use super::*;

    #[test]
    fn parses_series_genres() {
        let s = series_info(&fixture_json("stone-series.json")).unwrap();
        assert_eq!(s.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(&s.genres[..2], ["action", "comedy"]);
    }

    #[test]
    fn parses_list() {
        let v = fixture_json("stone-popular.json");
        let l = parse_list(&v).unwrap();
        assert_eq!(l.series.len(), 20);
        assert_eq!(l.series[0].key, "/series/plaything");
        assert_eq!(l.series[0].cover.as_deref(), Some("https://stonescape.xyz/pub/covers/dfccc982-dc11-404f-ac74-2409438bfe4d.gif"));
        let s = parse_list(&fixture_json("stone-search.json")).unwrap();
        assert_eq!(s.series[0].title, "Plaything");
        assert!(!s.has_next);
    }

    #[test]
    fn parses_chapters() {
        let ch = parse_chapters("plaything", &fixture_json("stone-chapters.json"));
        assert_eq!(ch.len(), 80);
        assert_eq!(ch[0].key, "/series/plaything/ch-1#16cc2d54-0d33-4349-a90e-d3553a6da062");
        assert_eq!(ch[0].title, "Chapter 1");
        assert_eq!(ch[0].date.as_deref(), Some("2026-02-26"));
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(&fixture_json("stone-chapter.json"));
        assert_eq!(p.len(), 25);
        assert!(p[0].url.starts_with("https://stonescape.xyz/pub/public-content/"));
        assert_eq!(p[0].size, Some((690, 1259)));
    }
}
