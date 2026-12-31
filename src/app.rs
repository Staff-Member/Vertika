//! The reader window: input, page residency (decode → CPU cache → GPU
//! textures, each bounded), and drawing the strip.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, Event, FontId, Key, Mesh, Modifiers, MouseWheelUnit, Order, Rect, Shape,
    TextureHandle, TextureOptions, Ui, ViewportCommand, pos2, vec2,
};
use serde::{Deserialize, Serialize};

use crate::chrome;
use crate::db::{self, ChapterRow};

mod app_updates;
mod end_splash;
mod frame_cap;
mod opening;
mod wheel_filter;
mod hud;
mod palette;
mod settings_page;
use crate::decode::{DecodedPage, Decoder, Strip};
use crate::keys::{Binding, Command};
use crate::library::{self, Library};
use crate::layout::Layout;
use crate::scroll::{HoldPolicy, ScrollController};
use crate::source::{self, Chapter};

pub const STEP_PRESETS: [f32; 4] = [10.0, 25.0, 75.0, 95.0];
const MB: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum WidthMode {
    /// A percentage of the window width.
    Window,
    /// One image pixel per device pixel (for lossless comparisons).
    Native,
}

/// How wide pages are drawn. Settings hold the default; Ctrl +/- while
/// reading a series saves a zoom for that series alone.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Zoom {
    pub width_mode: WidthMode,
    pub width_percent: f32,
    pub no_upscale: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Arrow-key step as a percentage of the viewport height.
    pub step_percent: f32,
    /// Time for one step to cover 95% of its distance. 0 = no animation.
    pub anim_ms: f32,
    pub hold: HoldPolicy,
    /// Speed limit while an arrow key is held, in screens per second.
    /// 0 = no limit (Suwayomi-like: each repeat aims a full step ahead).
    pub hold_speed: f32,
    /// Logical pixels per mouse-wheel notch.
    pub wheel_px: f32,
    pub width_mode: WidthMode,
    pub width_percent: f32,
    /// In window mode, never draw wider than the images' own width (in
    /// logical pixels, so it follows the Windows display scale).
    pub no_upscale: bool,
    pub background: [u8; 3],
    /// Linear texture filtering; off = nearest neighbour.
    pub linear_filter: bool,
    pub preload_ahead: usize,
    pub keep_behind: usize,
    /// Preloading also stops this many viewports below the screen, so a
    /// chapter of very tall pages does not preload tens of screens.
    pub preload_screens: f32,
    pub gpu_budget_mb: usize,
    pub cpu_budget_mb: usize,
    pub upload_mb_per_frame: usize,
    pub show_stats: bool,
    pub show_progress: bool,
    /// Reopen the last chapter, at the same place, when Vertika starts.
    pub resume_on_start: bool,
    /// Size limit of the online page cache (downloads don't count).
    pub cache_mb: u64,
    /// Changes to the default keys.
    pub keys: crate::keys::Keymap,
    /// Animate by whole display refreshes rather than measured frame times
    /// (see `scroll::FramePacer`).
    pub even_frames: bool,
    /// Hours between automatic checks for new chapters while Vertika is
    /// open (also on start, when the last check is older). 0 = off.
    pub update_hours: u32,
    /// Online chapters after the one being read to download in the
    /// background (unread ones only). 0 = off.
    pub download_ahead: u32,
    /// Delete a chapter's download once it has been read (when it leaves
    /// the reader).
    pub delete_after_read: bool,
    /// Download the chapters library updates find.
    pub auto_download_new: bool,
    /// Series titles on the library's covers.
    pub show_cover_titles: bool,
    /// Closing the window keeps Vertika running in the tray (Windows).
    pub close_to_tray: bool,
    /// Auto-scroll speed, in logical pixels per second.
    pub auto_scroll_speed: f32,
    /// Back up the library once a day while Vertika is open.
    pub auto_backup: bool,
    /// Where backups go (`None`: the backups folder in the data folder).
    pub backup_folder: Option<PathBuf>,
    /// Keep the chapter-open log and the last seconds of scroll timing.
    pub diagnostics: bool,
    /// Where downloaded chapters go (`None`: in the data folder).
    pub download_folder: Option<PathBuf>,
    /// Whether downloads are saved as folders of images or as `.cbz` files.
    pub download_format: crate::downloads::Format,
    /// Look for a new Vertika once a day (needs a GitHub token, see
    /// `updates`).
    pub check_app_updates: bool,
    /// Download new versions by themselves and install them when Vertika
    /// quits (see `updates`).
    pub auto_install_updates: bool,
    /// Where "End of chapter" goes after the last chapter there is.
    pub after_last_chapter: AfterLast,
    /// Bumped when a default changes enough that saved values should be
    /// replaced by it (see `ReaderApp::new`). Missing in old files = 0.
    #[serde(default)]
    pub version: u32,
}

const SETTINGS_VERSION: u32 = 2;

/// Where scrolling on past the last chapter there is goes back to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AfterLast {
    Library,
    /// The series' own page (its chapter list).
    Series,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            step_percent: 18.0,
            anim_ms: 200.0,
            hold: HoldPolicy::RepeatSteps,
            hold_speed: 4.0,
            wheel_px: 120.0,
            width_mode: WidthMode::Window,
            width_percent: 100.0,
            no_upscale: true,
            background: [0, 0, 0],
            linear_filter: true,
            preload_ahead: 3,
            keep_behind: 1,
            preload_screens: 3.0,
            gpu_budget_mb: 192,
            cpu_budget_mb: 0,
            upload_mb_per_frame: 2,
            show_stats: false,
            show_progress: true,
            resume_on_start: true,
            cache_mb: crate::cache::DEFAULT_LIMIT >> 20,
            update_hours: 12,
            download_ahead: 0,
            delete_after_read: false,
            auto_download_new: false,
            show_cover_titles: true,
            close_to_tray: true,
            auto_scroll_speed: 120.0,
            auto_backup: true,
            backup_folder: None,
            diagnostics: false,
            download_folder: None,
            download_format: crate::downloads::Format::Folder,
            keys: Default::default(),
            even_frames: true,
            check_app_updates: true,
            auto_install_updates: true,
            after_last_chapter: AfterLast::Library,
            version: SETTINGS_VERSION,
        }
    }
}

/// Page cache sizes offered in the settings, in MB.
const CACHE_SIZES: [u64; 7] = [256, 512, 1024, 2048, 5120, 10240, 20480];

/// Automatic update intervals offered in the settings, in hours (0 = off).
const UPDATE_HOURS: [u32; 6] = [0, 1, 3, 6, 12, 24];
const DOWNLOAD_AHEAD: [u32; 4] = [0, 1, 2, 3];

/// How long the mouse stays still in the reader before the pointer and the
/// modern layout's controls hide (together).
const IDLE_HIDE: Duration = Duration::from_millis(1500);

/// Where a library chapter of `pages` pages opens: where it was left, but
/// from the top again once it was finished. A place past the end (the
/// chapter has fewer pages than when it was read) becomes its last page.
pub(crate) fn start_anchor(row: &ChapterRow, pages: usize) -> (usize, f64) {
    if row.read && row.progress.0 + 1 >= pages {
        (0, 0.0)
    } else if row.progress.0 >= pages {
        (pages.saturating_sub(1), 0.0)
    } else {
        row.progress
    }
}

/// Trims the page cache to `mb` on a background thread, after `delay`.
fn prune_cache(mb: u64, delay: Duration) {
    std::thread::Builder::new()
        .name("cache prune".into())
        .spawn(move || {
            std::thread::sleep(delay);
            crate::cache::prune(mb.max(64) << 20)
        })
        .ok();
}

/// Where each texture tile sits within its page (in decoded source rows).
struct TileGeom {
    y0: u32,
    y1: u32,
    tex_y0: u32,
    tex_h: u32,
    bytes: usize,
}

#[derive(Default)]
struct PageState {
    width: u32,
    height: u32,
    /// The size is the page's own (read from its header or probed), not a
    /// guess; a guessed one is replaced by the decoded size.
    known: bool,
    /// Decoded height (may differ from the header if the page was too wide).
    decoded_h: u32,
    tiles: Vec<TileGeom>,
    cpu: Option<DecodedPage>,
    /// Uploaded tiles, in order; complete when `gpu.len() == tiles.len()`.
    gpu: Vec<TextureHandle>,
    last_used: u64,
    error: Option<String>,
    /// Failed attempts and when the last one failed (downloads are retried).
    failures: u32,
    failed_at: Option<Instant>,
    /// The banner between two chapters, not an image.
    divider: bool,
}

impl PageState {
    fn gpu_complete(&self) -> bool {
        !self.tiles.is_empty() && self.gpu.len() == self.tiles.len()
    }

    fn gpu_bytes(&self) -> usize {
        self.tiles[..self.gpu.len()].iter().map(|t| t.bytes).sum()
    }

    /// How long until the page may be read again after failing: at once
    /// if it never failed, never after a few failures.
    fn retry_in(&self) -> Option<Duration> {
        match self.failed_at {
            _ if self.error.is_none() => Some(Duration::ZERO),
            Some(t) if self.failures < 4 => {
                Some((Duration::from_secs(2u64 << self.failures)).saturating_sub(t.elapsed()))
            }
            _ => None,
        }
    }

    fn drop_gpu(&mut self) -> usize {
        let freed = self.gpu_bytes();
        self.gpu.clear();
        freed
    }
}

/// The decoded pages of the chapter the reader just left, kept a while (on
/// the graphics card and in memory, as they were) so that going back into
/// it shows them at once instead of decoding them again.
struct Parked {
    path: PathBuf,
    /// The chapter's page count (a list that changed since isn't reused).
    count: usize,
    /// By page index within the chapter.
    pages: Vec<(usize, PageState)>,
    gpu_bytes: usize,
    cpu_bytes: usize,
    at: Instant,
}

/// How long the pages of a chapter left behind are kept.
const PARKED_FOR: Duration = Duration::from_secs(10 * 60);

/// One chapter on the strip.
struct Segment {
    chapter: Arc<Chapter>,
    /// The chapter's library entry (for progress and chapter order).
    row: Option<ChapterRow>,
    /// Index in `Open::pages` of the chapter's first page. Every chapter but
    /// the first has a divider page just before it.
    start: usize,
    read: bool,
    /// Whether the reader has been at this chapter's start (or opened it
    /// directly). A chapter brought in above the one being read only counts
    /// as read once it has been read from its start, not because its last
    /// page was glimpsed while scrolling back.
    reached_start: bool,
}

impl Segment {
    fn title(&self) -> &str {
        self.row.as_ref().map_or(&self.chapter.title, |r| &r.title)
    }
}

/// Proportions of the banner between chapters (scaled to the strip width).
const DIVIDER: (u32, u32) = (1000, 300);

/// How long a touchpad event waits for a second one to confirm a gesture.
const WHEEL_CONFIRM: Duration = Duration::from_millis(80);

/// At most this many chapters are kept on the strip at once.
const MAX_SEGMENTS: usize = 3;

struct NeighbourLoad {
    open_id: u64,
    next: bool,
    result: Result<(Chapter, Option<ChapterRow>), String>,
    log: Arc<crate::open_log::Recorder>,
}

/// The reading strip: one chapter, plus the chapters before and after it as
/// you scroll into them.
struct Open {
    id: u64,
    segments: Vec<Segment>,
    generation: u64,
    pages: Vec<PageState>,
    layout: Option<Layout>,
    /// Physical pixels per point the layout was built for.
    layout_ppp: f32,
    /// Bumped when a page's size changes after decoding.
    sizes_version: u64,
    layout_sizes_version: u64,
    /// `native_width`'s last answer: (sizes_version, first page of the
    /// segment, width), so it isn't recounted every frame.
    native_cache: std::cell::Cell<Option<(u64, usize, u32)>>,
    /// Position to restore once the layout exists.
    pending_anchor: Option<(usize, f64)>,
    /// A neighbouring chapter is being opened in the background.
    loading: bool,
    no_next: bool,
    no_prev: bool,
    next_failed: bool,
    prev_failed: bool,
    preferred_group: Option<String>,
}

impl Open {
    /// The most common page width of the chapter holding strip page `page`:
    /// the "original width" of the chapter being read. Only that chapter
    /// counts, so a neighbour loading above or below (and its page sizes
    /// arriving) doesn't resize the strip under the reader.
    fn native_width(&self, page: usize) -> u32 {
        let (start, pages) = match self.pages.len() {
            0 => (0, &[][..]),
            n => {
                let seg = &self.segments[self.segment_of(page.min(n - 1))];
                (seg.start, &self.pages[seg.start..seg.start + seg.chapter.pages.len()])
            }
        };
        if let Some((version, at, w)) = self.native_cache.get()
            && version == self.sizes_version
            && at == start
        {
            return w;
        }
        let mut widths: Vec<u32> = pages.iter().map(|p| p.width).collect();
        widths.sort_unstable();
        let mut best = (0, 0);
        for run in widths.chunk_by(|a, b| a == b) {
            if run.len() > best.1 {
                best = (run[0], run.len());
            }
        }
        let w = best.0.max(1);
        self.native_cache.set(Some((self.sizes_version, start, w)));
        w
    }

    /// The chapter a strip page belongs to (a divider belongs to the
    /// chapter after it).
    fn segment_of(&self, page: usize) -> usize {
        let p = page + self.pages[page].divider as usize;
        self.segments.iter().rposition(|s| s.start <= p).unwrap_or(0)
    }

    /// A strip position as (chapter, position within that chapter).
    fn local(&self, (page, frac): (usize, f64)) -> (usize, (usize, f64)) {
        let k = self.segment_of(page);
        if self.pages[page].divider {
            (k, (0, 0.0))
        } else {
            (k, (page - self.segments[k].start, frac))
        }
    }

    fn strip(&self) -> Strip {
        self.segments.iter().map(|s| (s.start, s.chapter.clone())).collect()
    }

