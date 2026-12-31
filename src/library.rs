//! The library: state, background work (folder scans, cover thumbnails,
//! online source requests) and the library, browse and series screens.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Color32, ColorImage, CornerRadius, Layout, RichText, TextureHandle, TextureOptions, Ui, vec2,
};
use rusqlite::Connection;

use crate::db::{self, Category, ChapterRow, Id, RecentRow, SeriesRow};
use crate::scan;
use crate::source::Chapter;
use crate::downloads::{Downloads, Status};
use crate::sources::{self, Listing, SeriesDetails, SeriesInfo, Source};
use crate::cache;
use crate::net;
use crate::chrome;
use crate::theme::{self, Kind};

mod ahead;
mod modern;
mod modern_feeds;
mod preload;

/// Cover thumbnails: large enough for a big card at 150% display scale,
/// shrunk smoothly (mipmaps) on smaller cards.
const COVER_W: u32 = 420;
const COVER_H: u32 = 630;

fn cover_texture_options() -> TextureOptions {
    TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear))
}
/// Downloads of online covers running at once.
const THUMB_WORKERS: usize = 4;

enum Job {
    Scan,
}

enum Done {
    Scanned(Result<(), String>),
    Cover { series_id: Id, image: Option<ColorImage> },
    /// A browse result's cover, by URL.
    Thumb { url: String, image: Option<ColorImage> },
    Results { request: u64, source: &'static str, page: u32, result: Result<Listing, String> },
    /// A series' details and chapters. `add` puts it in the library.
    Details { source: &'static str, key: String, add: bool, result: Result<SeriesDetails, String> },
    /// Details loaded ahead of a click (see `preload`).
    Preloaded { source: &'static str, key: String, result: Result<SeriesDetails, String> },
    /// Library update progress: series checked of how many, and whether the
    /// last one checked had new chapters.
    UpdateProgress { done: usize, total: usize, found: bool },
    UpdateFinished(UpdateResult),
    /// The text of `sources::check_all`.
    SourceCheck(String),
    /// Search results for moving a series, from one source.
    MigrateResults { request: u64, source: usize, result: Result<Vec<SeriesInfo>, String> },
    /// The chosen series' details, to move `from` onto.
    MigrateTo { from: Id, source: &'static str, result: Result<SeriesDetails, String> },
    /// One source's results for a search of every source.
    SearchAll { request: u64, source: usize, result: Result<Vec<SeriesInfo>, String> },
    /// A library backup was written (or failed); `quiet` for automatic ones.
    BackedUp { result: Result<PathBuf, String>, quiet: bool },
    /// A custom cover was made (its thumbnail + temp files) for a series, or why not.
    CustomCover { request: u64, series_id: Id, result: Result<(ColorImage, PathBuf, PathBuf), String> },
}

#[derive(Default)]
struct UpdateResult {
    chapters: usize,
    series: usize,
    /// "Title (source): error" for each series that could not be checked.
    failed: Vec<String>,
}

/// Moving a series to another source: the title is searched on every
/// source and the user picks the match.

/// The "Change cover art" window state.
struct CoverEditor {
    series_id: Id,
    series_title: String,
    input: String,
    error: Option<String>,
    has_custom: bool,
    /// The new cover is being fetched and made (off the UI thread).
    busy: bool,
}

struct Migration {
    from: Id,
    query: String,
    request: u64,
    /// Per source (index into `sources::all`): `None` while searching.
    found: Vec<Option<Result<Vec<SeriesInfo>, String>>>,
    /// The picked result, while its chapters are fetched.
    moving: Option<String>,
}

/// The series screen's chapter filters (all off: every chapter).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ChapterFilter {
    unread: bool,
    downloaded: bool,
    bookmarked: bool,
    /// One chapter per chapter number (sites listing a chapter twice, by
    /// two groups or re-uploaded); also skipped when reading on.
    no_duplicates: bool,
}

impl ChapterFilter {
    fn parse(text: &str) -> Self {
        Self {
            unread: text.contains('u'),
            downloaded: text.contains('d'),
            bookmarked: text.contains('b'),
            no_duplicates: text.contains('x'),
        }
    }

    fn key(self) -> String {
        [(self.unread, 'u'), (self.downloaded, 'd'), (self.bookmarked, 'b'), (self.no_duplicates, 'x')]
            .iter()
            .filter(|f| f.0)
            .map(|f| f.1)
            .collect()
    }

}

/// The chapter number in a chapter title ("Chapter 12.5: …" → "12.5"):
/// the number after "chapter", "ch", "episode" or "ep", else the first one.
pub fn chapter_number(title: &str) -> Option<String> {
    let t = title.to_lowercase();
    let number_at = |i: usize| -> Option<String> {
        let rest = t[i..].trim_start_matches([' ', '.', ':', '#', '-']);
        let n: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let n = n.trim_end_matches('.');
        let v: f64 = n.parse().ok()?;
        Some(format!("{v}"))
    };
    for word in ["chapter", "episode", "ch", "ep"] {
        for (i, _) in t.match_indices(word) {
            let boundary = i == 0 || !t.as_bytes()[i - 1].is_ascii_alphanumeric();
            if boundary && let Some(n) = number_at(i + word.len()) {
                return Some(n);
            }
        }
    }
    let i = t.find(|c: char| c.is_ascii_digit())?;
    number_at(i)
}

/// Extracts the scanlation/release group from a chapter title, if present
/// (e.g. "Chapter 1 [WebToon]" -> Some("WebToon"), "Ep. 5 (Official)" -> Some("Official")).
pub fn chapter_group(title: &str) -> Option<&str> {
    let trimmed = title.trim();
    if let Some(rest) = trimmed.strip_suffix(']') {
        if let Some(start) = rest.rfind('[') {
            let group = rest[start + 1..].trim();
            if !group.is_empty() {
                return Some(group);
            }
        }
    }
    if let Some(rest) = trimmed.strip_suffix(')') {
        if let Some(start) = rest.rfind('(') {
            let group = rest[start + 1..].trim();
            if !group.is_empty() {
                return Some(group);
            }
        }
    }
    None
}

/// Determines the preferred scanlation/release group for a series:
/// 1. `active` group if provided (e.g. from the chapter currently being read)
/// 2. The group of the most recently read chapter with a group
/// 3. The group of any read chapter
/// 4. The most frequent group across all chapters in the series
pub fn preferred_group(chapters: &[ChapterRow], active: Option<&str>) -> Option<String> {
    if let Some(active) = active.filter(|s| !s.is_empty()) {
        return Some(active.to_owned());
    }
    if let Some(g) = chapters
        .iter()
        .filter(|c| c.last_read_at.is_some())
        .max_by_key(|c| c.last_read_at)
        .and_then(|c| chapter_group(&c.title))
    {
        return Some(g.to_owned());
    }
    if let Some(g) = chapters
        .iter()
        .filter(|c| c.read)
        .find_map(|c| chapter_group(&c.title))
    {
        return Some(g.to_owned());
    }
    let mut counts: HashMap<&str, (usize, usize)> = HashMap::new();
    for (i, c) in chapters.iter().enumerate() {
        if let Some(g) = chapter_group(&c.title) {
            counts
                .entry(g)
                .and_modify(|(n, _)| *n += 1)
                .or_insert((1, i));
        }
    }
    counts
        .into_iter()
        .max_by(|(g_a, (cnt_a, idx_a)), (g_b, (cnt_b, idx_b))| {
            cnt_a
                .cmp(cnt_b)
                .then_with(|| idx_b.cmp(idx_a))
                .then_with(|| g_b.cmp(g_a))
        })
        .map(|(g, _)| g.to_owned())
}

/// A series title reduced to what two sites would agree on, to spot the
/// same series twice: lower case, letters and digits only, without
/// bracketed notes ("(Official)", "[Remake]"), a leading "The", or the
/// difference between "&" and "and". Empty when nothing is left.
pub fn title_key(title: &str) -> String {
    let mut plain = String::with_capacity(title.len());
    let mut depth = 0u32;
    for ch in title.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '&' if depth == 0 => plain.push_str(" and "),
            // An apostrophe joins its word ("Mercenary's"), it doesn't split it.
            '\'' | '\u{2019}' => {}
            _ if depth == 0 => plain.extend(ch.to_lowercase()),
            _ => {}
        }
    }
    let mut words = plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).peekable();
    if words.peek() == Some(&"the") {
        words.next();
    }
    words.collect()
}

/// Library series whose titles match another library series' (see
/// `title_key`).
pub fn duplicate_series(series: &[SeriesRow]) -> HashSet<Id> {
    let mut by_key: HashMap<String, Vec<Id>> = HashMap::new();
    for s in series {
        let key = title_key(&s.title);
        if !key.is_empty() {
            by_key.entry(key).or_default().push(s.id);
        }
    }
    by_key.into_values().filter(|ids| ids.len() > 1).flatten().collect()
}

/// Where a library series comes from, for the duplicate warning.
fn series_origin(s: &SeriesRow) -> String {
    match s.source.as_deref() {
        Some(id) => sources::get(id).map_or_else(|| id.to_owned(), |src| src.name().to_owned()),
        None => "a library folder".to_owned(),
    }
}

/// Chapters that repeat an earlier chapter's number. Of each set, the one
/// kept is the one read/downloaded (preferring most recently read), else
/// the one matching the series' preferred scanlation group, else the first.
pub fn duplicate_chapters(chapters: &[ChapterRow], downloaded: impl Fn(&ChapterRow) -> bool) -> HashSet<Id> {
    duplicate_chapters_with_group(chapters, downloaded, None)
}

pub fn duplicate_chapters_with_group(
    chapters: &[ChapterRow],
    downloaded: impl Fn(&ChapterRow) -> bool,
    active_group: Option<&str>,
) -> HashSet<Id> {
    let pref = preferred_group(chapters, active_group);
    let mut by_number: HashMap<String, Vec<&ChapterRow>> = HashMap::new();
    for c in chapters {
        if let Some(n) = chapter_number(&c.title) {
            by_number.entry(n).or_default().push(c);
        }
    }
    let mut hide = HashSet::new();
    for set in by_number.values().filter(|s| s.len() > 1) {
        let keep_id = if let Some(target_g) = active_group.or(pref.as_deref()) {
            if let Some(c) = set.iter().find(|c| chapter_group(&c.title).is_some_and(|g| g.eq_ignore_ascii_case(target_g))) {
                c.id
            } else {
                let read_match = set
                    .iter()
                    .filter(|c| c.read || c.last_read_at.is_some() || downloaded(c))
                    .max_by_key(|c| c.last_read_at.unwrap_or(0));
                read_match.map(|c| c.id).unwrap_or(set[0].id)
            }
        } else {
            let read_match = set
                .iter()
                .filter(|c| c.read || c.last_read_at.is_some() || downloaded(c))
                .max_by_key(|c| c.last_read_at.unwrap_or(0));
            read_match.map(|c| c.id).unwrap_or(set[0].id)
        };
        hide.extend(set.iter().map(|c| c.id).filter(|id| *id != keep_id));
    }
    hide
}

/// Returns the chapters of a series in sequential reading order, deduplicating
/// chapters with identical numbers so each chapter number appears at most once,
/// prioritizing the scanlation group of `current` (or the series' preferred group).
///
/// `current` is always preserved in the resulting sequence.
#[allow(dead_code)]
pub fn sequential_chapters<'a>(
    chapters: &'a [ChapterRow],
    current: Option<&ChapterRow>,
    downloaded: impl Fn(&ChapterRow) -> bool,
) -> Vec<&'a ChapterRow> {
    let current_group = current.and_then(|c| chapter_group(&c.title));
    sequential_chapters_with_group(chapters, current, downloaded, current_group)
}

pub fn sequential_chapters_with_group<'a>(
    chapters: &'a [ChapterRow],
    current: Option<&ChapterRow>,
    downloaded: impl Fn(&ChapterRow) -> bool,
    active_group: Option<&str>,
) -> Vec<&'a ChapterRow> {
    let duplicates = duplicate_chapters_with_group(chapters, downloaded, active_group);
    let current_id = current.map(|c| c.id);
    let current_num = current.and_then(|c| chapter_number(&c.title));
    chapters
        .iter()
        .filter(|c| {
            if Some(c.id) == current_id {
                return true;
            }
            if duplicates.contains(&c.id) {
                return false;
            }
            if current_num.is_some() && chapter_number(&c.title) == current_num {
                return false;
            }
            true
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Title,
    Recent,
    Updated,
}

impl Sort {
    const ALL: [Sort; 3] = [Sort::Title, Sort::Recent, Sort::Updated];

    fn name(self) -> &'static str {
        match self {
            Sort::Title => "A–Z",
            Sort::Recent => "Recently read",
            Sort::Updated => "Latest update",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Sort::Title => "title",
            Sort::Recent => "recent",
            Sort::Updated => "updated",
        }
    }
}

/// A cover to make, for a library series (`series_id`) or a browse result.
struct ThumbJob {
    series_id: Option<Id>,
    from: CoverFrom,
}

enum CoverFrom {
    /// An online cover to download.
    Online { source: Arc<dyn Source>, url: String },
    /// A local series' first chapter (its first page makes the cover).
    Chapter(PathBuf),
    Custom(String),
}

/// Newest request first, so the covers on screen now load before ones that
/// were scrolled past.
#[derive(Default)]
struct ThumbQueue {
    jobs: Mutex<Vec<ThumbJob>>,
    wake: Condvar,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    Updates,
    History,
    Browse,
    Downloads,
}

/// The browse tab: one source's popular list or search results.
#[derive(Default)]
struct Browse {
    source: usize,
    query: String,
    /// The query the results are for (`None`: the popular list).
    shown_query: Option<String>,
    results: Vec<SeriesInfo>,
    /// Pages of results loaded so far, and whether the site has more.
    page: u32,
    has_next: bool,
    /// Keys of results already in the library.
    in_library: HashSet<String>,
    request: u64,
    loading: bool,
    loaded: bool,
    error: Option<String>,
    /// Details loaded ahead for the result under the pointer.
    preload: preload::Preload,
    /// Results being added to the library straight from the grid.
    adding: HashSet<String>,
    hide_in_library: bool,
    /// Saved searches: (source id, query).
    saved: Vec<(String, String)>,
    /// Each source's first page of its popular list, when fetched, for
    /// switching back to it at once.
    popular_cache: HashMap<&'static str, (Instant, Vec<SeriesInfo>, bool)>,
}

/// How long an unfinished chapter stays in the library's "Continue reading"
/// quick resume row (7 days). Older entries remain in the History tab.
const CONTINUE_MAX_AGE: i64 = 7 * 24 * 60 * 60;

/// Unfinished chapters read within the last week, latest first, one per
/// series (at most four), for the library's "Continue reading" quick resume.
pub(super) fn continue_items_at(recent: &[RecentRow], now: i64) -> Vec<RecentRow> {
    let cutoff = now - CONTINUE_MAX_AGE;
    let mut items: Vec<RecentRow> = recent
        .iter()
        .filter(|r| !r.chapter.read && r.chapter.last_read_at.is_some_and(|t| t >= cutoff))
        .cloned()
        .collect();
    items.sort_by(|a, b| b.chapter.last_read_at.cmp(&a.chapter.last_read_at));
    let mut seen = HashSet::new();
    items.retain(|r| seen.insert(r.chapter.series_id));
    items.truncate(4);
    items
}

/// How long a source's popular list is shown again without fetching it.
const POPULAR_FRESH: Duration = Duration::from_secs(600);

/// Browse covers kept in memory across sources (each is ~1.4 MB with mipmaps),
/// so switching back to a source shows its covers at once.
const THUMBS_KEPT: usize = 96;
/// Library covers kept in memory at once; off-screen covers reload quickly from
/// the local disk cache without lowering cover resolution.
const COVERS_KEPT: usize = 120;

