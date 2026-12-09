//! TCB Scans (tcbonepiecechapters.com): plain server-rendered HTML.
//! Port of Keiyoushi's `en/tcbscans`.

use std::time::Duration;

use scraper::Html;

use super::util::{changed, text};
use super::{ChapterInfo, Listing, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, absolute};

const BASE: &str = "https://tcbonepiecechapters.com";

pub struct Tcb {
    http: Http,
}

impl Tcb {
    pub fn new() -> Self {
        Self {
            http: Http::new(Duration::from_millis(300)),
        }
    }
}

fn key_of(href: &str) -> String {
    crate::net::site_path(BASE, href)
}

pub fn parse_projects(html: &str) -> Vec<SeriesInfo> {
    let doc = Html::parse_document(html);
    let link = crate::css!("a[href].text-white");
    let img = crate::css!("img");
    doc.select(crate::css!("div.bg-card"))
        .filter_map(|card| {
            let a = card.select(link).next()?;
            Some(SeriesInfo {
                key: key_of(a.value().attr("href")?),
                title: text(a),
                cover: card
                    .select(img)
                    .next()
                    .and_then(|i| i.value().attr("src"))
                    .map(|s| absolute(BASE, s)),
                description: None,
                genres: Vec::new(),
                status: None,
            })
        })
        .collect()
}

pub fn parse_series(key: &str, html: &str) -> Option<SeriesDetails> {
    let doc = Html::parse_document(html);
    let info = doc.select(crate::css!("div.order-1")).next()?;
    let series = SeriesInfo {
        key: key.to_owned(),
        title: text(info.select(crate::css!("h1")).next()?),
        cover: info
            .select(crate::css!("img"))
            .next()
            .and_then(|i| i.value().attr("src"))
            .map(|s| absolute(BASE, s)),
        description: info.select(crate::css!("p")).next().map(text),
        // The site lists no genres, and no status.
        genres: Vec::new(),
        status: None,
    };
    let name_sel = crate::css!("div.font-bold:not(.flex)");
    let desc_sel = crate::css!(".text-gray-500");
    let mut chapters: Vec<ChapterInfo> = doc
        .select(crate::css!("div.grid a[href]"))
        .filter_map(|a| {
            let href = a.value().attr("href")?;
            let raw = a.select(name_sel).map(text).collect::<Vec<_>>().join(" ");
            let desc = a.select(desc_sel).next().map(text).filter(|d| !d.is_empty());
            // "One Piece Chapter 1100" -> "Chapter 1100".
            let number = raw
                .rsplit(' ')
                .next()
                .filter(|n| n.chars().next().is_some_and(|c| c.is_ascii_digit()));
            let mut title = match number {
                Some(n) => format!("Chapter {n}"),
                None => raw,
            };
            if let Some(d) = desc {
                title = format!("{title}: {d}");
            }
            let date = href
                .split("-review-")
                .nth(1)
                .and_then(|s| s.split(['/', '?', '#']).next())
                .and_then(|s| s.parse::<i64>().ok())
                .map(super::util::epoch_to_date);
            Some(ChapterInfo {
                key: key_of(href),
                title,
                date,
            })
        })
        .collect();
    // The site lists newest first.
    chapters.reverse();
    Some(SeriesDetails { series, chapters })
}

pub fn parse_pages(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    doc.select(crate::css!("picture img, .image-container img"))
        .filter_map(|i| i.value().attr("src"))
        .map(|s| absolute(BASE, s.trim()))
        .collect()
}

impl Tcb {
    fn projects(&self) -> NetResult<Vec<SeriesInfo>> {
        Ok(parse_projects(&self.http.text(&format!("{BASE}/projects"), &[])?))
    }
}

impl Source for Tcb {
    fn id(&self) -> &'static str {
        "tcb"
    }

    fn name(&self) -> &'static str {
        "TCB Scans"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular_label(&self) -> &'static str {
        // The site has no popularity order: only its A-Z project list.
        "All series"
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        Ok(Listing::whole(self.projects()?, page))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        // The site has no search; filter the full project list like Keiyoushi.
        let mut all = self.projects()?;
        all.retain(|s| super::title_matches(&s.title, query));
        Ok(Listing::whole(all, page))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let html = self.http.text(&format!("{BASE}{key}"), &[])?;
        parse_series(key, &html).ok_or_else(|| changed("TCB Scans", "series details"))
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let pages = parse_pages(&self.http.text(&format!("{BASE}{chapter_key}"), &[])?);
        if pages.is_empty() {
            return Err(changed("TCB Scans", "chapter images"));
        }
        Ok(pages.into_iter().map(|url| PageRef { url, size: None }).collect())
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", "https://tcbonepiecechapters.com/")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn parses_projects() {
        let list = parse_projects(&fixture("tcb-projects.html"));
        assert!(list.len() > 5, "{}", list.len());
        assert_eq!(list[0].title, "Ace Novel - Manga Adaptation");
        assert_eq!(list[0].key, "/mangas/1/ace-novel-manga-adaptation");
        assert!(list[0].cover.as_deref().unwrap().starts_with("https://cdn.onepiecechapters.com/"));
    }

    #[test]
    fn parses_series() {
        let d = parse_series("/mangas/1/ace-novel-manga-adaptation", &fixture("tcb-series.html")).unwrap();
        assert_eq!(d.series.status, None);
        assert_eq!(d.series.title, "Ace Novel - Manga Adaptation");
        assert!(d.series.description.unwrap().starts_with("Washed up"));
        assert_eq!(d.chapters.len(), 4);
        assert!(d.chapters[0].title.starts_with("Chapter 1: "), "{}", d.chapters[0].title);
        assert_eq!(d.chapters[3].title, "Chapter 4: Final Chapter: Ace's Adventure");
        assert_eq!(d.chapters[3].key, "/chapters/276/ace-novel-manga-adaptation-chapter-4-review-1687770263");
        assert_eq!(d.chapters[3].date.as_deref(), Some("2023-06-26"));
    }

    #[test]
    fn parses_pages() {
        let pages = parse_pages(&fixture("tcb-chapter.html"));
        assert!(pages.len() > 10, "{}", pages.len());
        assert_eq!(pages[0], "https://cdn.onepiecechapters.com/file/CDN-M-A-N/op_ace_4_001.png");
        assert!(pages.iter().all(|p| !p.contains("h-logo")));
    }
}