    fn page_states(chapter: &Chapter) -> impl Iterator<Item = PageState> + '_ {
        chapter.pages.iter().map(|p| PageState {
            width: p.width,
            height: p.height,
            known: p.known,
            ..Default::default()
        })
    }

    fn divider() -> PageState {
        PageState {
            width: DIVIDER.0,
            height: DIVIDER.1,
            known: true,
            divider: true,
            ..Default::default()
        }
    }

    fn new(
        id: u64,
        chapter: Arc<Chapter>,
        row: Option<ChapterRow>,
        generation: u64,
        pages: Vec<PageState>,
        anchor: (usize, f64),
    ) -> Self {
        let read = row.as_ref().is_some_and(|r| r.read);
        let preferred_group = row
            .as_ref()
            .and_then(|r| library::chapter_group(&r.title))
            .map(str::to_owned);
        Self {
            id,
            segments: vec![Segment {
                chapter,
                row,
                start: 0,
                read,
                reached_start: true,
            }],
            generation,
            pages,
            layout: None,
            layout_ppp: 1.0,
            sizes_version: 0,
            layout_sizes_version: 0,
            native_cache: std::cell::Cell::new(None),
            pending_anchor: Some(anchor),
            loading: false,
            no_next: false,
            // Allow scrolling backwards from the start of a freshly opened chapter
            // once its first screen is ready (anchor rebasing prevents jumps).
            no_prev: false,
            next_failed: false,
            prev_failed: false,
            preferred_group,
        }
    }

    /// Which adjacent chapter (if any) to preload when near an unloaded end.
    fn next_neighbour_request(
        &self,
        scroll_px: i64,
        view_h_px: i64,
        total_px: i64,
        still_opening: bool,
    ) -> Option<bool> {
        if self.loading || still_opening {
            return None;
        }
        if !self.no_next && !self.next_failed && scroll_px + 3 * view_h_px >= total_px {
            Some(true)
        } else if !self.no_prev && !self.prev_failed && scroll_px <= 2 * view_h_px {
            Some(false)
        } else {
            None
        }
    }

    fn append_chapter(&mut self, chapter: Arc<Chapter>, row: Option<ChapterRow>, read: bool) {
        self.pages.push(Self::divider());
        let start = self.pages.len();
        self.pages.extend(Self::page_states(&chapter));
        self.segments.push(Segment {
            chapter,
            row,
            start,
            read,
            reached_start: true,
        });
    }

    fn prepend_chapter(
        &mut self,
        chapter: Arc<Chapter>,
        row: Option<ChapterRow>,
        read: bool,
        anchor: Option<(usize, f64)>,
    ) {
        let mut pages: Vec<PageState> = Self::page_states(&chapter).collect();
        pages.push(Self::divider());
        let k = pages.len();
        pages.append(&mut self.pages);
        self.pages = pages;
        for s in &mut self.segments {
            s.start += k;
        }
        self.segments.insert(
            0,
            Segment {
                chapter,
                row,
                start: 0,
                read,
                reached_start: false,
            },
        );
        self.pending_anchor = anchor.map(|(p, f)| (p + k, f));
    }
}

#[derive(Default)]
struct Stats {
    /// Frame intervals (ms) recorded while the strip is moving.
    intervals: VecDeque<f32>,
    ui_ms: VecDeque<f32>,
    decode_ms: VecDeque<f32>,
    uploads_last_second: VecDeque<(Instant, usize)>,
}

fn push_capped(q: &mut VecDeque<f32>, v: f32, cap: usize) {
    if q.len() == cap {
        q.pop_front();
    }
    q.push_back(v);
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Library,
    Series(db::Id),
    Reader,
}

pub struct ReaderApp {
    settings: Settings,
    open: Option<Open>,
    decoder: Decoder,
    generation: u64,
    scroll: ScrollController,
    frame_no: u64,
    last_frame: Option<Instant>,
    was_moving: bool,
    /// The reader scrolls by itself (`Settings::auto_scroll_speed`).
    auto_scroll: bool,
    pacer: crate::scroll::FramePacer,
    /// The monitor the window was on, and whether it was occluded or focused.
    pacer_monitor: Option<egui::Vec2>,
    pacer_state: (bool, Option<bool>),
    /// Whether the window was minimized last frame.
    was_minimized: bool,
    /// Whether the window was maximized last frame.
    last_maximized: Option<bool>,
    gpu_bytes: usize,
    cpu_bytes: usize,
    stats: Stats,
    show_settings: bool,
    show_help: bool,
    /// The command waiting for a new key in the Keys window.
    capturing: Option<Command>,
    message: Option<(String, Instant)>,
    last_title: String,
    adapter: String,
    max_texture_side: u32,
    started: Instant,
    /// Startup timings, filled in on the first frame.
    startup: String,
    library: Option<Library>,
    view: View,
    /// Reading position last seen, when it last changed, and last saved.
    progress_seen: Option<(usize, f64)>,
    /// Direction of a step key that may be held down.
    /// Where the mouse pointer was, and when it last moved (it hides in the
    /// reader after a few still seconds).
    pointer_seen: (Option<egui::Pos2>, Instant),
    /// The tray icon (Windows).
    tray: Option<crate::tray::Tray>,
    /// A file a second launch asked this Vertika to open.
    handoff: crate::single::Handoff,
    /// The step key being held: direction, and the key.
    held: Option<(f64, Key)>,
    progress_changed: Instant,
    progress_saved: Option<(db::Id, (usize, f64))>,
    open_counter: u64,
    neighbour_rx: Option<Receiver<NeighbourLoad>>,
    /// Downloaded chapters read to the end, deleted once they leave the
    /// reader (with `Settings::delete_after_read`).
    read_downloads: Vec<String>,
    /// Time and size of the last mouse-wheel event (touchpad filtering).
    last_wheel: Option<(Instant, f32)>,
    /// A touchpad event waiting for a second one to confirm a gesture.
    pending_wheel: Option<(Instant, f64)>,
    /// The zoom saved for the series being read, if it has its own.
    series_zoom: Option<(db::Id, Zoom)>,
    size_tx: Sender<SizeProbe>,
    size_rx: Receiver<SizeProbe>,
    /// The series whose saved zoom was last looked up.
    zoom_looked_up: Option<db::Id>,
    /// An online chapter whose page list is downloading.
    pending_open: Option<PendingOpen>,
    /// The cover and log of the chapter being opened.
    opening: Option<opening::Opening>,
    /// The pages of the chapter last left, kept for going back into it.
    parked: Option<Parked>,
    /// The native window (Windows' HWND), for asking about its display.
    hwnd: isize,
    /// Whether the Windows taskbar minimize style fix has been applied.
    fixed_taskbar: bool,
    /// Frames held below the display's refresh rate (see `frame_cap`).
    frame_cap: frame_cap::FrameCap,
    ctx: egui::Context,
    /// The layout whose look egui has now.
    theme_applied: bool,
    /// The command palette, while open.
    palette: Option<palette::Palette>,
    /// A key being bound that another command has: (command, key, other).
    key_conflict: Option<(Command, Binding, Command)>,
    /// The modern settings page's section and search.
    settings_section: settings_page::Section,
    settings_query: String,
    /// The modern reader's side panel, while open.
    reader_panel: Option<ReaderPanel>,
    /// New versions of Vertika itself.
    updater: crate::updates::Updater,
    /// `Settings::check_app_updates`, for the updater's thread.
    check_app_updates: Arc<std::sync::atomic::AtomicBool>,
    /// When "End of chapter" started counting down (see `end_splash`).
    end_countdown: Option<Instant>,
    /// Cached HUD metadata (series title + prev/next chapter titles) so
    /// `reader_hud` doesn't query SQLite or walk sibling directories per frame.
    hud_cache: Option<HudCache>,
    /// The key bindings and backup folder last handed to the library, so
    /// they're only passed on again when they change.
    synced_to_library: Option<(crate::keys::Keymap, Option<PathBuf>)>,
    /// The reader's Chapters panel list: series, when read, the chapters.
    hud_chapters: Option<(db::Id, Instant, Vec<ChapterRow>)>,
    /// Touchpad clean-up for the lists outside the reader.
    wheel_filter: wheel_filter::WheelFilter,
}

pub(super) struct HudCache {
    pub open_id: u64,
    pub path: PathBuf,
    pub skip_duplicates: bool,
    pub series_title: Option<String>,
    pub prev: Option<String>,
    pub next: Option<String>,
}

/// What the modern reader's side panel shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderPanel {
    Options,
    Chapters,
}

/// The size of an online page, learned in the background.
struct SizeProbe {
    chapter: Weak<Chapter>,
    page: usize,
    size: (u32, u32),
}

/// Pages whose size is probed at once in the background.
const SIZE_PROBES: usize = 4;

struct PendingOpen {
    rx: Receiver<Result<(Chapter, usize), String>>,
    /// The result, once it came, waiting for the cover to finish fading in.
    result: Option<Result<(Chapter, usize), String>>,
    row: Option<ChapterRow>,
    title: String,
}

