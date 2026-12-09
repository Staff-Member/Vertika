//! Flame Comics (flamecomics.xyz): a Next.js site whose JSON data routes are
//! keyed by the current build id. Port of Keiyoushi's `en/flamecomics`.
//!
//! The JSON is read loosely (numbers sometimes arrive as strings), so small
//! schema changes don't break the adapter.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use super::util::{changed, chapter_number, json, names, num, size_of, str_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, encode};

const BASE: &str = "https://flamecomics.xyz";
const CDN: &str = "https://cdn.flamecomics.xyz/uploads/images/series";

pub struct Flame {
    http: Http,
    build_id: Mutex<Option<String>>,
}

impl Flame {
    pub fn new() -> Self {
        Self {
            // Keiyoushi limits Flame to 2 requests per 2 seconds.
            http: Http::new(Duration::from_millis(1000)),
            build_id: Mutex::new(None),
        }
    }

    fn build_id(&self, failed_id: Option<&str>) -> NetResult<String> {
        {
            let cached = self.build_id.lock().unwrap();
            if let Some(id) = &*cached
                && failed_id != Some(id.as_str())
            {
                return Ok(id.clone());
            }
        }
        // Perform the network call without holding `self.build_id` so a
        // background refresh yielding to foreground cannot deadlock foreground.
        let home = self.http.text(BASE, &[])?;
        let id = parse_build_id(&home).ok_or_else(|| changed("Flame Comics", "build id"))?;
        *self.build_id.lock().unwrap() = Some(id.clone());
        Ok(id)
    }

    /// GETs `/_next/data/<build id>/<path>`, refreshing the build id once if
    /// the site was redeployed in the meantime (old ids return 404).
    fn data(&self, path: &str) -> NetResult<Value> {
        let mut failed_id: Option<String> = None;
        loop {
            let id = self.build_id(failed_id.as_deref())?;
            match self.http.text(&format!("{BASE}/_next/data/{id}/{path}"), &[]) {
                Err(NetError::Status(404, _)) if failed_id.is_none() => failed_id = Some(id),
                Err(e) => return Err(e),
                Ok(body) => {
                    let v: Value = json("Flame Comics", &body)?;
                    return Ok(v["pageProps"].clone());
                }
            }
        }
    }

    fn browse(&self) -> NetResult<Vec<SeriesInfo>> {
        let props = self.data("browse.json")?;
        let mut list: Vec<(i64, SeriesInfo)> = props["series"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| Some((num(&s["popularityRank"]).unwrap_or(i64::MAX), series_info(s)?))).collect())
            .unwrap_or_default();
        list.sort_by_key(|(rank, _)| *rank);
        Ok(list.into_iter().map(|(_, s)| s).collect())
    }
}

pub fn parse_build_id(home: &str) -> Option<String> {
    let start = home.find("\"buildId\":\"")? + "\"buildId\":\"".len();
    let len = home[start..].find('"')?;
    Some(home[start..start + len].to_owned())
}

