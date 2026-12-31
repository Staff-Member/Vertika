//! Online sources: one native adapter per site.
//!
//! Each adapter is a port of the matching Keiyoushi extension's logic (not a
//! way to run the extension). Adapters only fetch and parse; the library,
//! reader and download cache never depend on a particular site, and an error
//! in one adapter is reported for that source alone.
//!
//! Series and chapters are addressed by a source id plus the source's own
//! key (usually the URL path without the domain, as in Keiyoushi), so a site
//! moving to a new domain doesn't lose reading progress. In the library they
//! are stored as `vertika://<source>/<key>` paths.

mod asura;
mod drake;
pub mod edge;
mod ezmanhwa;
mod flame;
pub mod icons;
mod iken;
mod kodoku;
mod liliana;
mod mangathemesia;
mod stonescape;
mod tcb;
pub mod util;
mod webtoons;

use std::sync::{Arc, OnceLock};

pub use crate::net::{NetError, NetResult};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SeriesInfo {
    pub key: String,
    pub title: String,
    pub cover: Option<String>,
    pub description: Option<String>,
    /// The site's genres or tags for it (series details only).
    pub genres: Vec<String>,
    /// Ongoing, completed, hiatus or cancelled, as the site says (series
    /// details only; none where the site doesn't say).
    pub status: Option<crate::db::SeriesStatus>,
}

#[derive(Clone, Debug)]
pub struct ChapterInfo {
    pub key: String,
    pub title: String,
    pub date: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PageRef {
    pub url: String,
    /// Pixel size when the site reports it (lays the strip out before any
    /// image has downloaded).
    pub size: Option<(u32, u32)>,
}

/// One page of a source's listing or search results.
#[derive(Default)]
pub struct Listing {
    pub series: Vec<SeriesInfo>,
    pub has_next: bool,
}

impl Listing {
    /// A site that lists everything at once: page 1 has it all.
    pub fn whole(series: Vec<SeriesInfo>, page: u32) -> Self {
        Listing { series: if page <= 1 { series } else { Vec::new() }, has_next: false }
    }
}

#[derive(Clone)]
pub struct SeriesDetails {
    pub series: SeriesInfo,
    /// Oldest first.
    pub chapters: Vec<ChapterInfo>,
}

pub trait Source: Send + Sync {
    /// Stable id used in library paths. Never change it once released.
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    /// The site's home page (for its icon).
    fn site(&self) -> &str;
    /// The site's popular / all-series listing; pages count from 1.
    fn popular(&self, page: u32) -> NetResult<Listing>;
    /// What `popular` lists, for its button.
    fn popular_label(&self) -> &'static str {
        "Popular"
    }
    fn search(&self, query: &str, page: u32) -> NetResult<Listing>;
    fn series(&self, key: &str) -> NetResult<SeriesDetails>;
    /// A chapter's images, in reading order.
    fn pages(&self, chapter_key: &str) -> NetResult<Vec<PageRef>>;
    /// Downloads one image (with whatever headers the site needs); with
    /// `limit`, only its first bytes.
    fn image(&self, url: &str, limit: Option<u64>) -> NetResult<Vec<u8>>;
    /// Whether `unscramble` changes this page (most sites never scramble).
    fn is_scrambled(&self, _url: &str) -> bool {
        false
    }
    /// Puts back together a page the site sends scrambled. Most don't.
    fn unscramble(&self, _url: &str, img: image::RgbaImage) -> image::RgbaImage {
        img
    }
    /// For the library update: the keys of the series whose chapter lists
    /// may have changed, found in a few requests (a site's latest-updates
    /// list) instead of one per series. A series counts as changed when it
    /// got a chapter since `since` (seconds since 1970), or when a chapter
    /// the list shows as readable is one `have` (given a chapter key) says
    /// the library hasn't got: then a chapter that was locked when last
    /// checked is fetched as soon as the site lets it be read. `None` where
    /// the site has no such list, and an error, have every series checked.
    fn changed_since(&self, _since: i64, _have: &dyn Fn(&str) -> bool) -> Option<NetResult<std::collections::HashSet<String>>> {
        None
    }
    /// Builds the web browser URL for a series or chapter key.
    fn web_url(&self, key: &str) -> Option<String> {
        let path = key.trim_start_matches('/');
        Some(format!("{}/{path}", self.site().trim_end_matches('/')))
    }
}

/// Every source, in alphabetical order (as every list shows them).
pub fn all() -> &'static [Arc<dyn Source>] {
    static ALL: OnceLock<Vec<Arc<dyn Source>>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<Arc<dyn Source>> = vec![
            Arc::new(asura::Asura::new()),
            Arc::new(drake::Drake::new()),
            Arc::new(flame::Flame::new()),
            Arc::new(kodoku::Kodoku::new()),
            Arc::new(liliana::Liliana::manhuaplus()),
            Arc::new(ezmanhwa::EzManhwa::qiscans()),
            Arc::new(stonescape::StoneScape::new()),
            Arc::new(tcb::Tcb::new()),
            Arc::new(mangathemesia::MangaThemesia::thunder()),
            Arc::new(iken::Iken::vortex()),
            Arc::new(webtoons::Webtoons::new()),
        ];
        all.sort_by_key(|s| s.name().to_lowercase());
        all
    })
}

pub fn get(id: &str) -> Option<Arc<dyn Source>> {
    all().iter().find(|s| s.id() == id).cloned()
}

const SCHEME: &str = "vertika://";

/// The library path of a series or chapter of a source.
pub fn path_for(source: &str, key: &str) -> String {
    format!("{SCHEME}{source}/{}", key.trim_start_matches('/'))
}