impl ReaderApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial: Option<PathBuf>,
        started: Instant,
        instance: crate::single::Instance,
    ) -> Self {
        crate::fonts::install(&cc.egui_ctx);
        let library = Library::open(&cc.egui_ctx);
        let saved = library
            .as_ref()
            .ok()
            .and_then(|l| db::get_setting(&l.conn, "reader").ok().flatten())
            .and_then(|text: String| ron::from_str::<Settings>(&text).ok());
        // Before the library existed, settings lived in eframe's own file.
        let mut settings: Settings = saved
            .or_else(|| cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)))
            .unwrap_or_default();
        if settings.version < 1 {
            // Prototype builds saved larger memory budgets than the defaults
            // now are; nobody chose those by hand yet.
            let d = Settings::default();
            settings.gpu_budget_mb = d.gpu_budget_mb;
            settings.cpu_budget_mb = d.cpu_budget_mb;
        }
        if settings.version < 2 {
            settings.upload_mb_per_frame = Settings::default().upload_mb_per_frame;
        }
        settings.version = SETTINGS_VERSION;
        let (adapter, max_side) = cc
            .wgpu_render_state
            .as_ref()
            .map(|rs| {
                let info = rs.adapter.get_info();
                let max = rs.device.limits().max_texture_dimension_2d;
                (format!("{} ({:?})", info.name, info.backend), max)
            })
            .unwrap_or_else(|| ("unknown".into(), 8192));
        // Ctrl +/- is Vertika's reader zoom, not egui's whole-UI zoom.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let (size_tx, size_rx) = channel();
        // At least two: online pages download in the workers, and a page on
        // screen shouldn't wait behind one being preloaded.
        let workers = std::thread::available_parallelism()
            .map_or(2, |n| n.get().saturating_sub(1).clamp(2, 3));
        let check_app_updates = Arc::new(std::sync::atomic::AtomicBool::new(settings.check_app_updates));
        let mut app = Self {
            settings,
            open: None,
            decoder: Decoder::new(workers, cc.egui_ctx.clone()),
            generation: 0,
            scroll: ScrollController::default(),
            frame_no: 0,
            last_frame: None,
            was_moving: false,
            auto_scroll: false,
            pacer: Default::default(),
            pacer_monitor: None,
            pacer_state: (false, None),
            was_minimized: false,
            last_maximized: None,
            gpu_bytes: 0,
            cpu_bytes: 0,
            stats: Stats::default(),
            show_settings: false,
            show_help: false,
            capturing: None,
            pointer_seen: (None, Instant::now()),
            tray: None,
            handoff: Default::default(),
            message: None,
            last_title: String::new(),
            adapter,
            max_texture_side: max_side,
            started,
            library: None,
            view: View::Library,
            progress_seen: None,
            held: None,
            progress_changed: Instant::now(),
            progress_saved: None,
            open_counter: 0,
            neighbour_rx: None,
            read_downloads: Vec::new(),
            last_wheel: None,
            pending_wheel: None,
            pending_open: None,
            opening: None,
            parked: None,
            hwnd: window_handle(cc),
            fixed_taskbar: false,
            frame_cap: Default::default(),
            series_zoom: None,
            size_tx,
            size_rx,
            zoom_looked_up: None,
            ctx: cc.egui_ctx.clone(),
            theme_applied: false,
            palette: None,
            key_conflict: None,
            settings_section: settings_page::Section::Reading,
            settings_query: String::new(),
            reader_panel: None,
            updater: crate::updates::Updater::new(&cc.egui_ctx),
            check_app_updates: check_app_updates.clone(),
            end_countdown: None,
            hud_cache: None,
            synced_to_library: None,
            hud_chapters: None,
            wheel_filter: Default::default(),
            startup: format!(
                "gpu init {:.0} ms, app ready {:.0} ms",
                crate::gpu::INIT_TIME
                    .get()
                    .map_or(0.0, |d| d.as_secs_f32() * 1000.0),
                started.elapsed().as_secs_f32() * 1000.0
            ),
        };
        app.scroll.set_animation_ms(app.settings.anim_ms as f64);
        if let Some(path) = std::env::var_os("VERTIKA_TRACE") {
            let _ = set_trace(Some(std::path::Path::new(&path)));
            for line in app.trace_header(&cc.egui_ctx) {
                trace(format_args!("{line}"));
            }
        }
        // Later: listing a large cache shouldn't compete with starting up
        // for the disk.
        prune_cache(app.settings.cache_mb, Duration::from_secs(20));
        match library {
            Ok(lib) => app.library = Some(lib),
            Err(e) => app.notify(e),
        }
        // The window comes up at once, blank, while the chapter opens in the
        // background (not the library, which would flash for a moment).
        if let Some(path) = initial {
            app.open_path(path);
            app.view = View::Reader;
        } else if app.settings.resume_on_start {
            let last = app.library.as_ref().and_then(|l| {
                let id = db::get_setting(&l.conn, "last_chapter").ok().flatten()?.parse().ok()?;
                db::chapter(&l.conn, id).ok().flatten()
            });
            let removed = |r: &ChapterRow| app.library.as_ref().is_some_and(|l| db::removed_since_read(&l.conn, r));
            if let Some(row) = last.filter(|r| (r.path.exists() || Chapter::is_remote_path(&r.path)) && !removed(r)) {
                app.open_row(row);
                app.view = View::Reader;
            }
        }
        if let Some(lib) = &app.library {
            let bg = lib.background.clone();
            app.tray = crate::tray::Tray::new(&cc.egui_ctx, window_handle(cc), app.settings.close_to_tray, move || bg.check_now());
        }
        crate::display::fix_taskbar_minimize(app.hwnd);
        app.updater.watch(check_app_updates);
        let tray_state = app.tray.as_ref().map(|t| t.state.clone());
        app.handoff = instance.listen(&cc.egui_ctx, window_handle(cc), tray_state);
        app
    }

    /// The first lines of a scroll timing record: this computer and the
    /// settings that bear on scrolling.
    fn trace_header(&self, ctx: &egui::Context) -> Vec<String> {
        let s = &self.settings;
        let monitor = ctx.input(|i| i.viewport().monitor_size);
        vec![
            format!("Vertika {} on {} ({})", crate::updates::VERSION, std::env::consts::OS, self.adapter),
            self.startup.clone(),
            format!(
                "scale {:.2}, monitor {monitor:?}, refresh {:?} (display {:?} Hz, window in front {:?})",
                ctx.pixels_per_point(),
                self.pacer.period(),
                crate::display::refresh_hz(self.hwnd),
                crate::display::in_front(self.hwnd)
            ),
            format!(
                "step {}%, animation {} ms, hold {:?} at {} screens/s, even frames {}, width {:?} {}%, upload {} MB/frame, gpu budget {} MB",
                s.step_percent, s.anim_ms, s.hold, s.hold_speed, s.even_frames, s.width_mode, s.width_percent, s.upload_mb_per_frame, s.gpu_budget_mb
            ),
        ]
    }

    /// Saves the last `TRACE_KEEP` of scroll timing (always kept in
    /// memory), for a stutter that has just happened.
    fn save_recent_trace(&mut self, ctx: &egui::Context) {
        use std::io::Write;
        let header = self.trace_header(ctx);
        let result = std::fs::File::create(trace_file()).and_then(|mut f| {
            for line in header {
                writeln!(f, "{line}")?;
            }
            for (_, line) in RECENT.lock().unwrap().iter() {
                writeln!(f, "{line}")?;
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                library::open_folder(&library::data_dir());
                self.notify(format!("Saved the last {} s of scroll timing: scroll-trace.txt", TRACE_KEEP.as_secs()));
            }
            Err(e) => self.notify(format!("Couldn't save scroll timing: {e}")),
        }
    }

    /// Starts or stops the scroll timing record of Settings › Advanced.
    fn toggle_trace(&mut self, ctx: &egui::Context) {
        if tracing() {
            let _ = set_trace(None);
            library::open_folder(&library::data_dir());
            self.notify("Scroll timing saved: scroll-trace.txt");
        } else {
            match set_trace(Some(&trace_file())) {
                Ok(()) => {
                    for line in self.trace_header(ctx) {
                        trace(format_args!("{line}"));
                    }
                    self.notify("Recording scroll timing: read until it stutters, then stop");
                }
                Err(e) => self.notify(format!("Couldn't record scroll timing: {e}")),
            }
        }
    }

    /// Gives egui Vertika's look (once).
    fn apply_layout(&mut self, ctx: &egui::Context) {
        if !self.theme_applied {
            crate::theme::modern(ctx);
            self.theme_applied = true;
        }
    }


    fn notify(&mut self, text: impl Into<String>) {
        self.message = Some((text.into(), Instant::now()));
    }

    /// Opens a chapter folder, archive or image from anywhere; its series is
    /// added to the library so progress is kept.
    fn open_path(&mut self, path: PathBuf) {
        self.load_chapter(path, None);
    }

    fn open_row(&mut self, row: ChapterRow) {
        self.load_chapter(row.path.clone(), Some(row));
    }

    /// Opens a chapter in the background (an online page list downloads,
    /// an archive is read through, a RAR or 7z is unpacked) and keeps
    /// showing the current screen meanwhile.
    fn load_chapter(&mut self, path: PathBuf, row: Option<ChapterRow>) {
        self.save_progress();
        let first = row.as_ref().map_or(0, |r| start_anchor(r, r.page_count.map_or(usize::MAX, |n| n as usize)).0);
        let log = self.start_opening(&path, row.as_ref());
        log.note(format!("opening at page {first}"));
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let _ = std::thread::Builder::new().name("open".into()).spawn(move || {
            let _in = log.enter();
            // The library update and downloads hold back until it's open.
            let _foreground = crate::net::Foreground::begin();
            let _ = tx.send(Chapter::open_at(&path, first));
            ctx.request_repaint();
        });
        let title = row.as_ref().map_or_else(|| "chapter".to_owned(), |r| r.title.clone());
        self.pending_open = Some(PendingOpen { rx, result: None, row, title });
    }

    fn receive_pending_open(&mut self) {
        let Some(pending) = &mut self.pending_open else { return };
        if pending.result.is_none() {
            pending.result = match pending.rx.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("Loading the chapter failed".into())),
            };
            if let Some(o) = &self.opening {
                o.log.note("the chapter reached the window");
            }
        }
        let pending = self.pending_open.take().unwrap();
        let result = pending.result.unwrap().map_err(|e| format!("Could not open {}: {e}", pending.title));
        let started = Instant::now();
        let failed = result.as_ref().err().cloned();
        self.finish_load(result, pending.row);
        match failed {
            None => {
                if let Some(o) = &self.opening {
                    o.log.took(started, "put the chapter in the reader (window thread)");
                }
                self.opening_loaded();
            }
            Some(e) => self.opening_ended(&format!("failed: {e}")),
        }
    }

    fn finish_load(&mut self, result: Result<(Chapter, usize), String>, row: Option<ChapterRow>) {
        // Each step's time, for the chapter-open log.
        let log = self.opening.as_ref().map(|o| o.log.clone()).filter(|l| l.live());
        let mut at = Instant::now();
        let mut step = |what: &str| {
            if let Some(l) = &log {
                l.took(at, format!("reader setup: {what}"));
            }
            at = Instant::now();
        };
        self.save_progress();
        step("saved the place in the previous chapter");
        match result {
            Ok((chapter, start)) => {
                let row = row.or_else(|| self.library.as_mut().and_then(|l| l.chapter_for_path(&chapter.path)));
                step("found the chapter in the library");
                let anchor = match &row {
                    _ if start > 0 => (start.min(chapter.pages.len().saturating_sub(1)), 0.0),
                    Some(r) => start_anchor(r, chapter.pages.len()),
                    None => (0, 0.0),
                };
                if let (Some(lib), Some(r)) = (&self.library, &row) {
                    let _ = db::set_setting(&lib.conn, "last_chapter", &r.id.to_string());
                }
                step("saved it as the last chapter");
                self.generation += 1;
                self.open_counter += 1;
                self.neighbour_rx = None;
                self.held = None;
                self.end_countdown = None;
                self.hud_cache = None;
                let chapter = Arc::new(chapter);
                self.probe_sizes(&chapter, anchor.0);
                let mut pages: Vec<PageState> = Open::page_states(&chapter).collect();
                step("started the size probes, page states");
                // The chapter being left is kept; the one coming back (if it
                // was kept) gets its decoded pages back.
                self.park_current();
                let (gpu, cpu, reused) = self.unpark(&chapter, &mut pages);
                if reused > 0 {
                    step(&format!("reused {reused} decoded pages from the last time it was open"));
                }
                self.gpu_bytes = gpu;
                self.cpu_bytes = cpu;
                self.scroll.jump_to(0.0);
                self.progress_seen = None;
                self.progress_saved = row.as_ref().map(|r| (r.id, anchor));
                let ahead = row.clone();
                let open = Open::new(self.open_counter, chapter, row, self.generation, pages, anchor);
                self.decoder.set_strip(open.strip(), open.generation);
                self.open = Some(open);
                self.view = View::Reader;
                step("handed the pages to the decoders");
                self.delete_read_downloads();
                step("deleted read downloads");
                if let Some(r) = &ahead {
                    self.download_ahead(r);
                }
                step("queued downloads ahead");
                if let Some(lib) = &mut self.library {
                    lib.drop_covers();
                }
                step("let go of the library's covers");
            }
            Err(e) => {
                if self.open.is_none() {
                    self.view = View::Library;
                }
                self.notify(e)
            }
        }
    }

    /// The strip position at the top of the window.
    fn strip_anchor(&self) -> Option<(usize, f64)> {
        let open = self.open.as_ref()?;
        open.pending_anchor.or_else(|| {
            let layout = open.layout.as_ref()?;
            Some(layout.anchor((self.scroll.pos() * open.layout_ppp as f64).round()))
        })
    }

    /// The chapter at the top of the window and the position within it.
    fn current(&self) -> Option<(&Segment, (usize, f64))> {
        let open = self.open.as_ref()?;
        let (k, local) = open.local(self.strip_anchor()?);
        Some((&open.segments[k], local))
    }

    /// Leaves the reader for the chapter's series (or the library).
    fn close_reader(&mut self) {
        if self.opening.as_ref().is_some_and(|o| o.log.live()) {
            self.opening_ended("left the reader before the first screen was drawn");
        }
        if self.reader_panel == Some(ReaderPanel::Options) {
            self.save_settings();
        }
        self.save_progress();
        let series = self.current().and_then(|(s, _)| s.row.as_ref()).map(|r| r.series_id);
        self.park_current();
        self.open = None;
        self.auto_scroll = false;
        self.held = None;
        self.reader_panel = None;
        self.end_countdown = None;
        self.hud_cache = None;
        self.neighbour_rx = None;
        self.gpu_bytes = 0;
        self.cpu_bytes = 0;
        self.generation += 1;
        self.decoder.set_strip(Vec::new(), self.generation);
        self.decoder.set_wanted(&[], self.max_texture_side);
        while self.decoder.try_recv().is_some() {}
        while self.size_rx.try_recv().is_ok() {}
        self.view = series.map_or(View::Library, View::Series);
        self.delete_read_downloads();
        if let Some(lib) = &mut self.library {
            lib.reload();
        }
    }

    /// Keeps the decoded pages of the chapter at the reading position (see
    /// `Parked`), replacing any kept before.
    fn park_current(&mut self) {
        let Some(anchor) = self.strip_anchor() else { return };
        let Some(open) = &mut self.open else { return };
        let (k, _) = open.local(anchor);
        let (start, chapter) = (open.segments[k].start, open.segments[k].chapter.clone());
        let mut parked = Parked { path: chapter.path.clone(), count: chapter.pages.len(), pages: Vec::new(), gpu_bytes: 0, cpu_bytes: 0, at: Instant::now() };
        for i in 0..chapter.pages.len() {
            let Some(page) = open.pages.get_mut(start + i) else { break };
            if page.divider || (page.gpu.is_empty() && page.cpu.is_none()) {
                continue;
            }
            let page = std::mem::take(page);
            parked.gpu_bytes += page.gpu_bytes();
            parked.cpu_bytes += page.cpu.as_ref().map_or(0, |c| c.bytes());
            parked.pages.push((i, page));
        }
        self.gpu_bytes = self.gpu_bytes.saturating_sub(parked.gpu_bytes);
        self.cpu_bytes = self.cpu_bytes.saturating_sub(parked.cpu_bytes);
        trace(format_args!("parked {} pages of {}", parked.pages.len(), chapter.title));
        self.parked = (!parked.pages.is_empty()).then_some(parked);
    }

    /// Gives `chapter` back its kept pages, when they're its own: the bytes
    /// on the graphics card and in memory, and how many pages.
    fn unpark(&mut self, chapter: &Chapter, pages: &mut [PageState]) -> (usize, usize, usize) {
        let Some(parked) = self.parked.take_if(|p| p.path == chapter.path && p.count == pages.len() && p.at.elapsed() < PARKED_FOR) else {
            return (0, 0, 0);
        };
        let reused = parked.pages.len();
        for (i, page) in parked.pages {
            if let Some(slot) = pages.get_mut(i) {
                *slot = page;
            }
        }
        (parked.gpu_bytes, parked.cpu_bytes, reused)
    }

    /// Writes the current reading position if it changed since last saved.
    fn save_progress(&mut self) {
        let Some((Some(row), local, pages)) =
            self.current().map(|(s, l)| (s.row.clone(), l, s.chapter.pages.len()))
        else {
            return;
        };
        let Some(lib) = &self.library else { return };
        if self.progress_saved != Some((row.id, local)) {
            trace(format_args!("save progress {local:?}"));
            let _ = db::save_progress(&lib.conn, row.id, local, pages);
            if self.progress_saved.is_none_or(|(id, _)| id != row.id) {
                let _ = db::set_setting(&lib.conn, "last_chapter", &row.id.to_string());
            }
            self.progress_saved = Some((row.id, local));
        }
    }

    fn backup_dir(&self) -> PathBuf {
        self.settings.backup_folder.clone().unwrap_or_else(library::default_backup_dir)
    }

    /// Queues downloads of the next unread chapters after `row` (online
    /// chapters only, per `Settings::download_ahead`).
    fn download_ahead(&self, row: &ChapterRow) {
        let (n, Some(lib)) = (self.settings.download_ahead, &self.library) else { return };
        if n == 0 || !Chapter::is_remote_path(&row.path) {
            return;
        }
        let Ok(chapters) = db::chapters(&lib.conn, row.series_id) else { return };
        let downloaded = |c: &ChapterRow| lib.downloads.status(&c.path.to_string_lossy()) == crate::downloads::Status::Done;
        let session_group = self.open.as_ref().and_then(|o| o.preferred_group.as_deref());
        let active_group = session_group.or_else(|| library::chapter_group(&row.title));
        let list = library::sequential_chapters_with_group(&chapters, Some(row), downloaded, active_group);
        let Some(pos) = list.iter().position(|c| c.id == row.id) else { return };
        let mut paths = Vec::new();
        for next in list.iter().skip(pos + 1) {
            if !next.read && Chapter::is_remote_path(&next.path) {
                paths.push(next.path.to_string_lossy().into_owned());
                if paths.len() == n as usize {
                    break;
                }
            }
        }
        lib.downloads.enqueue(paths);
    }

    /// Deletes the downloads of chapters read to the end that are no longer
    /// on the reader's strip.
    fn delete_read_downloads(&mut self) {
        if self.read_downloads.is_empty() {
            return;
        }
        let on_strip: Vec<String> = self
            .open
            .iter()
            .flat_map(|o| &o.segments)
            .map(|s| s.chapter.path.to_string_lossy().into_owned())
            .collect();
        let (gone, keep): (Vec<String>, Vec<String>) =
            std::mem::take(&mut self.read_downloads).into_iter().partition(|p| !on_strip.contains(p));
        self.read_downloads = keep;
        if let Some(lib) = &self.library {
            trace(format_args!("delete read downloads {gone:?}"));
            lib.downloads.remove(&gone);
        }
    }

    fn save_settings(&self) {
        if let (Some(lib), Ok(text)) = (&self.library, ron::to_string(&self.settings)) {
            let _ = db::set_setting(&lib.conn, "reader", &text);
        }
    }

    /// The chapter before or after a chapter on the strip, if there is one.
    fn neighbour_of(&self, seg: &Segment, next: bool) -> Option<(PathBuf, Option<ChapterRow>)> {
        if let (Some(lib), Some(row)) = (&self.library, &seg.row) {
            if let Ok(chapters) = db::chapters(&lib.conn, row.series_id) {
                if !chapters.is_empty() {
                    let downloaded = |c: &ChapterRow| lib.downloads.status(&c.path.to_string_lossy()) == crate::downloads::Status::Done;
                    let skip_dup = lib.skip_duplicates();
                    let list: Vec<&ChapterRow> = if skip_dup {
                        let session_group = self.open.as_ref().and_then(|o| o.preferred_group.as_deref());
                        let active_group = session_group.or_else(|| library::chapter_group(&row.title));
                        library::sequential_chapters_with_group(&chapters, Some(row), downloaded, active_group)
                    } else {
                        chapters.iter().collect()
                    };
                    if let Some(pos) = list.iter().position(|c| c.id == row.id) {
                        let target = if next {
                            list.get(pos + 1)
                        } else {
                            pos.checked_sub(1).and_then(|p| list.get(p))
                        };
                        if let Some(r) = target {
                            return Some((r.path.clone(), Some((*r).clone())));
                        }
                        return None;
                    }
                }
            }
            let mut found = db::neighbour(&lib.conn, row.id, next).ok().flatten();
            let number = library::chapter_number(&row.title);
            for _ in 0..10 {
                match &found {
                    Some(r) if number.is_some() && library::chapter_number(&r.title) == number => {
                        found = db::neighbour(&lib.conn, r.id, next).ok().flatten();
                    }
                    _ => break,
                }
            }
            return found.map(|r| (r.path.clone(), Some(r)));
        }
        let (prev, nxt) = source::sibling_chapters(&seg.chapter.path);
        if next { nxt } else { prev }.map(|p| (p, None))
    }

    /// N / P: open the next or previous chapter on its own.
    fn open_sibling(&mut self, next: bool) {
        let Some((seg, _)) = self.current() else { return };
        match self.neighbour_of(seg, next) {
            Some((_, Some(row))) => self.open_row(row),
            Some((path, None)) => self.open_path(path),
            None => self.notify(if next {
                "No next chapter"
            } else {
                "No previous chapter"
            }),
        }
    }

    /// Opens the chapter after the strip's last (or before its first) in
    /// the background, once the reader gets close to that end.
    fn request_neighbour(&mut self, ctx: &egui::Context, next: bool) {
        let Some(open) = &self.open else { return };
        let seg = if next { open.segments.last() } else { open.segments.first() };
        let found = seg.and_then(|s| self.neighbour_of(s, next));
        let open = self.open.as_mut().unwrap();
        let Some((path, row)) = found else {
            if next {
                open.no_next = true;
            } else {
                open.no_prev = true;
            }
            return;
        };
        open.loading = true;
        let open_id = open.id;
        let (tx, rx) = channel();
        self.neighbour_rx = Some(rx);
        let ctx = ctx.clone();
        let log = crate::open_log::Recorder::start(format!(
            "{} chapter, while reading: {} [{}]",
            if next { "next" } else { "previous" },
            row.as_ref().map_or("", |r| r.title.as_str()),
            path.display()
        ));
        let (in_flight, holding) = crate::net::background_load();
        log.note(format!("asked for it near the end of the strip; background requests: {in_flight} in flight, {holding} holding back"));
        let _ = std::thread::Builder::new().name("open".into()).spawn(move || {
            let _in = log.enter();
            // Scrolling up into a chapter shows its last page first.
            let first = if next { 0 } else { usize::MAX };
            let result = Chapter::open_at(&path, first).map(|(c, _)| (c, row));
            let _ = tx.send(NeighbourLoad { open_id, next, result, log: log.clone() });
            ctx.request_repaint();
        });
    }

    fn receive_neighbour(&mut self) {
        let Some(rx) = &self.neighbour_rx else { return };
        let load = match rx.try_recv() {
            Ok(load) => load,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.neighbour_rx = None;
                if let Some(open) = &mut self.open {
                    open.loading = false;
                }
                return;
            }
        };
        self.neighbour_rx = None;
        let Some(open) = &mut self.open else { return };
        if open.id != load.open_id {
            load.log.finish("not needed any more (another chapter was opened)");
            return;
        }
        open.loading = false;
        match load.result {
            Ok((chapter, row)) => {
                let started = Instant::now();
                self.add_segment(chapter, row, load.next);
                load.log.took(started, "added to the strip (window thread)");
                load.log.finish("added to the strip");
            }
            Err(e) => {
                load.log.finish(&format!("failed: {e}"));
                trace(format_args!("neighbour failed: {e}"));
                if load.next {
                    open.next_failed = true;
                } else {
                    open.prev_failed = true;
                }
            }
        }
    }

    fn probe_sizes(&self, chapter: &Arc<Chapter>, from: usize) {
        probe_sizes(&self.ctx, self.size_tx.clone(), chapter, from);
    }

    /// Puts sizes learned in the background into the layout. Pages above
    /// the reading position may change height too: the layout keeps the
    /// view anchored to the page at the top, so nothing on screen moves.
    fn receive_sizes(&mut self) {
        while let Ok(p) = self.size_rx.try_recv() {
            let Some(open) = &mut self.open else { continue };
            let Some(seg) = open.segments.iter().find(|s| Weak::ptr_eq(&Arc::downgrade(&s.chapter), &p.chapter)) else {
                continue;
            };
            let page = &mut open.pages[seg.start + p.page];
            // A decoded page already has its real size.
            if page.tiles.is_empty() && (page.width, page.height) != p.size {
                (page.width, page.height) = p.size;
                open.sizes_version += 1;
            }
            page.known = true;
        }
    }

    /// Scrolling up was asked for: retry loading the previous chapter if an earlier fetch failed.
    pub(super) fn scroll_up_asked(&mut self) {
        if let Some(open) = &mut self.open {
            if open.prev_failed {
                open.prev_failed = false;
            }
        }
    }

    /// Puts a chapter on the strip after the last one or before the first,
    /// keeping the view exactly where it is, and drops the chapter at the
    /// far end when there are too many.
    fn add_segment(&mut self, chapter: Chapter, row: Option<ChapterRow>, next: bool) {
        let anchor = self.strip_anchor();
        let Some(open) = &mut self.open else { return };
        let chapter = Arc::new(chapter);
        let from = if next { 0 } else { chapter.pages.len().saturating_sub(1) };
        let tx = self.size_tx.clone();
        probe_sizes(&self.ctx, tx, &chapter, from);
        let read = row.as_ref().is_some_and(|r| r.read);
        trace(format_args!("add chapter {} next {next}", chapter.title));
        if next {
            open.append_chapter(chapter, row, read);
        } else {
            self.generation += 1;
            open.generation = self.generation;
            open.prepend_chapter(chapter, row, read, anchor);
        }
        open.sizes_version += 1;
        let ahead = if next { open.segments.last().and_then(|s| s.row.clone()) } else { None };
        let active_seg = anchor.map(|a| open.local(a).0);
        let drop_idx = if next { 0 } else { open.segments.len().saturating_sub(1) };
        if open.segments.len() > MAX_SEGMENTS && active_seg != Some(drop_idx) {
            self.drop_segment(next);
            self.delete_read_downloads();
        }
        if let Some(r) = ahead {
            self.download_ahead(&r);
        }
        if let Some(open) = &self.open {
            self.decoder.set_strip(open.strip(), open.generation);
        }
    }

    /// Removes the first (or last) chapter from the strip.
    fn drop_segment(&mut self, first: bool) {
        let anchor = self.strip_anchor();
        let Some(open) = &mut self.open else { return };
        let range = if first {
            0..open.segments[1].start
        } else {
            open.segments.last().unwrap().start - 1..open.pages.len()
        };
        for page in &mut open.pages[range.clone()] {
            self.gpu_bytes -= page.drop_gpu();
            if let Some(cpu) = page.cpu.take() {
                self.cpu_bytes -= cpu.bytes();
            }
        }
        let k = range.len();
        open.pages.drain(range);
        if first {
            self.generation += 1;
            open.generation = self.generation;
            open.segments.remove(0);
            for s in &mut open.segments {
                s.start -= k;
            }
            open.pending_anchor = anchor.map(|(p, f)| (p.saturating_sub(k), f));
            open.no_prev = false;
        } else {
            open.segments.pop();
            open.no_next = false;
        }
        open.sizes_version += 1;
    }

    fn pick_file(&mut self) {
        let file = rfd::FileDialog::new()
            .add_filter(
                "Chapters and images",
                &["cbz", "zip", "cbr", "rar", "cb7", "7z", "jpg", "jpeg", "png", "webp", "gif", "bmp", "avif", "jxl"],
            )
            .pick_file();
        if let Some(p) = file {
            self.open_path(p);
        }
    }

    fn pick_folder(&mut self) {
        if let Some(p) = rfd::FileDialog::new().pick_folder() {
            self.open_path(p);
        }
    }

    /// Drops every texture (used when texture options change).
    fn drop_all_textures(&mut self) {
        if let Some(open) = &mut self.open {
            for p in &mut open.pages {
                p.drop_gpu();
            }
        }
        self.parked = None;
        self.gpu_bytes = 0;
    }

    fn texture_options(&self) -> TextureOptions {
        if self.settings.linear_filter {
            TextureOptions::LINEAR
        } else {
            TextureOptions::NEAREST
        }
    }

    // ---------------------------------------------------------------- input

    fn handle_input(&mut self, ctx: &egui::Context, view_h: f64) {
        let (events, dropped) = ctx.input(|i| {
            (
                i.events.clone(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
            )
        });
        if let Some(p) = dropped.into_iter().next() {
            self.open_path(p);
        }
        let keyboard_free = !ctx.egui_wants_keyboard_input();
        let pointer_on_reader = ctx
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| ctx.layer_id_at(p))
            .is_none_or(|l| l.order == Order::Background);
        let step = view_h * self.settings.step_percent as f64 / 100.0;

        for event in events {
            match event {
                Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } if keyboard_free => {
                    self.on_key(ctx, key, repeat, modifiers, step, view_h);
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } if pointer_on_reader => {
                    if modifiers.command {
                        let notches = match unit {
                            MouseWheelUnit::Point => delta.y / 50.0,
                            _ => delta.y,
                        };
                        self.zoom(ctx, 1.1f32.powf(notches));
                        continue;
                    }
                    trace(format_args!("wheel {unit:?} {:.3} pos {:.1} target {:.1}", delta.y, self.scroll.pos(), self.scroll.target()));
                    // A palm on a laptop's touchpad while an arrow key is
                    // held sends small scrolls, which fought the key (one
                    // back up looked like a bounce). Touchpads send pixels or
                    // fractions of a notch; a mouse wheel's whole notches
                    // still count.
                    if delta.y < 0.0 {
                        self.scroll_down_asked();
                    } else if delta.y > 0.0 {
                        self.scroll_up_asked();
                    }
                    // A purely sideways event (tilt wheel, horizontal swipe)
                    // doesn't scroll the strip, and mustn't count as a
                    // direction for the stray-reversal filter below.
                    if delta.y == 0.0 {
                        continue;
                    }
                    let touchpad = unit == MouseWheelUnit::Point || delta.y.fract() != 0.0;
                    if self.held.is_some() && touchpad {
                        trace(format_args!("ignored touchpad while a key is held"));
                        continue;
                    }
                    match unit {
                        MouseWheelUnit::Point => self.scroll.shift(-delta.y as f64),
                        MouseWheelUnit::Line => {
                            let d = -delta.y as f64 * self.settings.wheel_px as f64;
                            // Some laptop touchpads send a stray event on its
                            // own a moment after a flick has come to rest,
                            // which scrolled again (or briefly backwards).
                            // Touchpad events (fractional notches) come in
                            // bursts every few ms, so the first event after a
                            // pause is held back until a second one confirms
                            // a real gesture, and dropped if none comes. Mouse
                            // wheels send whole notches and are never held.
                            //
                            // Mid-flick, the same touchpads now and then send
                            // one event the opposite way (a +13 among -22s),
                            // which reversed the flick and pulled the page
                            // back. A reversal is held back the same way: a
                            // real change of direction is a stream of events,
                            // a stray one is followed by the original direction.
                            let now = Instant::now();
                            let paused = self
                                .last_wheel
                                .is_none_or(|(t, _)| now - t > Duration::from_millis(150));
                            let reversing = !paused
                                && self.last_wheel.is_some_and(|(_, last)| last.signum() != delta.y.signum());
                            self.last_wheel = Some((now, delta.y));
                            if delta.y.fract() != 0.0 {
                                if let Some((_, held)) = self.pending_wheel.take() {
                                    if held.signum() == d.signum() {
                                        self.scroll.step(held, false, view_h.max(held.abs() * 2.0));
                                    } else {
                                        trace(format_args!("dropped stray reverse event {held:.1}"));
                                    }
                                } else if paused || reversing {
                                    self.pending_wheel = Some((now, d));
                                    ctx.request_repaint_after(WHEEL_CONFIRM);
                                    continue;
                                }
                            }
                            self.scroll.step(d, false, view_h.max(d.abs() * 2.0));
                        }
                        MouseWheelUnit::Page => {
                            let d = -delta.y as f64 * view_h;
                            self.scroll.step(d, false, d.abs());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Drops a held-back touchpad event that no gesture followed.
    fn expire_pending_wheel(&mut self) {
        if let Some((t, d)) = self.pending_wheel
            && t.elapsed() >= WHEEL_CONFIRM
        {
            trace(format_args!("dropped lone touchpad event {d:.1}"));
            self.pending_wheel = None;
        }
    }

    fn on_key(
        &mut self,
        ctx: &egui::Context,
        key: Key,
        repeat: bool,
        m: Modifiers,
        step: f64,
        view_h: f64,
    ) {
        if key == Key::Escape {
            if self.end_countdown.take().is_some() {
                // Stays in the chapter.
            } else if self.reader_panel.take().is_some() {
                self.save_settings();
            } else if self.show_settings || self.show_help {
                self.show_settings = false;
                self.show_help = false;
                self.save_settings();
            } else if ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            } else if self.library.is_some() {
                self.close_reader();
            }
            return;
        }
        let Some(cmd) = self.settings.keys.command(key, m, &Command::ALL) else { return };
        self.run_command(ctx, cmd, key, repeat, step, view_h);
    }

    /// Runs a reader command, from a key (`key`, `repeat`) or the page's
    /// right-click menu.
    fn run_command(&mut self, ctx: &egui::Context, cmd: Command, key: Key, repeat: bool, step: f64, view_h: f64) {
        trace(format_args!("key {cmd:?}{} pos {:.1} target {:.1}", if repeat { " (repeat)" } else { "" }, self.scroll.pos(), self.scroll.target()));
        match cmd {
            Command::StepDown | Command::ScreenDown => self.scroll_down_asked(),
            Command::StepUp | Command::ScreenUp => self.scroll_up_asked(),
            _ => {}
        }
        match cmd {
            Command::StepDown | Command::StepUp => {
                // Key auto-repeat is ignored: a held key is turned into smooth
                // continuous scrolling by the frame loop (see `hold_scroll`).
                if !repeat {
                    let dir = if cmd == Command::StepDown { 1.0 } else { -1.0 };
                    self.scroll.release();
                    self.scroll.step(dir * step, false, step);
                    self.held = (self.settings.hold == HoldPolicy::RepeatSteps).then_some((dir, key));
                }
            }
            Command::ScreenDown => self.scroll.step(view_h, repeat, view_h),
            Command::ScreenUp => self.scroll.step(-view_h, repeat, view_h),
            Command::ChapterStart | Command::ChapterEnd => {
                // Start or end of the chapter being read, not the whole strip.
                if let Some(open) = &self.open
                    && let Some(layout) = &open.layout
                    && let Some(anchor) = self.strip_anchor()
                {
                    let seg = &open.segments[open.local(anchor).0];
                    let ppp = open.layout_ppp as f64;
                    let y = if cmd == Command::ChapterStart {
                        layout.top(seg.start) as f64
                    } else {
                        let last = seg.start + seg.chapter.pages.len() - 1;
                        layout.bottom(last) as f64 - view_h * ppp
                    };
                    self.scroll.jump_to(y / ppp);
                }
            }
            Command::NextChapter if !repeat => self.open_sibling(true),
            Command::PrevChapter if !repeat => self.open_sibling(false),
            Command::Step1 | Command::Step2 | Command::Step3 | Command::Step4 if !repeat => {
                let i = [Command::Step1, Command::Step2, Command::Step3, Command::Step4]
                    .iter()
                    .position(|c| *c == cmd)
                    .unwrap();
                self.settings.step_percent = STEP_PRESETS[i];
                self.notify(format!("Arrow step {}%", STEP_PRESETS[i]));
            }
            Command::Fullscreen if !repeat => {
                let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!full));
            }
            Command::AutoScroll if !repeat => {
                self.auto_scroll = !self.auto_scroll;
                self.notify(if self.auto_scroll {
                    format!("Auto-scroll on ({:.0} px/s; [ and ] change the speed)", self.settings.auto_scroll_speed)
                } else {
                    "Auto-scroll off".to_owned()
                });
            }
            Command::AutoScrollFaster | Command::AutoScrollSlower => {
                let f = if cmd == Command::AutoScrollFaster { 1.25 } else { 0.8 };
                self.settings.auto_scroll_speed = (self.settings.auto_scroll_speed * f).clamp(10.0, 3000.0).round();
                self.auto_scroll = true;
                self.notify(format!("Auto-scroll {:.0} px/s", self.settings.auto_scroll_speed));
            }
            Command::Back if !repeat && self.library.is_some() => self.close_reader(),
            Command::RetryPages if !repeat => {
                if let Some(open) = &mut self.open {
                    let mut n = 0;
                    for page in open.pages.iter_mut().filter(|p| p.error.is_some()) {
                        page.error = None;
                        page.failures = 0;
                        page.failed_at = None;
                        n += 1;
                    }
                    if n > 0 {
                        self.notify(format!("Retrying {n} page{}", if n == 1 { "" } else { "s" }));
                    }
                }
            }
            Command::OpenFile if !repeat => self.pick_file(),
            Command::OpenFolder if !repeat => self.pick_folder(),
            Command::ZoomIn => self.zoom(ctx, 1.1),
            Command::ZoomOut => self.zoom(ctx, 1.0 / 1.1),
            Command::ZoomReset => self.reset_zoom(),
            Command::Keys if !repeat => self.show_help = !self.show_help,
            Command::Settings if !repeat => self.show_settings = !self.show_settings,
            Command::Stats if !repeat => self.settings.show_stats = !self.settings.show_stats,
            _ => {}
        }
    }

    /// Right-click on the page: the reader's commands for mouse users, with
    /// their keys as a reminder.
    fn reader_menu(&mut self, ui: &mut Ui, ctx: &egui::Context, rect: Rect, view_h: f64) {
        let resp = ui.interact(rect, ui.scope_id().with("reader_page"), egui::Sense::click());
        let mut chosen = None;
        resp.context_menu(|ui| {
            self.zoom_controls(ui);
            ui.separator();
            for cmd in [
                Command::ChapterStart,
                Command::ChapterEnd,
                Command::PrevChapter,
                Command::NextChapter,
                Command::AutoScroll,
                Command::Fullscreen,
                Command::Back,
            ] {
                let keys = self.settings.keys.bindings(cmd);
                let hint = keys.first().map(|b| b.to_string()).unwrap_or_default();
                let label = match cmd {
                    Command::Back => "Back to the series",
                    Command::AutoScroll if self.auto_scroll => "Stop auto-scroll",
                    Command::AutoScroll => "Auto-scroll",
                    c => c.label(),
                };
                if ui.add(egui::Button::new(label).shortcut_text(hint)).clicked() {
                    chosen = Some(cmd);
                    ui.close();
                }
            }
            let web_url = self.current().and_then(|(seg, _)| {
                seg.row.as_ref().and_then(|r| crate::sources::web_url(&r.path.to_string_lossy()))
                    .or_else(|| crate::sources::web_url(&seg.chapter.path.to_string_lossy()))
            });
            if let Some(url) = web_url {
                ui.separator();
                if ui.button("View on Browser").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                    ui.close();
                }
            }
        });
        if let Some(cmd) = chosen {
            let step = view_h * self.settings.step_percent as f64 / 100.0;
            self.run_command(ctx, cmd, Key::Escape, false, step, view_h);
        }
    }

    /// Hides the mouse pointer over the page after it has been still for a
    /// few seconds; any movement or click brings it back.
    fn hide_idle_pointer(&mut self, ctx: &egui::Context) {
        let (pos, active) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_down() || i.pointer.any_pressed()));
        if pos != self.pointer_seen.0 || active {
            self.pointer_seen = (pos, Instant::now());
        }
        let on_page = pos
            .and_then(|p| ctx.layer_id_at(p))
            .is_none_or(|l| l.order == Order::Background);
        let still = self.pointer_seen.1.elapsed();
        if !on_page || self.show_help || self.show_settings {
            return;
        }
        if still >= IDLE_HIDE {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        } else {
            ctx.request_repaint_after(IDLE_HIDE - still);
        }
    }

    /// Smooth continuous scrolling while a step key is held down.
    fn hold_scroll(&mut self, ctx: &egui::Context, view_h: f64, dt: f64) {
        let Some((dir, key)) = self.held else { return };
        let down = ctx.input(|i| i.key_down(key));
        if !down || ctx.egui_wants_keyboard_input() {
            self.held = None;
            self.scroll.release();
            return;
        }
        // The same average speed that repeated steps gave, capped by the
        // held-key speed setting.
        let step = view_h * self.settings.step_percent as f64 / 100.0;
        let mut speed = self.scroll.speed_for_lead(step).unwrap_or(step * 30.0);
        if self.settings.hold_speed > 0.0 {
            speed = speed.min(self.settings.hold_speed as f64 * view_h);
        }

        // When scrolling continuously, pause when reaching pages that are still loading
        // so holding Down Arrow does not fly through unprobed placeholder pages to the end.
        let mut limit = None;
        if dir > 0.0 && let Some(open) = &self.open && let Some(layout) = &open.layout {
            let ppp = open.layout_ppp as f64;
            let scroll_px = (self.scroll.pos() * ppp).round() as i64;
            let first_visible = layout.page_at(scroll_px);
            let loading = (first_visible..open.pages.len()).find(|&p| {
                let page = &open.pages[p];
                !page.divider
                    && page.cpu.is_none()
                    && !page.gpu_complete()
                    && (page.error.is_none() || page.retry_in().is_some())
            });
            if let Some(p) = loading {
                let stop_px = layout.top(p);
                let stop_pos = stop_px as f64 / ppp;
                limit = Some(stop_pos);
                if self.scroll.pos() >= stop_pos {
                    self.scroll.cap_target(stop_pos);
                    speed = 0.0;
                } else {
                    let dist = (stop_pos - self.scroll.pos()).max(0.0);
                    speed = speed.min(dist / dt.max(0.001));
                }
            }
        } else if dir < 0.0 && let Some(open) = &self.open && let Some(layout) = &open.layout {
            let ppp = open.layout_ppp as f64;
            let scroll_px = (self.scroll.pos() * ppp).round() as i64;
            let view_h_px = (view_h * ppp).round() as i64;
            let last_visible = layout.page_at(scroll_px + view_h_px - 1);
            let loading = (0..=last_visible).rev().find(|&p| {
                let page = &open.pages[p];
                !page.divider
                    && page.cpu.is_none()
                    && !page.gpu_complete()
                    && (page.error.is_none() || page.retry_in().is_some())
            });
            if let Some(p) = loading {
                let stop_px = layout.bottom(p) - view_h_px;
                let stop_pos = (stop_px as f64 / ppp).max(0.0);
                limit = Some(stop_pos);
                if self.scroll.pos() <= stop_pos {
                    self.scroll.floor_target(stop_pos);
                    speed = 0.0;
                } else {
                    let dist = (self.scroll.pos() - stop_pos).max(0.0);
                    speed = speed.min(dist / dt.max(0.001));
                }
            }
        }
        self.scroll.limit_hold(limit);

        self.scroll.hold(dir, speed, dt);
        if dir > 0.0 {
            self.scroll_down_asked();
        } else if dir < 0.0 {
            self.scroll_up_asked();
        }
    }

    fn library_frame(&mut self, ui: &mut Ui, ctx: &egui::Context, ppp: f32) {
        if self.view == View::Reader {
            self.view = View::Library;
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(p) = dropped {
            self.open_path(p);
            return;
        }
        if !ctx.egui_wants_keyboard_input() {
            let keys: Vec<(Key, Modifiers)> = ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        Event::Key { key, pressed: true, repeat: false, modifiers, .. } => Some((*key, *modifiers)),
                        _ => None,
                    })
                    .collect()
            });
            for (key, m) in keys {
                let cmd = if key == Key::Escape {
                    None
                } else {
                    self.settings.keys.command(key, m, &Command::ALL)
                };
                match (key, cmd) {
                    (_, Some(Command::OpenFolder)) => self.pick_folder(),
                    (_, Some(Command::OpenFile)) => self.pick_file(),
                    (_, Some(Command::Keys)) => self.show_help = !self.show_help,
                    (_, Some(Command::Settings)) => self.show_settings = !self.show_settings,
                    (_, Some(Command::Stats)) => self.settings.show_stats = !self.settings.show_stats,
                    (_, Some(Command::Fullscreen)) => {
                        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!full));
                    }
                    (Key::Escape, _) if self.show_settings || self.show_help => {
                        self.show_settings = false;
                        self.show_help = false;
                        self.save_settings();
                    }
                    (Key::Escape, _) if self.library.as_mut().is_some_and(|l| l.cancel_selection()) => {}
                    (Key::Escape, _) | (_, Some(Command::Back)) => self.view = View::Library,
                    (_, Some(Command::Continue)) => {
                        if let Some(row) = self.library.as_ref().and_then(|l| l.recent_first()) {
                            self.open_row(row);
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some(lib) = &mut self.library else { return };
        let series = match self.view {
            View::Series(id) => Some(id),
            _ => None,
        };
        let actions = lib.modern_ui(ui, series);
        for action in actions {
            self.handle_action(ctx, action);
        }
        self.app_update_notice(ctx);
        self.draw_overlays(ctx, None, ppp, (0, 0));
        if self.last_title != "Vertika" {
            ctx.send_viewport_cmd(ViewportCommand::Title("Vertika".into()));
            self.last_title = "Vertika".into();
        }
    }

    /// Does what a library screen (or the command palette) asked.
    fn handle_action(&mut self, ctx: &egui::Context, action: library::Action) {
        match action {
            library::Action::OpenChapter(row) => self.open_row(row),
            library::Action::ShowSeries(id) => self.view = View::Series(id),
            library::Action::ShowLibrary => self.view = View::Library,
            library::Action::AddFolder => {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    if let Some(lib) = &mut self.library {
                        lib.add_folder(&p);
                    }
                }
            }
            library::Action::ImportBackup => {
                let file = rfd::FileDialog::new()
                    .add_filter("Suwayomi / Mihon backup", &["tachibk", "proto", "gz"])
                    .pick_file();
                if let (Some(p), Some(lib)) = (file, &mut self.library) {
                    lib.import_backup(&p);
                }
            }
            library::Action::BackUpNow => {
                let dir = self.backup_dir();
                if let Some(lib) = &mut self.library {
                    lib.back_up(dir);
                }
            }
            library::Action::RestoreBackup => {
                let file = rfd::FileDialog::new()
                    .set_directory(self.backup_dir())
                    .add_filter("Vertika backup", &["db"])
                    .pick_file();
                if let (Some(p), Some(lib)) = (file, &mut self.library) {
                    lib.stage_restore(&p);
                }
            }
            library::Action::OpenBackups => {
                let dir = self.backup_dir();
                let _ = std::fs::create_dir_all(&dir);
                library::open_folder(&dir);
            }
            library::Action::OpenFile => self.pick_file(),
            library::Action::OpenFolder => self.pick_folder(),
            library::Action::Settings => self.show_settings = true,
            library::Action::ToggleAutoDownload => {
                self.settings.auto_download_new = !self.settings.auto_download_new;
                self.save_settings();
            }
            library::Action::ToggleDeleteAfterRead => {
                self.settings.delete_after_read = !self.settings.delete_after_read;
                self.save_settings();
            }
            library::Action::Keys => self.show_help = true,
            library::Action::Quit => {
                if let Some(tray) = &self.tray {
                    tray.state.quitting.store(true, Ordering::Relaxed);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// The zoom in effect: the series' own, else the default.
    fn current_zoom(&self) -> Zoom {
        self.series_zoom.map_or(
            Zoom {
                width_mode: self.settings.width_mode,
                width_percent: self.settings.width_percent,
                no_upscale: self.settings.no_upscale,
            },
            |(_, z)| z,
        )
    }

    /// The series at the top of the window.
    fn current_series(&self) -> Option<db::Id> {
        self.current().and_then(|(s, _)| s.row.as_ref()).map(|r| r.series_id)
    }

    fn load_series_zoom(&mut self) {
        let series = self.current_series();
        if self.zoom_looked_up == series {
            return;
        }
        self.zoom_looked_up = series;
        self.series_zoom = series.and_then(|id| {
            let lib = self.library.as_ref()?;
            let text = db::get_setting(&lib.conn, &format!("zoom:{id}")).ok().flatten()?;
            Some((id, ron::from_str(&text).ok()?))
        });
    }

    /// The page width on screen, as a percentage of the window's.
    fn shown_percent(&self, ctx: &egui::Context) -> Option<f32> {
        let layout = self.open.as_ref()?.layout.as_ref()?;
        let screen_px = ctx.content_rect().width() * ctx.pixels_per_point();
        Some((100.0 * layout.width as f32 / screen_px).clamp(10.0, 100.0))
    }

    /// Draws pages at `percent` of the window width, saved for the series
    /// being read.
    fn zoom_to(&mut self, percent: f32) {
        self.set_zoom(Some(Zoom {
            width_mode: WidthMode::Window,
            width_percent: percent.clamp(10.0, 100.0),
            no_upscale: false,
        }));
    }

    fn zoom(&mut self, ctx: &egui::Context, factor: f32) {
        // Continue from what is on screen, which may be narrower than the
        // zoom's percentage (original width, or never wider than it).
        let from = self.shown_percent(ctx).unwrap_or_else(|| self.current_zoom().width_percent);
        self.zoom_to(from * factor);
    }

    /// The zoom slider of the reader's menu: the page width, saved for the
    /// series being read, and a way back to the default.
    fn zoom_controls(&mut self, ui: &mut Ui) {
        let Some(mut percent) = self.shown_percent(ui.ctx()) else { return };
        let own = self.series_zoom.is_some();
        ui.horizontal(|ui| {
            ui.label("Zoom");
            let slider = egui::Slider::new(&mut percent, 10.0..=100.0).suffix("%").fixed_decimals(0);
            let hint = if self.current_series().is_some() {
                "Page width, saved for this series"
            } else {
                "Page width"
            };
            if ui.add(slider).on_hover_text(hint).changed() {
                self.zoom_to(percent);
            }
            if own && ui.button("Default").on_hover_text("Back to the default width (Settings)").clicked() {
                self.reset_zoom();
            }
        });
    }

    /// Ctrl+0: back to the default zoom (for this series, or the default
    /// itself to 100% when no series is open).
    fn reset_zoom(&mut self) {
        if self.current_series().is_some() {
            self.set_zoom(None);
        } else {
            self.settings.width_mode = WidthMode::Window;
            self.settings.width_percent = 100.0;
        }
    }

    /// Saves a zoom for the series being read (or changes the default
    /// when reading a file outside the library).
    fn set_zoom(&mut self, zoom: Option<Zoom>) {
        let Some(id) = self.current_series() else {
            // Not in the library: there is no series to remember it for.
            if let Some(z) = zoom {
                self.settings.width_mode = z.width_mode;
                self.settings.width_percent = z.width_percent;
                self.settings.no_upscale = z.no_upscale;
            }
            return;
        };
        self.series_zoom = zoom.map(|z| (id, z));
        if let Some(lib) = &self.library {
            let text = zoom.and_then(|z| ron::to_string(&z).ok()).unwrap_or_default();
            let _ = db::set_setting(&lib.conn, &format!("zoom:{id}"), &text);
        }
    }

    // -------------------------------------------------------- page residency

    fn receive_decoded(&mut self) {
        while let Some(done) = self.decoder.try_recv() {
            push_capped(&mut self.stats.decode_ms, done.millis, 64);
            let Some(open) = &mut self.open else { continue };
            let Some(seg) = open.segments.iter().find(|s| Arc::ptr_eq(&s.chapter, &done.chapter)) else {
                continue;
            };
            let page_idx = seg.start + done.local;
            let Some(page) = open.pages.get_mut(page_idx) else {
                continue;
            };
            trace(format_args!("decoded page {} in {} ms", page_idx, done.millis));
            match done.result {
                Ok(decoded) => {
                    let header = (page.width, page.height);
                    let actual = (decoded.width, decoded.height);
                    // A size that was only guessed (even one with the same
                    // aspect, which still has the wrong width for native
                    // zoom), or a page scaled to fit the GPU whose aspect
                    // changed: fix the layout to match the real page.
                    let ratio = |(w, h): (u32, u32)| h as f64 / w.max(1) as f64;
                    if (!page.known && header != actual) || (ratio(header) - ratio(actual)).abs() > 1e-3 {
                        trace(format_args!("page {page_idx} size {header:?} -> {actual:?}"));
                        (page.width, page.height) = actual;
                        open.sizes_version += 1;
                    }
                    page.known = true;
                    self.gpu_bytes -= page.drop_gpu();
                    page.decoded_h = decoded.height;
                    page.tiles = decoded
                        .tiles
                        .iter()
                        .map(|t| TileGeom {
                            y0: t.y0,
                            y1: t.y1,
                            tex_y0: t.tex_y0,
                            tex_h: t.tex_height(),
                            bytes: t.bytes(),
                        })
                        .collect();
                    if let Some(old) = page.cpu.replace(decoded) {
                        self.cpu_bytes -= old.bytes();
                    }
                    self.cpu_bytes += page.cpu.as_ref().unwrap().bytes();
                    page.error = None;
                    page.failures = 0;
                }
                Err(e) => {
                    page.error = Some(e);
                    page.failures += 1;
                    page.failed_at = Some(Instant::now());
                }
            }
        }
    }

    /// Pages to keep resident, most urgent first: visible pages, then the
    /// ones below (preload), then the ones above. Returns `(wanted, visible)`
    /// where `visible` is the count of non-divider visible pages at the front.
    fn wanted_pages(&self, layout: &Layout, top: i64, view_h_px: i64) -> (Vec<usize>, usize) {
        let n = layout.len();
        let first = layout.page_at(top);
        let last = layout.page_at(top + view_h_px - 1);
        let mut wanted: Vec<usize> = (first..=last).collect();
        if let Some(open) = &self.open {
            wanted.retain(|&p| !open.pages[p].divider);
        }
        let visible = wanted.len();
        let limit =
            top + view_h_px + (self.settings.preload_screens as f64 * view_h_px as f64) as i64;
        let min_ahead = self.settings.preload_ahead.min(2);
        for (k, p) in (last + 1..n).enumerate() {
            if k >= self.settings.preload_ahead || (k >= min_ahead && layout.top(p) > limit) {
                break;
            }
            wanted.push(p);
        }
        wanted.extend((first.saturating_sub(self.settings.keep_behind)..first).rev());
        if let Some(open) = &self.open {
            wanted.retain(|&p| !open.pages[p].divider);
        }
        (wanted, visible)
    }

    /// `wanted[..visible]` are the pages on screen right now.
    fn manage_residency(&mut self, ctx: &egui::Context, wanted: &[usize], visible: usize) -> bool {
        let options = self.texture_options();
        let frame_no = self.frame_no;
        let Some(open) = &mut self.open else {
            return false;
        };
        for &p in wanted {
            open.pages[p].last_used = frame_no;
        }

        // Upload decoded tiles, most urgent pages first. Preloaded pages
        // trickle in under a small per-frame byte budget so a texture upload
        // never costs a frame; tiles of pages already on screen may use a much
        // larger budget, because a placeholder there is worse than one slow
        // frame. At least one tile per frame so progress is guaranteed.
        let trickle = self.settings.upload_mb_per_frame * MB;
        let keep_cpu = self.settings.cpu_budget_mb > 0;
        let mut uploaded = 0usize;
        let mut more_uploads = false;
        'pages: for (i, &p) in wanted.iter().enumerate() {
            let budget = if i < visible {
                trickle.max(64 * MB)
            } else {
                trickle
            };
            let page = &mut open.pages[p];
            if page.cpu.is_none() {
                continue;
            }
            while page.gpu.len() < page.tiles.len() {
                let k = page.gpu.len();
                let tile_bytes = page.cpu.as_ref().unwrap().tiles[k].bytes();
                if uploaded > 0 && uploaded + tile_bytes > budget {
                    more_uploads = true;
                    break 'pages;
                }
                let img = {
                    let tile = &mut page.cpu.as_mut().unwrap().tiles[k];
                    if keep_cpu {
                        tile.image.clone()
                    } else {
                        tile.image.take()
                    }
                };
                let Some(img) = img else {
                    // Partial CPU copy after GPU eviction (only if cpu_budget_mb changed mid-upload): re-decode.
                    if let Some(old) = page.cpu.take() {
                        self.cpu_bytes = self.cpu_bytes.saturating_sub(old.bytes());
                    }
                    break;
                };
                let tex = ctx.load_texture(
                    format!("g{}p{p}t{k}", open.generation),
                    img,
                    options,
                );
                page.gpu.push(tex);
                uploaded += tile_bytes;
                self.gpu_bytes += tile_bytes;
                if !keep_cpu {
                    self.cpu_bytes = self.cpu_bytes.saturating_sub(tile_bytes);
                }
            }
            if !keep_cpu && page.gpu_complete() {
                if let Some(old) = page.cpu.take() {
                    self.cpu_bytes = self.cpu_bytes.saturating_sub(old.bytes());
                }
            }
        }
        if uploaded > 0 {
            trace(format_args!("uploaded {} kB", uploaded / 1024));
            self.stats
                .uploads_last_second
                .push_back((Instant::now(), uploaded));
        }

        // Decode what is neither on the GPU nor in the CPU cache.
        let to_decode: Vec<usize> = wanted
            .iter()
            .copied()
            .filter(|&p| {
                let page = &open.pages[p];
                page.cpu.is_none() && !page.gpu_complete() && page.retry_in().is_some_and(|t| t.is_zero())
            })
            .collect();
        // Wake up for the next retry of a failed download.
        if let Some(t) = wanted.iter().filter_map(|&p| open.pages[p].retry_in()).filter(|t| !t.is_zero()).min() {
            ctx.request_repaint_after(t);
        }
        self.decoder.set_wanted(&to_decode, self.max_texture_side);

        // GPU budget: drop parked textures first, then evict least recently
        // wanted pages (never wanted ones).
        let gpu_budget = self.settings.gpu_budget_mb * MB;
        if let Some(parked) = &self.parked
            && self.gpu_bytes + parked.gpu_bytes > gpu_budget
        {
            self.parked = None;
        }
        while self.gpu_bytes > gpu_budget {
            let victim = (0..open.pages.len())
                .filter(|p| !open.pages[*p].gpu.is_empty() && !wanted.contains(p))
                .min_by_key(|p| open.pages[*p].last_used);
            let Some(v) = victim else { break };
            self.gpu_bytes -= open.pages[v].drop_gpu();
        }

        // CPU budget: decoded copies are only needed until uploaded, or to
        // re-upload quickly. Keep copies that still have tiles to upload for
        // a wanted page.
        let cpu_budget = self.settings.cpu_budget_mb * MB;
        while self.cpu_bytes > cpu_budget {
            let victim = (0..open.pages.len())
                .filter(|p| {
                    let page = &open.pages[*p];
                    page.cpu.is_some() && (page.gpu_complete() || !wanted.contains(p))
                })
                .min_by_key(|p| open.pages[*p].last_used);
            let Some(v) = victim else { break };
            let cpu = open.pages[v].cpu.take().unwrap();
            self.cpu_bytes -= cpu.bytes();
        }
        more_uploads
    }

    // -------------------------------------------------------------- drawing

    fn draw_strip(
        &self,
        ui: &Ui,
        rect: Rect,
        ppp: f32,
        scroll_px: i64,
        origin: (i64, i64),
        view_h_px: i64,
    ) {
        let painter = ui.painter_at(rect);
        let [r, g, b] = self.settings.background;
        let bg = Color32::from_rgb(r, g, b);
        painter.rect_filled(rect, 0.0, bg);
        let Some(open) = &self.open else { return };
        let Some(layout) = &open.layout else { return };
        let to_pt = |px: i64| px as f32 / ppp;
        let (ox, oy) = origin;
        let x0 = to_pt(ox);
        let x1 = to_pt(ox + layout.width as i64);
        let placeholder = if bg.intensity() > 0.5 {
            bg.gamma_multiply(0.92)
        } else {
            Color32::from_gray(r.max(g).max(b).saturating_add(18))
        };
        let text_color = if bg.intensity() > 0.5 {
            Color32::from_gray(90)
        } else {
            Color32::from_gray(150)
        };

        let first = layout.page_at(scroll_px);
        let last = layout.page_at(scroll_px + view_h_px - 1);
        for p in first..=last {
            let page = &open.pages[p];
            let y = |row: i64| to_pt(row - scroll_px + oy);
            if page.divider {
                let k = open.segment_of(p);
                let r = Rect::from_x_y_ranges(x0..=x1, y(layout.top(p))..=y(layout.bottom(p)));
                let c = r.center();
                let gap = (r.height() * 0.12).clamp(12.0, 28.0);
                painter.text(
                    c - vec2(0.0, gap),
                    Align2::CENTER_CENTER,
                    format!("Finished: {}", open.segments[k - 1].title()),
                    FontId::proportional(16.0),
                    text_color,
                );
                painter.text(
                    c + vec2(0.0, gap),
                    Align2::CENTER_CENTER,
                    format!("Next: {}", open.segments[k].title()),
                    FontId::proportional(20.0),
                    text_color,
                );
                continue;
            }
            let local = p - open.segments[open.segment_of(p)].start;
            let mut missing: Vec<(i64, i64)> = Vec::new();
            if page.tiles.is_empty() {
                missing.push((layout.top(p), layout.bottom(p)));
            }
            for (k, t) in page.tiles.iter().enumerate() {
                let top = layout.row_in_page(p, t.y0, page.decoded_h);
                let bottom = layout.row_in_page(p, t.y1, page.decoded_h);
                if bottom <= scroll_px || top >= scroll_px + view_h_px {
                    continue;
                }
                let Some(tex) = page.gpu.get(k) else {
                    missing.push((top, bottom));
                    continue;
                };
                let uv = Rect::from_min_max(
                    pos2(0.0, (t.y0 - t.tex_y0) as f32 / t.tex_h as f32),
                    pos2(1.0, (t.y1 - t.tex_y0) as f32 / t.tex_h as f32),
                );
                // A plain mesh: unlike shapes, meshes get no anti-aliasing
                // feathering, so edges land exactly on device pixels.
                let mut mesh = Mesh::with_texture(tex.id());
                mesh.add_rect_with_uv(
                    Rect::from_x_y_ranges(x0..=x1, y(top)..=y(bottom)),
                    uv,
                    Color32::WHITE,
                );
                painter.add(Shape::mesh(mesh));
            }
            for (top, bottom) in missing {
                let r = Rect::from_x_y_ranges(x0..=x1, y(top)..=y(bottom));
                painter.rect_filled(r, 0.0, placeholder);
                let visible = r.intersect(rect);
                let label = match &page.error {
                    Some(e) if page.retry_in().is_some() => format!("Page {} failed to load, retrying:\n{e}", local + 1),
                    Some(e) => format!(
                        "Page {} could not be loaded:\n{e}\nPress {} to try again",
                        local + 1,
                        self.settings.keys.bindings(Command::RetryPages).first().map_or("R".to_owned(), |b| b.to_string())
                    ),
                    None => format!("Loading page {}", local + 1),
                };
                painter.text(
                    visible.center(),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(16.0),
                    text_color,
                );
            }
        }

        // Progress through the chapter at the top of the window.
        let seg = &open.segments[open.segment_of(layout.page_at(scroll_px))];
        let ch_top = layout.top(seg.start);
        let ch_h = layout.bottom(seg.start + seg.chapter.pages.len() - 1) - ch_top;
        if self.settings.show_progress && ch_h > view_h_px {
            let frac_top = ((scroll_px - ch_top) as f32 / ch_h as f32).clamp(0.0, 1.0);
            let frac_h = view_h_px as f32 / ch_h as f32;
            let bar = Rect::from_min_size(
                pos2(rect.right() - 3.0, rect.top() + frac_top * rect.height()),
                vec2(3.0, (frac_h * rect.height()).max(12.0)),
            );
            painter.rect_filled(bar, 1.5, Color32::from_white_alpha(40));
        }
    }

    fn draw_overlays(
        &mut self,
        ctx: &egui::Context,
        page_now: Option<(usize, usize)>,
        ppp: f32,
        view: (i64, i64),
    ) {
        if self.open.is_none() && self.library.is_none() {
            egui::Area::new(egui::Id::unique("empty"))
                .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.heading("Vertika");
                        ui.label("Drop a chapter folder, comic archive or image here.");
                        ui.label("O: open archive/image   Shift+O: open folder   F1: keys");
                        ui.add_space(8.0);
                        if ui.button("Open archive or image").clicked() {
                            self.pick_file();
                        }
                        if ui.button("Open folder").clicked() {
                            self.pick_folder();
                        }
                    });
                });
        }

        if self.show_help {
            self.show_help = false;
            self.show_settings = true;
            self.settings_section = settings_page::Section::Keyboard;
        }
        if self.show_settings {
            self.settings_page(ctx);
        }

        if self.settings.show_stats {
            let text = self.stats_text(page_now, ppp, view);
            egui::Area::new(egui::Id::unique("stats"))
                .anchor(Align2::LEFT_TOP, vec2(8.0, 8.0))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(egui::RichText::new(text).monospace().size(12.0));
                    });
                });
        }

        if let Some(lib) = &mut self.library {
            lib.update_log_window(ctx);
        }

        if let Some((msg, at)) = &self.message {
            let age = at.elapsed();
            if age > Duration::from_millis(2500) {
                self.message = None;
            } else {
                egui::Area::new(egui::Id::unique("toast"))
                    .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(msg.as_str()));
                    });
                ctx.request_repaint_after(Duration::from_millis(2500) - age);
            }
        }
    }

    fn stats_text(
        &mut self,
        page_now: Option<(usize, usize)>,
        ppp: f32,
        (view_w, view_h): (i64, i64),
    ) -> String {
        let mut iv: Vec<f32> = self.stats.intervals.iter().copied().collect();
        iv.sort_by(f32::total_cmp);
        let median = percentile(&iv, 0.5);
        let hitches = iv.iter().filter(|&&v| v > median * 1.5).count();
        let mut ui_ms: Vec<f32> = self.stats.ui_ms.iter().copied().collect();
        ui_ms.sort_by(f32::total_cmp);
        let dec: f32 =
            self.stats.decode_ms.iter().sum::<f32>() / self.stats.decode_ms.len().max(1) as f32;
        let now = Instant::now();
        self.stats.uploads_last_second.retain(|(t, _)| now.saturating_duration_since(*t) < Duration::from_secs(1));
        let up: usize = self.stats.uploads_last_second.iter().map(|(_, b)| b).sum();
        let (queued, decoding) = self.decoder.pending();
        let (resident, cached) = self.open.as_ref().map_or((0, 0), |o| {
            (
                o.pages.iter().filter(|p| p.gpu_complete()).count(),
                o.pages.iter().filter(|p| p.cpu.is_some()).count(),
            )
        });
        let page = page_now.map_or("-".into(), |(p, n)| format!("{}/{n}", p + 1));
        let width = self
            .open
            .as_ref()
            .and_then(|o| o.layout.as_ref())
            .map_or(0, |l| l.width);
        let mem = memory_stats::memory_stats().map_or((0.0, 0.0), |m| {
            (
                m.physical_mem as f32 / MB as f32,
                m.virtual_mem as f32 / MB as f32,
            )
        });
        format!(
            "frame interval while moving (last {n}):\n  median {median:.2} ms ({fps:.0} fps)  p95 {p95:.2}  p99 {p99:.2}  max {max:.2}\n  hitches (>1.5x median): {hitches}\n\
             ui cpu time: median {um:.2} ms  max {ux:.2} ms\n\
             decode: avg {dec:.1} ms  queued {queued}  in flight {decoding}\n\
             textures: {gpu:.1} MB of {gb} MB  ({resident} pages)  uploads {upm:.1} MB/s\n\
             decoded cache: {cpu:.1} MB of {cb} MB ({cached} pages)\n\
             page {page}  strip width {width}px  view {view_w}x{view_h}px  scale {ppp:.2}\n\
             scroll {pos:.1} -> {target:.1}\n\
             process memory: {rss:.0} MB working set, {private:.0} MB private\n\
             gpu: {adapter}  max texture {mts}\n\
             startup: {startup}",
            n = iv.len(),
            fps = if median > 0.0 { 1000.0 / median } else { 0.0 },
            p95 = percentile(&iv, 0.95),
            p99 = percentile(&iv, 0.99),
            max = iv.last().copied().unwrap_or(0.0),
            um = percentile(&ui_ms, 0.5),
            ux = ui_ms.last().copied().unwrap_or(0.0),
            gpu = self.gpu_bytes as f32 / MB as f32,
            gb = self.settings.gpu_budget_mb,
            upm = up as f32 / MB as f32,
            cpu = self.cpu_bytes as f32 / MB as f32,
            cb = self.settings.cpu_budget_mb,
            pos = self.scroll.pos(),
            target = self.scroll.target(),
            rss = mem.0,
            private = mem.1,
            adapter = self.adapter,
            startup = self.startup,
            mts = self.max_texture_side,
        )
    }
}

