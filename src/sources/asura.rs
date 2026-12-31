//! Asura Scans (asurascans.com): a JSON API for listings; series and
//! chapter pages are Astro sites whose data sits in `<astro-island props>`.
//! Port of Keiyoushi's `en/asurascans`.
//!
//! Series URLs end in a random part that the site changes now and then
//! (`/comics/overgeared-11fe7da3`). Keys use the API's stable slug instead
//! (`/series/overgeared`), and the current URL is looked up when needed (the
//! site redirects the bare slug to it).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image::RgbaImage;
#[cfg(test)]
use scraper::Html;
use serde_json::Value;

#[cfg(test)]
use super::util::json_list_after;
use super::util::{changed, json, names, num, size_of, strip_html};
use super::{ChapterInfo, Listing, NetError, NetResult, PageRef, SeriesDetails, SeriesInfo, Source};
use super::edge::{self, BrowserSession};
use crate::net::{Http, encode};

const BASE: &str = "https://asurascans.com";
const API: &str = "https://api.asurascans.com/api";
const PER_PAGE: u32 = 20;
/// Allowance for the site's clock and ours not agreeing, and for a chapter
/// that went up while the last check was running.
const CLOCK_SLACK: i64 = 10 * 60;
/// How far before the last check the latest-updates list is read: four
/// times the longest early access seen (six hours), so a chapter that the
/// site still shows as paid for a while after its early access ends is
/// still looked for until it can be read.
const EARLY_ACCESS_MAX: i64 = 24 * 3600;
/// Pages of the latest-updates list read at most before checking every
/// series instead (20 series a page; a day of updates is one or two).
const MAX_LATEST_PAGES: u32 = 10;

static ASURA_SESSION: Mutex<Option<BrowserSession>> = Mutex::new(None);
static ASURA_SOLVE_LOCK: Mutex<()> = Mutex::new(());

fn session_file_path() -> PathBuf {
    crate::library::data_dir().join("asura-session.json")
}

fn load_session() -> Option<BrowserSession> {
    let path = session_file_path();
    let data = std::fs::read(&path).ok()?;
    serde_json::from_slice(&data).ok()
}

fn save_session(session: &BrowserSession) {
    let path = session_file_path();
    if let Ok(data) = serde_json::to_vec(session) {
        let _ = std::fs::write(path, data);
    }
}

fn get_cached_session() -> Option<BrowserSession> {
    let lock = ASURA_SESSION.lock().unwrap();
    if let Some(ref s) = *lock {
        return Some(s.clone());
    }
    drop(lock);
    let loaded = load_session()?;
    let mut lock = ASURA_SESSION.lock().unwrap();
    *lock = Some(loaded.clone());
    Some(loaded)
}

fn force_resolve_session() -> Result<BrowserSession, NetError> {
    let _guard = ASURA_SOLVE_LOCK.lock().unwrap();
    if let Some(s) = get_cached_session() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        if now.saturating_sub(s.created_at) < 30 {
            return Ok(s);
        }
    }
    let session = edge::resolve_session("https://asurascans.com/comics", "asurascans.com", &["cf_clearance"], false)?;
    save_session(&session);
    let mut lock = ASURA_SESSION.lock().unwrap();
    *lock = Some(session.clone());
    Ok(session)
}

pub struct Asura {
    http: Http,
    /// Stable slug -> current URL slug.
    slugs: Mutex<HashMap<String, String>>,
    /// The code the site last put after slugs (`overgeared-3ebcc5a9`): one
    /// for every series at a time, changed now and then.
    suffix: Mutex<Option<String>>,
}

impl Asura {
    pub fn new() -> Self {
        // Keiyoushi limits Asura to 2 requests per 2 seconds.
        Self { http: Http::new(Duration::from_millis(1000)), slugs: Mutex::new(HashMap::new()), suffix: Mutex::new(None) }
    }

    /// Notes series' current URL slugs, and the site's current suffix.
    fn remember(&self, pairs: impl IntoIterator<Item = (String, String)>) {
        let mut slugs = self.slugs.lock().unwrap();
        for (slug, current) in pairs {
            if let Some(suffix) = suffix_of(&slug, &current) {
                *self.suffix.lock().unwrap() = Some(suffix.to_owned());
            }
            slugs.insert(slug, current);
        }
    }

