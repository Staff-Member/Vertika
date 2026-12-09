//! Kodoku Studio (kodokustudio.com): fan-made manhwa adaptation of Reverend
//! Insanity. Served via a JSON API on the site itself.

use std::time::Duration;

use serde_json::Value;

use super::util::{changed, json, num, size_of, str_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use crate::net::Http;

const BASE: &str = "https://kodokustudio.com";

pub struct Kodoku {
    http: Http,
}

impl Kodoku {
    pub fn new() -> Self {
        Self {
            http: Http::new(Duration::from_millis(300)),
        }
    }

    fn get(&self, path: &str) -> NetResult<Value> {
        json("Kodoku Studio", &self.http.text(&format!("{BASE}/api{path}"), &[("Referer", "https://kodokustudio.com/")])?)
    }
}

fn site_url(u: &str) -> String {
    // Also right for `//cdn...` and paths without a leading slash.
    crate::net::absolute(BASE, u)
}

pub fn series_info(s: &Value) -> Option<SeriesInfo> {
    let slug = s["slug"].as_str()?;
    Some(SeriesInfo {
        key: format!("/manhwa/{slug}"),
        title: s["title"].as_str()?.trim().to_owned(),
        cover: s["coverUrl"].as_str().filter(|c| !c.is_empty()).map(site_url),
        description: s["description"]
            .as_str()
            .map(strip_html)
            .filter(|d| !d.is_empty())
            .or_else(|| Some("Kodoku Studio fan adaptation of Reverend Insanity.".to_owned())),
        genres: Vec::new(),
        // The site doesn't say.
        status: None,
    })
}

pub fn parse_list(v: &Value) -> Listing {
    let array = v.as_array().or_else(|| v["data"].as_array());
    let series: Vec<SeriesInfo> = array
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(series_info)
        .collect();
    Listing::whole(series, 1)
}

fn format_number(s: &str) -> String {
    s.parse::<f64>().map_or_else(|_| s.to_owned(), |n| format!("{n}"))
}

/// Chapters, oldest first. Skips paywalled Patreon early-access chapters and
/// gated access codes.
pub fn parse_chapters(slug: &str, target_lang: &str, v: &Value) -> Vec<ChapterInfo> {
    let array = v.as_array().or_else(|| v["chapters"].as_array());
    let mut out: Vec<(f64, ChapterInfo)> = array
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|c| {
            // Free and publicly available chapters only (no Patreon early-access or Russian access code gate)
            c["available"].as_bool() == Some(true) && c["requiresAccessCode"].as_bool() != Some(true)
        })
        .filter_map(|c| {
            let lang = c["languageCode"].as_str().unwrap_or("en");
            if lang != target_lang {
                return None;
            }
            let num_raw = str_of(&c["chapterNumber"])?;
            let number = format_number(&num_raw);
            let mut title = format!("Chapter {number}");
            if let Some(t) = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                title = format!("{title} - {t}");
            }
            let date = c["uploadedAt"]
                .as_str()
                .or_else(|| c["availableAt"].as_str())
                .and_then(super::util::parse_date);
            let order = number.parse().unwrap_or(f64::MAX);
            Some((
                order,
                ChapterInfo {
                    key: format!("/read/{slug}/{lang}/{num_raw}"),
                    title,
                    date,
                },
            ))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, c)| c).collect()
}

pub fn parse_pages(v: &Value) -> Vec<PageRef> {
    let list = v["images"].as_array().or_else(|| v["pages"].as_array());
    let mut pages: Vec<(i64, PageRef)> = list
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let seq = num(&p["sequence"]).unwrap_or(i as i64);
            let url = p["url"].as_str()?;
            Some((
                seq,
                PageRef {
                    url: site_url(url),
                    size: size_of(p),
                },
            ))
        })
        .collect();
    pages.sort_by_key(|(s, _)| *s);
    pages.into_iter().map(|(_, p)| p).collect()
}

/// Splits a series key into (slug, target_language).
pub fn parse_series_key(key: &str) -> (&str, &str) {
    let parts: Vec<&str> = key.trim_matches('/').split('/').collect();
    if parts.len() >= 3 && (parts[0] == "manhwa" || parts[0] == "series") {
        (parts[1], parts[2])
    } else if parts.len() == 2 && (parts[0] == "manhwa" || parts[0] == "series") {
        (parts[1], "en")
    } else if parts.len() == 2 {
        (parts[0], parts[1])
    } else if !parts.is_empty() {
        (parts[0], "en")
    } else {
        ("reverend-insanity", "en")
    }
}

/// Splits a chapter key into (slug, language, chapter_number).
pub fn parse_chapter_key(key: &str) -> Option<(&str, &str, &str)> {
    let parts: Vec<&str> = key.trim_matches('/').split('/').collect();
    if parts.len() >= 4 && (parts[0] == "read" || parts[0] == "chapters") {
        Some((parts[1], parts[2], parts[3]))
    } else if parts.len() >= 5 && parts[0] == "series" && parts[2] == "chapters" {
        // e.g. /series/reverend-insanity/chapters/1/en
        Some((parts[1], parts[4], parts[3]))
    } else if parts.len() == 3 && parts[0] == "read" {
        // e.g. /read/reverend-insanity/1 -> default to "en"
        Some((parts[1], "en", parts[2]))
    } else if parts.len() >= 3 {
        Some((parts[0], parts[1], parts[2]))
    } else {
        None
    }
}

