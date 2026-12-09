//! Sites on the "Iken" theme (Vortex Scans): a JSON API at `api.<domain>`.
//! Port of Keiyoushi's `lib-multisrc/iken`.

use std::time::Duration;

use serde_json::Value;

use super::util::{chapter_number, changed, json, names, num, size_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, encode};

const PER_PAGE: u32 = 18;

pub struct Iken {
    id: &'static str,
    name: &'static str,
    base: &'static str,
    api: &'static str,
    http: Http,
}

impl Iken {
    pub fn vortex() -> Self {
        Self {
            id: "vortex",
            name: "Vortex Scans",
            base: "https://vortexscans.org",
            api: "https://api.vortexscans.org/api",
            http: Http::new(Duration::from_millis(300)),
        }
    }

    fn get(&self, path: &str) -> NetResult<Value> {
        json(self.name, &self.http.text(&format!("{}{path}", self.api), &[("Referer", self.base)])?)
    }

    fn query(&self, page: u32, extra: &str) -> NetResult<Listing> {
        let v = self.get(&format!("/query?page={page}&perPage={PER_PAGE}{extra}"))?;
        parse_query(&v, page).ok_or_else(|| changed(self.name, "series list"))
    }
}

fn is_novel(p: &Value) -> bool {
    p["isNovel"].as_bool() == Some(true) || p["seriesType"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("novel"))
}

fn series_info(p: &Value) -> Option<SeriesInfo> {
    Some(SeriesInfo {
        key: format!("/series/{}", p["slug"].as_str()?),
        title: p["postTitle"].as_str()?.trim().to_owned(),
        cover: p["featuredImage"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        description: p["postContent"].as_str().map(strip_html),
        genres: names(&p["genres"]),
        status: p["seriesStatus"].as_str().and_then(crate::db::SeriesStatus::from_site),
    })
}

pub fn parse_query(v: &Value, page: u32) -> Option<Listing> {
    let posts = v["posts"].as_array()?;
    let total = num(&v["totalCount"]).unwrap_or(0);
    Some(Listing {
        series: posts.iter().filter(|p| !is_novel(p)).filter_map(series_info).collect(),
        has_next: total > (page * PER_PAGE) as i64,
    })
}

fn locked(c: &Value) -> bool {
    c["isLocked"].as_bool() == Some(true)
        || c["isAccessible"].as_bool() == Some(false)
        || c["isPermanentlyLocked"].as_bool() == Some(true)
        || c["isTimeLocked"].as_bool() == Some(true)
        || (c["chapterPurchased"].as_bool() == Some(false) && num(&c["price"]).unwrap_or(0) != 0)
}

/// Readable chapters, oldest first. Keys carry the chapter id, which the
/// page list is fetched by.
pub fn parse_chapters(series_slug: &str, chapters: &[Value]) -> Vec<ChapterInfo> {
    let mut out: Vec<(f64, ChapterInfo)> = chapters
        .iter()
        .filter(|c| !locked(c))
        .filter_map(|c| {
            let id = num(&c["id"])?;
            let slug = c["slug"].as_str()?;
            let number = chapter_number(&c["number"]).unwrap_or_default();
            let mut title = format!("Chapter {number}");
            if let Some(t) = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                title = format!("{title} - {t}");
            }
            let date = c["createdAt"]
                .as_str()
                .or_else(|| c["created_at"].as_str())
                .and_then(super::util::parse_date);
            let order = number.parse().unwrap_or(f64::MAX);
            Some((order, ChapterInfo { key: format!("/series/{series_slug}/{slug}#{id}"), title, date }))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, c)| c).collect()
}