/// Splits a library path back into (source, key); `None` for local files.
pub fn parse_path(path: &str) -> Option<(Arc<dyn Source>, String)> {
    let rest = path.replace('\\', "/");
    let rest = rest.strip_prefix(SCHEME)?;
    let (id, key) = rest.split_once('/')?;
    Some((get(id)?, format!("/{key}")))
}

/// The web browser URL for a library path (`vertika://<source>/<key>`).
pub fn web_url(path: &str) -> Option<String> {
    let (source, key) = parse_path(path)?;
    source.web_url(&key)
}

/// Case- and punctuation-insensitive title match, for sites without search.
pub fn title_matches(title: &str, query: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    };
    norm(title).contains(&norm(query))
}

/// Smoke-checks every source against the live site: popular list, then the
/// first series' chapters, the newest chapter's pages and its first image.
/// One line per step; a failing source doesn't stop the others.
pub fn check_all() -> String {
    all().iter().map(|s| check(&**s).0).collect()
}

/// Tries one source's list, search, a series, a chapter's pages, an image
/// and a cover: the report, and whether every step worked.
pub fn check(s: &dyn Source) -> (String, bool) {
    use std::fmt::Write;
    let mut out = String::new();
    let mut ok = true;
    let _ = writeln!(out, "{} ({})", s.name(), s.id());
    let t = std::time::Instant::now();
    let mut step = |out: &mut String, what: &str, r: Result<String, String>| {
        let ms = t.elapsed().as_millis();
        let _ = match &r {
            Ok(v) => writeln!(out, "  ok   {what}: {v} [{ms} ms]"),
            Err(e) => writeln!(out, "  FAIL {what}: {e} [{ms} ms]"),
        };
        ok &= r.is_ok();
        r.ok()
    };
    let popular = match s.popular(1) {
        Ok(l) => l.series,
        Err(e) => {
            step(&mut out, "popular", Err(e.to_string()));
            return (out, false);
        }
    };
    step(&mut out, "popular", Ok(format!("{} series", popular.len())));
    let Some(first) = popular.first() else {
        step(&mut out, "popular", Err("no series listed".into()));
        return (out, false);
    };
    let found = s.search(&first.title, 1).map(|r| r.series.iter().any(|x| x.key == first.key));
    step(&mut out, "search", found.map_err(|e| e.to_string()).and_then(|ok| {
        if ok { Ok(format!("found {:?}", first.title)) } else { Err("first series not found by title".into()) }
    }));
    let details = match s.series(&first.key) {
        Ok(d) => d,
        Err(e) => {
            step(&mut out, "series", Err(format!("{}: {e}", first.key)));
            return (out, false);
        }
    };
    let status = details.series.status.map_or("no status given", crate::db::SeriesStatus::name);
    step(&mut out, "series", Ok(format!("{:?}, {} chapters, {status}", details.series.title, details.chapters.len())));
    let Some(ch) = details.chapters.last() else {
        step(&mut out, "series", Err("no chapters listed".into()));
        return (out, false);
    };
    let pages = match s.pages(&ch.key) {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => {
            step(&mut out, "pages", Err(format!("{:?} has no pages", ch.title)));
            return (out, false);
        }
        Err(e) => {
            step(&mut out, "pages", Err(e.to_string()));
            return (out, false);
        }
    };
    let sized = pages.iter().filter(|p| p.size.is_some()).count();
    step(&mut out, "pages", Ok(format!("{:?}: {} pages ({sized} with sizes)", ch.title, pages.len())));
    step(&mut out, "image", s.image(&pages[0].url, None).map_err(|e| e.to_string()).and_then(|b| {
        let size = imagesize::blob_size(&b).map_err(|e| format!("{} bytes, not an image: {e}", b.len()))?;
        Ok(format!("{} bytes, {}x{}", b.len(), size.width, size.height))
    }));
    if let Some(cover) = &first.cover {
        step(&mut out, "cover", s.image(cover, None).map_err(|e| e.to_string()).map(|b| format!("{} bytes", b.len())));
    }
    if ok {
        crate::health::resolve(s.name());
    }
    (out, ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_round_trip() {
        let p = path_for("tcb", "/chapters/123/one-piece-1100");
        assert_eq!(p, "vertika://tcb/chapters/123/one-piece-1100");
        let (s, key) = parse_path(&p).unwrap();
        assert_eq!(s.id(), "tcb");
        assert_eq!(key, "/chapters/123/one-piece-1100");

        let p = path_for("kodoku", "/manhwa/reverend-insanity");
        assert_eq!(p, "vertika://kodoku/manhwa/reverend-insanity");
        let (s, key) = parse_path(&p).unwrap();
        assert_eq!(s.id(), "kodoku");
        assert_eq!(key, "/manhwa/reverend-insanity");
        assert_eq!(
            web_url("vertika://kodoku/manhwa/reverend-insanity"),
            Some("https://kodokustudio.com/manhwa/reverend-insanity".into())
        );
        assert_eq!(
            web_url("vertika://kodoku/read/reverend-insanity/en/1"),
            Some("https://kodokustudio.com/read/reverend-insanity/en/1".into())
        );
        assert!(parse_path("C:\\Manga\\x").is_none());
        assert!(title_matches("One Piece!", "one piece"));

        assert_eq!(
            web_url("vertika://tcb/chapters/123/one-piece-1100"),
            Some("https://tcbonepiecechapters.com/chapters/123/one-piece-1100".into())
        );
        assert_eq!(
            web_url("vertika://asura/series/overgeared/chapter/314"),
            Some("https://asurascans.com/comics/overgeared/chapter/314".into())
        );
        assert_eq!(
            web_url("vertika://asura/series/overgeared"),
            Some("https://asurascans.com/comics/overgeared".into())
        );
        assert!(web_url("C:\\Manga\\x").is_none());
    }

}
