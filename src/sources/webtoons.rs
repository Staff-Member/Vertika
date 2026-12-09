//! Webtoons.com (English): HTML pages on www, the episode list from the
//! mobile site's JSON API. Port of Keiyoushi's `all/webtoons`.

use std::time::Duration;

use scraper::{ElementRef, Html};
use serde_json::Value;

use super::util::{changed, epoch_to_date, json, num, text};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::{Http, absolute, encode};

const BASE: &str = "https://www.webtoons.com";
const MOBILE: &str = "https://m.webtoons.com";
const LANG: &str = "en";
/// Skips the age gate and the GDPR banner, like Keiyoushi.
const COOKIES: &str = "ageGatePass=true; locale=en; needGDPR=false";
const RANKINGS: [&str; 4] = ["trending", "popular", "originals", "canvas"];

pub struct Webtoons {
    http: Http,
    mobile: Http,
}

impl Webtoons {
    pub fn new() -> Self {
        Self {
            http: Http::new(Duration::from_millis(300)),
            // Keiyoushi allows one request a second to the mobile site.
            mobile: Http::new(Duration::from_millis(1000)),
        }
    }

    fn get(&self, path: &str) -> NetResult<String> {
        self.http.text(&absolute(BASE, path), &[("Cookie", COOKIES), ("Referer", "https://www.webtoons.com/")])
    }
}

fn path_of(href: &str) -> String {
    crate::net::site_path(BASE, href)
}

fn card(a: ElementRef) -> Option<SeriesInfo> {
    Some(SeriesInfo {
        key: path_of(a.value().attr("href")?),
        title: a.select(crate::css!(".title")).next().map(text).filter(|t| !t.is_empty())?,
        cover: a.select(crate::css!("img")).next().and_then(|i| i.value().attr("src")).map(|s| absolute(BASE, s)),
        description: None,
        genres: Vec::new(),
        status: None,
    })
}

pub fn parse_list(html: &str) -> (Vec<SeriesInfo>, bool) {
    let doc = Html::parse_document(html);
    let series = doc.select(crate::css!(".webtoon_list li a")).filter_map(card).collect();
    let has_next = doc.select(crate::css!("a.pagination[aria-current=true] + a")).next().is_some();
    (series, has_next)
}

pub fn parse_details(key: &str, html: &str) -> Option<SeriesInfo> {
    let doc = Html::parse_document(html);
    Some(SeriesInfo {
        key: key.to_owned(),
        title: doc.select(crate::css!("h1.subj, h3.subj")).next().map(text)?,
        cover: doc
            .select(crate::css!("head meta[property='og:image']"))
            .next()
            .and_then(|m| m.value().attr("content"))
            .map(str::to_owned),
        description: doc.select(crate::css!("#_asideDetail p.summary, p.summary")).next().map(text).filter(|d| !d.is_empty()),
        genres: {
            let mut g: Vec<String> = doc.select(crate::css!("h2.genre, p.genre")).map(text).filter(|t| !t.is_empty()).collect();
            g.dedup();
            g
        },
        // "UP EVERY SATURDAY" or "COMPLETED".
        status: doc.select(crate::css!("p.day_info")).next().map(text).as_deref().and_then(crate::db::SeriesStatus::from_site),
    })
}

/// "title_no" (or "titleNo") from a series key.
fn title_no(key: &str) -> Option<&str> {
    let (_, query) = key.split_once('?')?;
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == "title_no" || k == "titleNo").then_some(v)
    })
}

fn is_canvas(key: &str) -> bool {
    key.split('/').nth(2) == Some("canvas") || key.starts_with("/challenge/")
}

/// One page of the episode list (oldest first), and the cursor of the next
/// page (0 when there is none).
pub fn parse_episodes(v: &Value) -> Option<(Vec<ChapterInfo>, i64)> {
    let r = &v["result"];
    let episodes = r["episodeList"]
        .as_array()?
        .iter()
        .filter_map(|e| {
            let link = e["viewerLink"].as_str()?;
            let title = e["episodeTitle"].as_str()?;
            // Entities are decoded, but nothing is read as a tag: a title
            // like "Ep. 5 <Special>" keeps its "<Special>".
            let mut title = super::util::decode_entities(title).trim().to_owned();
            if e["hasBgm"].as_bool() == Some(true) {
                title.push_str(" ♫");
            }
            let date = num(&e["exposureDateMillis"]).map(|ms| epoch_to_date(ms / 1000));
            Some(ChapterInfo { key: path_of(link), title, date })
        })
        .collect();
    Some((episodes, r["nextCursor"].as_i64().unwrap_or(0)))
}

pub fn parse_pages(html: &str) -> Vec<PageRef> {
    let doc = Html::parse_document(html);
    doc.select(crate::css!("div#_imageList > img"))
        .filter_map(|img| {
            let a = img.value();
            let url = a.attr("data-url")?.trim().to_owned();
            let dim = |k| a.attr(k).and_then(|v: &str| v.parse::<f64>().ok()).filter(|v| *v > 0.0);
            let size = dim("width").zip(dim("height")).map(|(w, h)| (w as u32, h as u32));
            Some(PageRef { url, size })
        })
        .collect()
}