impl eframe::App for ReaderApp {
    /// Runs every pass, also while the window is minimized or hidden in the
    /// tray (when `ui` doesn't): lets parked pages go once their time is up,
    /// waking for it even when nothing else would.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(p) = &self.parked {
            let age = p.at.elapsed();
            if age > PARKED_FOR {
                self.parked = None;
            } else {
                ctx.request_repaint_after(PARKED_FOR - age + Duration::from_secs(1));
            }
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // The reader cleans up touchpad scrolling itself (`handle_input`).
        if self.view == View::Reader && self.open.is_some() {
            self.wheel_filter.reset();
        } else {
            self.wheel_filter.filter(ctx, &mut raw_input.events);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let started = Instant::now();
        let _watch = self.watch_frame(started);
        // Where a slow frame's time went (written to the scroll trace).
        let mut marks: Vec<(&'static str, Instant)> = Vec::with_capacity(12);
        let ctx = ui.ctx().clone();
        self.frame_no += 1;
        if self.frame_no == 1 {
            self.startup += &format!(
                ", first frame {:.0} ms",
                self.started.elapsed().as_secs_f32() * 1000.0
            );
        }
        let handed = self.handoff.lock().unwrap().take();
        if let Some(path) = handed {
            self.open_path(path);
        }
        let ppp = ctx.pixels_per_point();
        let rect = ui.max_rect();
        self.apply_layout(&ctx);
        self.poll_app_update(&ctx);
        self.palette_key(&ctx);
        self.palette_ui(&ctx);

        chrome::resize_edges(&ctx);
        if !self.fixed_taskbar {
            crate::display::fix_taskbar_minimize(self.hwnd);
            self.fixed_taskbar = true;
        }
        let to_tray = self.tray.as_ref().is_some_and(|tray| {
            tray.sync_close_to_tray(&mut self.settings.close_to_tray);
            // Closing (the X, Alt+F4) goes to the tray unless Quit was chosen.
            ctx.input(|i| i.viewport().close_requested())
                && self.settings.close_to_tray
                && !tray.state.quitting.load(Ordering::Relaxed)
        });
        if to_tray {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.save_progress();
            self.save_settings();
            if let Some(tray) = &self.tray {
                tray.hide_window();
            }
        }

        let is_minimized = crate::display::is_iconic(self.hwnd)
            || ctx.input(|i| i.viewport().minimized == Some(true));

        if is_minimized {
            self.was_minimized = true;
            self.last_frame = None;
            return;
        }

        if self.was_minimized {
            self.was_minimized = false;
            self.last_frame = None;
            self.pacer.reset();
            crate::display::nudge(self.hwnd);
            ctx.request_repaint();
        }

        let is_maximized = ctx.input(|i| i.viewport().maximized == Some(true));
        if self.last_maximized.is_some() && self.last_maximized != Some(is_maximized) {
            self.last_maximized = Some(is_maximized);
            self.last_frame = None;
            self.pacer.reset();
            ctx.request_repaint();
        } else {
            self.last_maximized = Some(is_maximized);
        }

        if let Some(lib) = &mut self.library {
            let bg = &lib.background;
            bg.update_hours.store(self.settings.update_hours, Ordering::Relaxed);
            bg.auto_backup.store(self.settings.auto_backup, Ordering::Relaxed);
            bg.auto_download.store(self.settings.auto_download_new, Ordering::Relaxed);
            KEEP_RECENT.store(self.settings.diagnostics, Ordering::Relaxed);
            crate::open_log::ENABLED.store(self.settings.diagnostics, Ordering::Relaxed);
            lib.downloads.configure(self.settings.download_folder.clone(), self.settings.download_format, &ctx);
            let synced = self
                .synced_to_library
                .as_ref()
                .is_some_and(|(keys, folder)| *keys == self.settings.keys && *folder == self.settings.backup_folder);
            if !synced {
                *bg.backup_dir.lock().unwrap() =
                    self.settings.backup_folder.clone().unwrap_or_else(library::default_backup_dir);
                let key = |c| self.settings.keys.bindings(c).first().map(|b| b.to_string()).unwrap_or_default();
                lib.menu_keys = [key(Command::Settings), key(Command::Keys), key(Command::OpenFile), key(Command::Continue)];
                self.synced_to_library = Some((self.settings.keys.clone(), self.settings.backup_folder.clone()));
            }
            lib.show_titles = self.settings.show_cover_titles;
            lib.auto_download_new = self.settings.auto_download_new;
            lib.delete_after_read = self.settings.delete_after_read;
            lib.reading = self.view == View::Reader && self.open.is_some();
            lib.poll(&ctx);
            marks.push(("library", Instant::now()));

        }
        if let Some(cmd) = self.capturing {
            // The next key press becomes the command's key (Esc cancels); it
            // is taken out of the input so it doesn't also run anything.
            let pressed = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, m)) = pressed {
                let b = Binding::new(key, m);
                let confirm = self.key_conflict.filter(|(c, _, _)| *c == cmd && key == Key::Enter);
                if key == Key::Escape {
                    self.capturing = None;
                    self.key_conflict = None;
                } else if let Some((_, b, _)) = confirm {
                    self.settings.keys.add(cmd, b);
                    self.save_settings();
                    self.capturing = None;
                    self.key_conflict = None;
                } else {
                    // Asks before taking a key from another command.
                    let other = Command::ALL.into_iter().find(|o| *o != cmd && self.settings.keys.bindings(*o).contains(&b));
                    match other {
                        Some(o) => self.key_conflict = Some((cmd, b, o)),
                        _ => {
                            self.settings.keys.add(cmd, b);
                            self.save_settings();
                            self.capturing = None;
                            self.key_conflict = None;
                        }
                    }
                }
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { .. })));
            }
        }
        self.receive_pending_open();
        self.cancel_opening_key(&ctx);
        self.opening_cover(&ctx);
        if self.view == View::Reader && self.open.is_none() && self.pending_open.is_some() {
            // Starting up into a chapter that is still opening. Esc or
            // Backspace gives up on it, for the library.
            let back = ctx.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Backspace));
            if back && self.library.is_some() {
                self.pending_open = None;
                self.opening_ended("given up");
                self.view = View::Library;
            } else {
                self.draw_overlays(&ctx, None, ppp, (0, 0));
                return;
            }
        }
        if self.library.is_some() && (self.view != View::Reader || self.open.is_none()) {
            self.library_frame(ui, &ctx, ppp);
            return;
        }

        // Device-pixel geometry of the reading area.
        let left_px = (rect.left() * ppp).round() as i64;
        let top_px = (rect.top() * ppp).round() as i64;
        let view_w_px = ((rect.width() * ppp).round() as i64).max(1);
        let view_h_px = ((rect.height() * ppp).round() as i64).max(1);
        let view_h = view_h_px as f64 / ppp as f64;

        marks.push(("start", Instant::now()));
        self.handle_input(&ctx, view_h);
        self.reader_menu(ui, &ctx, rect, view_h);
        marks.push(("input", Instant::now()));
        self.hide_idle_pointer(&ctx);
        self.expire_pending_wheel();
        marks.push(("pointer", Instant::now()));
        self.receive_decoded();
        marks.push(("uploads", Instant::now()));
        self.receive_neighbour();
        self.receive_sizes();
        marks.push(("receive", Instant::now()));

        // (Re)build the layout when width, scale or page sizes change,
        // keeping the reader's place.
        self.load_series_zoom();
        let zoom = self.current_zoom();
        let native = zoom.width_mode == WidthMode::Native;
        let top_page = self.strip_anchor().map_or(0, |(page, _)| page);
        if let Some(open) = &mut self.open {
            let width = if view_w_px >= 100 {
                let width = if native {
                    open.native_width(top_page) as i64
                } else {
                    let w = (view_w_px as f32 * zoom.width_percent / 100.0).round() as i64;
                    if zoom.no_upscale {
                        // Like a browser: one image pixel per logical pixel, so
                        // pages grow with the Windows display scale.
                        let native_w = open.native_width(top_page) as i64;
                        w.min((native_w as f32 * ppp).round() as i64)
                    } else {
                        w
                    }
                }
                .max(16) as u32;
                Some(width)
            } else if open.layout.is_none() || open.layout_sizes_version != open.sizes_version {
                // Keep `layout.len() == open.pages.len()` even if the window is
                // transiently narrower than 100 physical pixels.
                Some(open.layout.as_ref().map_or(view_w_px.max(16) as u32, |l| l.width))
            } else {
                None
            };
            if let Some(width) = width {
                let stale = open.layout.as_ref().is_none_or(|l| l.width != width)
                    || open.layout_ppp != ppp
                    || open.layout_sizes_version != open.sizes_version;
                if stale {
                    let anchor = match (&open.layout, open.pending_anchor.take()) {
                        (_, Some(a)) => a,
                        (Some(l), None) => l.anchor(self.scroll.pos() * open.layout_ppp as f64),
                        (None, None) => (0, 0.0),
                    };
                    let layout = Layout::new(open.pages.iter().map(|p| (p.width, p.height)), width);
                    let y = layout.resolve(anchor);
                    trace(format_args!("layout rebuild anchor {anchor:?} pos {:.1} -> {:.1}", self.scroll.pos(), y / ppp as f64));
                    let max = (layout.total() - view_h_px).max(0) as f64 / ppp as f64;
                    // Moves the view with any running animation intact, so a
                    // chapter added above while scrolling up doesn't stop it.
                    self.scroll.rebase(y / ppp as f64, max);
                    open.layout = Some(layout);
                    open.layout_ppp = ppp;
                    open.layout_sizes_version = open.sizes_version;
                }
            }
            if let Some(layout) = &open.layout {
                let total = layout.total();
                let max = (total - view_h_px).max(0) as f64 / ppp as f64;
                if max != self.scroll.max() {
                    trace(format_args!("max {:.1} -> {max:.1} pos {:.1}", self.scroll.max(), self.scroll.pos()));
                }
                self.scroll.set_max(max);
            }
        }

        // Advance the scroll animation by real elapsed time. Coming out of
        // idle there is no meaningful previous frame, so use one frame's time.
        let now = Instant::now();
        let real_dt = self.last_frame.map_or(0.0, |t| (now - t).as_secs_f64());
        let moving_before = self.was_moving;
        let (occluded, focused, monitor) = ctx.input(|i| {
            let v = i.viewport();
            (v.minimized == Some(true) || v.occluded == Some(true), v.focused, v.monitor_size)
        });
        if monitor != self.pacer_monitor {
            self.pacer.forget();
            self.pacer_monitor = monitor;
        } else if (occluded, focused) != self.pacer_state {
            self.pacer.reset();
        }
        if focused == Some(true) && self.pacer_state.1 != Some(true) {
            crate::display::nudge(self.hwnd);
        }
        self.pacer_state = (occluded, focused);
        let dt = if moving_before && self.settings.even_frames && !occluded {
            self.pacer.tick(real_dt.min(0.1))
        } else if moving_before {
            real_dt.min(0.1)
        } else {
            self.pacer.reset();
            // One refresh: egui's guess is a 60 Hz frame, four times too
            // long at 240 Hz, which made every press start with a jump.
            self.pacer.period().unwrap_or_else(|| ctx.input(|i| i.predicted_dt as f64).min(1.0 / 60.0))
        };
        if moving_before && real_dt > 0.0 {
            push_capped(&mut self.stats.intervals, (real_dt * 1000.0) as f32, 600);
        }
        if moving_before && !occluded {
            self.watch_frame_cap(focused == Some(true));
        }
        self.hold_scroll(&ctx, view_h, dt);
        let auto = self.auto_scroll && self.open.is_some() && self.held.is_none();
        if auto {
            if self.scroll.pos() >= self.scroll.max() && self.open.as_ref().is_some_and(|o| o.no_next) {
                self.auto_scroll = false;
                self.notify("End of the last chapter: auto-scroll off");
            } else {
                self.scroll.shift(self.settings.auto_scroll_speed as f64 * dt);
                ctx.request_repaint();
            }
        }
        let pos_before = self.scroll.pos();
        let animating = self.scroll.update(dt, 0.25 / ppp as f64);
        if self.scroll.pos() != pos_before {
            trace(format_args!(
                "frame dt {:.4} (measured {:.4}, refresh {:.4}) pos {:.1} target {:.1}",
                dt,
                real_dt,
                self.pacer.period().unwrap_or(0.0),
                self.scroll.pos(),
                self.scroll.target()
            ));
        }
        self.last_frame = Some(now);

        // Snap the drawn offset to whole device pixels.
        let scroll_px = (self.scroll.pos() * ppp as f64).round() as i64;
        let mut page_now = None;
        let mut chapter_title = None;
        let mut more_uploads = false;
        let mut origin = (left_px, top_px);
        if let Some(open) = &self.open {
            let Some(layout) = &open.layout else { return };
            origin.0 = left_px + (view_w_px - layout.width as i64).div_euclid(2).max(0);
            let (wanted, visible) = self.wanted_pages(layout, scroll_px, view_h_px);
            let (k, (local, _)) = open.local((layout.page_at(scroll_px + view_h_px / 2), 0.0));
            page_now = Some((local, open.segments[k].chapter.pages.len()));
            chapter_title = Some(open.segments[k].title().to_owned());
            marks.push(("layout", Instant::now()));
            more_uploads = self.manage_residency(&ctx, &wanted, visible);
            self.opening_progress(&wanted, visible);
            marks.push(("pages", Instant::now()));
        }

        // Save the reading position once the strip has been still for a
        // moment, mark chapters read when their end is on screen, and bring
        // in the next or previous chapter when the view nears an end.
        let mut save_now = false;
        let mut save_pending = false;
        let mut finished = Vec::new();
        let mut at_start = None;
        let mut want_neighbour = None;
        if let Some(open) = &self.open
            && let Some(layout) = &open.layout
        {
            let anchor = layout.anchor(scroll_px as f64);
            if self.progress_seen != Some(anchor) {
                self.progress_seen = Some(anchor);
                self.progress_changed = now;
            }
            let (k, local) = open.local(anchor);
            if let Some(row) = &open.segments[k].row
                && self.progress_saved != Some((row.id, local))
            {
                if !animating && now - self.progress_changed > Duration::from_millis(500) {
                    save_now = true;
                } else {
                    save_pending = true;
                }
            }
            // The chapter being read (at the top of the window) is finished
            // once its end is on screen.
            let seg = &open.segments[k];
            if local.0 == 0 && !seg.reached_start {
                at_start = Some(k);
            }
            let last = seg.start + seg.chapter.pages.len() - 1;
            if !seg.read
                && (seg.reached_start || local.0 == 0)
                && scroll_px + view_h_px >= layout.bottom(last) - 2
            {
                finished.push(k);
            }
            let still_opening = self.opening.as_ref().is_some_and(opening::Opening::blocks_neighbour);
            want_neighbour = open.next_neighbour_request(scroll_px, view_h_px, layout.total(), still_opening);
        }
        if save_now {
            self.save_progress();
        }
        if save_pending {
            ctx.request_repaint_after(Duration::from_millis(600));
        }
        if let Some(open) = &mut self.open {
            if let Some(k) = at_start {
                open.segments[k].reached_start = true;
            }
            for i in finished {
                let seg = &mut open.segments[i];
                seg.read = true;
                if let (Some(row), Some(lib)) = (&seg.row, &self.library) {
                    let _ = db::set_read(&lib.conn, &[row.id], true);
                    let path = row.path.to_string_lossy().into_owned();
                    if self.settings.delete_after_read
                        && Chapter::is_remote_path(&row.path)
                        && lib.downloads.status(&path) != crate::downloads::Status::None
                    {
                        self.read_downloads.push(path);
                    }
                }
            }
        }
        if let Some(next) = want_neighbour {
            self.request_neighbour(&ctx, next);
        }

        marks.push(("save/read", Instant::now()));
        self.draw_strip(ui, rect, ppp, scroll_px, origin, view_h_px);
        marks.push(("draw", Instant::now()));
        self.reader_hud(&ctx, rect, ppp);
        self.end_splash(&ctx);
        marks.push(("controls", Instant::now()));
        if self.open.is_none() {
            // The countdown went back to the series.
            self.was_moving = false;
            ctx.request_repaint();
            return;
        }
        self.draw_overlays(&ctx, page_now, ppp, (view_w_px, view_h_px));

        let title = match (&self.open, page_now) {
            (Some(_), Some((p, n))) => format!(
                "{} – {}/{n} – Vertika",
                chapter_title.unwrap_or_default(),
                p + 1
            ),
            _ => "Vertika".to_owned(),
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }

        self.was_moving = animating || auto;
        if animating || more_uploads {
            ctx.request_repaint();
        }
        if animating {
            let ms = started.elapsed().as_secs_f32() * 1000.0;
            trace(format_args!("work {ms:.2} ms"));
            if ms > 4.0 {
                marks.push(("overlays", Instant::now()));
                let mut from = started;
                let parts: Vec<String> = marks
                    .iter()
                    .map(|(name, at)| {
                        let part = format!("{name} {:.2}", (*at - from).as_secs_f32() * 1000.0);
                        from = *at;
                        part
                    })
                    .collect();
                trace(format_args!("slow frame: {}", parts.join(", ")));
            }
            push_capped(&mut self.stats.ui_ms, ms, 600);
        }
    }

    fn on_exit(&mut self) {
        crate::tray::mark_exiting();
        crate::updates::install_staged_on_quit();
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // eframe saves before `on_exit` when quitting: once Quit was chosen,
        // this is the shutdown, and the tray's quit backstop must not cut it
        // short. (Earlier periodic saves happen before any Quit, so they
        // leave the backstop armed.)
        if self.tray.as_ref().is_some_and(|t| t.state.quitting.load(Ordering::Relaxed)) {
            crate::tray::mark_exiting();
        }
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
        self.save_settings();
        self.save_progress();
        self.delete_read_downloads();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let [r, g, b] = self.settings.background;
        Color32::from_rgb(r, g, b).to_normalized_gamma_f32()
    }
}