/// Where a source's last popular list is kept between sessions.
fn popular_file(source: &str) -> PathBuf {
    data_dir().join("browse").join(format!("{source}.json"))
}

enum Cover {
    Loading,
    Ready(TextureHandle),
    /// None to show (failed, or nothing to make one from), as of when:
    /// tried again after `COVER_RETRY` (a network hiccup, or a local
    /// series whose chapters weren't scanned yet).
    None(std::time::Instant),
}

/// How long a missing cover stays missing before it's tried again.
const COVER_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

impl Cover {
    fn retry_due(&self) -> bool {
        matches!(self, Cover::None(at) if at.elapsed() > COVER_RETRY)
    }
}

/// Moves `key` to the back (most recently used) of an LRU order.
fn touch<T: PartialEq>(order: &mut std::collections::VecDeque<T>, key: &T) {
    if let Some(pos) = order.iter().rposition(|k| k == key)
        && pos + 1 != order.len()
        && let Some(k) = order.remove(pos)
    {
        order.push_back(k);
    }
}

/// What a library screen asks the app to do.
pub enum Action {
    OpenChapter(ChapterRow),
    ShowSeries(Id),
    ShowLibrary,
    AddFolder,
    OpenFile,
    OpenFolder,
    ImportBackup,
    BackUpNow,
    RestoreBackup,
    OpenBackups,
    Settings,
    Keys,
    Quit,
    /// Flip `Settings::auto_download_new`.
    ToggleAutoDownload,
    /// Flip `Settings::delete_after_read`.
    ToggleDeleteAfterRead,
}

/// Which library series the modern layout shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Show {
    All,
    Unread,
    Downloaded,
    Online,
    Local,
    /// Series whose title matches another library series'.
    Duplicates,
}

impl Show {
    const ALL: [Show; 6] = [Show::All, Show::Unread, Show::Downloaded, Show::Online, Show::Local, Show::Duplicates];

    fn name(self) -> &'static str {
        match self {
            Show::All => "All",
            Show::Unread => "Unread",
            Show::Downloaded => "Downloaded",
            Show::Online => "Online",
            Show::Local => "Local",
            Show::Duplicates => "Duplicates",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Show::All => "all",
            Show::Unread => "unread",
            Show::Downloaded => "downloaded",
            Show::Online => "online",
            Show::Local => "local",
            Show::Duplicates => "duplicates",
        }
    }
}

/// A series about to be added whose title matches series already in the
/// library: the warning waits for Add anyway, Open or Cancel.
struct DuplicateAdd {
    title: String,
    existing: Vec<SeriesRow>,
    then: AddThen,
}

/// What Add anyway does.
enum AddThen {
    /// A Browse result, from the source at this index.
    Result(usize, SeriesInfo),
    /// A series that is already known (its page's Add to library).
    Series(SeriesRow),
}

pub struct Library {
    pub conn: Connection,
    /// A reload was asked for; done once, at the next `poll` the library
    /// is on screen (see `reload`).
    reload_due: bool,
    /// Lookups the screens make every frame, kept until the next reload
    /// (which every change goes through): series by id, the library
    /// folders, and when new chapters were last looked for.
    series_cache: std::cell::RefCell<HashMap<Id, Option<SeriesRow>>>,
    all_series_cache: std::cell::RefCell<Option<Vec<(Id, String)>>>,
    /// Index into `recent` of each series' latest reading.
    recent_by_series: HashMap<Id, usize>,
    roots_cache: Option<Vec<(Id, PathBuf)>>,
    last_check_cache: Option<Option<i64>>,
    /// `update-failures.txt`, read once per reload instead of every frame.
    failures_log: Option<String>,
    /// The reader is open: the library isn't on screen, so reloads wait.
    pub reading: bool,
    /// The modern side menu is hidden (the V logo toggles it).
    rail_hidden: bool,
    /// The side menu's categories are folded away.
    categories_folded: bool,
    pub downloads: Downloads,
    jobs: Sender<Job>,
    done: Receiver<Done>,
    done_tx: Sender<Done>,
    thumbs_queue: Arc<ThumbQueue>,
    ctx: egui::Context,
    /// Browse result covers, by URL.
    thumbs: HashMap<String, Cover>,
    /// Browse covers in the order they were first wanted, oldest first
    /// (the oldest go beyond `THUMBS_KEPT`).
    thumb_order: std::collections::VecDeque<String>,
    browse: Browse,
    /// Chapters got ready before they are clicked.
    ahead: ahead::Ahead,
    /// An online series whose chapter list is being refreshed.
    refreshing: Option<Id>,
    /// A series screen to switch to (when its details have arrived).
    show: Option<Id>,
    /// Chapters selected on the series screen (selection mode while any
    /// are, or after "Select"), and the last one clicked (Shift ranges).
    selected: HashSet<Id>,
    selecting: bool,
    select_anchor: Option<Id>,
    /// Series selected in the library grid (Ctrl / Shift-click), the last
    /// one clicked, and the grid's order last frame (for Shift ranges).
    picked: HashSet<Id>,
    pick_anchor: Option<Id>,
    grid_order: Vec<Id>,
    /// Which chapters the series screen lists.
    filter: ChapterFilter,
    /// The "Move to another source" window.
    migration: Option<Migration>,
    cover_editor: Option<CoverEditor>,
    scanning: bool,
    /// A short message for the user, shown as a toast (see `status_toast`).
    status: Option<String>,
    /// The message the toast shows and since when (hovering it restarts the
    /// clock).
    status_since: Option<(String, std::time::Instant)>,
    series: Vec<SeriesRow>,
    recent: Vec<RecentRow>,
    /// The Updates tab: chapters found by library updates, how many unread
    /// ones arrived since the tab was last opened, and when that was before
    /// this visit (rows found after it are marked new).
    updates: Vec<db::UpdateRow>,
    updates_unseen: u32,
    updates_seen_before: i64,
    categories: Vec<Category>,
    category: Option<Id>,
    search: String,
    covers: HashMap<Id, Cover>,
    /// Library covers, least recently shown first (evicted beyond `COVERS_KEPT`).
    cover_order: std::collections::VecDeque<Id>,
    /// Series screen cache, and the series' genres.
    /// The open series, its chapters (shared: screens take a copy every
    /// frame) and categories.
    open_series: Option<(SeriesRow, Arc<Vec<ChapterRow>>, Vec<Id>)>,
    open_genres: Vec<String>,
    tab: Tab,
    newest_first: bool,
    sort: Sort,
    unread_only: bool,
    db_path: PathBuf,
    /// A library update in progress: (series checked, of how many).
    updating: Option<(usize, usize)>,
    /// Why series could not be checked in the last update (status hover).
    update_failures: Vec<String>,
    /// Whether the in-app update log modal is open.
    pub update_log_open: bool,
    /// (series title, chapter title) by chapter path, for the downloads tab.
    labels: HashMap<String, (String, String)>,
    /// Source breakages the user dismissed: (source, when).
    dismissed: HashSet<(String, i64)>,
    checking_sources: bool,
    /// Scheduled work and its settings, shared with the scheduler thread.
    pub background: Arc<Background>,
    /// Titles on library covers (set by the app from its settings).
    pub show_titles: bool,
    /// The keys for Settings, the shortcut list and opening a file, shown
    /// in the menus.
    pub menu_keys: [String; 4],
    /// Download settings the modern downloads panel shows (set by the app).
    pub auto_download_new: bool,
    pub delete_after_read: bool,
    /// The modern layout's library filter, list view and genre filter.
    show_filter: Show,
    list_view: bool,
    genre: Option<String>,
    /// Library series of each genre, most series first.
    genres: Vec<(String, Vec<Id>)>,
    all_genres: bool,
    category_counts: HashMap<Id, u32>,
    /// Series in the library, whatever category is chosen.
    library_count: usize,
    /// Series with downloaded chapters, for the number of downloads it was
    /// worked out from.
    downloaded_series: (u64, HashSet<Id>),
    /// Library series whose title matches another's (whole library, not
    /// only the open category).
    duplicate_ids: HashSet<Id>,
    /// The "already in your library" warning, while it's open.
    duplicate_add: Option<DuplicateAdd>,
    /// A category being named in the side menu.
    new_category: Option<String>,
    /// The side menu's name box was just opened and should take the keyboard
    /// (once: asking every frame kept it from ever losing focus).
    new_category_focus: bool,
    /// A name being typed for a new category in a series' Categories menu.
    menu_new_category: Option<String>,
    /// The series screen's "go to chapter" text, and whether the
    /// description is shown in full.
    chapter_query: String,
    description_open: bool,
    /// Searching every source at once (browse).
    search_all: Option<SearchAll>,
    /// Monotonic counter invalidating in-flight `set_custom_cover` jobs on
    /// resubmit, reset, or cancel.
    cover_request: u64,
}

/// A search across every source: results per source (`None` while that
/// source answers).
struct SearchAll {
    query: String,
    request: u64,
    found: Vec<Option<Result<Vec<SeriesInfo>, String>>>,
}

/// What the scheduler thread does on its own, and the settings for it (the
/// app copies them in). It runs whether or not the window is shown, so
/// updates and backups keep happening with Vertika in the tray.
#[derive(Default)]
pub struct Background {
    pub updating: AtomicBool,
    pub backing_up: AtomicBool,
    /// Hours between automatic checks for new chapters (0 = off).
    pub update_hours: AtomicU32,
    pub auto_backup: AtomicBool,
    /// Download the chapters an update finds.
    pub auto_download: AtomicBool,
    pub backup_dir: Mutex<PathBuf>,
    /// Asks for a check for new chapters now.
    check_now: AtomicBool,
    wake: (Mutex<()>, Condvar),
}

impl Background {
    /// Starts a check for new chapters as soon as possible.
    pub fn check_now(&self) {
        self.check_now.store(true, Ordering::Relaxed);
        self.wake.1.notify_all();
    }
}

/// How many automatic and manual library backups are kept.
pub const BACKUPS_KEPT: usize = 10;

/// Where backups go unless the settings name another folder.
pub fn default_backup_dir() -> PathBuf {
    data_dir().join("backups")
}

/// Where the library, covers, cache and downloads live: a `data` folder
/// next to the exe in portable mode (a `portable.txt` file beside it),
/// otherwise the user's app data folder.
pub fn data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        portable_dir()
            .or_else(|| eframe::storage_dir("vertika"))
            .unwrap_or_else(|| PathBuf::from("."))
    })
    .clone()
}

pub fn portable_dir() -> Option<PathBuf> {
    static PORTABLE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PORTABLE
        .get_or_init(|| {
            let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
            exe_dir.join("portable.txt").is_file().then(|| exe_dir.join("data"))
        })
        .clone()
}

impl Library {
    pub fn open_update_failures_log(&mut self) {
        self.failures_log = None;
        self.update_log_open = true;
    }