impl Source for Webtoons {
    fn id(&self) -> &'static str {
        "webtoons"
    }

    fn name(&self) -> &'static str {
        "Webtoons"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular_label(&self) -> &'static str {
        "Rankings"
    }

    /// The site's four rankings in turn: trending, popular, originals, canvas.
    fn popular(&self, page: u32) -> NetResult<Listing> {
        let Some(ranking) = RANKINGS.get(page.max(1) as usize - 1) else {
            return Ok(Listing::default());
        };
        let (series, _) = parse_list(&self.get(&format!("/{LANG}/ranking/{ranking}"))?);
        Ok(Listing { series, has_next: (page as usize) < RANKINGS.len() })
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        let mut path = format!("/{LANG}/search?keyword={}", encode(query.trim()));
        if page > 1 {
            path.push_str(&format!("&page={page}"));
        }
        let (series, has_next) = parse_list(&self.get(&path)?);
        Ok(Listing { series, has_next })
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let series = parse_details(key, &self.get(key)?).ok_or_else(|| changed("Webtoons.com", "series"))?;
        let no = title_no(key).ok_or_else(|| NetError::Other(format!("Webtoons.com: no title number in {key}")))?;
        let kind = if is_canvas(key) { "canvas" } else { "webtoon" };
        let mut chapters = Vec::new();
        let mut cursor = 0;
        for _ in 0..50 {
            let mut url = format!("{MOBILE}/api/v1/{kind}/{no}/episodes?pageSize=99999");
            if kind == "canvas" {
                url.push_str(&format!("&readingLanguageCode={LANG}"));
            }
            if cursor > 0 {
                url.push_str(&format!("&cursor={cursor}"));
            }
            let v = json("Webtoons.com", &self.mobile.text(&url, &[("Cookie", COOKIES), ("Referer", "https://m.webtoons.com/")])?)?;
            let (page, next) = parse_episodes(&v).ok_or_else(|| changed("Webtoons.com", "episode list"))?;
            chapters.extend(page);
            if next <= cursor || next == 0 {
                break;
            }
            cursor = next;
        }
        Ok(SeriesDetails { series, chapters })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let pages = parse_pages(&self.get(chapter_key)?);
        if pages.is_empty() {
            // Motion comics and Daily Pass episodes have no plain image list.
            return Err(NetError::Other("Webtoons.com: no images in this episode (it may be a motion comic or locked)".into()));
        }
        Ok(pages)
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        // The image host refuses requests without the site as Referer.
        self.http.bytes(url, &[("Referer", "https://www.webtoons.com/")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::{fixture, fixture_json};
    use super::*;

    #[test]
    fn parses_rankings_and_search() {
        let (l, _) = parse_list(&fixture("wt-popular.html"));
        assert!(l.len() >= 20, "{}", l.len());
        assert_eq!(l[0].key, "/en/action/the-druid-of-seoul-station/list?title_no=3453");
        assert_eq!(l[0].title, "The Druid of Seoul Station");
        assert!(l[0].cover.as_deref().unwrap().starts_with("https://webtoon-phinf.pstatic.net/"));
        let (s, _) = parse_list(&fixture("wt-search.html"));
        assert!(s.iter().any(|s| s.title == "The Druid of Seoul Station"), "{:?}", s.iter().map(|s| &s.title).collect::<Vec<_>>());
    }

    #[test]
    fn parses_series() {
        let key = "/en/action/the-druid-of-seoul-station/list?title_no=3453";
        let d = parse_details(key, &fixture("wt-series.html")).unwrap();
        assert_eq!(d.status, Some(crate::db::SeriesStatus::Completed));
        assert_eq!(d.title, "The Druid of Seoul Station");
        assert_eq!(d.genres, ["Action"]);
        assert!(d.description.unwrap().starts_with("What started out"));
        assert_eq!(title_no(key), Some("3453"));
        assert!(!is_canvas(key));
        assert!(is_canvas("/en/canvas/meme-girls/list?title_no=304446"));
        let (eps, next) = parse_episodes(&fixture_json("wt-episodes.json")).unwrap();
        assert_eq!(next, 0);
        assert_eq!(eps.len(), 7);
        assert_eq!(eps[0].title, "Episode 1");
        assert_eq!(eps[0].key, "/en/action/the-druid-of-seoul-station/episode-1/viewer?title_no=3453&episode_no=1");
        assert_eq!(eps[0].date.as_deref(), Some("2021-10-10"));
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(&fixture("wt-chapter.html"));
        assert!(p.len() > 10, "{}", p.len());
        assert_eq!(p[0].url, "https://webtoon-phinf.pstatic.net/20211009_16/1633742767524OduiN_JPEG/1633742762946345319.jpg?type=q90");
        assert_eq!(p[0].size, Some((690, 1000)));
    }
}