    /// The URL slug to ask for: the series' own if known, else the slug with
    /// the site's latest suffix, else the bare slug. A stale or missing
    /// suffix is redirected to the current URL, so this never needs the
    /// series page first (which cost a request, and the site's pacing).
    fn url_slug_for(&self, slug: &str) -> String {
        if let Some(current) = self.slugs.lock().unwrap().get(slug) {
            return current.clone();
        }
        match self.suffix.lock().unwrap().as_deref() {
            Some(suffix) => format!("{slug}-{suffix}"),
            None => slug.to_owned(),
        }
    }

    fn get(&self, url: &str) -> NetResult<String> {
        let session = get_cached_session();
        let make_headers = |s: Option<&BrowserSession>| -> Vec<(&'static str, String)> {
            let mut h = vec![("Referer", "https://asurascans.com/".to_owned())];
            if let Some(s) = s {
                h.push(("Cookie", s.cookie_header.clone()));
                h.push(("User-Agent", s.user_agent.clone()));
            }
            h
        };

        let headers_vec = make_headers(session.as_ref());
        let headers: Vec<(&str, &str)> = headers_vec.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let res = self.http.text(url, &headers);
        match res {
            Ok(body) => Ok(body),
            Err(NetError::Blocked(_)) | Err(NetError::Status(403, _)) => {
                crate::app::trace(format_args!("Asura Scans 403 / Cloudflare check on {url}, resolving session via Edge..."));
                let new_session = match force_resolve_session() {
                    Ok(s) => s,
                    Err(e) => {
                        crate::app::trace(format_args!("Asura Scans session resolution failed: {e}"));
                        return Err(NetError::Blocked("asurascans.com".into()));
                    }
                };
                let headers_vec = make_headers(Some(&new_session));
                let headers: Vec<(&str, &str)> = headers_vec.iter().map(|(k, v)| (*k, v.as_str())).collect();
                self.http.text(url, &headers)
            }
            Err(e) => Err(e),
        }
    }

    fn list(&self, page: u32, extra: &str) -> NetResult<Listing> {
        let offset = (page.max(1) - 1) * PER_PAGE;
        let v = json("Asura Scans", &self.get(&format!("{API}/series?offset={offset}&limit={PER_PAGE}{extra}"))?)?;
        let parsed = parse_list(&v).or_else(|| (extra.contains("&search=") && no_results(&v)).then(Default::default));
        let (listing, slugs) = parsed.ok_or_else(|| changed("Asura Scans", "series list"))?;
        self.remember(slugs);
        Ok(listing)
    }

    /// See `Source::changed_since`: reads the latest-updates list (newest
    /// chapter first) back to a day before `since`.
    fn changed_since_list(&self, since: i64, have: &dyn Fn(&str) -> bool) -> NetResult<HashSet<String>> {
        let now = now();
        let mut keys = HashSet::new();
        for page in 0..MAX_LATEST_PAGES {
            let offset = page * PER_PAGE;
            let v = json("Asura Scans", &self.get(&format!("{API}/series?offset={offset}&limit={PER_PAGE}&sort=latest&order=desc"))?)?;
            if let Some((_, slugs)) = parse_list(&v) {
                self.remember(slugs);
            }
            // Not understood: every series is checked instead, so this
            // isn't reported as the site having changed.
            match scan_latest(&v, since, now, have, &mut keys) {
                Some(Latest::Done) => return Ok(keys),
                Some(Latest::More) => {}
                None => return Err(NetError::Other("Asura Scans: the latest updates list isn't in the expected order".into())),
            }
        }
        Err(NetError::Other(format!("Asura Scans: more than {MAX_LATEST_PAGES} pages of updates to look through")))
    }
}

/// What one page of the latest-updates list told `scan_latest`.
#[derive(Debug, PartialEq)]
enum Latest {
    /// The page reached series last updated before anything that matters.
    Done,
    /// The next page is needed.
    More,
}

