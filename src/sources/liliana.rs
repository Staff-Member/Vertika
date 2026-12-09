//! Sites on the "Liliana" theme (ManhuaPlus): plain HTML, with each
//! chapter's images behind a small AJAX call. Port of Keiyoushi's
//! `lib-multisrc/liliana` and `en/manhuaplusorg`.

use std::time::Duration;

use scraper::{ElementRef, Html};

use super::util::{changed, json, text};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, absolute, encode};

pub struct Liliana {
    id: &'static str,
    name: &'static str,
    base: &'static str,
    http: Http,
}

impl Liliana {
    pub fn manhuaplus() -> Self {
        Self {
            id: "manhuaplus",
            name: "ManhuaPlus",
            base: "https://manhuaplus.org",
            http: Http::new(Duration::from_millis(300)),
        }
    }

    fn get(&self, path: &str, headers: &[(&str, &str)]) -> NetResult<String> {
        self.http.text(&absolute(self.base, path), headers)
    }

    fn list(&self, path: &str) -> NetResult<Listing> {
        Ok(parse_list(self.base, &self.get(path, &[])?))
    }
}

fn path_of(base: &str, href: &str) -> String {
    crate::net::site_path(base, href)
}

fn img_src<'a>(img: ElementRef<'a>) -> Option<&'a str> {
    let a = img.value();
    // Lazy-loading placeholders are inline `data:` images, not the page.
    [a.attr("data-lazy-src"), a.attr("data-src"), a.attr("src")]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with("data:"))
}

pub fn parse_list(base: &str, html: &str) -> Listing {
    let doc = Html::parse_document(html);
    let (link, img) = (crate::css!(".text-center a"), crate::css!("img"));
    let series = doc
        .select(crate::css!("div#main div.grid > div"))
        .filter_map(|card| {
            let a = card.select(link).next()?;
            Some(SeriesInfo {
                key: path_of(base, a.value().attr("href")?),
                title: text(a),
                cover: card.select(img).next().and_then(img_src).map(|s| absolute(base, s)),
                description: None,
                genres: Vec::new(),
                status: None,
            })
        })
        .collect();
    let has_next = doc.select(crate::css!(".blog-pager > span.pagecurrent + span")).next().is_some();
    Listing { series, has_next }
}

pub fn parse_series(base: &str, key: &str, html: &str) -> Option<SeriesDetails> {
    let doc = Html::parse_document(html);
    let series = SeriesInfo {
        key: key.to_owned(),
        title: doc.select(crate::css!(".a2 header h1")).next().map(text)?,
        cover: doc.select(crate::css!(".a1 > figure img")).next().and_then(img_src).map(|s| absolute(base, s)),
        description: doc.select(crate::css!("div#syn-target")).next().map(text).filter(|d| !d.is_empty()),
        genres: doc.select(crate::css!("article.a2 a[href*='/genres/']")).map(text).filter(|g| !g.is_empty()).collect(),
        // "Status <span class="dt">OnGoing</span>" by an RSS icon.
        status: doc.select(crate::css!("div.y6x11p i.fa-rss + span.dt")).next().map(text).as_deref().and_then(crate::db::SeriesStatus::from_site),
    };
    let a_sel = crate::css!("a");
    let time_sel = crate::css!("time");
    let mut chapters: Vec<ChapterInfo> = doc
        .select(crate::css!("ul > li.chapter"))
        .filter_map(|li| {
            let a = li.select(a_sel).next()?;
            let date = li
                .select(time_sel)
                .next()
                .and_then(|t| t.value().attr("datetime").or_else(|| t.value().attr("title")))
                .and_then(super::util::parse_date);
            Some(ChapterInfo { key: path_of(base, a.value().attr("href")?), title: text(a), date })
        })
        .collect();
    // Newest first on the site.
    chapters.reverse();
    Some(SeriesDetails { series, chapters })
}

pub fn chapter_id(html: &str) -> Option<&str> {
    let start = html.find("const CHAPTER_ID = ")? + "const CHAPTER_ID = ".len();
    let len = html[start..].find(';')?;
    Some(html[start..start + len].trim()).filter(|id| !id.is_empty())
}