    pub fn open(ctx: &egui::Context) -> Result<Self, String> {
        let dir = data_dir();
        let db_path = dir.join("library.db");
        let restored = apply_restore(&db_path, &default_backup_dir());
        let conn = db::open(&db_path).map_err(|e| format!("library database: {e}"))?;
        let _ = db::upgrade_cover_urls(&conn, crate::sources::util::full_size);
        let (jobs, job_rx) = channel();
        let (done_tx, done) = channel();
        let covers_dir = dir.join("covers");
        let thumbs_queue = Arc::new(ThumbQueue::default());
        let _ = std::fs::create_dir_all(&covers_dir);
        for i in 0..THUMB_WORKERS {
            let (queue, done, ctx, dir) = (thumbs_queue.clone(), done_tx.clone(), ctx.clone(), covers_dir.clone());
            thread::Builder::new()
                .name(format!("thumbs-{i}"))
                .spawn(move || thumb_worker(&queue, &dir, &done, &ctx))
                .map_err(|e| e.to_string())?;
        }
        let worker_ctx = ctx.clone();
        let worker_done = done_tx.clone();
        let worker_db = db_path.clone();
        thread::Builder::new()
            .name("library".into())
            .spawn(move || worker(&worker_db, &job_rx, &worker_done, &worker_ctx))
            .map_err(|e| e.to_string())?;
        let mut lib = Self {
            conn,
            downloads: Downloads::start(ctx),
            jobs,
            done,
            done_tx,
            thumbs_queue,
            ctx: ctx.clone(),
            thumbs: HashMap::new(),
            thumb_order: Default::default(),
            rail_hidden: false,
            reload_due: false,
            series_cache: Default::default(),
            all_series_cache: Default::default(),
            recent_by_series: HashMap::new(),
            roots_cache: None,
            last_check_cache: None,
            failures_log: None,
            reading: false,
            categories_folded: false,
            browse: Browse::default(),
            ahead: ahead::Ahead::default(),
            refreshing: None,
            show: None,
            selected: HashSet::new(),
            selecting: false,
            select_anchor: None,
            picked: HashSet::new(),
            pick_anchor: None,
            grid_order: Vec::new(),
            filter: ChapterFilter::default(),
            migration: None,
            cover_editor: None,
            scanning: false,
            status: None,
            status_since: None,
            series: Vec::new(),
            recent: Vec::new(),
            updates: Vec::new(),
            updates_unseen: 0,
            updates_seen_before: 0,
            categories: Vec::new(),
            category: None,
            search: String::new(),
            covers: HashMap::new(),
            cover_order: std::collections::VecDeque::new(),
            open_series: None,
            open_genres: Vec::new(),
            tab: Tab::Library,
            newest_first: true,
            sort: Sort::Title,
            unread_only: false,
            db_path,
            updating: None,
            update_failures: Vec::new(),
            update_log_open: false,
            labels: HashMap::new(),
            dismissed: HashSet::new(),
            checking_sources: false,
            background: Arc::new(Background::default()),
            show_titles: true,
            menu_keys: Default::default(),
            auto_download_new: false,
            delete_after_read: false,
            show_filter: Show::All,
            list_view: false,
            genre: None,
            genres: Vec::new(),
            all_genres: false,
            category_counts: HashMap::new(),
            library_count: 0,
            downloaded_series: (u64::MAX, HashSet::new()),
            duplicate_ids: HashSet::new(),
            duplicate_add: None,
            new_category: None,
            new_category_focus: false,
            menu_new_category: None,
            chapter_query: String::new(),
            description_open: false,
            search_all: None,
            cover_request: 0,
        };
        {
            let (bg, db_path, done, ctx, downloads) =
                (lib.background.clone(), lib.db_path.clone(), lib.done_tx.clone(), ctx.clone(), lib.downloads.clone());
            thread::Builder::new()
                .name("scheduler".into())
                .spawn(move || scheduler(&bg, &db_path, &done, &ctx, &downloads))
                .map_err(|e| e.to_string())?;
        }
        lib.status = match restored {
            Ok(false) => None,
            Ok(true) => Some("Library restored from the backup".to_owned()),
            Err(e) => Some(format!("Restoring the backup failed: {e}")),
        };
        let setting = |key| db::get_setting(&lib.conn, key).ok().flatten().unwrap_or_default();
        lib.sort = Sort::ALL.into_iter().find(|s| s.key() == setting("library_sort")).unwrap_or(Sort::Title);
        lib.unread_only = setting("library_unread_only") == "1";
        lib.show_filter = Show::ALL.into_iter().find(|s| s.key() == setting("library_show")).unwrap_or(Show::All);
        lib.list_view = setting("library_view") == "list";
        lib.newest_first = setting("chapters_oldest_first") != "1";
        lib.filter = ChapterFilter::parse(&setting("chapter_filter"));
        lib.browse.hide_in_library = setting("browse_hide_in_library") == "1";
        lib.rail_hidden = setting("rail_hidden") == "1";
        lib.categories_folded = setting("categories_folded") == "1";
        lib.browse.saved = setting("saved_searches")
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(s, q)| (s.to_owned(), q.to_owned()))
            .collect();
        lib.reload_now();
        lib.rescan();
        Ok(lib)
    }

    pub fn rescan(&mut self) {
        if !self.scanning {
            self.scanning = true;
            let _ = self.jobs.send(Job::Scan);
        }
    }

    /// Re-reads the lists from the database.
    /// Asks for the library to be read again from the database. It happens
    /// once at the start of the next frame however often it was asked for
    /// (startup asked four times in a row), and not while reading: a reload
    /// is several queries over every chapter, and on the reader's thread it
    /// cost a 16-19 ms hitch when a background check finished mid-chapter.
    pub fn reload(&mut self) {
        self.roots_cache = None;
        self.reload_due = true;
        self.ctx.request_repaint();
    }

    /// A series by id, from memory when it was looked up since the last
    /// reload (the Updates and History lists ask for every row, every frame).
    pub(crate) fn series_by_id(&self, id: Id) -> Option<SeriesRow> {
        if let Some(s) = self.series.iter().find(|s| s.id == id) {
            return Some(s.clone());
        }
        self.series_cache
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| db::series(&self.conn, id).ok().flatten())
            .clone()
    }

    /// The library folders (cached until the next reload).
    pub fn roots(&mut self) -> Vec<(Id, PathBuf)> {
        self.roots_cache.get_or_insert_with(|| db::roots(&self.conn).unwrap_or_default()).clone()
    }

    /// When new chapters were last looked for (cached until the next reload).
    pub(crate) fn last_update_check(&mut self) -> Option<i64> {
        *self
            .last_check_cache
            .get_or_insert_with(|| db::get_setting(&self.conn, "last_update_check").ok().flatten().and_then(|v| v.parse().ok()))
    }

    fn reload_now(&mut self) {
        self.reload_due = false;
        self.series_cache.get_mut().clear();
        *self.all_series_cache.get_mut() = None;
        self.roots_cache = None;
        self.last_check_cache = None;
        self.failures_log = None;
        let started = Instant::now();
        self.series = db::list_series(&self.conn, self.category).unwrap_or_default();
        self.recent = db::recent(&self.conn, 100).unwrap_or_default();
        self.recent_by_series.clear();
        for (i, r) in self.recent.iter().enumerate() {
            self.recent_by_series.entry(r.chapter.series_id).or_insert(i);
        }
        self.updates = db::updates(&self.conn, 300).unwrap_or_default();
        if self.tab == Tab::Updates {
            self.mark_updates_seen();
        } else {
            let seen = self.updates_seen();
            self.updates_unseen = db::unread_updates_since(&self.conn, seen).unwrap_or(0);
        }
        self.categories = db::categories(&self.conn).unwrap_or_default();
        if self.category.is_some_and(|c| !self.categories.iter().any(|k| k.id == c)) {
            self.category = None;
            self.series = db::list_series(&self.conn, None).unwrap_or_default();
        }
        if self.category.is_none() {
            self.library_count = self.series.len();
            self.duplicate_ids = duplicate_series(&self.series);
        } else {
            let all = db::list_series(&self.conn, None).unwrap_or_default();
            self.library_count = all.len();
            self.duplicate_ids = duplicate_series(&all);
        }
        self.category_counts = db::category_counts(&self.conn).unwrap_or_default();
        let mut genres: Vec<(String, Vec<Id>)> = db::genre_members(&self.conn).unwrap_or_default().into_iter().collect();
        genres.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        self.genres = genres;
        if let Some((s, _, _)) = &self.open_series {
            let id = s.id;
            self.load_series(id);
        }
        crate::app::trace(format_args!("library reload {:.2} ms", started.elapsed().as_secs_f32() * 1000.0));
    }

    pub fn load_series(&mut self, id: Id) {
        self.open_genres = db::series_genres(&self.conn, id).unwrap_or_default();
        self.open_series = db::series(&self.conn, id).ok().flatten().map(|s| {
            let chapters = db::chapters(&self.conn, id).unwrap_or_default();
            let cats = db::series_categories(&self.conn, id).unwrap_or_default();
            (s, Arc::new(chapters), cats)
        });
    }

    /// Finds the library entry for a chapter path, adding its series to the
    /// library if it was opened from outside any library folder.
    pub fn chapter_for_path(&mut self, path: &Path) -> Option<ChapterRow> {
        if let Some(row) = db::chapter_by_path(&self.conn, path).ok().flatten() {
            // Opening a chapter of a removed local series brings it back.
            if db::readd_local(&self.conn, row.series_id).unwrap_or(false) {
                self.reload();
            }
            return Some(row);
        }
        if sources::parse_path(&path.to_string_lossy()).is_some() {
            return None;
        }
        let parent = path.parent()?;
        let found = scan::scan_series(parent)?;
        db::apply_scan(&mut self.conn, None, &[found], &[parent.to_path_buf()]).ok()?;
        self.reload();
        db::chapter_by_path(&self.conn, path).ok().flatten()
    }

    /// Imports a Suwayomi / Mihon backup and reports the result in the status line.
    pub fn import_backup(&mut self, path: &Path) {
        self.status = Some(match crate::backup::import_file(&mut self.conn, path) {
            Ok(r) => r.summary(),
            Err(e) => format!("Import failed: {e}"),
        });
        self.reload();
    }

    pub fn add_folder(&mut self, path: &Path) {
        if db::add_root(&self.conn, path).is_ok() {
            self.roots_cache = None;
            self.status = Some(format!("Added {}", path.display()));
            self.scanning = false;
            self.rescan();
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        self.poll_done(ctx);
        if self.reload_due && !self.reading {
            self.reload_now();
        }
    }

    fn poll_done(&mut self, ctx: &egui::Context) {
        while let Ok(done) = self.done.try_recv() {
            match done {
                Done::Scanned(result) => {
                    self.scanning = false;
                    if let Err(e) = result {
                        self.status = Some(format!("Scan failed: {e}"));
                    }
                    self.reload();
                }
                Done::Cover { series_id, image } => {
                    // Evicted or dropped while entering the reader: don't upload.
                    if let Some(c) = self.covers.get_mut(&series_id) {
                        *c = match image {
                            Some(img) => Cover::Ready(ctx.load_texture(
                                format!("cover{series_id}"),
                                img,
                                cover_texture_options(),
                            )),
                            None => Cover::None(std::time::Instant::now()),
                        };
                    }
                }
                Done::Thumb { url, image } => {
                    // Dropped meanwhile (a new search or evicted): don't upload.
                    if let Some(c) = self.thumbs.get_mut(&url) {
                        *c = match image {
                            Some(img) => Cover::Ready(ctx.load_texture(
                                format!("thumb {url}"),
                                img,
                                cover_texture_options(),
                            )),
                            None => Cover::None(std::time::Instant::now()),
                        };
                    }
                }
                Done::Results { request, source, page, result } => {
                    if request != self.browse.request {
                        continue;
                    }
                    self.browse.loading = false;
                    self.browse.loaded = true;
                    match result {
                        Ok(listing) => {
                            crate::health::resolve(source);
                            let mut results = if page > 1 { std::mem::take(&mut self.browse.results) } else { Vec::new() };
                            for s in listing.series {
                                if !results.iter().any(|r| r.key == s.key) {
                                    results.push(s);
                                }
                            }
                            self.browse.page = page;
                            self.browse.has_next = listing.has_next;
                            self.browse.in_library = self.keys_in_library(source, &results);
                            if page == 1 && self.browse.shown_query.is_none() {
                                self.browse.popular_cache.insert(source, (Instant::now(), results.clone(), listing.has_next));
                                let file = popular_file(source);
                                if let (Some(dir), Ok(json)) = (file.parent(), serde_json::to_string(&(&results, listing.has_next))) {
                                    let _ = std::fs::create_dir_all(dir);
                                    let _ = std::fs::write(&file, json);
                                }
                            }
                            self.browse.results = results;
                            self.browse.error = None;
                        }
                        // A later page failing keeps what is shown.
                        Err(e) if page > 1 => {
                            self.browse.has_next = false;
                            self.status = Some(e);
                        }
                        // So does a refresh of a list shown from before.
                        Err(e) if !self.browse.results.is_empty() => {
                            self.status = Some(format!("Showing the list from before: {e}"));
                        }
                        Err(e) => {
                            self.browse.results.clear();
                            self.browse.error = Some(e);
                        }
                    }
                }
                Done::Preloaded { source, key, result } => {
                    if self.browse.preload.arrived(source, &key, result.as_ref().ok(), Instant::now()) {
                        let _ = self.done_tx.send(Done::Details { source, key, add: false, result });
                        self.ctx.request_repaint();
                    }
                }
                Done::Details { source, key, add, result } => {
                    if add {
                        self.browse.adding.remove(&key);
                    } else {
                        // Only this series' spinner: another one may have
                        // been opened since.
                        let refreshing_this = self.refreshing.is_some_and(|id| {
                            db::series(&self.conn, id).ok().flatten().is_some_and(|s| {
                                sources::parse_path(&s.path.to_string_lossy()).is_some_and(|(src, k)| src.id() == source && k == key)
                            })
                        });
                        if refreshing_this {
                            self.refreshing = None;
                        }
                    }
                    match result {
                        Ok(details) => {
                            crate::health::resolve(source);
                            match db::upsert_online(&mut self.conn, source, &details) {
                                Ok((id, _)) => {
                                    if add {
                                        let _ = db::set_in_library(&self.conn, id, true);
                                        self.browse.in_library.insert(key);
                                        self.status = Some(format!("Added {} to the library", details.series.title));
                                    }
                                    self.reload();
                                }
                                Err(e) => self.status = Some(format!("Could not save series: {e}")),
                            }
                        }
                        Err(e) => self.status = Some(e),
                    }
                }
                Done::SourceCheck(report) => {
                    // Each source's block starts unindented; failed steps say FAIL.
                    let mut failing = Vec::new();
                    let mut current = "";
                    for line in report.lines() {
                        if !line.starts_with(' ') {
                            current = line.split(" (").next().unwrap_or(line);
                        } else if line.trim_start().starts_with("FAIL") && failing.last() != Some(&current) {
                            failing.push(current);
                        }
                    }
                    self.checking_sources = false;
                    self.status = Some(if failing.is_empty() {
                        "All sources work".to_owned()
                    } else {
                        format!("Problems with {}", failing.join(", "))
                    });
                    self.update_failures = report.lines().filter(|l| l.contains("FAIL")).map(str::to_owned).collect();
                }
                Done::MigrateResults { request, source, result } => {
                    if result.is_ok() {
                        if let Some(src) = sources::all().get(source) {
                            crate::health::resolve(src.id());
                        }
                    }
                    if let Some(m) = &mut self.migration
                        && m.request == request
                    {
                        m.found[source] = Some(result);
                    }
                }
                Done::SearchAll { request, source, result } => {
                    if result.is_ok() {
                        if let Some(src) = sources::all().get(source) {
                            crate::health::resolve(src.id());
                        }
                    }
                    if let Some(s) = &mut self.search_all
                        && s.request == request
                    {
                        s.found[source] = Some(result);
                    }
                }
                Done::MigrateTo { from, source, result } => {
                    if let Some(m) = &mut self.migration {
                        m.moving = None;
                    }
                    if result.is_ok() {
                        crate::health::resolve(source);
                    }
                    match result.and_then(|d| db::upsert_online(&mut self.conn, source, &d).map_err(|e| e.to_string())) {
                        Ok((to, _)) if to != from => {
                            let carried = self.move_series(from, to);
                            self.migration = None;
                            self.status = Some(format!("Moved; progress carried over for {carried} chapters"));
                            self.show = Some(to);
                            self.reload();
                        }
                        Ok(_) => self.status = Some("That is the same series".to_owned()),
                        Err(e) => self.status = Some(format!("Could not move: {e}")),
                    }
                }
                Done::CustomCover { request, series_id, result } => self.custom_cover_made(request, series_id, result),
                Done::BackedUp { result, quiet } => {
                    match result {
                        Ok(path) if !quiet => {
                            self.status = Some(format!("Backed up to {}", path.display()));
                        }
                        Ok(_) => {}
                        Err(e) => self.status = Some(format!("Backup failed: {e}")),
                    }
                }
                Done::UpdateProgress { done, total, found } => {
                    self.updating = Some((done, total));
                    if found {
                        self.reload();
                    }
                }
                Done::UpdateFinished(r) => {
                    self.updating = None;
                    self.failures_log = None;
                    self.last_check_cache = None;
                    // New chapters show as the Updates tab's count; only
                    // problems get a line of their own.
                    let mut status = String::new();
                    if !r.failed.is_empty() {
                        status = format!("{} series couldn't be checked", r.failed.len());
                    }
                    self.status = (!status.is_empty()).then_some(status);
                    self.update_failures = r.failed;
                    self.reload();
                }
            }
        }
    }

    /// Checks every online series in the library for new chapters (but
    /// completed ones, see `db::online_library`), in the background (see `run_update`). Does nothing if a check is running.
    pub fn update_library(&mut self) {
        if self.background.updating.load(Ordering::Relaxed) {
            return;
        }
        self.update_failures.clear();
        let (bg, db_path, done, ctx, downloads) =
            (self.background.clone(), self.db_path.clone(), self.done_tx.clone(), self.ctx.clone(), self.downloads.clone());
        let _ = thread::Builder::new().name("update".into()).spawn(move || run_update(&bg, &db_path, &done, &ctx, &downloads));
    }

    /// Writes a backup of the library database into `dir` in the
    /// background, keeping the newest `BACKUPS_KEPT` there.
    pub fn back_up(&mut self, dir: PathBuf) {
        if self.background.backing_up.swap(true, Ordering::Relaxed) {
            return;
        }
        self.status = Some("Backing up the library".to_owned());
        let (db_path, bg) = (self.db_path.clone(), self.background.clone());
        self.spawn_request(move || {
            let result = write_backup(&db_path, &dir);
            bg.backing_up.store(false, Ordering::Relaxed);
            Done::BackedUp { result, quiet: false }
        });
    }

    /// Checks a backup file and puts it in place of the library the next
    /// time Vertika starts (the open library can't be swapped while its
    /// background threads use it).
    pub fn stage_restore(&mut self, file: &Path) {
        self.status = Some(match db::check_backup(file) {
            Err(e) => format!("Can't restore {}: {e}", file.display()),
            Ok(()) => match std::fs::copy(file, self.db_path.with_extension("restore")) {
                Ok(_) => "Restart Vertika to finish restoring. Your current library is kept in the backups folder.".to_owned(),
                Err(e) => format!("Can't restore: {e}"),
            },
        });
    }

    /// Runs a source request on its own thread; its result comes back
    /// through `poll`. One source failing never holds up anything else.
    fn spawn_request(&self, f: impl FnOnce() -> Done + Send + 'static) {
        let (done, ctx) = (self.done_tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let _ = done.send(f());
            ctx.request_repaint();
        });
    }

    /// `spawn_request` for something the user just clicked (a listing, a
    /// search, a series being opened or added): it skips the site's pacing,
    /// as a chapter being opened does, and the library update holds back
    /// meanwhile. On a source with many library series the hourly update
    /// keeps the pacing queue full for minutes, and a click otherwise waited
    /// at the back of it.
    fn spawn_clicked(&self, f: impl FnOnce() -> Done + Send + 'static) {
        self.spawn_request(move || {
            let _foreground = net::Foreground::begin();
            f()
        });
    }

    /// Loads the browse source's popular list, or searches it.
    fn browse_load(&mut self, query: Option<String>) {
        // The old results go at once: kept on screen while the new ones
        // load, their covers (just dropped) flickered back before being
        // replaced.
        self.browse.shown_query = query;
        self.browse.error = None;
        self.browse.results.clear();
        self.browse.in_library.clear();
        self.browse.has_next = false;
        self.drop_pending_thumbs();
        let source = sources::all()[self.browse.source].id();
        if self.browse.shown_query.is_none() {
            // Seen in the last few minutes: as it was, without asking the
            // site. Seen before (this session or the last): shown at once
            // while the site is asked again.
            let cached = match self.browse.popular_cache.get(source) {
                Some((at, results, has_next)) => Some((at.elapsed() < POPULAR_FRESH, results.clone(), *has_next)),
                None => std::fs::read_to_string(popular_file(source))
                    .ok()
                    .and_then(|text| serde_json::from_str::<(Vec<SeriesInfo>, bool)>(&text).ok())
                    .map(|(results, has_next)| (false, results, has_next)),
            };
            if let Some((fresh, results, has_next)) = cached {
                self.browse.loaded = true;
                self.browse.page = 1;
                self.browse.has_next = has_next;
                self.browse.in_library = self.keys_in_library(source, &results);
                self.browse.results = results;
                if fresh {
                    self.browse.request += 1;
                    self.browse.loading = false;
                    return;
                }
            }
        }
        self.browse_page(1);
    }

    /// The keys of `results` whose series are in the library.
    fn keys_in_library(&self, source: &str, results: &[SeriesInfo]) -> HashSet<String> {
        results
            .iter()
            .filter(|r| {
                db::series_by_path(&self.conn, &sources::path_for(source, &r.key))
                    .ok()
                    .flatten()
                    .and_then(|id| db::series(&self.conn, id).ok().flatten())
                    .is_some_and(|s| s.in_library)
            })
            .map(|r| r.key.clone())
            .collect()
    }

    /// Loads one page of the current listing (pages after the first are
    /// added below the results already shown).
    fn browse_page(&mut self, page: u32) {
        let source = sources::all()[self.browse.source].clone();
        let query = self.browse.shown_query.clone();
        self.browse.request += 1;
        self.browse.loading = true;
        let request = self.browse.request;
        self.spawn_clicked(move || {
            let result = match &query {
                Some(q) => source.search(q, page),
                None => source.popular(page),
            };
            if result.is_ok() {
                crate::health::resolve(source.name());
            }
            Done::Results { request, source: source.id(), page, result: result.map_err(|e| with_source(source.name(), &e)) }
        });
    }

    /// Fetches an online series' details and chapters into the library
    /// (or uses what was loaded ahead).
    fn fetch_details(&mut self, source: Arc<dyn Source>, key: String) {
        if let Some(details) = self.browse.preload.take(source.id(), &key, Instant::now()) {
            let _ = self.done_tx.send(Done::Details { source: source.id(), key, add: false, result: Ok(details) });
            self.ctx.request_repaint();
            return;
        }
        if self.browse.preload.want(source.id(), &key) {
            return;
        }
        self.spawn_clicked(move || {
            let result = source.series(&key);
            if result.is_ok() {
                crate::health::resolve(source.name());
            }
            Done::Details {
                source: source.id(),
                add: false,
                result: result.map_err(|e| with_source(source.name(), &e)),
                key,
            }
        });
    }

    /// Shows a browse result at once. One never seen before starts with what
    /// was loaded ahead, else with what the listing says; its screen then
    /// asks for the rest as it opens.
    fn open_result(&mut self, source_index: usize, r: &SeriesInfo, actions: &mut Vec<Action>) {
        let source = sources::all()[source_index].id();
        let known = db::series_by_path(&self.conn, &sources::path_for(source, &r.key)).ok().flatten();
        let opened = known.map_or_else(
            || match self.browse.preload.peek(source, &r.key, Instant::now()) {
                Some(details) => db::upsert_online(&mut self.conn, source, details),
                None => db::upsert_online(&mut self.conn, source, &SeriesDetails { series: r.clone(), chapters: Vec::new() }),
            }
            .map(|(id, _)| id),
            Ok,
        );
        match opened {
            Ok(id) => actions.push(Action::ShowSeries(id)),
            Err(e) => self.status = Some(format!("Could not save series: {e}")),
        }
    }

    /// The pointer is on a browse result: one never seen before is loaded
    /// ahead once the pointer rests there.
    fn hover_result(&mut self, source_index: usize, r: &SeriesInfo) {
        let source = sources::all()[source_index].clone();
        let now = Instant::now();
        match self.browse.preload.hover(source.id(), &r.key, now) {
            preload::Hover::Wait(left) => self.ctx.request_repaint_after(left),
            preload::Hover::Nothing => {}
            preload::Hover::Rested => {
                let known = db::series_by_path(&self.conn, &sources::path_for(source.id(), &r.key)).ok().flatten();
                if known.is_some() || !self.browse.preload.begin(source.id(), &r.key, now) {
                    return;
                }
                let key = r.key.clone();
                self.spawn_clicked(move || {
                    let result = source.series(&key).map_err(|e| with_source(source.name(), &e));
                    Done::Preloaded { source: source.id(), key, result }
                });
            }
        }
    }

    /// Adds a browse result to the library (or takes it out) without
    /// opening it; an unknown series' details are fetched first. Adding one
    /// whose title matches a library series asks first.
    fn toggle_result(&mut self, r: &SeriesInfo) {
        let inside = self.browse.in_library.contains(&r.key);
        if !inside {
            let existing = self.library_matches(&r.title, None);
            if !existing.is_empty() {
                self.duplicate_add =
                    Some(DuplicateAdd { title: r.title.clone(), existing, then: AddThen::Result(self.browse.source, r.clone()) });
                return;
            }
        }
        self.toggle_result_now(self.browse.source, r, inside);
    }

    /// Library series (other than `except`) whose title matches `title`.
    fn library_matches(&self, title: &str, except: Option<Id>) -> Vec<SeriesRow> {
        let key = title_key(title);
        if key.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<SeriesRow> = db::list_series(&self.conn, None)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| Some(s.id) != except && title_key(&s.title) == key)
            .collect();
        found.sort_by_key(|s| s.id);
        found
    }

    fn toggle_result_now(&mut self, source_index: usize, r: &SeriesInfo, inside: bool) {
        let Some(source) = sources::all().get(source_index).cloned() else { return };
        // The marks belong to the source being browsed; the warning may have
        // stayed open while another was picked.
        let marks = self.browse.source == source_index;
        let known = db::series_by_path(&self.conn, &sources::path_for(source.id(), &r.key)).ok().flatten();
        match known {
            Some(id) => {
                let _ = db::set_in_library(&self.conn, id, !inside);
                if marks {
                    if inside {
                        self.browse.in_library.remove(&r.key);
                    } else {
                        self.browse.in_library.insert(r.key.clone());
                    }
                }
                self.reload();
            }
            None if !inside && self.browse.adding.insert(r.key.clone()) => {
                let key = r.key.clone();
                self.spawn_clicked(move || {
                    let result = source.series(&key);
                    if result.is_ok() {
                        crate::health::resolve(source.name());
                    }
                    Done::Details {
                        source: source.id(),
                        add: true,
                        result: result.map_err(|e| with_source(source.name(), &e)),
                        key,
                    }
                });
            }
            None => {}
        }
    }

    /// Searches every source for a series' title, to move it.
    fn migration_search(&mut self, from: Id, query: String) {
        let request = self.migration.as_ref().map_or(1, |m| m.request + 1);
        let all = sources::all();
        self.migration = Some(Migration { from, query: query.clone(), request, found: vec![None; all.len()], moving: None });
        for (i, source) in all.iter().enumerate() {
            let (source, query) = (source.clone(), query.clone());
            self.spawn_clicked(move || {
                let res = source.search(&query, 1);
                if res.is_ok() {
                    crate::health::resolve(source.name());
                }
                Done::MigrateResults {
                    request,
                    source: i,
                    // The window names each source already.
                    result: res.map(|l| l.series).map_err(|e| e.to_string()),
                }
            });
        }
    }

    /// Carries reading state from one series to another, chapter by chapter
    /// number, along with its categories. The old series leaves the library
    /// if it is an online one (a local folder stays). Returns how many
    /// chapters had something to carry over.
    fn move_series(&mut self, from: Id, to: Id) -> usize {
        let old = db::chapters(&self.conn, from).unwrap_or_default();
        let new = db::chapters(&self.conn, to).unwrap_or_default();
        let by_number: HashMap<String, Id> =
            new.iter().rev().filter_map(|c| Some((chapter_number(&c.title)?, c.id))).collect();
        let mut carried = 0;
        for c in old.iter().filter(|c| c.read || c.bookmarked || c.last_read_at.is_some()) {
            if let Some(to_chapter) = chapter_number(&c.title).and_then(|n| by_number.get(&n)) {
                let _ = db::copy_chapter_state(&self.conn, c.id, *to_chapter);
                carried += 1;
            }
        }
        for cat in db::series_categories(&self.conn, from).unwrap_or_default() {
            let _ = db::set_series_category(&self.conn, to, cat, true);
        }
        let _ = db::set_in_library(&self.conn, to, true);
        if db::series(&self.conn, from).ok().flatten().is_some_and(|s| s.source.is_some()) {
            let _ = db::set_in_library(&self.conn, from, false);
        }
        carried
    }

    /// The "Move to another source" window.

    /// Opens the cover editor modal for `series_id`.
    pub fn open_cover_editor(&mut self, series_id: Id, series_title: String, custom_cover: Option<String>) {
        self.cover_editor = Some(CoverEditor {
            series_id,
            series_title,
            input: String::new(),
            error: None,
            has_custom: custom_cover.is_some(),
            busy: false,
        });
    }

    /// Sets a user-chosen cover for `series_id` from a local file path or web URL.
    /// Starts making a custom cover from a file or URL (in the background:
    /// downloading, decoding and resizing took the UI thread with it);
    /// `Done::CustomCover` finishes it.
    pub fn set_custom_cover(&mut self, series_id: Id, input: &str) -> Result<(), String> {
        let mut raw = input.trim().trim_matches('"');
        if let Some(rest) = raw.strip_prefix("file:///") {
            raw = rest;
        } else if let Some(rest) = raw.strip_prefix("file://") {
            raw = rest;
        }
        if raw.is_empty() {
            return Err("Please provide a file path or URL".into());
        }
        self.cover_request += 1;
        let request = self.cover_request;
        let raw = raw.to_owned();
        self.status = Some("Setting the cover…".into());
        self.spawn_request(move || {
            crate::net::background_thread();
            Done::CustomCover { request, series_id, result: make_custom_cover(series_id, request, &raw) }
        });
        Ok(())
    }

    /// The end of `set_custom_cover`, back on the UI thread.
    fn custom_cover_made(&mut self, request: u64, series_id: Id, result: Result<(ColorImage, PathBuf, PathBuf), String>) {
        if request != self.cover_request {
            if let Ok((_, tmp_full, tmp_thumb)) = result {
                let _ = std::fs::remove_file(tmp_full);
                let _ = std::fs::remove_file(tmp_thumb);
            }
            return;
        }
        let editing = self.cover_editor.as_ref().is_some_and(|ed| ed.series_id == series_id);
        let (thumb, tmp_full, tmp_thumb) = match result {
            Ok(v) => v,
            Err(e) => {
                if editing && let Some(ed) = &mut self.cover_editor {
                    ed.busy = false;
                    ed.error = Some(e);
                } else {
                    self.status = Some(format!("Couldn't set the cover: {e}"));
                }
                return;
            }
        };
        let covers_dir = data_dir().join("covers");
        let dest_full = covers_dir.join(format!("{series_id}-custom.jpg"));
        let dest_thumb = covers_dir.join(format!("{series_id}-custom-{COVER_W}.jpg"));
        let _ = std::fs::rename(&tmp_thumb, &dest_thumb).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp_thumb);
        });
        let _ = std::fs::rename(&tmp_full, &dest_full).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp_full);
        });
        let spec = format!("{series_id}-custom.jpg");
        if let Err(e) = db::set_custom_cover(&self.conn, series_id, Some(&spec)) {
            let msg = format!("Database error: {e}");
            if editing && let Some(ed) = &mut self.cover_editor {
                ed.busy = false;
                ed.error = Some(msg);
            } else {
                self.status = Some(format!("Couldn't set the cover: {msg}"));
            }
            return;
        }
        let tex = self.ctx.load_texture(format!("cover{series_id}"), thumb, cover_texture_options());
        self.insert_cover(series_id, Cover::Ready(tex));
        if let Some((s, _, _)) = &mut self.open_series
            && s.id == series_id
        {
            s.custom_cover = Some(spec);
        }
        if editing {
            self.cover_editor = None;
        }
        self.reload();
        self.ctx.request_repaint();
        self.status = Some("Cover art updated".into());
    }

    /// Sets a series' status (none: ongoing).
    pub fn set_series_status(&mut self, series_id: Id, status: Option<db::SeriesStatus>) {
        if let Err(e) = db::set_status(&self.conn, series_id, status) {
            self.status = Some(format!("Couldn't set the status: {e}"));
            return;
        }
        if let Some((s, _, _)) = &mut self.open_series
            && s.id == series_id
        {
            s.status = status;
        }
        self.reload();
        self.ctx.request_repaint();
    }

    /// The statuses to choose from (in a menu): for an online series first
    /// what its site says, then each to set by hand, overriding it.
    pub(super) fn status_choices(&mut self, ui: &mut Ui, s: &SeriesRow) {
        let choose = |ui: &mut Ui, this: &mut Self, chosen: bool, label: String, status: Option<db::SeriesStatus>| {
            if ui.selectable_label(chosen, label).clicked() {
                this.set_series_status(s.id, status);
                ui.close();
            }
        };
        if s.source.is_some() {
            let site = s.site_status.map_or("not given", db::SeriesStatus::name);
            choose(ui, self, s.status.is_none(), format!("As the site says ({site})"), None);
            ui.separator();
            for st in db::SeriesStatus::ALL {
                choose(ui, self, s.status == Some(st), st.name().to_owned(), Some(st));
            }
        } else {
            // A folder has no site: unset is ongoing.
            for st in db::SeriesStatus::ALL {
                let chosen = s.status.unwrap_or(db::SeriesStatus::Ongoing) == st;
                let status = (st != db::SeriesStatus::Ongoing).then_some(st);
                choose(ui, self, chosen, st.name().to_owned(), status);
            }
        }
    }

    /// Resets `series_id`'s cover art back to the original source or chapter cover.
    pub fn reset_custom_cover(&mut self, series_id: Id) -> Result<(), String> {
        self.cover_request += 1;
        let covers_dir = data_dir().join("covers");
        let _ = std::fs::remove_file(covers_dir.join(format!("{series_id}-custom.jpg")));
        let _ = std::fs::remove_file(covers_dir.join(format!("{series_id}-custom-{COVER_W}.jpg")));

        db::set_custom_cover(&self.conn, series_id, None)
            .map_err(|e| format!("Database error: {e}"))?;

        self.covers.remove(&series_id);
        self.cover_order.retain(|&id| id != series_id);
        if let Some((s, _, _)) = &mut self.open_series {
            if s.id == series_id {
                s.custom_cover = None;
            }
        }
        self.reload();
        self.ctx.request_repaint();
        self.status = Some("Cover art reset to default".into());
        Ok(())
    }

    /// The "Change cover art" modal window.
    fn cover_editor_window(&mut self, ctx: &egui::Context) {
        let Some(ed) = &mut self.cover_editor else { return };
        let mut open = true;
        let mut apply = None;
        let mut reset = false;
        let mut pick_file = false;

        egui::Window::new("Change cover art")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(RichText::new(&ed.series_title).font(crate::fonts::semibold(16.0)));
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Choose an image from your computer or enter an image URL to customize this cover.")
                        .weak(),
                );
                ui.add_space(10.0);

                ui.add_enabled_ui(!ed.busy, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Browse local image").on_hover_text("Pick JPG, PNG, WEBP, AVIF, JXL, GIF, BMP").clicked() {
                            pick_file = true;
                        }
                    });

                    ui.add_space(8.0);
                    ui.label("Or paste image URL / file path:");
                    let text_edit = ui.add(
                        egui::TextEdit::singleline(&mut ed.input).id_salt("cover_url")
                            .hint_text(r"https:// or C:\")
                            .desired_width(ui.available_width()),
                    );
                    let enter = text_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if enter {
                        apply = Some(ed.input.trim().to_owned());
                    }
                });

                if let Some(err) = &ed.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).color(Color32::from_rgb(235, 87, 87)));
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    if ed.busy {
                        ui.spinner();
                    } else if ui.add(egui::Button::new(RichText::new("Apply").color(Color32::WHITE)).fill(crate::theme::ACCENT).min_size(vec2(70.0, 28.0))).clicked() {
                        apply = Some(ed.input.trim().to_owned());
                    }

                    if ed.has_custom
                        && ui.add_enabled(!ed.busy, egui::Button::new("Reset to default"))
                            .on_hover_text("Removes custom cover and restores original artwork")
                            .clicked()
                    {
                        reset = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            ui.close();
                        }
                    });
                });
            });

        if !open {
            self.cover_request += 1;
            self.cover_editor = None;
            return;
        }

        if pick_file {
            let file = rfd::FileDialog::new()
                .add_filter(
                    "Image files",
                    &["jpg", "jpeg", "png", "webp", "avif", "jxl", "gif", "bmp"],
                )
                .pick_file();
            if let Some(p) = file {
                if let Some(ed) = &mut self.cover_editor {
                    ed.input = p.to_string_lossy().into_owned();
                    apply = Some(ed.input.clone());
                }
            }
        }

        if reset {
            if let Some(ed) = self.cover_editor.take() {
                if let Err(e) = self.reset_custom_cover(ed.series_id) {
                    self.status = Some(format!("Failed to reset cover: {e}"));
                }
            }
        } else if let Some(input) = apply {
            if input.is_empty() {
                if let Some(ed) = &mut self.cover_editor {
                    ed.error = Some("Please select a file or enter a URL".into());
                }
            } else {
                let id = self.cover_editor.as_ref().unwrap().series_id;
                match self.set_custom_cover(id, &input) {
                    Ok(()) => {
                        // Closes when the cover is made (or shows why not).
                        if let Some(ed) = &mut self.cover_editor {
                            ed.busy = true;
                            ed.error = None;
                        }
                    }
                    Err(e) => {
                        if let Some(ed) = &mut self.cover_editor {
                            ed.error = Some(e);
                        }
                    }
                }
            }
        }
    }

    /// The warning shown before adding a series whose title matches one
    /// already in the library.
    fn duplicate_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(d) = &self.duplicate_add else { return };
        let mut open = true;
        let mut add = false;
        let mut cancel = false;
        let mut show = None;
        egui::Window::new("Already in your library?")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(format!("“{}” looks like a series you already have:", d.title));
                ui.add_space(8.0);
                for s in &d.existing {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&s.title).strong());
                            ui.label(RichText::new(format!("From {}", series_origin(s))).color(theme::MUTED).small());
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::button(ui, None, "Open", Kind::Secondary).clicked() {
                                show = Some(s.id);
                            }
                        });
                    });
                    ui.add_space(4.0);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if theme::button(ui, Some(theme::Icon::Plus), "Add anyway", Kind::Primary).clicked() {
                        add = true;
                    }
                    if theme::button(ui, None, "Cancel", Kind::Ghost).clicked() {
                        cancel = true;
                    }
                });
            });
        if let Some(id) = show {
            self.duplicate_add = None;
            actions.push(Action::ShowSeries(id));
        } else if add {
            match self.duplicate_add.take().map(|d| d.then) {
                Some(AddThen::Result(source, r)) => self.toggle_result_now(source, &r, false),
                Some(AddThen::Series(s)) => self.set_series_in_library(&s, true),
                None => {}
            }
        } else if cancel || !open {
            self.duplicate_add = None;
        }
    }

    fn migration_window(&mut self, ctx: &egui::Context) {
        let Some(m) = &mut self.migration else { return };
        let mut open = true;
        let mut search = None;
        let mut pick = None;
        let all = sources::all();
        egui::Window::new("Move to another source")
            .open(&mut open)
            .collapsible(false)
            .default_size(vec2(520.0, 480.0))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Pick the same series on another site. Read chapters, bookmarks and places are matched \
                         by chapter number.",
                    )
                    .weak(),
                );
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut m.query).id_salt("migration_query").desired_width(300.0));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if enter || ui.button("Search").clicked() {
                        search = Some(m.query.trim().to_owned());
                    }
                    if m.moving.is_some() {
                        ui.spinner();
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (i, found) in m.found.iter().enumerate() {
                        ui.label(RichText::new(all[i].name()).strong());
                        match found {
                            None => {
                                ui.spinner();
                            }
                            Some(Err(e)) => {
                                ui.label(RichText::new(e).weak().small());
                            }
                            Some(Ok(list)) if list.is_empty() => {
                                ui.label(RichText::new("Not found").weak());
                            }
                            Some(Ok(list)) => {
                                for r in list.iter().take(6) {
                                    if ui.add_enabled(m.moving.is_none(), egui::Button::new(&r.title).frame(false)).clicked() {
                                        pick = Some((all[i].clone(), r.key.clone()));
                                    }
                                }
                            }
                        }
                        ui.add_space(6.0);
                    }
                });
            });
        let from = m.from;
        if let Some((source, key)) = pick {
            m.moving = Some(key.clone());
            self.spawn_clicked(move || {
                let res = source.series(&key);
                if res.is_ok() {
                    crate::health::resolve(source.name());
                }
                Done::MigrateTo {
                    from,
                    source: source.id(),
                    result: res.map_err(|e| with_source(source.name(), &e)),
                }
            });
        }
        if let Some(q) = search.filter(|q| !q.is_empty()) {
            self.migration_search(from, q);
        }
        if !open {
            self.migration = None;
        }
    }

    pub fn update_log_window(&mut self, ctx: &egui::Context) {
        if !self.update_log_open {
            return;
        }
        let mut open = true;
        let mut try_again = false;
        let mut copy_text: Option<String> = None;
        // Read once per reload (an update finishing reloads), not every frame.
        let saved_log = self
            .failures_log
            .get_or_insert_with(|| std::fs::read_to_string(data_dir().join("update-failures.txt")).unwrap_or_default())
            .clone();

        egui::Window::new("Library Update Log")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(580.0, 440.0))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Library Update Log").font(crate::fonts::semibold(16.0)));
                    if self.updating.is_some() {
                        ui.add_space(8.0);
                        ui.spinner();
                        ui.label(RichText::new("Checking updates...").weak());
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Recent library update checks and error details for any series that couldn't be checked.")
                        .weak(),
                );
                ui.add_space(10.0);

                if !self.update_failures.is_empty() {
                    ui.label(RichText::new("Issues from last check:").strong().color(theme::WARN_TEXT));
                    ui.add_space(2.0);
                    for f in &self.update_failures {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("•").color(theme::WARN_TEXT));
                            ui.label(RichText::new(f).color(theme::TEXT2));
                        });
                    }
                    ui.add_space(10.0);
                }

                ui.label(RichText::new("History:").strong());
                ui.add_space(2.0);

                let mut log_text = {
                    if !saved_log.is_empty() {
                        saved_log.clone()
                    } else if !self.update_failures.is_empty() {
                        self.update_failures.join("\n")
                    } else {
                        "No update log entries yet. All checks have passed successfully.".to_owned()
                    }
                };

                let avail_h = (ui.available_height() - 50.0).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut log_text)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(ui.available_width())
                                .interactive(true),
                        );
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    if theme::button(ui, None, "Check now", Kind::Primary).clicked() {
                        try_again = true;
                    }
                    if theme::button(ui, None, "Copy log", Kind::Secondary).clicked() {
                        copy_text = Some(log_text);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            ui.close();
                        }
                    });
                });
            });

        if !open {
            self.update_log_open = false;
        }
        if let Some(text) = copy_text {
            ctx.copy_text(text);
        }
        if try_again {
            self.update_library();
        }
    }

    fn save_searches(&self) {
        let text: Vec<String> = self.browse.saved.iter().map(|(s, q)| format!("{s}\t{q}")).collect();
        let _ = db::set_setting(&self.conn, "saved_searches", &text.join("\n"));
    }

    fn queue_thumb(&self, job: ThumbJob) {
        self.thumbs_queue.jobs.lock().unwrap().push(job);
        self.thumbs_queue.wake.notify_one();
    }

    fn drop_thumbs(&mut self) {
        self.thumbs.clear();
        self.thumb_order.clear();
        self.thumbs_queue.jobs.lock().unwrap().retain(|j| j.series_id.is_some());
    }

    /// Switching source or search: covers already loaded stay (for
    /// switching back), but ones still waiting to load are forgotten, so the
    /// new results' covers don't queue behind them.
    fn drop_pending_thumbs(&mut self) {
        self.thumbs_queue.jobs.lock().unwrap().retain(|j| j.series_id.is_some());
        self.thumbs.retain(|_, c| !matches!(c, Cover::Loading));
        let thumbs = &self.thumbs;
        self.thumb_order.retain(|u| thumbs.contains_key(u));
    }

    fn thumb(&mut self, url: &str) -> Option<egui::TextureId> {
        self.thumb_from(sources::all()[self.browse.source].clone(), url)
    }

    /// A browse result's cover, downloaded from `source`.
    fn thumb_from(&mut self, source: Arc<dyn Source>, url: &str) -> Option<egui::TextureId> {
        let url_owned = url.to_owned();
        let retry = self.thumbs.get(url).is_some_and(Cover::retry_due);
        if retry {
            self.thumbs.insert(url_owned.clone(), Cover::Loading);
            touch(&mut self.thumb_order, &url_owned);
            self.queue_thumb(ThumbJob { series_id: None, from: CoverFrom::Online { source: source.clone(), url: url_owned.clone() } });
        } else if self.thumbs.contains_key(url) {
            touch(&mut self.thumb_order, &url_owned);
        }
        if !self.thumbs.contains_key(url) {
            self.thumbs.insert(url.to_owned(), Cover::Loading);
            self.thumb_order.push_back(url.to_owned());
            while self.thumb_order.len() > THUMBS_KEPT {
                if let Some(old) = self.thumb_order.pop_front() {
                    self.thumbs.remove(&old);
                }
            }
            self.queue_thumb(ThumbJob { series_id: None, from: CoverFrom::Online { source, url: url.to_owned() } });
        }
        match self.thumbs.get(url) {
            Some(Cover::Ready(t)) => Some(t.id()),
            _ => None,
        }
    }

    fn insert_cover(&mut self, id: Id, cover: Cover) {
        let is_new = !self.covers.contains_key(&id);
        self.covers.insert(id, cover);
        if is_new {
            self.cover_order.push_back(id);
            while self.cover_order.len() > COVERS_KEPT {
                if let Some(old) = self.cover_order.pop_front() {
                    self.covers.remove(&old);
                }
            }
        }
    }

    fn cover(&mut self, s: &SeriesRow) -> Option<&TextureHandle> {
        match self.covers.get(&s.id) {
            Some(c) if c.retry_due() => {
                self.covers.remove(&s.id);
                self.cover_order.retain(|&id| id != s.id);
            }
            Some(_) => touch(&mut self.cover_order, &s.id),
            None => {}
        }
        if !self.covers.contains_key(&s.id) {
            if let Some(custom) = &s.custom_cover {
                self.insert_cover(s.id, Cover::Loading);
                self.queue_thumb(ThumbJob { series_id: Some(s.id), from: CoverFrom::Custom(custom.clone()) });
            } else {
                let online = s.source.as_deref().and_then(sources::get).zip(s.cover_url.clone());
                match (online, &s.first_chapter) {
                    (Some((source, url)), _) => {
                        self.insert_cover(s.id, Cover::Loading);
                        self.queue_thumb(ThumbJob { series_id: Some(s.id), from: CoverFrom::Online { source, url } });
                    }
                    (None, Some(ch)) => {
                        // Not on the library worker, where it would wait for
                        // the scan that starts with Vertika.
                        self.insert_cover(s.id, Cover::Loading);
                        self.queue_thumb(ThumbJob { series_id: Some(s.id), from: CoverFrom::Chapter(ch.clone()) });
                    }
                    (None, None) => {
                        self.insert_cover(s.id, Cover::None(std::time::Instant::now()));
                    }
                }
            }
        }
        match self.covers.get(&s.id) {
            Some(Cover::Ready(t)) => Some(t),
            _ => None,
        }
    }

    /// Frees cover textures (while reading, they are not needed).
    /// A series' cover if it's loaded already (for the opening cover).
    pub fn loaded_cover(&self, id: Id) -> Option<TextureHandle> {
        match self.covers.get(&id) {
            Some(Cover::Ready(t)) => Some(t.clone()),
            _ => None,
        }
    }

    pub fn drop_covers(&mut self) {
        self.covers.clear();
        self.cover_order.clear();
        self.thumbs.clear();
        self.thumb_order.clear();
        self.thumbs_queue.jobs.lock().unwrap().clear();
    }

    /// "Remove from history": the series leaves the history and Continue
    /// reading until it is read again (its progress is kept).
    pub(super) fn forget_history(&mut self, series: Id, title: &str) {
        let _ = db::clear_history(&self.conn, series);
        self.status = Some(format!("Removed {title} from the history"));
        self.reload();
    }

    /// The pointer is on a chapter: it's got ready once the pointer rests.
    fn hover_chapter(&mut self, c: &ChapterRow) {
        match self.ahead.rested(c.id, Instant::now()) {
            Ok(true) => self.ahead.now(c),
            Ok(false) => {}
            Err(left) => self.ctx.request_repaint_after(left),
        }
    }

    pub(super) fn continue_items(&self) -> Vec<RecentRow> {
        continue_items_at(&self.recent, db::now())
    }

    pub fn recent_first(&self) -> Option<ChapterRow> {
        self.continue_items()
            .into_iter()
            .next()
            .map(|r| r.chapter)
            .or_else(|| self.recent.first().map(|r| r.chapter.clone()))
    }

    // -------------------------------------------------------------- screens

    /// The chapter the play button / "Continue" should open: the most
    /// recently read unfinished chapter, else the first unread, else the first.
    /// The chapter to continue with: one started (and not finished) after
    /// the last chapter marked read, else the first unread chapter after it,
    /// else the first unread one at all. `None` when everything is read.
    fn next_to_read(chapters: &[ChapterRow]) -> Option<&ChapterRow> {
        let after = chapters.iter().rposition(|c| c.read).map_or(0, |i| i + 1);
        let rest = &chapters[after..];
        rest.iter()
            .filter(|c| c.last_read_at.is_some() && !c.read)
            .max_by_key(|c| c.last_read_at)
            .or_else(|| rest.iter().find(|c| !c.read))
            .or_else(|| chapters.iter().find(|c| !c.read))
    }

    fn main_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.set_width(250.0);
        ui.spacing_mut().button_padding = vec2(8.0, 5.0);
        let item = |ui: &mut Ui, label: &str, keys: &str| {
            ui.add(egui::Button::new(label).shortcut_text(RichText::new(keys).weak()).min_size(vec2(250.0, 0.0)))
        };
        let push = |ui: &mut Ui, actions: &mut Vec<Action>, action: Action| {
            actions.push(action);
            ui.close();
        };
        let [settings_key, keys_key, _, _] = self.menu_keys.clone();
        if item(ui, "Settings", &settings_key).clicked() {
            push(ui, actions, Action::Settings);
        }
        if item(ui, "Keyboard shortcuts", &keys_key).clicked() {
            push(ui, actions, Action::Keys);
        }
        ui.separator();
        if item(ui, "Open archive or image", "").clicked() {
            push(ui, actions, Action::OpenFile);
        }
        if item(ui, "Open chapter folder", "").clicked() {
            push(ui, actions, Action::OpenFolder);
        }
        ui.menu_button("Library folders", |ui| {
            ui.set_min_width(220.0);
            self.folders_menu(ui, actions);
        });
        ui.menu_button("Backups", |ui| {
            ui.set_min_width(220.0);
            let busy = self.background.backing_up.load(Ordering::Relaxed);
            if ui
                .add_enabled(!busy, egui::Button::new("Back up now"))
                .on_hover_text("Saves the library, read progress and settings")
                .clicked()
            {
                push(ui, actions, Action::BackUpNow);
            }
            if ui.button("Restore from a backup").clicked() {
                push(ui, actions, Action::RestoreBackup);
            }
            if ui.button("Open backups folder").clicked() {
                push(ui, actions, Action::OpenBackups);
            }
            ui.separator();
            if ui
                .button("Import a Suwayomi backup")
                .on_hover_text("Adds the library, read chapters and progress from a .tachibk backup")
                .clicked()
            {
                push(ui, actions, Action::ImportBackup);
            }
        });
        if ui
            .add_enabled(!self.checking_sources, egui::Button::new("Check sources for site changes"))
            .on_hover_text("Tries each site's list, search, a series and a chapter, to spot sites that changed")
            .clicked()
        {
            self.check_sources();
            ui.close();
        }
        ui.separator();
        if item(ui, "Quit Vertika", "").on_hover_text("Closes Vertika completely, even when it closes to the tray").clicked() {
            push(ui, actions, Action::Quit);
        }
    }

    /// One line per source whose site seems to have changed, with a way to
    /// save a report for whoever updates its adapter.
    fn breakage_banner(&mut self, ui: &mut Ui) {
        for b in crate::health::current() {
            if self.dismissed.contains(&(b.source.clone(), b.at)) {
                continue;
            }
            ui.add_space(6.0);
            egui::Frame::NONE
                .fill(crate::theme::WARN_BG)
                .stroke(egui::Stroke::new(1.0, crate::theme::WARN_BORDER))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} may have changed its site, so Vertika needs an update for it.", b.source))
                                .color(Color32::WHITE)
                                .strong(),
                        );
                        // The buttons first (right to left), then the error in what is left.
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                self.dismissed.insert((b.source.clone(), b.at));
                            }
                            if ui
                                .button("Save report for an update")
                                .on_hover_text(
                                    "Saves what failed and the page the site sent, and copies the report",
                                )
                                .clicked()
                            {
                                self.status = Some(match crate::health::save_report(&b) {
                                    Ok((dir, text)) => {
                                        ui.ctx().copy_text(text);
                                        open_folder(&dir);
                                        "Report copied, and saved in the folder just opened".to_owned()
                                    }
                                    Err(e) => format!("Could not save the report: {e}"),
                                });
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(&b.error).color(Color32::from_gray(225))).truncate())
                                    .on_hover_text(&b.error);
                            });
                        });
                    });
                });
        }
    }

    fn folders_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let roots = self.roots();
        if roots.is_empty() {
            ui.label("None yet.");
        }
        for (id, path) in roots {
            ui.horizontal(|ui| {
                ui.label(path.display().to_string());
                if ui.small_button("Remove").on_hover_text("Removes it from the library. Files are not touched.").clicked() {
                    let _ = db::remove_root(&mut self.conn, id);
                    self.reload();
                }
            });
        }
        ui.separator();
        if ui.button("Add library folder").clicked() {
            actions.push(Action::AddFolder);
            ui.close();
        }
    }

    /// Takes series out of the library, and out of Browse's "in library"
    /// marks so their cards offer Add again.
    pub(crate) fn remove_from_library(&mut self, ids: &[Id]) {
        for id in ids {
            let _ = db::set_in_library(&self.conn, *id, false);
            let path = match self.series.iter().find(|s| s.id == *id) {
                Some(s) => Some(s.path.clone()),
                None => self.series_by_id(*id).map(|s| s.path),
            };
            if let Some((_, k)) = path.and_then(|p| sources::parse_path(&p.to_string_lossy())) {
                self.browse.in_library.remove(&k);
            }
        }
    }

    /// "Categories ▸": ticks for the user's categories, for these series.
    fn categories_menu(&mut self, ui: &mut Ui, ids: &[Id]) {
        let cfg = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let mut add = |ui: &mut Ui| {
            ui.set_min_width(200.0);
            let member: HashMap<Id, usize> = ids
                .iter()
                .flat_map(|id| db::series_categories(&self.conn, *id).unwrap_or_default())
                .fold(HashMap::new(), |mut m, c| {
                    *m.entry(c).or_default() += 1;
                    m
                });
            for c in self.categories.clone() {
                let mut on = member.get(&c.id).is_some_and(|n| *n == ids.len());
                if ui.checkbox(&mut on, &c.name).changed() {
                    for id in ids {
                        let _ = db::set_series_category(&self.conn, *id, c.id, on);
                    }
                    self.reload();
                }
            }
            if !self.categories.is_empty() {
                ui.separator();
            }
            // Named right here (the classic layout has no side menu to type
            // it in); the series the menu is for go straight into it.
            match &mut self.menu_new_category {
                None => {
                    if ui.button("New category").clicked() {
                        self.menu_new_category = Some(String::new());
                    }
                }
                Some(name) => {
                    let r = ui.add(egui::TextEdit::singleline(name).hint_text("Name, then Enter").desired_width(190.0));
                    if !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let name = name.trim().to_owned();
                        self.menu_new_category = None;
                        if !name.is_empty() && db::add_category(&self.conn, &name).is_ok() {
                            let made = db::categories(&self.conn).ok().and_then(|cs| cs.into_iter().find(|c| c.name == name));
                            if let Some(c) = made {
                                for id in ids {
                                    let _ = db::set_series_category(&self.conn, *id, c.id, true);
                                }
                            }
                            self.status = Some(format!("Made the category {name}"));
                            self.reload();
                        }
                        ui.close();
                    } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) || r.lost_focus() {
                        self.menu_new_category = None;
                    }
                }
            }
        };
        let open = if egui::containers::menu::is_in_menu(ui) {
            egui::containers::menu::SubMenuButton::new("Categories").config(cfg).ui(ui, &mut add).1.is_some()
        } else {
            egui::containers::menu::MenuButton::new("Categories").config(cfg).ui(ui, &mut add).1.is_some()
        };
        if !open {
            self.menu_new_category = None;
        }
    }

    /// Tries every source's list, search, a series and a chapter (in the
    /// background; the result shows in the status line).
    pub fn check_sources(&mut self) {
        if !self.checking_sources {
            self.checking_sources = true;
            self.status = Some("Checking sources".to_owned());
            self.spawn_request(|| Done::SourceCheck(sources::check_all()));
        }
    }

    /// Library series whose title contains `query`, for the command palette.
    pub fn find_series(&self, query: &str, limit: usize) -> Vec<(Id, String)> {
        let q = query.to_lowercase();
        let matches = |t: &str| t.to_lowercase().contains(&q);
        if self.category.is_none() {
            return self.series.iter().filter(|s| matches(&s.title)).take(limit).map(|s| (s.id, s.title.clone())).collect();
        }
        // A category is showing, so `series` is only part of the library:
        // the whole list is read once per reload, not every frame.
        let mut all = self.all_series_cache.borrow_mut();
        let all = all.get_or_insert_with(|| {
            db::list_series(&self.conn, None).unwrap_or_default().into_iter().map(|s| (s.id, s.title)).collect()
        });
        all.iter().filter(|(_, t)| matches(t)).take(limit).cloned().collect()
    }

    /// Shows one of the library screens.
    pub fn show_tab(&mut self, tab: Tab) {
        self.switch_tab(tab);
    }

    /// Whether reading on should skip chapters that repeat a number.
    pub fn skip_duplicates(&self) -> bool {
        self.filter.no_duplicates
    }

    pub fn set_skip_duplicates(&mut self, skip: bool) {
        self.filter.no_duplicates = skip;
        let _ = db::set_setting(&self.conn, "chapter_filter", &self.filter.key());
    }

    fn updates_seen(&self) -> i64 {
        db::get_setting(&self.conn, "updates_seen").ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// The Updates tab is open: its badge clears.
    fn mark_updates_seen(&mut self) {
        let _ = db::set_setting(&self.conn, "updates_seen", &db::now().to_string());
        self.updates_unseen = 0;
    }

    /// (series title, chapter title) for a chapter path, from the cache.
    fn label(&self, path: &str) -> (String, String) {
        self.labels.get(path).cloned().unwrap_or_else(|| (String::new(), path.rsplit('/').next().unwrap_or(path).to_owned()))
    }

    /// Looks up the titles of downloads not seen yet (see `label`).
    fn load_labels(&mut self, snap: &crate::downloads::Snapshot) {
        let missing: Vec<String> = snap
            .active
            .iter()
            .map(|a| &a.0)
            .chain(&snap.queue)
            .chain(snap.failed.iter().map(|f| &f.0))
            .chain(&snap.done)
            .filter(|p| !self.labels.contains_key(*p))
            .cloned()
            .collect();
        if !missing.is_empty() {
            for (p, series, chapter) in db::chapter_labels(&self.conn, &missing).unwrap_or_default() {
                self.labels.insert(p, (series, chapter));
            }
            // Unknown paths (not in the library any more) aren't looked up again.
            for p in missing {
                self.labels.entry(p.clone()).or_insert_with(|| (String::new(), p.rsplit('/').next().unwrap_or(&p).to_owned()));
            }
        }
    }

    /// Ctrl-click toggles a series in the selection, Shift-click selects the
    /// range from the last one clicked; while any are selected a plain click
    /// toggles too.
    fn pick(&mut self, id: Id, m: egui::Modifiers) {
        let range = self.pick_anchor.filter(|_| m.shift).and_then(|a| {
            let i = self.grid_order.iter().position(|x| *x == a)?;
            let j = self.grid_order.iter().position(|x| *x == id)?;
            Some(self.grid_order[i.min(j)..=i.max(j)].to_vec())
        });
        match range {
            Some(ids) => self.picked.extend(ids),
            None => {
                if !self.picked.remove(&id) {
                    self.picked.insert(id);
                }
            }
        }
        self.pick_anchor = Some(id);
    }

    /// A series' menu (right-click on a cover, or its ⋮ button).
    fn series_menu(&mut self, ui: &mut Ui, s: &SeriesRow, actions: &mut Vec<Action>) {
        ui.set_min_width(200.0);
        if ui.button(RichText::new("Open").strong()).clicked() {
            actions.push(Action::ShowSeries(s.id));
            ui.close();
        }
        if ui.button("Select").on_hover_text("Or Ctrl-click covers").clicked() {
            self.picked.insert(s.id);
            self.pick_anchor = Some(s.id);
            ui.close();
        }
        ui.separator();
        let chapters = db::chapters(&self.conn, s.id).unwrap_or_default();
        let ids: Vec<Id> = chapters.iter().map(|c| c.id).collect();
        if s.source.is_some() {
            let unread: Vec<String> = chapters
                .iter()
                .filter(|c| !c.read && Chapter::is_remote_path(&c.path))
                .map(|c| c.path.to_string_lossy().into_owned())
                .collect();
            ui.add_enabled_ui(!unread.is_empty(), |ui| {
                ui.menu_button("Download", |ui| {
                    for (label, n) in [("Next unread chapter", 1), ("Next 5 unread", 5), ("Next 10 unread", 10), ("All unread", usize::MAX)] {
                        if ui.button(label).clicked() {
                            self.downloads.enqueue(unread.iter().take(n).cloned());
                            ui.close();
                        }
                    }
                });
            });
            let downloaded: Vec<String> = chapters
                .iter()
                .map(|c| c.path.to_string_lossy().into_owned())
                .filter(|p| self.downloads.status(p) == Status::Done)
                .collect();
            if ui
                .add_enabled(!downloaded.is_empty(), egui::Button::new("Delete downloads"))
                .on_hover_text("Removes the offline copies (chapters and progress stay)")
                .clicked()
            {
                self.downloads.remove(&downloaded);
                ui.close();
            }
            ui.separator();
        }
        if ui.button("Mark all read").clicked() {
            let _ = db::set_read(&self.conn, &ids, true);
            self.reload();
            ui.close();
        }
        if ui.button("Mark all unread").clicked() {
            let _ = db::set_read(&self.conn, &ids, false);
            self.reload();
            ui.close();
        }
        ui.separator();
        self.categories_menu(ui, &[s.id]);
        ui.menu_button(format!("Status: {}", db::status_name(s.shown_status())), |ui| self.status_choices(ui, s));
        if ui.button("Change cover art").clicked() {
            self.open_cover_editor(s.id, s.title.clone(), s.custom_cover.clone());
            ui.close();
        }
        if ui.button("Move to another source").on_hover_text("For when a site closes or another has newer chapters").clicked() {
            self.migration_search(s.id, s.title.clone());
            ui.close();
        }
        let tip = if s.source.is_some() {
            "Reading progress is kept if you add it again"
        } else {
            "Hides it from the library; its files are not touched. Opening it again brings it back."
        };
        if ui.button("Remove from library").on_hover_text(tip).clicked() {
            let _ = db::set_in_library(&self.conn, s.id, false);
            if let Some((_, k)) = sources::parse_path(&s.path.to_string_lossy()) {
                self.browse.in_library.remove(&k);
            }
            self.status = Some(format!("Removed {} from the library", s.title));
            self.reload();
            ui.close();
        }
    }

    /// Leaves chapter selection; true if it was on (so Esc does nothing else).
    pub fn cancel_selection(&mut self) -> bool {
        let was = self.selecting || !self.picked.is_empty();
        self.picked.clear();
        self.pick_anchor = None;
        self.selecting = false;
        self.selected.clear();
        self.select_anchor = None;
        was
    }

    /// A click opens the chapter, or with Ctrl / Shift (or while selecting)
    /// selects it or the range from the last clicked chapter.
    fn chapter_clicked(&mut self, c: &ChapterRow, m: egui::Modifiers, order: &[&ChapterRow], actions: &mut Vec<Action>) {
        if !(self.selecting || m.command || m.shift) {
            actions.push(Action::OpenChapter(c.clone()));
            return;
        }
        self.selecting = true;
        let pos = |id: Id| order.iter().position(|x| x.id == id);
        match self.select_anchor.and_then(pos).zip(pos(c.id)) {
            Some((a, b)) if m.shift => {
                let on = self.selected.contains(&order[a].id);
                for x in &order[a.min(b)..=a.max(b)] {
                    if on {
                        self.selected.insert(x.id);
                    } else {
                        self.selected.remove(&x.id);
                    }
                }
            }
            _ => {
                if !self.selected.remove(&c.id) {
                    self.selected.insert(c.id);
                }
            }
        }
        self.select_anchor = Some(c.id);
    }

    /// A chapter's menu (its ⋮ button, or right-click).
    fn chapter_menu(&mut self, ui: &mut Ui, c: &ChapterRow) {
        let path = c.path.to_string_lossy().into_owned();
        let download = self.downloads.status(&path);
        if ui.button(if c.read { "Mark unread" } else { "Mark read" }).clicked() {
            let _ = db::set_read(&self.conn, &[c.id], !c.read);
            self.reload();
            ui.close();
        }
        if ui.button("Mark previous chapters read").clicked() {
            let owned;
            let all: &[ChapterRow] = match &self.open_series {
                Some((s, all, _)) if s.id == c.series_id => all.as_slice(),
                _ => {
                    owned = db::chapters(&self.conn, c.series_id).unwrap_or_default();
                    &owned
                }
            };
            if let Some(pos) = all.iter().position(|x| x.id == c.id) {
                let ids: Vec<Id> = all[..pos].iter().map(|x| x.id).collect();
                let _ = db::set_read(&self.conn, &ids, true);
            }
            self.reload();
            ui.close();
        }
        if ui.button(if c.bookmarked { "Remove bookmark" } else { "Bookmark" }).clicked() {
            let _ = db::set_bookmarked(&self.conn, c.id, !c.bookmarked);
            self.reload();
            ui.close();
        }
        if let Some(url) = crate::sources::web_url(&path) {
            if ui.button("View on Browser").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                ui.close();
            }
        }
        if Chapter::is_remote_path(&c.path) {
            match &download {
                Status::None | Status::Failed(_) => {
                    if ui.button("Download").clicked() {
                        self.downloads.enqueue([path.clone()]);
                        ui.close();
                    }
                }
                Status::Done => {
                    if ui.button("Delete download").clicked() {
                        self.downloads.remove(std::slice::from_ref(&path));
                        ui.close();
                    }
                }
                Status::Queued | Status::Active(..) => {
                    if ui.button("Cancel download").clicked() {
                        self.downloads.remove(std::slice::from_ref(&path));
                        ui.close();
                    }
                }
            }
        }
    }

}