/// Adds to `changed` the keys of the series on one page of the
/// latest-updates list that got a chapter since `since`, or whose newest
/// chapters include one that can be read now (by `now`) and that `have`
/// says the library hasn't got. `None` for a page that isn't in
/// newest-first order or can't be read: then nothing it says is trusted.
///
/// A chapter in early access is shown as paid (`is_premium`) until a little
/// after it ends, so the time it ends can't be relied on: what counts is
/// that the site shows it free and the library doesn't have it yet.
fn scan_latest(v: &Value, since: i64, now: i64, have: &dyn Fn(&str) -> bool, changed: &mut HashSet<String>) -> Option<Latest> {
    let from = since - CLOCK_SLACK;
    // The oldest date so far: each one after it may not be newer.
    let mut oldest = i64::MAX;
    for s in v["data"].as_array()? {
        let slug = s["slug"].as_str()?;
        let key = format!("/series/{slug}");
        let pinned = s["is_pinned"].as_bool() == Some(true);
        let Some(last) = s["last_chapter_at"].as_str().and_then(unix_time) else {
            // No date to go by: checked, to be safe.
            changed.insert(key);
            continue;
        };
        let missing = s["latest_chapters"].as_array().is_some_and(|cs| {
            cs.iter()
                .filter(|c| !locked(c, now))
                .filter_map(|c| number_text(&c["number"]))
                .any(|n| !have(&format!("{key}/chapter/{n}")))
        });
        if last >= from || missing {
            changed.insert(key);
        }
        // Pinned series come first whatever their date.
        if pinned {
            continue;
        }
        if last > oldest.saturating_add(CLOCK_SLACK) {
            return None;
        }
        oldest = oldest.min(last);
        if last < from - EARLY_ACCESS_MAX {
            return Some(Latest::Done);
        }
    }
    Some(if v["meta"]["has_more"].as_bool() == Some(true) { Latest::More } else { Latest::Done })
}

/// The page data of the first Astro island whose props mention every key.
#[cfg(test)]
pub fn astro_props(html: &str, keys: &[&str]) -> Option<Value> {
    let doc = Html::parse_document(html);
    doc.select(crate::css!("astro-island[props]")).find_map(|e| {
        let props = e.value().attr("props")?;
        if !keys.iter().all(|k| props.contains(k)) {
            return None;
        }
        Some(unwrap_astro(serde_json::from_str(props).ok()?))
    })
}

/// Astro serialises each value as `[type, value]`; this strips that.
#[cfg(test)]
fn unwrap_astro(v: Value) -> Value {
    match v {
        Value::Array(mut a) => match a.len() {
            0 => Value::Null,
            1 if a[0].is_i64() => Value::Null,
            2 if a[0].is_i64() => unwrap_astro(a.pop().unwrap()),
            _ => Value::Array(a.into_iter().map(unwrap_astro).collect()),
        },
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, unwrap_astro(v))).collect()),
        v => v,
    }
}

/// The last path segment of a public URL: "/comics/overgeared-11fe7da3" ->
/// "overgeared-11fe7da3".
/// The site's suffix in a current URL slug (`3ebcc5a9` in
/// `overgeared-3ebcc5a9` for `overgeared`).
fn suffix_of<'a>(slug: &str, current: &'a str) -> Option<&'a str> {
    let suffix = current.strip_prefix(slug)?.strip_prefix('-')?;
    (suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit())).then_some(suffix)
}

