//! Opening a chapter goes straight to the reader as soon as the chapter is
//! loaded. Only when that takes longer than `SHOW_AFTER` (a site that's slow
//! to answer, a big archive) does the window fade to a cover (series art,
//! titles, a spinner) meanwhile, which fades again once the page at the top
//! is drawn. The opening's step-by-step timing goes to the
//! chapter-open log either way.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, FontId, Rect, Sense, TextureHandle, pos2, vec2};

use super::ReaderApp;
use crate::db::{self, ChapterRow};
use crate::open_log::Recorder;
use crate::theme;

/// The cover shows only for a chapter that isn't loaded this long after it
/// was asked for; most open sooner and go straight to the reader.
const SHOW_AFTER: Duration = Duration::from_millis(150);
const FADE_IN: Duration = Duration::from_millis(100);
const FADE_OUT: Duration = Duration::from_millis(120);
/// The cover lifts this long after the chapter is in place even if its
/// first screen of pages isn't drawn yet (the reader shows its own
/// placeholders then).
const COVER_AT_MOST: Duration = Duration::from_millis(1000);
/// The longest an opening is recorded.
const LOG_AT_MOST: Duration = Duration::from_secs(30);
/// Hints appear under the spinner after this long.
const SLOW: Duration = Duration::from_secs(3);

pub(super) struct Opening {
    pub log: Arc<Recorder>,
    since: Instant,
    series: String,
    chapter: String,
    cover: Option<TextureHandle>,
    /// When the chapter was put in place.
    loaded: Option<Instant>,
    /// When the cover started showing (only for a slow opening).
    shown: Option<Instant>,
    /// When the cover started fading out.
    reveal: Option<Instant>,
    /// First-screen pages already noted as drawn.
    noted: Vec<usize>,
}

impl Opening {
    fn alpha(&self) -> f32 {
        let Some(shown) = self.shown else { return 0.0 };
        let fade_in = (shown.elapsed().as_secs_f32() / FADE_IN.as_secs_f32()).min(1.0);
        match self.reveal {
            None => fade_in,
            Some(t) => fade_in.min(1.0 - t.elapsed().as_secs_f32() / FADE_OUT.as_secs_f32()).max(0.0),
        }
    }

    fn lift(&mut self) {
        self.reveal.get_or_insert_with(Instant::now);
    }

    /// True until the first screen is drawn (or takes too long).
    pub(super) fn blocks_neighbour(&self) -> bool {
        self.log.live() && self.loaded.is_none_or(|t| t.elapsed() <= COVER_AT_MOST)
    }
}

/// Notes a slow window frame in the opening's log when dropped.
pub(super) struct FrameWatch {
    log: Arc<Recorder>,
    started: Instant,
}

impl Drop for FrameWatch {
    fn drop(&mut self) {
        if self.started.elapsed() > Duration::from_millis(20) {
            self.log.took(self.started, "slow window frame");
        }
    }
}