/// "5 min ago"-style age of a unix timestamp.
fn ago(t: Option<i64>) -> String {
    let Some(t) = t else { return String::new() };
    let s = (db::now() - t).max(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        86400..172_800 => "1 day ago".into(),
        172_800..2_592_000 => format!("{} days ago", s / 86400),
        2_592_000..5_184_000 => "1 month ago".into(),
        _ => format!("{} months ago", s / 2_592_000),
    }
}

/// Runs scheduled work: a check for new chapters when the last one is
/// `update_hours` old (or when asked), and a daily backup. Checks the clock
/// every minute, on its own thread, for as long as Vertika runs (in the
/// tray too). Nothing runs once Vertika has exited.
fn scheduler(bg: &Arc<Background>, db_path: &Path, done: &Sender<Done>, ctx: &egui::Context, downloads: &Downloads) {
    // Give the app a moment to pass its settings in.
    let mut wait = std::time::Duration::from_secs(5);
    loop {
        {
            let guard = bg.wake.0.lock().unwrap();
            let _ = bg.wake.1.wait_timeout(guard, wait).unwrap();
        }
        wait = std::time::Duration::from_secs(60);
        let Ok(conn) = db::open(db_path) else { continue };
        let since = |key: &str| {
            let last: i64 = db::get_setting(&conn, key).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
            db::now() - last
        };
        let hours = bg.update_hours.load(Ordering::Relaxed);
        let due = hours > 0 && since("last_update_check") >= i64::from(hours) * 3600;
        if bg.check_now.swap(false, Ordering::Relaxed) || due {
            run_update(bg, db_path, done, ctx, downloads);
        }
        if bg.auto_backup.load(Ordering::Relaxed)
            && since("last_backup") >= 86_400
            && !bg.backing_up.swap(true, Ordering::Relaxed)
        {
            let dir = bg.backup_dir.lock().unwrap().clone();
            let result = write_backup(db_path, &dir);
            bg.backing_up.store(false, Ordering::Relaxed);
            let _ = done.send(Done::BackedUp { result, quiet: true });
            ctx.request_repaint();
        }
    }
}