pub fn parse_pages(v: &Value) -> Result<Vec<PageRef>, String> {
    let ch = &v["chapter"];
    for (flag, why) in [
        ("isShortLinkLocked", "locked (short link)"),
        ("isLockedByCoins", "locked (coins required)"),
        ("isPermanentlyLocked", "permanently locked"),
    ] {
        if ch[flag].as_bool() == Some(true) {
            return Err(format!("Chapter {why}"));
        }
    }
    let mut images: Vec<(i64, PageRef)> = ch["images"]
        .as_array()
        .ok_or("no image list")?
        .iter()
        .filter_map(|i| {
            let url = i["url"].as_str()?.replace(' ', "%20");
            Some((num(&i["order"]).unwrap_or(i64::MAX), PageRef { url, size: size_of(i) }))
        })
        .collect();
    images.sort_by_key(|(o, _)| *o);
    Ok(images.into_iter().map(|(_, p)| p).collect())
}

impl Source for Iken {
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
        self.query(page, "&searchTerm=&orderBy=totalViews")
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.query(page, &format!("&searchTerm={}", encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let slug = key.trim_start_matches("/series/");
        let v = self.get(&format!("/post?postSlug={}", encode(slug)))?;
        let post = &v["post"];
        let series = series_info(post).ok_or_else(|| changed(self.name, "series"))?;
        let mut chapters = post["chapters"].as_array().cloned().unwrap_or_default();
        // The post usually lists few or no chapters; the chapters endpoint
        // has them all.
        if num(&v["totalChapterCount"]).is_none_or(|n| n > chapters.len() as i64) {
            let id = num(&post["id"]).ok_or_else(|| changed(self.name, "series id"))?;
            let all = self.get(&format!("/chapters?postId={id}"))?;
            if let Some(list) = all["post"]["chapters"].as_array()
                && list.len() > chapters.len()
            {
                chapters = list.clone();
            }
        }
        Ok(SeriesDetails { series: SeriesInfo { key: key.to_owned(), ..series }, chapters: parse_chapters(slug, &chapters) })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let id = chapter_key.rsplit_once('#').map(|(_, id)| id).ok_or_else(|| changed(self.name, "chapter id"))?;
        let v = self.get(&format!("/chapter?chapterId={id}"))?;
        parse_pages(&v).map_err(|e| NetError::Other(format!("{}: {e}", self.name)))
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", self.base)], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::fixture_json;
    use super::*;

    #[test]
    fn parses_series_genres() {
        let v = fixture_json("vortex-series.json");
        let s = series_info(&v["post"]).unwrap();
        assert_eq!(s.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(&s.genres[..3], ["Shounen", "Comedy", "Adventure"]);
    }

    #[test]
    fn parses_query() {
        let l = parse_query(&fixture_json("vortex-popular.json"), 1).unwrap();
        assert_eq!(l.series.len(), 18);
        assert!(l.has_next);
        assert_eq!(l.series[0].key, "/series/reality-quest-2");
        assert_eq!(l.series[0].title, "Reality Quest");
        assert!(l.series[0].cover.as_deref().unwrap().starts_with("https://storage.vortexscans.org/"));
        let s = parse_query(&fixture_json("vortex-search.json"), 1).unwrap();
        assert!(!s.has_next);
        assert!(s.series.iter().any(|s| s.title == "Reality Quest"));
    }

    #[test]
    fn parses_chapters() {
        let v = fixture_json("vortex-chapters.json");
        let ch = parse_chapters("reality-quest-2", v["post"]["chapters"].as_array().unwrap());
        assert_eq!(ch.len(), 239);
        assert_eq!(ch[0].title, "Chapter 1");
        assert!(ch[0].key.starts_with("/series/reality-quest-2/chapter-1-cqixkoid#"));
        assert_eq!(ch.last().unwrap().key, "/series/reality-quest-2/chapter-227#34271");
        assert_eq!(ch.last().unwrap().date.as_deref(), Some("2026-10-21"));
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(&fixture_json("vortex-chapter.json")).unwrap();
        assert_eq!(p.len(), 45);
        assert!(p[0].url.contains("page-0001_01"), "{}", p[0].url);
        assert_eq!(p[0].size, Some((800, 5000)));
    }
}
