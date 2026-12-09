//! Sites on the "EZManhwa" theme (QiScans): a paged JSON API. Port of
//! Keiyoushi's `lib-multisrc/ezmanhwa` and `en/qiscans`.

use std::time::Duration;

use serde_json::Value;

use super::util::{chapter_number, changed, json, names, num, size_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, encode};

pub struct EzManhwa {
    id: &'static str,
    name: &'static str,
    base: &'static str,
    api: &'static str,
    http: Http,
}

const HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/json, text/plain, */*"),
    ("Sec-Fetch-Dest", "empty"),
    ("Sec-Fetch-Mode", "cors"),
    ("Sec-Fetch-Site", "same-site"),
];

impl EzManhwa {
    pub fn qiscans() -> Self {
        Self {
            id: "qiscans",
            name: "QiScans",
            base: "https://qimanga.com",
            api: "https://api.qimanga.com/api/v1",
            http: Http::new(Duration::from_millis(300)),
        }
    }

    fn get(&self, path: &str) -> NetResult<Value> {
        let referer = format!("{}/", self.base);
        let mut headers = HEADERS.to_vec();
        headers.push(("Referer", &referer));
        json(self.name, &self.http.text(&format!("{}{path}", self.api), &headers)?)
    }

    fn list(&self, path: &str) -> NetResult<Listing> {
        parse_list(&self.get(path)?).ok_or_else(|| changed(self.name, "series list"))
    }
}

fn series_info(s: &Value) -> Option<SeriesInfo> {
    Some(SeriesInfo {
        key: format!("/series/{}", s["slug"].as_str()?),
        title: s["title"].as_str()?.trim().to_owned(),
        cover: s["cover"].as_str().filter(|c| !c.is_empty()).map(str::to_owned),
        description: s["description"].as_str().map(strip_html),
        genres: names(&s["genres"]),
        status: s["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
    })
}

pub fn parse_list(v: &Value) -> Option<Listing> {
    let data = v["data"].as_array()?;
    Some(Listing {
        series: data
            .iter()
            .filter(|s| s["type"].as_str() != Some("NOVEL"))
            .filter_map(series_info)
            .collect(),
        has_next: num(&v["current"]).unwrap_or(1) < num(&v["totalPages"]).unwrap_or(1),
    })
}

/// "Chapter 12 - Title", like Keiyoushi, without repeating a title that
/// already says "Chapter 12".
fn chapter_title(c: &Value) -> String {
    let number = chapter_number(&c["number"]).unwrap_or_default();
    let title = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty() && *t != number);
    match title {
        None if number.is_empty() => "Chapter".to_owned(),
        None => format!("Chapter {number}"),
        Some(t) if number.is_empty() => t.to_owned(),
        Some(t) if t.contains(&number) && t.to_lowercase().starts_with(['c', 'e']) => t.to_owned(),
        Some(t) if t.starts_with(['-', ':']) => format!("Chapter {number} {t}"),
        Some(t) => format!("Chapter {number} - {t}"),
    }
}

/// Readable chapters of one page of the chapter list (newest first there).
pub fn parse_chapters(series_slug: &str, v: &Value) -> Vec<(f64, ChapterInfo)> {
    v["data"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|c| c["requiresPurchase"].as_bool() != Some(true))
        .filter_map(|c| {
            let slug = c["slug"].as_str()?;
            // The number comes as a number or as text ("12.5").
            let order = c["number"]
                .as_f64()
                .or_else(|| c["number"].as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                .filter(|n| n.is_finite())
                .unwrap_or(-1.0);
            let date = c["createdAt"]
                .as_str()
                .or_else(|| c["created_at"].as_str())
                .and_then(super::util::parse_date);
            Some((order, ChapterInfo { key: format!("/series/{series_slug}/chapters/{slug}"), title: chapter_title(c), date }))
        })
        .collect()
}

pub fn parse_pages(v: &Value) -> Result<Vec<PageRef>, String> {
    if v["requiresPurchase"].as_bool() == Some(true) {
        return Err("chapter requires purchase".into());
    }
    let images = v["images"].as_array().ok_or("no images (the chapter may be locked)")?;
    let mut pages: Vec<(i64, PageRef)> = images
        .iter()
        .enumerate()
        .filter_map(|(n, i)| {
            let order = num(&i["order"]).unwrap_or(n as i64);
            Some((order, PageRef { url: i["url"].as_str()?.replace(' ', "%20"), size: size_of(i) }))
        })
        .collect();
    pages.sort_by_key(|(o, _)| *o);
    Ok(pages.into_iter().map(|(_, p)| p).collect())
}

impl Source for EzManhwa {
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
        self.list(&format!("/series?page={page}&perPage=20&sort=popular"))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(&format!("/series/search?page={page}&perPage=20&q={}", encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let slug = key.trim_start_matches("/series/");
        let details = self.get(&format!("/series/{slug}"))?;
        let series = series_info(&details).ok_or_else(|| changed(self.name, "series"))?;
        let mut chapters = Vec::new();
        let mut page = 1;
        loop {
            let v = self.get(&format!("/series/{slug}/chapters?page={page}&perPage=100&sort=desc"))?;
            chapters.extend(parse_chapters(slug, &v));
            if num(&v["current"]).unwrap_or(1) >= num(&v["totalPages"]).unwrap_or(1) || page >= 50 {
                break;
            }
            page += 1;
        }
        chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(SeriesDetails {
            series: SeriesInfo { key: key.to_owned(), ..series },
            chapters: chapters.into_iter().map(|(_, c)| c).collect(),
        })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let v = self.get(chapter_key)?;
        parse_pages(&v).map_err(|e| NetError::Other(format!("{}: {e}", self.name)))
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", &format!("{}/", self.base))], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::fixture_json;
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_list() {
        let l = parse_list(&fixture_json("qi-popular.json")).unwrap();
        assert_eq!(l.series.len(), 20);
        assert!(l.has_next);
        assert_eq!(l.series[0].key, "/series/4190634673-eleceed");
        assert_eq!(l.series[0].title, "Eleceed");
        let s = parse_list(&fixture_json("qi-search.json")).unwrap();
        assert!(!s.has_next);
        assert_eq!(s.series.len(), 3);
    }

    #[test]
    fn parses_series_and_chapters() {
        let s = series_info(&fixture_json("qi-series.json")).unwrap();
        assert_eq!(s.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(s.genres, ["Action", "Comedy", "Fantasy", "superpower"]);
        assert!(s.description.unwrap().starts_with("Jiwoo is a kind-hearted"));
        let ch = parse_chapters("4190634673-eleceed", &fixture_json("qi-chapters.json"));
        assert_eq!(ch.len(), 100);
        assert_eq!(ch[0].1.key, "/series/4190634673-eleceed/chapters/chapter-423");
        assert_eq!(ch[0].1.title, "Chapter 423");
        assert_eq!(ch[0].1.date.as_deref(), Some("2026-10-20"));
    }

    #[test]
    fn parses_pages_with_spaces() {
        let v = json!({
            "images": [
                {"order": 0, "url": "https://media.qimanga.com/file/00 SpearD-6-Cred.webp", "width": 2368, "height": 1410}
            ]
        });
        let pages = parse_pages(&v).unwrap();
        assert_eq!(pages[0].url, "https://media.qimanga.com/file/00%20SpearD-6-Cred.webp");
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(&fixture_json("qi-chapter.json")).unwrap();
        assert_eq!(p.len(), 16);
        assert!(p[0].url.ends_with("/00.webp"), "{}", p[0].url);
        assert_eq!(p[0].size, Some((800, 14375)));
    }
}