fn url_slug(public_url: &str) -> Option<String> {
    public_url.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// A listing page, plus each series' current URL slug.
pub fn parse_list(v: &Value) -> Option<(Listing, Vec<(String, String)>)> {
    let mut slugs = Vec::new();
    let series = v["data"]
        .as_array()?
        .iter()
        .filter_map(|s| {
            let slug = s["slug"].as_str()?;
            if let Some(current) = s["public_url"].as_str().and_then(url_slug) {
                slugs.push((slug.to_owned(), current));
            }
            Some(SeriesInfo {
                key: format!("/series/{slug}"),
                title: s["title"].as_str()?.trim().to_owned(),
                cover: s["cover"].as_str().or(s["coverUrl"].as_str()).map(str::to_owned),
                description: s["description"].as_str().map(strip_html),
                genres: Vec::new(),
                status: s["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
            })
        })
        .collect();
    Some((Listing { series, has_next: v["meta"]["has_more"].as_bool() == Some(true) }, slugs))
}

/// A search answer with no list in it (no `data` array: nothing found),
/// rather than a page the adapter doesn't understand.
fn no_results(v: &Value) -> bool {
    let empty = match &v["data"] {
        Value::Null => true,
        Value::Object(m) => m.is_empty(),
        _ => false,
    };
    v.is_object() && empty && v.get("error").is_none()
}

/// Seconds since 1970 of an RFC 3339 time ("2026-10-17T02:05:29.88Z");
/// the offset is taken as UTC, which is all the site sends.
fn unix_time(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Premium and still-early-access chapters can't be read without an account.
fn locked(c: &Value, now: i64) -> bool {
    c["is_premium"].as_bool() == Some(true)
        || c["is_locked"].as_bool() == Some(true)
        || c["early_access_until"].as_str().and_then(unix_time).is_some_and(|t| t > now)
}

/// "314" or "12.5" for a chapter number.
fn number_text(v: &Value) -> Option<String> {
    let n = v.as_f64().or_else(|| v.as_str()?.parse().ok())?;
    Some(format!("{n}"))
}

#[cfg(test)]
pub fn parse_series(key: &str, html: &str, now: i64) -> Option<(SeriesDetails, Option<String>)> {
    let info = astro_props(html, &["title", "description"])?;
    let list = astro_props(html, &["chapters", "publicUrl"])?;
    let current = list["publicUrl"].as_str().and_then(url_slug);
    let mut chapters: Vec<(f64, ChapterInfo)> = list["chapters"]
        .as_array()?
        .iter()
        .filter(|c| !locked(c, now))
        .filter_map(|c| {
            let number = number_text(&c["number"])?;
            let slug = c["series_slug"].as_str().unwrap_or(key.trim_start_matches("/series/"));
            let mut title = format!("Chapter {number}");
            if let Some(t) = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                title = format!("{title} - {t}");
            }
            let date = c["published_at"]
                .as_str()
                .or_else(|| c["created_at"].as_str())
                .and_then(super::util::parse_date);
            let order = number.parse().unwrap_or(0.0);
            Some((order, ChapterInfo { key: format!("/series/{slug}/chapter/{number}"), title, date }))
        })
        .collect();
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    let series = SeriesInfo {
        key: key.to_owned(),
        title: info["title"].as_str()?.trim().to_owned(),
        cover: info["coverUrl"].as_str().map(str::to_owned),
        description: info["description"].as_str().map(strip_html).filter(|d| !d.is_empty()),
        genres: json_list_after(html, "\"genre\":"),
        status: info["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
    };
    Some((SeriesDetails { series, chapters: chapters.into_iter().map(|(_, c)| c).collect() }, current))
}

pub fn parse_series_json(
    key: &str,
    series_val: &Value,
    chapters_val: &Value,
    now: i64,
) -> Option<(SeriesDetails, Option<String>)> {
    let s = series_val
        .get("data")
        .and_then(|d| d.get("series").or(Some(d)))
        .or_else(|| series_val.get("series"))
        .unwrap_or(series_val);
    let current = s
        .get("public_url")
        .or_else(|| s.get("publicUrl"))
        .and_then(Value::as_str)
        .and_then(url_slug);
    let raw_chapters = chapters_val
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| chapters_val.as_array())?;
    let mut chapters: Vec<(f64, ChapterInfo)> = raw_chapters
        .iter()
        .filter(|c| !locked(c, now))
        .filter_map(|c| {
            let number = number_text(&c["number"])?;
            let slug = c["series_slug"].as_str().unwrap_or_else(|| key.trim_start_matches("/series/"));
            let mut title = format!("Chapter {number}");
            if let Some(t) = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                title = format!("{title} - {t}");
            }
            let date = c["published_at"]
                .as_str()
                .or_else(|| c["created_at"].as_str())
                .and_then(super::util::parse_date);
            let order = number.parse().unwrap_or(0.0);
            Some((order, ChapterInfo { key: format!("/series/{slug}/chapter/{number}"), title, date }))
        })
        .collect();
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    let genres_val = s
        .get("genres")
        .or_else(|| series_val.get("genres"))
        .or_else(|| series_val.get("data").and_then(|d| d.get("genres")));
    let series = SeriesInfo {
        key: key.to_owned(),
        title: s["title"].as_str()?.trim().to_owned(),
        cover: s["cover"].as_str().or(s["cover_url"].as_str()).or(s["coverUrl"].as_str()).map(str::to_owned),
        description: s["description"].as_str().map(strip_html).filter(|d| !d.is_empty()),
        genres: genres_val.map(names).unwrap_or_default(),
        status: s["status"].as_str().and_then(crate::db::SeriesStatus::from_site),
    };
    Some((SeriesDetails { series, chapters: chapters.into_iter().map(|(_, c)| c).collect() }, current))
}

fn parse_page_list(pages: &[Value]) -> Vec<PageRef> {
    pages
        .iter()
        .filter_map(|p| {
            let mut url = p["url"].as_str()?.to_owned();
            if let Some(tiles) = p["tiles"].as_array().filter(|t| !t.is_empty()) {
                let order: Vec<String> = tiles.iter().filter_map(num).map(|t| t.to_string()).collect();
                let cols = num(&p["tile_cols"]).unwrap_or(4);
                let rows = num(&p["tile_rows"]).unwrap_or(5);
                url = format!("{url}#tiles={cols},{rows},{}", order.join("."));
            }
            Some(PageRef { url, size: size_of(p) })
        })
        .collect()
}

pub fn parse_chapter_pages_json(v: &Value) -> Option<Vec<PageRef>> {
    let pages = v["data"]["chapter"]["pages"].as_array().or_else(|| v["pages"].as_array())?;
    Some(parse_page_list(pages))
}

/// Page images; a scrambled page carries its tile order in the URL fragment
/// ("#tiles=cols,rows,t0.t1.t2…") for `unscramble`.
#[cfg(test)]
pub fn parse_pages(html: &str) -> Option<Vec<PageRef>> {
    let props = astro_props(html, &["pages", "chapterNumber"])?;
    let pages = props["pages"].as_array()?;
    Some(parse_page_list(pages))
}

/// Puts a tiled page back together: tile `i` of the image (left to right,
/// top to bottom) belongs at position `tiles[i]`.
pub fn untile(img: &RgbaImage, cols: u32, rows: u32, tiles: &[u32]) -> RgbaImage {
    let (tw, th) = (img.width() / cols, img.height() / rows);
    let mut out = RgbaImage::new(tw * cols, th * rows);
    for (i, &to) in tiles.iter().enumerate() {
        let i = i as u32;
        if i >= cols * rows || to >= cols * rows {
            continue;
        }
        let tile = image::imageops::crop_imm(img, (i % cols) * tw, (i / cols) * th, tw, th);
        image::imageops::replace(&mut out, &*tile, ((to % cols) * tw) as i64, ((to / cols) * th) as i64);
    }
    out
}

fn tile_data(url: &str) -> Option<(u32, u32, Vec<u32>)> {
    let (_, frag) = url.split_once("#tiles=")?;
    let mut parts = frag.splitn(3, ',');
    let cols = parts.next()?.parse().ok().filter(|c| *c > 0)?;
    let rows = parts.next()?.parse().ok().filter(|r| *r > 0)?;
    let tiles = parts.next()?.split('.').filter_map(|t| t.parse().ok()).collect();
    Some((cols, rows, tiles))
}

impl Source for Asura {
    fn id(&self) -> &'static str {
        "asura"
    }

    fn name(&self) -> &'static str {
        "Asura Scans"
    }

    fn site(&self) -> &str {
        BASE
    }

    fn popular(&self, page: u32) -> NetResult<Listing> {
        self.list(page, "&sort=popular&order=desc")
    }

    fn search(&self, query: &str, page: u32) -> NetResult<Listing> {
        self.list(page, &format!("&search={}", encode(query.trim())))
    }

    fn changed_since(&self, since: i64, have: &dyn Fn(&str) -> bool) -> Option<NetResult<HashSet<String>>> {
        Some(self.changed_since_list(since, have))
    }

    fn series(&self, key: &str) -> NetResult<SeriesDetails> {
        let slug = key.trim_start_matches("/series/");
        // The site takes about half a second over the first of these.
        let (series, chapters) = crate::net::both(
            || self.get(&format!("{API}/series/{slug}")),
            || self.get(&format!("{API}/series/{slug}/chapters")),
        );
        let series_val = json("Asura Scans", &series?)?;
        let chapters_val = json("Asura Scans", &chapters?)?;
        let (details, current) = parse_series_json(key, &series_val, &chapters_val, now())
            .ok_or_else(|| changed("Asura Scans", "series"))?;
        if let Some(current) = current {
            self.remember([(slug.to_owned(), current)]);
        }
        Ok(details)
    }

    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>> {
        let rest = chapter_key.trim_start_matches("/series/");
        let (slug, number) = rest.split_once("/chapter/").ok_or_else(|| changed("Asura Scans", "chapter key"))?;
        let v = json("Asura Scans", &self.get(&format!("{API}/series/{slug}/chapters/{number}"))?)?;
        match parse_chapter_pages_json(&v) {
            Some(p) if !p.is_empty() => Ok(p),
            _ => Err(NetError::Other("Asura Scans: no pages found (the chapter may need an account)".into())),
        }
    }

    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>> {
        let url = url.split('#').next().unwrap_or(url);
        let host = crate::net::host_of(url);
        let is_asura = host.eq_ignore_ascii_case("asurascans.com") || host.to_ascii_lowercase().ends_with(".asurascans.com");
        let build_headers = |session: Option<&crate::sources::edge::BrowserSession>| {
            let mut h = vec![("Referer", "https://asurascans.com/".to_owned())];
            if let Some(s) = session {
                if is_asura {
                    h.push(("Cookie", s.cookie_header.clone()));
                }
                h.push(("User-Agent", s.user_agent.clone()));
            }
            h
        };
        let session = get_cached_session();
        let headers_vec = build_headers(session.as_ref());
        let headers: Vec<(&str, &str)> = headers_vec.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match self.http.bytes(url, &headers, limit) {
            Ok(b) => Ok(b),
            Err(NetError::Status(403, _) | NetError::Blocked(_)) if is_asura => {
                if let Ok(fresh) = force_resolve_session() {
                    let retry_vec = build_headers(Some(&fresh));
                    let retry_headers: Vec<(&str, &str)> = retry_vec.iter().map(|(k, v)| (*k, v.as_str())).collect();
                    return self.http.bytes(url, &retry_headers, limit);
                }
                Err(NetError::Blocked("asurascans.com".to_owned()))
            }
            Err(e) => Err(e),
        }
    }

    fn is_scrambled(&self, url: &str) -> bool {
        tile_data(url).is_some()
    }

    fn unscramble(&self, url: &str, img: RgbaImage) -> RgbaImage {
        match tile_data(url) {
            Some((cols, rows, tiles)) => untile(&img, cols, rows, &tiles),
            None => img,
        }
    }

    fn web_url(&self, key: &str) -> Option<String> {
        if let Some(rest) = key.strip_prefix("/series/") {
            if let Some((slug, number)) = rest.split_once("/chapter/") {
                let current = self.url_slug_for(slug);
                return Some(format!("{BASE}/comics/{current}/chapter/{number}"));
            }
            let current = self.url_slug_for(rest);
            return Some(format!("{BASE}/comics/{current}"));
        }
        let path = key.trim_start_matches('/');
        Some(format!("{BASE}/{path}"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::util::{fixture, fixture_json};
    use super::*;

    #[test]
    fn chapter_urls_need_no_series_page() {
        let a = Asura::new();
        // Nothing known yet: the bare slug (the site redirects it).
        assert_eq!(a.url_slug_for("murim-psychopath"), "murim-psychopath");
        // A listing teaches the site's current suffix, used for every series.
        a.remember([("overgeared".to_owned(), "overgeared-3ebcc5a9".to_owned())]);
        assert_eq!(a.url_slug_for("overgeared"), "overgeared-3ebcc5a9");
        assert_eq!(a.url_slug_for("murim-psychopath"), "murim-psychopath-3ebcc5a9");
        assert_eq!(suffix_of("overgeared", "overgeared-11fe7da3"), Some("11fe7da3"));
        assert_eq!(suffix_of("overgeared", "overgeared"), None);
        assert_eq!(suffix_of("overgeared", "overgeared-season-2"), None);
    }

    /// Live test against the Asura Scans JSON API:
    /// `cargo test asura_live -- --ignored`.
    #[test]
    #[ignore]
    fn asura_live_pages() {
        let a = Asura::new();
        assert!(!a.pages("/series/murim-psychopath/chapter/0").unwrap().is_empty());
    }

    /// `cargo test asura_live_changed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn asura_live_changed_since() {
        let a = Asura::new();
        for hours in [1, 24] {
            let keys = a.changed_since(now() - hours * 3600, &|_| true).unwrap().unwrap();
            println!("changed in the last {hours} h: {}", keys.len());
        }
    }

    #[test]
    #[ignore]
    fn asura_live_series() {
        let a = Asura::new();
        let s = a.series("/series/overgeared").unwrap();
        assert_eq!(s.series.title, "Overgeared");
        assert!(!s.chapters.is_empty());
    }

    #[test]
    fn parses_list() {
        let (l, slugs) = parse_list(&fixture_json("asura-popular.json")).unwrap();
        assert_eq!(l.series.len(), 20);
        assert!(l.has_next);
        assert_eq!(l.series[0].key, "/series/overgeared");
        assert_eq!(l.series[0].title, "Overgeared");
        assert_eq!(slugs[0], ("overgeared".into(), "overgeared-11fe7da3".into()));
        let (s, _) = parse_list(&fixture_json("asura-search.json")).unwrap();
        assert_eq!(s.series.len(), 1);
        assert!(!s.has_next);
    }

    #[test]
    fn search_without_a_list_is_no_results() {
        assert!(no_results(&serde_json::json!({ "data": null, "meta": { "has_more": false } })));
        assert!(no_results(&serde_json::json!({ "meta": { "has_more": false } })));
        assert!(no_results(&serde_json::json!({ "data": {} })));
        assert!(!no_results(&serde_json::json!({ "error": "bad request" })));
        assert!(!no_results(&serde_json::json!({ "data": "x" })));
        assert!(!no_results(&serde_json::json!([])));
    }

    #[test]
    fn reads_times() {
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2026-10-17T02:05:29.882866Z"), Some(1792202729));
    }

    #[test]
    fn parses_series() {
        let html = fixture("asura-series.html");
        let now = unix_time("2026-10-22T20:00:00Z").unwrap();
        let (d, current) = parse_series("/series/overgeared", &html, now).unwrap();
        assert_eq!(d.series.status, Some(crate::db::SeriesStatus::Ongoing));
        assert_eq!(current.as_deref(), Some("overgeared-11fe7da3"));
        assert_eq!(d.series.title, "Overgeared");
        assert_eq!(d.series.genres, ["Action", "Adventure", "Comedy", "Fantasy", "Game"]);
        assert!(d.series.description.unwrap().starts_with("Shin Youngwoo"));
        assert_eq!(d.chapters.len(), 345);
        assert_eq!(d.chapters[0].title, "Chapter 0 - Prologue");
        assert_eq!(d.chapters[344].key, "/series/overgeared/chapter/344");
        assert_eq!(d.chapters[344].date.as_deref(), Some("2026-10-16"));
        // Early access hides the newest chapters until it ends.
        let early = unix_time("2026-10-16T21:00:00Z").unwrap();
        let (d, _) = parse_series("/series/overgeared", &html, early).unwrap();
        assert!(d.chapters.len() < 345);
    }

    #[test]
    fn parses_pages() {
        let p = parse_pages(&fixture("asura-chapter.html")).unwrap();
        assert_eq!(p.len(), 17);
        assert_eq!(p[0].url, "https://cdn.asurascans.com/asura-images/chapters/overgeared/314/001.webp?v=1791877385");
        assert_eq!(p[1].size, Some((800, 13660)));
    }

    /// A latest-updates page: (slug, pinned, last chapter, newest chapter's
    /// early access end, whether the site still shows it as paid). Each
    /// series' newest chapter is number 9.
    fn latest_page(series: &[(&str, bool, &str, &str, bool)], has_more: bool) -> Value {
        let data: Vec<Value> = series
            .iter()
            .map(|(slug, pinned, last, early, premium)| {
                serde_json::json!({
                    "slug": slug, "title": slug, "is_pinned": pinned, "last_chapter_at": last,
                    "latest_chapters": [{ "number": 9, "early_access_until": early, "is_premium": premium }],
                })
            })
            .collect();
        serde_json::json!({ "data": data, "meta": { "has_more": has_more } })
    }

    const LONG_AGO: &str = "2026-01-01T00:00:00Z";

    #[test]
    fn latest_list_finds_changed_series() {
        let t = |s: &str| unix_time(s).unwrap();
        let since = t("2026-12-15T12:00:00Z");
        let now = t("2026-12-15T13:00:00Z");
        // The library has chapter 9 of every series but these.
        let lacking = ["/series/lagging/chapter/9", "/series/freed/chapter/9", "/series/locked/chapter/9", "/series/old-missing/chapter/9"];
        let have = |k: &str| !lacking.contains(&k);
        let page = latest_page(
            &[
                // Pinned: old, first anyway, and not where the list ends.
                ("pinned", true, "2026-11-01T00:00:00Z", LONG_AGO, false),
                ("new", false, "2026-12-15T12:30:00Z", LONG_AGO, false),
                // Went up during the last check, within the slack.
                ("during", false, "2026-12-15T11:55:00Z", LONG_AGO, false),
                // Still in early access: next time.
                ("locked", false, "2026-12-15T09:00:00Z", "2026-12-15T15:00:00Z", true),
                // Early access is over, but the site still shows it as paid:
                // not readable yet, so not fetched yet.
                ("lagging", false, "2026-12-15T06:20:00Z", "2026-12-15T12:20:00Z", true),
                // Free now and not in the library, though its early access
                // ended before the last check: fetched.
                ("freed", false, "2026-12-15T05:00:00Z", "2026-12-15T11:00:00Z", false),
                // Free, and already in the library: left alone.
                ("had", false, "2026-12-15T04:00:00Z", "2026-12-15T10:00:00Z", false),
                ("old-missing", false, "2026-12-14T20:00:00Z", LONG_AGO, false),
            ],
            true,
        );
        let mut keys = HashSet::new();
        assert_eq!(scan_latest(&page, since, now, &have, &mut keys), Some(Latest::More));
        let mut got: Vec<_> = keys.iter().map(String::as_str).collect();
        got.sort();
        assert_eq!(got, ["/series/during", "/series/freed", "/series/new", "/series/old-missing"]);

        // An hour later the site shows the lagging one free: fetched then.
        let page = latest_page(&[("lagging", false, "2026-12-15T06:20:00Z", "2026-12-15T12:20:00Z", false)], false);
        let mut keys = HashSet::new();
        scan_latest(&page, now, now + 3600, &have, &mut keys);
        assert!(keys.contains("/series/lagging"));

        // A series from before anything that matters ends the walk.
        let page = latest_page(&[("older", false, "2026-12-13T00:00:00Z", LONG_AGO, false)], true);
        let mut keys = HashSet::new();
        assert_eq!(scan_latest(&page, since, now, &have, &mut keys), Some(Latest::Done));
        assert!(keys.is_empty());
        // So does the end of the list.
        let page = latest_page(&[("recent", false, "2026-12-15T10:00:00Z", LONG_AGO, false)], false);
        assert_eq!(scan_latest(&page, since, now, &have, &mut HashSet::new()), Some(Latest::Done));
    }

    #[test]
    fn latest_list_out_of_order_is_not_trusted() {
        let since = unix_time("2026-12-15T12:00:00Z").unwrap();
        let have = |_: &str| true;
        let page = latest_page(
            &[("a", false, "2026-12-14T12:00:00Z", LONG_AGO, false), ("b", false, "2026-12-15T12:30:00Z", LONG_AGO, false)],
            true,
        );
        assert_eq!(scan_latest(&page, since, since + 3600, &have, &mut HashSet::new()), None);
        assert_eq!(scan_latest(&serde_json::json!({ "error": "x" }), since, since, &have, &mut HashSet::new()), None);
    }

    #[test]
    fn untiles() {
        // A 2x1 grid with its tiles swapped.
        let mut img = RgbaImage::new(4, 2);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([if x < 2 { 1 } else { 2 }, 0, 0, 255]);
        }
        let url = "https://x/1.webp#tiles=2,1,1.0";
        let (cols, rows, tiles) = tile_data(url).unwrap();
        let out = untile(&img, cols, rows, &tiles);
        assert_eq!(out.get_pixel(0, 0)[0], 2);
        assert_eq!(out.get_pixel(3, 1)[0], 1);
    }

    #[test]
    fn parses_series_json_test() {
        let series_val = serde_json::json!({
            "data": {
                "series": {
                    "title": "Overgeared",
                    "cover": "https://cdn.asurascans.com/cover.webp",
                    "description": "<p>A legendary blacksmith...</p>",
                    "status": "ongoing",
                    "public_url": "/comics/overgeared-11fe7da3",
                    "genres": [{"name": "Action"}, {"name": "Fantasy"}]
                }
            }
        });
        let chapters_val = serde_json::json!({
            "data": [
                {
                    "number": 1,
                    "title": "Start",
                    "published_at": "2026-10-15T12:00:00Z",
                    "series_slug": "overgeared"
                },
                {
                    "number": 2,
                    "title": "Next",
                    "published_at": "2026-10-16T12:00:00Z",
                    "series_slug": "overgeared",
                    "is_premium": true
                }
            ]
        });
        let (d, current) = parse_series_json("/series/overgeared", &series_val, &chapters_val, 0).unwrap();
        assert_eq!(d.series.title, "Overgeared");
        assert_eq!(current.as_deref(), Some("overgeared-11fe7da3"));
        assert_eq!(d.series.genres, ["Action", "Fantasy"]);
        assert_eq!(d.chapters.len(), 1);
        assert_eq!(d.chapters[0].title, "Chapter 1 - Start");
        assert_eq!(d.chapters[0].key, "/series/overgeared/chapter/1");
    }

    #[test]
    fn parses_chapter_pages_json_test() {
        let v = serde_json::json!({
            "data": {
                "chapter": {
                    "pages": [
                        {
                            "url": "https://cdn.asurascans.com/001.webp",
                            "width": 1200,
                            "height": 800
                        },
                        {
                            "url": "https://cdn.asurascans.com/002.webp",
                            "tiles": [1, 0],
                            "tile_cols": 2,
                            "tile_rows": 1
                        }
                    ]
                }
            }
        });
        let pages = parse_chapter_pages_json(&v).unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].url, "https://cdn.asurascans.com/001.webp");
        assert_eq!(pages[0].size, Some((1200, 800)));
        assert_eq!(pages[1].url, "https://cdn.asurascans.com/002.webp#tiles=2,1,1.0");
    }
}