/// A check for new chapters, start to end: records the time, checks every
/// online library series, queues downloads of what was found (when set),
/// and reports through `done`. Does nothing if one is running.
fn run_update(bg: &Background, db_path: &Path, done: &Sender<Done>, ctx: &egui::Context, downloads: &Downloads) {
    if bg.updating.swap(true, Ordering::Relaxed) {
        return;
    }
    let started = db::now();
    let paths = match db::open(db_path) {
        Ok(conn) => {
            let _ = db::set_setting(&conn, "last_update_check", &started.to_string());
            db::online_library(&conn).unwrap_or_default()
        }
        Err(_) => Vec::new(),
    };
    // Series from a source Vertika no longer has (Comix) can't be checked.
    let paths: Vec<String> = paths.into_iter().filter(|p| sources::parse_path(p).is_some()).collect();
    let _ = done.send(Done::UpdateProgress { done: 0, total: paths.len(), found: false });
    ctx.request_repaint();
    let result = update(db_path, paths, done, ctx);
    if bg.auto_download.load(Ordering::Relaxed)
        && result.chapters > 0
        && let Ok(conn) = db::open(db_path)
    {
        downloads.enqueue(db::found_since(&conn, started, None).unwrap_or_default());
    }
    bg.updating.store(false, Ordering::Relaxed);
    let _ = done.send(Done::UpdateFinished(result));
    ctx.request_repaint();
}