fn series_info(s: &Value) -> Option<SeriesInfo> {
    let id = num(&s["series_id"])?;
    let cover = s["cover"].as_str().map(|c| {
        let version = str_of(&s["last_edit"]).unwrap_or_default();
        format!("{CDN}/{id}/{}?{version}", encode(c))
    });
    Some(SeriesInfo {
        key: format!("/series/{id}"),
        title: s["title"].as_str()?.to_owned(),
        cover,
        description: s["description"].as_str().map(strip_html),
        genres: names(&s["tags"]),
        status: s["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
    })
}

pub fn parse_series(key: &str, props: &Value) -> Option<SeriesDetails> {
    let mut series = series_info(&props["series"])?;
    series.key = key.to_owned();
    let mut chapters: Vec<(f64, ChapterInfo)> = props["chapters"]
        .as_array()?
        .iter()
        .filter_map(|c| {
            let series_id = num(&c["series_id"])?;
            let token = c["token"].as_str()?;
            let number = chapter_number(&c["chapter"]);
            let mut title = match &number {
                Some(n) => format!("Chapter {n}"),
                None => "Chapter".to_owned(),
            };
            if let Some(t) = c["title"].as_str().filter(|t| !t.trim().is_empty()) {
                title = format!("{title} - {}", t.trim());
            }
            let date = num(&c["release_date"]).map(super::util::epoch_to_date);
            let order = number.and_then(|n| n.parse().ok()).unwrap_or(0.0);
            Some((order, ChapterInfo { key: format!("/series/{series_id}/{token}"), title, date }))
        })
        .collect();
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(SeriesDetails {
        series,
        chapters: chapters.into_iter().map(|(_, c)| c).collect(),
    })
}

pub fn parse_pages(props: &Value) -> Option<Vec<PageRef>> {
    let ch = &props["chapter"];
    let series_id = num(&ch["series_id"])?;
    let token = ch["token"].as_str()?;
    let version = str_of(&ch["release_date"]).unwrap_or_default();
    let mut images: Vec<(i64, &Value)> = ch["images"]
        .as_object()?
        .iter()
        .map(|(k, v)| (k.parse().unwrap_or(i64::MAX), v))
        .collect();
    images.sort_by_key(|(k, _)| *k);
    Some(
        images
            .into_iter()
            .filter_map(|(_, img)| {
                let name = img["name"].as_str()?;
                Some(PageRef {
                    url: format!("{CDN}/{series_id}/{token}/{}?{version}", encode(name)),
                    size: size_of(img),
                })
            })
            .collect(),
    )
}

impl Source for Flame {
    fn id(&self) -> &'static str {
        "flame"
    }

    fn name(&self) -> &'static str {
        "Flame Comics"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        Ok(Listing::whole(self.browse()?, page))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        // Like Keiyoushi: the browse list holds every series.
        let mut all = self.browse()?;
        all.retain(|s| super::title_matches(&s.title, query));
        Ok(Listing::whole(all, page))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let id = key.trim_start_matches("/series/");
        let props = self.data(&format!("series/{id}.json?id={id}"))?;
        parse_series(key, &props).ok_or_else(|| changed("Flame Comics", "series data"))
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let mut parts = chapter_key.trim_start_matches("/series/").split('/');
        let (Some(id), Some(token)) = (parts.next(), parts.next()) else {
            return Err(NetError::Other(format!("Flame Comics: bad chapter key {chapter_key}")));
        };
        let props = self.data(&format!("series/{id}/{token}.json?id={id}&token={token}"))?;
        match parse_pages(&props) {
            Some(p) if !p.is_empty() => Ok(p),
            _ => Err(NetError::Other("Flame Comics: no pages found in chapter".into())),
        }
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", "https://flamecomics.xyz/")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let s = std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        serde_json::from_str::<Value>(&s).unwrap()["pageProps"].clone()
    }

    #[test]
    fn finds_build_id() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{},"page":"/","buildId":"fIDHjkKs1HH8MedfXh2pb","isFallback":false}</script>"#;
        assert_eq!(parse_build_id(html).as_deref(), Some("fIDHjkKs1HH8MedfXh2pb"));
    }

    #[test]
    fn parses_browse() {
        let props = fixture("flame-browse.json");
        let list: Vec<SeriesInfo> = props["series"].as_array().unwrap().iter().filter_map(series_info).collect();
        assert!(list.len() > 20);
        let s = &list[0];
        assert_eq!(s.key, "/series/165");
        assert_eq!(s.title, "30 Years Have Passed Since the Prologue");
        assert_eq!(s.cover.as_deref(), Some("https://cdn.flamecomics.xyz/uploads/images/series/165/thumbnail.webp?1786358505"));
    }

    #[test]
    fn parses_series() {
        let d = parse_series("/series/165", &fixture("flame-series.json")).unwrap();
        assert_eq!(d.series.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(d.series.title, "30 Years Have Passed Since the Prologue");
        assert_eq!(d.series.genres.len(), 8);
        assert_eq!(d.series.genres[0], "Academy");
        assert!(d.series.description.unwrap().starts_with("I 'transmigrated'"));
        assert!(d.chapters.len() >= 20);
        let last = d.chapters.last().unwrap();
        assert_eq!(last.key, "/series/165/afb39d65a21a97e5");
        assert_eq!(last.title, "Chapter 21 - There's Always an Attack at the Academy Practical Lesson (3)");
        assert_eq!(last.date.as_deref(), Some("2026-10-20"));
    }

    #[test]
    fn parses_pages() {
        let pages = parse_pages(&fixture("flame-chapter.json")).unwrap();
        assert!(pages.len() > 5);
        assert_eq!(pages[0].url, "https://cdn.flamecomics.xyz/uploads/images/series/165/afb39d65a21a97e5/30YRS-21-00.webp?1792492987");
        assert_eq!(pages[0].size, Some((1778, 1000)));
        assert_eq!(pages[1].size, Some((800, 15868)));
    }
}