/// Learns the sizes of an online chapter's unprobed pages in the
/// background, nearest to `from` first. Stops once the chapter is closed.
fn probe_sizes(ctx: &egui::Context, tx: Sender<SizeProbe>, chapter: &Arc<Chapter>, from: usize) {
    let mut todo: Vec<usize> = (0..chapter.pages.len()).filter(|&i| !chapter.pages[i].known).collect();
    if todo.is_empty() {
        return;
    }
    todo.sort_by_key(|&i| i.abs_diff(from));
    let threads = SIZE_PROBES.min(todo.len());
    let todo = Arc::new(std::sync::Mutex::new(todo.into_iter()));
    let weak = Arc::downgrade(chapter);
    for _ in 0..threads {
        let (todo, weak, tx, ctx) = (todo.clone(), weak.clone(), tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            loop {
                let Some(page) = todo.lock().unwrap().next() else { break };
                let Some(chapter) = weak.upgrade() else { break };
                if let Some(size) = chapter.probe_size(page) {
                    drop(chapter);
                    if tx.send(SizeProbe { chapter: weak.clone(), page, size }).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
        });
    }
}

/// The scroll timing record, while one is being made (Settings › Advanced,
/// or the VERTIKA_TRACE environment variable naming the file).
static TRACE: std::sync::Mutex<Option<(Instant, std::fs::File)>> = std::sync::Mutex::new(None);

/// The last `TRACE_KEEP` of the trace, always kept, so a stutter can be
/// saved after it happened (`save_recent_trace`).
static RECENT: std::sync::Mutex<std::collections::VecDeque<(Instant, String)>> = std::sync::Mutex::new(std::collections::VecDeque::new());
const TRACE_KEEP: Duration = Duration::from_secs(20);

/// Whether the last `TRACE_KEEP` of timing is kept (Settings › Advanced ›
/// Diagnostic logs; off by default).
static KEEP_RECENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn trace(msg: std::fmt::Arguments) {
    use std::io::Write;
    if !KEEP_RECENT.load(Ordering::Relaxed) && !tracing() {
        return;
    }
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = Instant::now();
    let line = format!("{:9.3} {msg}", (now - *START.get_or_init(|| now)).as_secs_f64());
    if let Ok(mut t) = TRACE.lock()
        && let Some((_, f)) = t.as_mut()
    {
        let _ = writeln!(f, "{line}");
    }
    if let Ok(mut recent) = RECENT.lock() {
        while recent.front().is_some_and(|(t, _)| now - *t > TRACE_KEEP) || recent.len() >= 50_000 {
            recent.pop_front();
        }
        recent.push_back((now, line));
    }
}

/// Where a scroll timing record started from the settings goes.
fn trace_file() -> PathBuf {
    library::data_dir().join("scroll-trace.txt")
}

fn tracing() -> bool {
    TRACE.lock().is_ok_and(|t| t.is_some())
}

/// Starts recording scroll timing to `path` (replacing what it had), or
/// stops with `None`.
fn set_trace(path: Option<&std::path::Path>) -> std::io::Result<()> {
    let file = path.map(std::fs::File::create).transpose()?;
    *TRACE.lock().unwrap() = file.map(|f| (Instant::now(), f));
    Ok(())
}

/// The native window handle (Windows' HWND), for the tray; 0 elsewhere.
fn window_handle(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_bmp(w: u32, h: u32) -> Vec<u8> {
        let row_bytes = (w * 3).div_ceil(4) * 4;
        let img_bytes = row_bytes * h;
        let file_bytes = 54 + img_bytes;
        let mut out = Vec::with_capacity(file_bytes as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&file_bytes.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(w as i32).to_le_bytes());
        out.extend_from_slice(&(h as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&[0u8; 24]);
        out.resize(file_bytes as usize, 0);
        out
    }

    fn temp_chapter(tag: &str, count: usize) -> (PathBuf, Arc<Chapter>) {
        let dir = std::env::temp_dir().join(format!("vertika-app-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = tiny_bmp(10, 15);
        for i in 0..count {
            std::fs::write(dir.join(format!("{i:03}.bmp")), &bytes).unwrap();
        }
        let (chapter, _) = Chapter::open(&dir).unwrap();
        (dir, Arc::new(chapter))
    }

    #[test]
    fn fresh_chapter_preloads_previous_when_at_start() {
        let (dir, ch) = temp_chapter("preload-prev", 3);
        let pages: Vec<PageState> = Open::page_states(&ch).collect();
        let mut open = Open::new(1, ch, None, 1, pages, (0, 0.0));

        assert!(!open.no_prev);
        assert!(!open.no_next);
        assert_eq!(open.next_neighbour_request(0, 1000, 10_000, true), None);
        assert_eq!(open.next_neighbour_request(0, 1000, 10_000, false), Some(false));
        assert_eq!(open.next_neighbour_request(5000, 1000, 10_000, false), None);

        open.prev_failed = true;
        assert_eq!(open.next_neighbour_request(0, 1000, 10_000, false), None);
        open.prev_failed = false;
        assert_eq!(open.next_neighbour_request(0, 1000, 10_000, false), Some(false));

        open.no_prev = true;
        assert_eq!(open.next_neighbour_request(0, 1000, 10_000, false), None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepend_chapter_inserts_divider_and_preserves_anchor() {
        let (dir72, ch72) = temp_chapter("prepend-72", 2);
        let (dir73, ch73) = temp_chapter("prepend-73", 2);
        let pages73: Vec<PageState> = Open::page_states(&ch73).collect();
        let mut open = Open::new(1, ch73, None, 1, pages73, (0, 0.0));

        open.prepend_chapter(ch72, None, true, Some((0, 0.0)));

        assert_eq!(open.pages.len(), 5);
        assert!(open.pages[2].divider);
        assert_eq!(open.segments.len(), 2);
        assert_eq!(open.segments[0].start, 0);
        assert_eq!(open.segments[1].start, 3);
        // Brought in above the chapter being read: not auto-read until its start is reached.
        assert!(!open.segments[0].reached_start);
        assert!(open.segments[1].reached_start);
        assert_eq!(open.pending_anchor, Some((3, 0.0)));
        assert_eq!(open.segment_of(2), 1);
        assert_eq!(open.local((2, 0.5)), (1, (0, 0.0)));
        assert_eq!(open.local((1, 0.5)), (0, (1, 0.5)));

        let _ = std::fs::remove_dir_all(dir72);
        let _ = std::fs::remove_dir_all(dir73);
    }
}