/// How often every series of a source is checked, even when the source can
/// say which ones changed (see `Source::changed_since`): catches what that
/// can't see, such as a paid chapter turning free or a chapter taken down.
const FULL_UPDATE_EVERY: i64 = 24 * 3600;

/// What a source's thread in the library update sends back.
enum UpdateMsg {
    /// One series: its details, or `None` when it was left alone because the
    /// source said it hadn't changed.
    Series { id: &'static str, name: &'static str, path: String, key: String, r: Result<Option<SeriesDetails>, String> },
    /// All of a source's series are done; `full` when every one was checked.
    SourceDone { id: &'static str, full: bool },
}

/// What the library update keeps per source between runs (in settings).
fn update_keys(id: &str) -> [String; 3] {
    [format!("update_since:{id}"), format!("full_update:{id}"), format!("update_retry:{id}")]
}

/// The library update itself (see `run_update`).
///
/// A source that can say which series changed since its last check (Asura
/// Scans, from its latest-updates list) has only those fetched, plus any
/// that failed last time; every series is still checked once a day, and
/// whenever the source can't tell.
fn update(db_path: &Path, paths: Vec<String>, done: &Sender<Done>, ctx: &egui::Context) -> UpdateResult {
    let mut result = UpdateResult::default();
    let started = db::now();
    let total = paths.len();
    let mut conn = match db::open(db_path) {
        Ok(c) => c,
        Err(e) => {
            result.failed.push(format!("library database: {e}"));
            return result;
        }
    };
    let mut by_source: HashMap<&'static str, (Arc<dyn Source>, Vec<(String, String)>)> = HashMap::new();
    for path in paths {
        match sources::parse_path(&path) {
            Some((source, key)) => by_source.entry(source.id()).or_insert_with(|| (source, Vec::new())).1.push((path, key)),
            None => result.failed.push(format!("{path}: unknown source")),
        }
    }
    // Per source: when its last check started (unless a full one is due),
    // the series that failed then, and the chapters the library has.
    let plans: HashMap<&'static str, (Option<i64>, HashSet<String>, HashSet<String>)> = by_source
        .keys()
        .map(|&id| {
            let [since_key, full_key, retry_key] = update_keys(id);
            let setting = |key: &str| db::get_setting(&conn, key).ok().flatten();
            let full_at = setting(&full_key).and_then(|v| v.parse::<i64>().ok());
            let since = setting(&since_key)
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|_| full_at.is_some_and(|t| (0..FULL_UPDATE_EVERY).contains(&(started - t))));
            let retry = setting(&retry_key).map(|v| v.lines().map(str::to_owned).collect()).unwrap_or_default();
            // The chapters already in the library, when the source may be
            // asked what changed.
            let have = match since {
                Some(_) => db::library_chapter_paths(&conn, id).unwrap_or_default(),
                None => HashSet::new(),
            };
            (id, (since, retry, have))
        })
        .collect();
    let (tx, rx) = channel();
    thread::scope(|scope| {
        for (source, series) in by_source.into_values() {
            let tx = tx.clone();
            let (since, retry, have) = plans.get(source.id()).cloned().unwrap_or_default();
            scope.spawn(move || {
                net::background_thread();
                let (id, name) = (source.id(), source.name());
                let have = |key: &str| have.contains(&sources::path_for(id, key));
                let changed = since.and_then(|since| match source.changed_since(since, &have)? {
                    Ok(keys) => Some(keys),
                    Err(e) => {
                        crate::app::trace(format_args!("{name}: couldn't tell which series changed, checking them all: {e}"));
                        None
                    }
                });
                if let Some(keys) = &changed {
                    let fetch = series.iter().filter(|(_, k)| keys.contains(k) || retry.contains(k)).count();
                    crate::app::trace(format_args!("{name}: {fetch} of {} series changed since the last check", series.len()));
                }
                for (path, key) in series {
                    let r = match &changed {
                        Some(keys) if !keys.contains(&key) && !retry.contains(&key) => Ok(None),
                        _ => source.series(&key).map(Some).map_err(|e| e.to_string()),
                    };
                    if tx.send(UpdateMsg::Series { id, name, path, key, r }).is_err() {
                        return;
                    }
                }
                let _ = tx.send(UpdateMsg::SourceDone { id, full: changed.is_none() });
            });
        }
        drop(tx);
        let mut i = 0;
        let mut failed_keys: HashMap<&str, Vec<String>> = HashMap::new();
        for msg in rx {
            let (id, name, path, key, r) = match msg {
                UpdateMsg::Series { id, name, path, key, r } => (id, name, path, key, r),
                UpdateMsg::SourceDone { id, full } => {
                    let [since_key, full_key, retry_key] = update_keys(id);
                    let _ = db::set_setting(&conn, &since_key, &started.to_string());
                    if full {
                        let _ = db::set_setting(&conn, &full_key, &started.to_string());
                    }
                    let _ = db::set_setting(&conn, &retry_key, &failed_keys.remove(id).unwrap_or_default().join("\n"));
                    continue;
                }
            };
            i += 1;
            let mut found = false;
            let upserted = r.and_then(|d| d.map(|d| db::upsert_online(&mut conn, id, &d).map_err(|e| e.to_string())).transpose());
            match upserted {
                Ok(None) => {}
                Ok(Some((_, 0))) => {
                    crate::health::resolve(id);
                }
                Ok(Some((_, n))) => {
                    crate::health::resolve(id);
                    result.chapters += n;
                    result.series += 1;
                    found = true;
                }
                Err(e) => {
                    failed_keys.entry(id).or_default().push(key);
                    let title = conn
                        .query_row("SELECT title FROM series WHERE path = ?1", [&path], |r| r.get::<_, String>(0))
                        .unwrap_or(path);
                    result.failed.push(format!("{title} ({name}): {e}"));
                }
            }
            let _ = done.send(Done::UpdateProgress { done: i, total, found });
            ctx.request_repaint();
        }
    });
    log_update_result(&result.failed, total);
    result
}