impl Source for Kodoku {
    fn id(&self) -> &'static str {
        "kodoku"
    }

    fn name(&self) -> &'static str {
        "Kodoku Studio"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular_label(&self) -> &'static str {
        "All series"
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        let val = self.get("/series")?;
        Ok(parse_list(&val))
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        if page > 1 {
            return Ok(Listing { series: Vec::new(), has_next: false });
        }
        let mut listing = self.popular(1)?;
        listing.series.retain(|s| super::title_matches(&s.title, query));
        Ok(listing)
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let (slug, lang) = parse_series_key(key);
        let details = self.get(&format!("/series/{slug}"))?;
        let mut series = series_info(&details).ok_or_else(|| changed("Kodoku Studio", "series details"))?;
        series.key = if key.starts_with('/') { key.to_owned() } else { format!("/{key}") };
        let chapters_val = self.get(&format!("/series/{slug}/chapters"))?;
        let chapters = parse_chapters(slug, lang, &chapters_val);
        Ok(SeriesDetails { series, chapters })
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let (slug, lang, num) = parse_chapter_key(chapter_key)
            .ok_or_else(|| changed("Kodoku Studio", "chapter key"))?;
        let res = self.get(&format!("/series/{slug}/chapters/{num}/{lang}"));
        let value = match res {
            Ok(v) => v,
            Err(NetError::Status(403, _)) => {
                return Err(NetError::Other("This chapter is locked behind Patreon early access".into()));
            }
            Err(e) => return Err(e),
        };
        let pages = parse_pages(&value);
        if pages.is_empty() {
            return Err(changed("Kodoku Studio", "chapter pages"));
        }
        Ok(pages)
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        self.http.bytes(url, &[("Referer", "https://kodokustudio.com/")], limit)
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::fixture_json;
    use super::*;

    #[test]
    fn parses_series_info_and_list() {
        let list_val = fixture_json("kodoku-series.json");
        let listing = parse_list(&list_val);
        assert_eq!(listing.series.len(), 1);
        assert_eq!(listing.series[0].title, "Reverend Insanity");
        assert_eq!(listing.series[0].key, "/manhwa/reverend-insanity");
        assert!(listing.series[0].cover.as_deref().unwrap().starts_with("https://kodokustudio.com/kodoku-chapters/"));

        let detail_val = fixture_json("kodoku-series-detail.json");
        let s = series_info(&detail_val).unwrap();
        assert_eq!(s.status, None);
        assert_eq!(s.title, "Reverend Insanity");
        assert_eq!(s.key, "/manhwa/reverend-insanity");
    }

    #[test]
    fn parses_chapters_and_skips_paywall() {
        let ch_val = fixture_json("kodoku-chapters.json");
        let chapters = parse_chapters("reverend-insanity", "en", &ch_val);
        // Chapters 33, 34, 35 are locked behind Patreon; only 1-32 free chapters returned
        assert_eq!(chapters.len(), 32);
        assert_eq!(chapters[0].title, "Chapter 1");
        assert_eq!(chapters[0].date.as_deref(), Some("2026-09-15"));
        assert_eq!(chapters[0].key, "/read/reverend-insanity/en/1");
        assert_eq!(chapters[31].title, "Chapter 32");
        assert_eq!(chapters[31].key, "/read/reverend-insanity/en/32");
        // Ensure no locked chapters (33, 34, 35) leaked through
        assert!(chapters.iter().all(|c| c.title != "Chapter 33" && c.title != "Chapter 34" && c.title != "Chapter 35"));
    }

    #[test]
    fn parses_pages() {
        let p_val = fixture_json("kodoku-chapter.json");
        let pages = parse_pages(&p_val);
        assert_eq!(pages.len(), 68);
        assert!(pages[0].url.starts_with("https://kodokustudio.com/kodoku-chapters/"));
        assert_eq!(pages[0].size, Some((1600, 3775)));
    }

    #[test]
    fn parses_keys() {
        assert_eq!(parse_series_key("/manhwa/reverend-insanity"), ("reverend-insanity", "en"));
        assert_eq!(parse_series_key("/series/reverend-insanity"), ("reverend-insanity", "en"));
        assert_eq!(parse_series_key("/manhwa/reverend-insanity/ru"), ("reverend-insanity", "ru"));

        assert_eq!(
            parse_chapter_key("/read/reverend-insanity/en/1"),
            Some(("reverend-insanity", "en", "1"))
        );
        assert_eq!(
            parse_chapter_key("/read/reverend-insanity/en/32"),
            Some(("reverend-insanity", "en", "32"))
        );
    }

    #[test]
    #[ignore]
    fn smoke_check_live() {
        let k = Kodoku::new();
        let (report, ok) = super::super::check(&k);
        println!("{report}");
        assert!(ok);
    }
}