impl ReaderApp {
    /// Starts the cover and the log for opening `path`; the log to record
    /// the opening's own thread with.
    pub(super) fn start_opening(&mut self, path: &Path, row: Option<&ChapterRow>) -> Arc<Recorder> {
        if let Some(old) = self.opening.take() {
            old.log.finish("another chapter was asked for before this one showed");
        }
        let series = row
            .zip(self.library.as_ref())
            .and_then(|(r, l)| db::series(&l.conn, r.series_id).ok().flatten())
            .map(|s| s.title)
            .unwrap_or_default();
        let cover = row.zip(self.library.as_ref()).and_then(|(r, l)| l.loaded_cover(r.series_id));
        let chapter = row.map_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned(), |r| r.title.clone());
        let what = if series.is_empty() { chapter.clone() } else { format!("{series} › {chapter}") };
        let log = Recorder::start(format!("{what} [{}]", path.display()));
        let updating = self.library.as_ref().is_some_and(|l| l.background.updating.load(Ordering::Relaxed));
        let (in_flight, holding) = crate::net::background_load();
        log.note(format!(
            "asked to open (from the {}); library update {}; background requests: {in_flight} in flight, {holding} holding back; decode queue {:?}",
            if self.open.is_some() { "reader" } else { "library" },
            if updating { "running" } else { "not running" },
            self.decoder.pending(),
        ));
        self.opening = Some(Opening { log: log.clone(), since: Instant::now(), series, chapter, cover, loaded: None, shown: None, reveal: None, noted: Vec::new() });
        log
    }

    /// The chapter is in place.
    pub(super) fn opening_loaded(&mut self) {
        if let Some(o) = &mut self.opening {
            o.loaded = Some(Instant::now());
        }
    }

    /// The opening failed or was given up.
    pub(super) fn opening_ended(&mut self, outcome: &str) {
        if let Some(o) = &mut self.opening {
            o.log.finish(outcome);
            o.lift();
        }
    }

    /// After the frame's uploads: notes first-screen pages as they're drawn,
    /// and lifts the cover once the topmost is (the others show as they come).
    pub(super) fn opening_progress(&mut self, wanted: &[usize], visible: usize) {
        let (Some(o), Some(open)) = (&mut self.opening, &self.open) else { return };
        if o.loaded.is_none() || !o.log.live() || visible == 0 {
            return;
        }
        let mut all = true;
        for &p in &wanted[..visible.min(wanted.len())] {
            let Some(page) = open.pages.get(p) else { continue };
            if page.gpu_complete() {
                if !o.noted.contains(&p) {
                    o.noted.push(p);
                    o.log.note(format!("page {p} drawn ({} tiles on the graphics card)", page.gpu.len()));
                }
            } else if let Some(e) = &page.error {
                if !o.noted.contains(&p) {
                    o.noted.push(p);
                    o.log.note(format!("page {p} failed: {e}"));
                }
            } else {
                all = false;
            }
        }
        if wanted.first().is_some_and(|p| o.noted.contains(p)) {
            o.lift();
        }
        if all {
            o.log.finish(&format!("first screen drawn (pages {:?})", &wanted[..visible.min(wanted.len())]));
            o.lift();
        }
    }

    /// Times the frame for the log while an opening is recorded.
    pub(super) fn watch_frame(&self, started: Instant) -> Option<FrameWatch> {
        self.opening.as_ref().filter(|o| o.log.live()).map(|o| FrameWatch { log: o.log.clone(), started })
    }

    /// Esc gives up on a chapter that's still opening.
    pub(super) fn cancel_opening_key(&mut self, ctx: &egui::Context) {
        if self.pending_open.is_some()
            && self.opening.as_ref().is_some_and(|o| o.reveal.is_none())
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.pending_open = None;
            self.opening_ended("given up (Esc)");
        }
    }

    /// The cover, while it shows; time limits.
    pub(super) fn opening_cover(&mut self, ctx: &egui::Context) {
        let Some(o) = &mut self.opening else { return };
        if o.reveal.is_none() && o.loaded.is_some_and(|t| t.elapsed() > COVER_AT_MOST) {
            o.log.note("cover lifted before the first screen was drawn");
            o.lift();
        }
        if o.log.live() && o.log.elapsed() > LOG_AT_MOST {
            o.log.finish("first screen not drawn within 30 s");
            o.lift();
        }
        // Only a chapter that's still loading after a moment gets the cover.
        if o.shown.is_none() && o.loaded.is_none() && o.reveal.is_none() {
            let wait = SHOW_AFTER.saturating_sub(o.since.elapsed());
            if wait.is_zero() {
                o.log.note("still loading: showing the cover");
                o.shown = Some(Instant::now());
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        let alpha = o.alpha();
        if alpha <= 0.0 {
            // Never shown, or faded out: kept until the log is finished.
            if (o.reveal.is_some() || o.loaded.is_some()) && !o.log.live() {
                self.opening = None;
            }
            return;
        }
        let [r, g, b] = self.settings.background;
        let bg = Color32::from_rgb(r, g, b);
        // Text that reads on the reader's background, light or dark.
        let light = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32 > 140.0;
        let (strong, soft, faint) = if light {
            (Color32::from_gray(20), Color32::from_gray(60), Color32::from_gray(100))
        } else {
            (theme::TEXT, theme::TEXT2, theme::FAINT)
        };
        let rect = ctx.content_rect();
        let since = o.since.elapsed();
        let area = egui::Area::new(egui::Id::unique("opening cover"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .interactable(true)
            .show(ctx, |ui| {
                // Takes the clicks meant for the screen underneath.
                let _ = ui.allocate_rect(Rect::from_min_size(rect.min, rect.size()), Sense::click_and_drag());
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::ZERO, bg.gamma_multiply(alpha));
                let fade = |c: Color32| c.gamma_multiply(alpha);
                let art = vec2(150.0, 225.0);
                let mut y = rect.center().y - 150.0;
                if let Some(t) = &o.cover {
                    let r = Rect::from_center_size(pos2(rect.center().x, y + art.y / 2.0), art);
                    let [w, h] = t.size();
                    // Cropped to fill, like the library's covers.
                    let (tw, th) = (w as f32, h as f32);
                    let scale = (art.x / tw).max(art.y / th);
                    let (u, v) = (art.x / (tw * scale), art.y / (th * scale));
                    let uv = Rect::from_center_size(pos2(0.5, 0.5), vec2(u, v));
                    egui::Image::new((t.id(), art)).uv(uv).corner_radius(10).tint(fade(Color32::WHITE)).paint_at(ui, r);
                    y += art.y + 22.0;
                } else {
                    y += 90.0;
                }
                let text = |painter: &egui::Painter, y: f32, s: &str, size: f32, color: Color32| {
                    let galley = painter.layout(s.to_owned(), FontId::proportional(size), fade(color), rect.width() - 64.0);
                    let h = galley.size().y;
                    painter.galley(pos2(rect.center().x - galley.size().x / 2.0, y), galley, fade(color));
                    h
                };
                if !o.series.is_empty() {
                    y += text(painter, y, &o.series, 20.0, strong) + 4.0;
                }
                y += text(painter, y, &o.chapter, 15.0, soft) + 18.0;
                if o.reveal.is_none() {
                    let spin = Rect::from_center_size(pos2(rect.center().x, y + 12.0), vec2(24.0, 24.0));
                    egui::Spinner::new().color(fade(theme::ACCENT)).paint_at(ui, spin);
                    if since > SLOW {
                        let hint = if o.loaded.is_some() { "Getting the first pages" } else { "Still opening, the site is slow to answer. Esc to go back." };
                        text(painter, y + 36.0, hint, 13.0, faint);
                    }
                }
            });
        ctx.move_to_top(area.response.layer_id);
        ctx.request_repaint();
    }
}

impl ReaderApp {
    /// Opens open-log.txt in the text editor.
    pub(super) fn open_open_log(&mut self) {
        let file = crate::open_log::file();
        if file.exists() {
            crate::library::open_folder(&file);
        } else {
            self.notify("No chapter openings logged yet: open one, then look again");
        }
    }

    /// Opens the in-app library update log modal.
    pub(super) fn open_update_failures_log(&mut self) {
        if let Some(lib) = &mut self.library {
            lib.update_log_open = true;
        }
    }
}