fn split_log_entries(text: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = text.match_indices("\n=== [").map(|(i, _)| i + 1).collect();
    if text.starts_with("=== [") {
        starts.insert(0, 0);
    }
    starts.iter().enumerate().map(|(k, &s)| &text[s..starts.get(k + 1).copied().unwrap_or(text.len())]).collect()
}

fn utc_now_string() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn log_update_result(failed: &[String], total: usize) {
    let log_path = data_dir().join("update-failures.txt");
    let now = utc_now_string();
    let entry = if failed.is_empty() {
        format!("=== [{now}] All {total} series checked successfully (0 failures) ===\n")
    } else {
        let mut s = format!("=== [{now}] {} of {total} series failed update check ===\n", failed.len());
        for f in failed {
            s.push_str(&format!("  - {f}\n"));
            crate::app::trace(format_args!("Update failure: {f}"));
        }
        s
    };
    let old = std::fs::read_to_string(&log_path).unwrap_or_default();
    let mut entries = vec![entry];
    entries.extend(split_log_entries(&old).into_iter().take(49).map(str::to_owned));
    let mut text = String::new();
    for e in entries {
        text.push_str(e.trim_end());
        text.push_str("\n\n");
    }
    let _ = std::fs::write(&log_path, text);
}

fn worker(db_path: &Path, jobs: &Receiver<Job>, done: &Sender<Done>, ctx: &egui::Context) {
    let mut conn = match db::open(db_path) {
        Ok(c) => c,
        Err(e) => {
            let _ = done.send(Done::Scanned(Err(e.to_string())));
            return;
        }
    };
    while let Ok(job) = jobs.recv() {
        let result = match job {
            Job::Scan => Done::Scanned(scan_all(&mut conn)),
        };
        if done.send(result).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn thumb_worker(queue: &ThumbQueue, covers_dir: &Path, done: &Sender<Done>, ctx: &egui::Context) {
    loop {
        let job = {
            let mut jobs = queue.jobs.lock().unwrap();
            loop {
                if let Some(job) = jobs.pop() {
                    break job;
                }
                jobs = queue.wake.wait(jobs).unwrap();
            }
        };
        let image = match (&job.from, job.series_id) {
            (CoverFrom::Custom(spec), Some(id)) => {
                let kept = covers_dir.join(format!("{id}-custom-{COVER_W}.jpg"));
                load_kept(&kept).or_else(|| {
                    let full = covers_dir.join(spec);
                    let img = image::open(&full).ok()?;
                    let (w, h) = (img.width(), img.height());
                    let crop_h = h.min(w * COVER_H / COVER_W).max(1);
                    let thumb = img
                        .crop_imm(0, 0, w, crop_h)
                        .resize_to_fill(COVER_W, COVER_H, image::imageops::FilterType::Lanczos3)
                        .into_rgba8();
                    keep(&kept, &thumb);
                    Some(thumb)
                })
            }
            (CoverFrom::Custom(_), None) => None,
            (CoverFrom::Chapter(chapter), Some(id)) => {
                local_cover(&covers_dir.join(format!("{id}-{COVER_W}.jpg")), chapter)
            }
            (CoverFrom::Chapter(_), None) => None,
            (CoverFrom::Online { source, url }, id) => {
                // A library cover's thumbnail is kept, so it isn't decoded
                // and scaled down from the full-size image on every start.
                let kept = id.map(|id| covers_dir.join(format!("{id}-{}-{COVER_W}.jpg", cache::hash(&cache::key_of(url)))));
                kept.as_deref().and_then(load_kept).or_else(|| {
                    let bytes = cache::get(url).or_else(|| {
                        let bytes = source.image(url, None).ok()?;
                        cache::put(url, &bytes);
                        Some(bytes)
                    })?;
                    let img = crate::codecs::load(&bytes).ok()?;
                    let thumb = img.resize_to_fill(COVER_W, COVER_H, image::imageops::FilterType::Lanczos3).into_rgba8();
                    if let Some(path) = &kept {
                        keep(path, &thumb);
                    }
                    Some(thumb)
                })
            }
        };
        let image = image.map(|img| {
            let size = [img.width() as usize, img.height() as usize];
            ColorImage::from_rgba_unmultiplied(size, img.as_raw())
        });
        let result = match (job.series_id, job.from) {
            (Some(series_id), _) => Done::Cover { series_id, image },
            (None, CoverFrom::Online { url, .. }) => Done::Thumb { url, image },
            (None, CoverFrom::Chapter(_)) => continue,
            (None, CoverFrom::Custom(_)) => continue,
        };
        if done.send(result).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// A cover thumbnail kept on disk.
fn load_kept(path: &Path) -> Option<image::RgbaImage> {
    image::open(path).ok().map(|img| img.into_rgba8())
}

/// Reads (or downloads) the image for a custom cover, saves it and its
/// thumbnail in the covers folder, and returns the thumbnail. Runs off the
/// UI thread.
fn make_custom_cover(series_id: Id, request: u64, raw: &str) -> Result<(ColorImage, PathBuf, PathBuf), String> {
    let covers_dir = data_dir().join("covers");
    let _ = std::fs::create_dir_all(&covers_dir);
    let pid = std::process::id();
    let dest_full = covers_dir.join(format!("{series_id}-custom.part.{pid}.{request}.jpg"));
    let dest_thumb = covers_dir.join(format!("{series_id}-custom-{COVER_W}.part.{pid}.{request}.jpg"));

    let bytes = if raw.starts_with("http://") || raw.starts_with("https://") {
        let http = crate::net::Http::new(Duration::from_millis(100));
        http.bytes(raw, &[], None).map_err(|e| format!("Failed to download image: {e}"))?
    } else {
        let path = Path::new(raw);
        if !path.exists() {
            return Err("File does not exist".into());
        }
        std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?
    };

    let img = crate::codecs::load(&bytes).map_err(|e| format!("Failed to decode image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Invalid image dimensions".into());
    }

    let crop_h = h.min(w * COVER_H / COVER_W).max(1);
    let thumb = img
        .crop_imm(0, 0, w, crop_h)
        .resize_to_fill(COVER_W, COVER_H, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    keep(&dest_thumb, &thumb);

    let rgb = img.into_rgb8();
    if let Ok(file) = std::fs::File::create(&dest_full) {
        let mut out = std::io::BufWriter::new(file);
        let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).encode_image(&rgb);
    }
    let size = [thumb.width() as usize, thumb.height() as usize];
    Ok((ColorImage::from_rgba_unmultiplied(size, thumb.as_raw()), dest_full, dest_thumb))
}

fn keep(path: &Path, thumb: &image::RgbaImage) {
    let rgb = image::DynamicImage::ImageRgba8(thumb.clone()).to_rgb8();
    if let Ok(file) = std::fs::File::create(path) {
        let mut out = std::io::BufWriter::new(file);
        let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).encode_image(&rgb);
    }
}

fn scan_all(conn: &mut Connection) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    for (id, path) in db::roots(conn).map_err(e)? {
        if path.is_dir() {
            let found = scan::scan_root(&path);
            db::apply_scan(conn, Some(id), &found, &[]).map_err(e)?;
        }
    }
    let loose = db::loose_series_paths(conn).map_err(e)?;
    let found: Vec<_> = loose.iter().filter_map(|p| scan::scan_series(p)).collect();
    db::apply_scan(conn, None, &found, &loose).map_err(e)
}

/// Loads a kept cover thumbnail, or makes one from the chapter's first
/// page: its top part at a 2:3 aspect ratio, `COVER_W` wide.
fn local_cover(kept: &Path, chapter: &Path) -> Option<image::RgbaImage> {
    load_kept(kept).or_else(|| {
        let (ch, _) = Chapter::open(chapter).ok()?;
        let bytes = ch.read_page(0).ok()?;
        let page = crate::codecs::load(&bytes).ok()?;
        let (w, h) = (page.width(), page.height());
        let crop_h = h.min(w * COVER_H / COVER_W).max(1);
        let thumb = page
            .crop_imm(0, 0, w, crop_h)
            .resize_to_fill(COVER_W, COVER_H, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        keep(kept, &thumb);
        Some(thumb)
    })
}

// The bundled fonts have no icon glyphs, so icons are drawn as shapes.

/// Shows a folder in the system file manager.
/// Copies the database to `dir/vertika-<local time>.db` and removes all
/// but the newest `BACKUPS_KEPT` copies there.
fn write_backup(db_path: &Path, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let conn = db::open(db_path).map_err(|e| e.to_string())?;
    let stamp: String = conn
        .query_row("SELECT strftime('%Y-%m-%d-%H%M%S', 'now', 'localtime')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let dest = dir.join(format!("vertika-{stamp}.db"));
    db::backup_to(&conn, &dest).map_err(|e| e.to_string())?;
    let _ = db::set_setting(&conn, "last_backup", &db::now().to_string());
    let mut old: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("vertika-") && n.ends_with(".db")))
                .collect()
        })
        .unwrap_or_default();
    old.sort();
    for p in &old[..old.len().saturating_sub(BACKUPS_KEPT)] {
        let _ = std::fs::remove_file(p);
    }
    Ok(dest)
}