/// The image list's HTML fragment: separators with links to each image,
/// ordered by their `data-index` when they have one.
pub fn parse_images(base: &str, fragment: &str) -> Vec<String> {
    let doc = Html::parse_fragment(fragment);
    let a_sel = crate::css!("a");
    let mut pages: Vec<(i64, String)> = doc
        .select(crate::css!("div.separator"))
        .enumerate()
        .filter_map(|(i, d)| {
            let url = absolute(base, d.select(a_sel).next()?.value().attr("href")?);
            let path = url.to_lowercase();
            let path = path.split(['?', '#']).next().unwrap_or_default();
            if path.ends_with(".svg") || url.contains("loading_comments") {
                return None;
            }
            let index = d.value().attr("data-index").and_then(|n| n.parse().ok()).unwrap_or(i as i64);
            Some((index, url))
        })
        .collect();
    pages.sort_by_key(|(i, _)| *i);
    pages.into_iter().map(|(_, u)| u).collect()
}

impl Source for Liliana {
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
        self.list(&format!("/ranking/week/{page}"))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(&format!("/search/{page}/?keyword={}", encode(query.trim())))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        parse_series(self.base, key, &self.get(key, &[])?).ok_or_else(|| changed(self.name, "series"))
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let html = self.get(chapter_key, &[])?;
        let id = chapter_id(&html).ok_or_else(|| changed(self.name, "chapter id"))?;
        let referer = absolute(self.base, chapter_key);
        let body = self.get(
            &format!("/ajax/image/list/chap/{id}"),
            &[
                ("Accept", "application/json, text/javascript, */*; q=0.01"),
                ("X-Requested-With", "XMLHttpRequest"),
                ("Referer", &referer),
            ],
        )?;
        let v = json(self.name, &body)?;
        if v["status"].as_bool() != Some(true) {
            let msg = v["msg"].as_str().unwrap_or("the site refused the image list");
            return Err(NetError::Other(format!("{}: {msg}", self.name)));
        }
        let pages = parse_images(self.base, v["html"].as_str().unwrap_or_default());
        if pages.is_empty() {
            return Err(changed(self.name, "chapter images"));
        }
        Ok(pages.into_iter().map(|url| PageRef { url, size: None }).collect())
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        // Like Keiyoushi: the image host wants no Referer.
        self.http.bytes(url, &[("Accept", "image/avif,image/webp,*/*")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::{fixture, fixture_json};
    use super::*;

    const BASE: &str = "https://manhuaplus.org";

    #[test]
    fn parses_list() {
        let l = parse_list(BASE, &fixture("mp-popular.html"));
        assert!(l.series.len() >= 20, "{}", l.series.len());
        assert!(l.has_next);
        assert_eq!(l.series[0].key, "/manga/demon-magic-emperor");
        assert_eq!(l.series[0].title, "Magic Emperor");
        assert_eq!(l.series[0].cover.as_deref(), Some("https://manhuaplus.org/uploads/covers/demon-magic-emperor.jpg?1697626580"));
        let s = parse_list(BASE, &fixture("mp-search.html"));
        assert!(s.series.iter().any(|s| s.title.contains("Magic")));
    }

    #[test]
    fn parses_series() {
        let d = parse_series(BASE, "/manga/demon-magic-emperor", &fixture("mp-series.html")).unwrap();
        assert_eq!(d.series.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(d.series.title, "Magic Emperor");
        assert!(d.series.description.unwrap().starts_with("Because he had the heritage"));
        assert!(d.series.cover.unwrap().contains("/uploads/covers/"));
        assert!(d.chapters.len() > 900, "{}", d.chapters.len());
        let last = d.chapters.last().unwrap();
        assert_eq!(last.key, "/manga/demon-magic-emperor/chapter-924");
        assert_eq!(last.title, "Chapter 924");
        assert_eq!(last.date.as_deref(), Some("2026-10-18"));
    }

    #[test]
    fn parses_pages() {
        assert_eq!(chapter_id(&fixture("mp-chapter.html")), Some("103275"));
        let v = fixture_json("mp-images.json");
        let p = parse_images(BASE, v["html"].as_str().unwrap());
        assert!(p.len() > 5, "{}", p.len());
        assert!(p[0].starts_with("https://cdn.manhuaplus.cc/"));
    }
}