/// Puts a backup chosen with "Restore from backup" in place of the library
/// (before it is opened). The library it replaces is moved to `keep`.
/// Returns whether a restore happened.
fn apply_restore(db_path: &Path, keep: &Path) -> Result<bool, String> {
    let staged = db_path.with_extension("restore");
    if !staged.is_file() {
        return Ok(false);
    }
    if db_path.exists() {
        // Leaving WAL mode folds the log into the file, so the file alone
        // is the whole library.
        if let Ok(c) = Connection::open(db_path) {
            let _ = c.pragma_update(None, "journal_mode", "DELETE");
        }
        std::fs::create_dir_all(keep).map_err(|e| e.to_string())?;
        std::fs::rename(db_path, keep.join(format!("before-restore-{}.db", db::now()))).map_err(|e| e.to_string())?;
    }
    for ext in ["db-wal", "db-shm"] {
        let _ = std::fs::remove_file(db_path.with_extension(ext));
    }
    std::fs::rename(&staged, db_path).map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn open_folder(dir: &Path) {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(not(windows))]
    let program = "xdg-open";
    let _ = std::process::Command::new(program).arg(dir).spawn();
}

/// An error message that names its source once.
fn with_source(name: &str, e: &sources::NetError) -> String {
    let text = e.to_string();
    if text.starts_with(name) { text } else { format!("{name}: {text}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_keys_match_the_same_series_across_sites() {
        let same = [
            ("The Regressed Mercenary's Machinations", "Regressed Mercenary’s Machinations"),
            ("Solo Max-Level Newbie", "solo max level newbie"),
            ("Overgeared", "Overgeared (Official)"),
            ("Return of the Mount Hua Sect [Remake]", "Return of the Mount Hua Sect"),
            ("Sword & Magic", "Sword and Magic"),
            ("I Am the Fated Villain", "I am the fated villain!"),
        ];
        for (a, b) in same {
            assert_eq!(title_key(a), title_key(b), "{a} / {b}");
        }
        let different = [("Eleceed", "Elected"), ("Theater of War", "Ater of War"), ("Solo Leveling", "Solo Leveling Ragnarok")];
        for (a, b) in different {
            assert_ne!(title_key(a), title_key(b), "{a} / {b}");
        }
        assert_eq!(title_key("(Official)"), "");
        assert_eq!(title_key("나 혼자만 레벨업"), title_key("나 혼자만 레벨업 (Official)"));
    }

    #[test]
    fn duplicate_series_finds_only_matching_titles() {
        let row = |id: Id, title: &str, source: Option<&str>| SeriesRow {
            id,
            title: title.into(),
            source: source.map(Into::into),
            ..Default::default()
        };
        let series = [
            row(1, "Overgeared", Some("asura")),
            row(2, "Eleceed", Some("asura")),
            row(3, "Overgeared (Official)", Some("flame")),
            row(4, "(Official)", Some("flame")),
            row(5, "[Official]", None),
        ];
        assert_eq!(duplicate_series(&series), HashSet::from([1, 3]));
        assert_eq!(series_origin(&series[4]), "a library folder");
    }

    #[test]
    fn chapter_numbers_and_duplicates() {
        assert_eq!(chapter_number("Chapter 12.5: The end").as_deref(), Some("12.5"));
        assert_eq!(chapter_number("Ch. 007").as_deref(), Some("7"));
        assert_eq!(chapter_number("Season 2 Episode 40").as_deref(), Some("40"));
        assert_eq!(chapter_number("Vol.3 Chapter 21").as_deref(), Some("21"));
        assert_eq!(chapter_number("1102").as_deref(), Some("1102"));
        assert_eq!(chapter_number("Prologue"), None);
        let row = |id, title: &str, read| ChapterRow {
            id,
            series_id: 1,
            title: title.into(),
            path: PathBuf::from(format!("/x/{id}")),
            page_count: None,
            read,
            bookmarked: false,
            progress: (0, 0.0),
            last_read_at: None,
            date: None,
        };
        let list = [row(1, "Chapter 1", false), row(2, "Chapter 2", false), row(3, "Chapter 2", true), row(4, "Prologue", false)];
        assert_eq!(duplicate_chapters(&list, |_| false), HashSet::from([2]));
        assert_eq!(duplicate_chapters(&list[..2], |_| false), HashSet::new());
    }

    #[test]
    fn chapter_group_and_preferred() {
        assert_eq!(chapter_group("Chapter 1 [WebToon]"), Some("WebToon"));
        assert_eq!(chapter_group("Chapter 11 [Official]"), Some("Official"));
        assert_eq!(chapter_group("Episode 5 (Scanlation Group)"), Some("Scanlation Group"));
        assert_eq!(chapter_group("Chapter 1"), None);
        assert_eq!(chapter_group("Chapter 1 []"), None);

        let row = |id, title: &str, read, last_read_at| ChapterRow {
            id,
            series_id: 1,
            title: title.into(),
            path: PathBuf::from(format!("/x/{id}")),
            page_count: None,
            read,
            bookmarked: false,
            progress: (0, 0.0),
            last_read_at,
            date: None,
        };

        // WebToon is read on chapter 1 -> preferred group should be WebToon
        let list = [
            row(1, "Chapter 1 [WebToon]", true, Some(100)),
            row(2, "Chapter 1 [Swole Knight Scans]", false, None),
            row(3, "Chapter 2 [WebToon]", false, None),
            row(4, "Chapter 8 [Official]", false, None),
            row(5, "Chapter 8 [WebToon]", false, None),
        ];
        assert_eq!(preferred_group(&list, None), Some("WebToon".into()));

        // Duplicates should keep Chapter 1 [WebToon] and Chapter 8 [WebToon], hiding Official and Swole Knight Scans
        let dupes = duplicate_chapters(&list, |_| false);
        assert!(dupes.contains(&2)); // Swole Knight Scans hidden
        assert!(dupes.contains(&4)); // Chapter 8 [Official] hidden
        assert!(!dupes.contains(&1)); // Chapter 1 [WebToon] kept
        assert!(!dupes.contains(&3)); // Chapter 2 [WebToon] kept
        assert!(!dupes.contains(&5)); // Chapter 8 [WebToon] kept

        // Sequential reading from Chapter 1 [WebToon]
        let seq = sequential_chapters(&list, Some(&list[0]), |_| false);
        let titles: Vec<&str> = seq.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, vec!["Chapter 1 [WebToon]", "Chapter 2 [WebToon]", "Chapter 8 [WebToon]"]);

        // When user explicitly reads Chapter 8 [Official] with active_group "Official",
        // it should prioritize Official releases and fall back to WebToon when Official is not present
        let full_list = [
            row(1, "Chapter 1 [WebToon]", true, Some(100)),
            row(2, "Chapter 1 [Swole Knight Scans]", false, None),
            row(3, "Chapter 8 [Official]", false, None),
            row(4, "Chapter 8 [WebToon]", true, Some(200)), // Read in past
            row(5, "Chapter 9 [Official]", false, None),
            row(6, "Chapter 9 [WebToon]", true, Some(300)), // Read in past
            row(7, "Chapter 10 [WebToon]", false, None),    // Only WebToon exists
            row(8, "Chapter 11 [Official]", false, None),
            row(9, "Chapter 11 [WebToon]", true, Some(400)), // Read in past
        ];
        let seq_official = sequential_chapters_with_group(&full_list, Some(&full_list[2]), |_| false, Some("Official"));
        let official_titles: Vec<&str> = seq_official.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(
            official_titles,
            vec![
                "Chapter 1 [WebToon]",
                "Chapter 8 [Official]",
                "Chapter 9 [Official]",
                "Chapter 10 [WebToon]",
                "Chapter 11 [Official]"
            ]
        );

        // Tied chapter counts between groups must be deterministic across repeated calls (no HashMap order flicker)
        let tied_list = [
            row(10, "Chapter 0 [WebToon]", false, None),
            row(11, "Chapter 1 [Asura Scans]", false, None),
            row(12, "Chapter 1 [WebToon]", false, None),
            row(13, "Chapter 2 [Asura Scans]", false, None),
        ];
        // WebToon has 2 chapters (first seen at idx 0), Asura Scans has 2 chapters (first seen at idx 1)
        for _ in 0..100 {
            assert_eq!(preferred_group(&tied_list, None), Some("WebToon".into()));
        }
    }

    #[test]
    fn backups_rotate_and_restore() {
        let dir = std::env::temp_dir().join(format!("vertika-restore-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db_path = dir.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::add_category(&conn, "Before").unwrap();
        let backups = dir.join("backups");
        for i in 0..BACKUPS_KEPT + 2 {
            // Older copies, as earlier automatic backups would have left.
            std::fs::create_dir_all(&backups).unwrap();
            std::fs::write(backups.join(format!("vertika-2000-01-01-0000{i:02}.db")), b"old").unwrap();
        }
        let saved = write_backup(&db_path, &backups).unwrap();
        let kept = std::fs::read_dir(&backups).unwrap().count();
        assert_eq!(kept, BACKUPS_KEPT);
        assert!(saved.exists());

        db::add_category(&conn, "After").unwrap();
        drop(conn);
        std::fs::copy(&saved, db_path.with_extension("restore")).unwrap();
        let keep = dir.join("keep");
        assert_eq!(apply_restore(&db_path, &keep), Ok(true));
        let names: Vec<String> = db::categories(&db::open(&db_path).unwrap()).unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["Before"]);
        assert_eq!(std::fs::read_dir(&keep).unwrap().count(), 1);
        assert_eq!(apply_restore(&db_path, &keep), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn continue_items_expires_after_week_and_orders_latest_first() {
        let now = 2_000_000_000i64;
        let day = 86_400i64;
        let entry = |id, series_id, read, last_read_at| RecentRow {
            series_title: format!("Series {series_id}"),
            chapter: ChapterRow {
                id,
                series_id,
                title: format!("Chapter {id}"),
                path: PathBuf::from(format!("/x/{id}")),
                page_count: Some(20),
                read,
                bookmarked: false,
                progress: (5, 0.0),
                last_read_at,
                date: None,
            },
        };
        let recent = vec![
            entry(1, 10, false, Some(now - 3 * day)),       // 3 days ago
            entry(2, 20, false, Some(now - 8 * day)),       // 8 days ago -> expired
            entry(3, 30, false, Some(now - 60)),            // 1 min ago -> should be FIRST
            entry(4, 40, true, Some(now - 10)),             // finished -> skipped
            entry(5, 50, false, Some(now - 7 * day)),       // exactly 7 days -> kept
            entry(6, 30, false, Some(now - 2 * day)),       // older dup of series 30 -> skipped
            entry(7, 60, false, Some(now - 1 * day)),       // 1 day ago
            entry(8, 70, false, Some(now - 5 * day)),       // 5 days ago -> 5th, truncated to 4
        ];
        let items = continue_items_at(&recent, now);
        let ids: Vec<Id> = items.iter().map(|r| r.chapter.id).collect();
        assert_eq!(ids, vec![3, 7, 1, 8]);
    }
}
