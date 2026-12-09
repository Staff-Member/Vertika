//! The modern reader's controls: bars that show while the mouse moves
//! (chapter picker, page, width, auto-scroll, bookmark, options, the
//! position in the chapter and the chapters either side), the auto-scroll
//! pill, retry buttons on pages that failed, and the side panel with the
//! reading options and the chapter list.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Order, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::{ReaderApp, ReaderPanel, STEP_PRESETS, WidthMode, Zoom};
use crate::chrome;
use crate::db;
use crate::downloads::Status;
use crate::keys::Command;
use crate::library;
use crate::scroll::HoldPolicy;
use crate::theme::{self, Icon, Kind};

/// How long the controls stay after the mouse stops.
const SHOW_FOR: Duration = super::IDLE_HIDE;
const TOP_H: f32 = 52.0;
const BOTTOM_H: f32 = 70.0;
const PANEL_W: f32 = 380.0;

impl ReaderApp {
    /// Draws the modern reader's controls over the page strip.
    pub(super) fn reader_hud(&mut self, ctx: &egui::Context, rect: Rect, ppp: f32) {
        let Some(open) = &self.open else { return };
        let Some(layout) = &open.layout else { return };
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let near_edge = pointer.is_some_and(|p| p.y < rect.top() + TOP_H + 16.0 || p.y > rect.bottom() - BOTTOM_H - 16.0);
        let recent = self.pointer_seen.1.elapsed() < SHOW_FOR && pointer.is_some_and(|p| rect.contains(p));
        let menus = egui::Popup::is_any_open(ctx);
        let show = recent || near_edge || menus || self.reader_panel.is_some();
        if recent {
            ctx.request_repaint_after(SHOW_FOR.saturating_sub(self.pointer_seen.1.elapsed()) + Duration::from_millis(30));
        }
        let t = ctx.animate_bool_with_time(egui::Id::unique("hud_shown"), show, 0.15);

        if t > 0.0 {
            // Where the reader is: the chapter at the top, page at the middle.
            let scroll_px = (self.scroll.pos() * ppp as f64).round() as i64;
            let view_h_px = (rect.height() * ppp) as i64;
            let (k, (page, _)) = open.local((layout.page_at(scroll_px + view_h_px / 2), 0.0));
            let seg = &open.segments[k];
            let open_id = open.id;
            let seg_path = seg.chapter.path.clone();
            let pages = seg.chapter.pages.len();
            let title = seg.title().to_owned();
            let bookmarked = seg.row.as_ref().map(|r| r.bookmarked);
            let row_id = seg.row.as_ref().map(|r| r.id);
            let ch_top = layout.top(seg.start);
            let ch_bottom = layout.bottom(seg.start + pages - 1);
            let frac = ((scroll_px - ch_top) as f32 / (ch_bottom - ch_top - view_h_px).max(1) as f32).clamp(0.0, 1.0);
            // Where each page starts along the chapter bar (pages differ in
            // height, so the sections do too).
            let marks: Vec<f32> = (0..pages)
                .map(|i| ((layout.top(seg.start + i) - ch_top) as f32 / (ch_bottom - ch_top - view_h_px).max(1) as f32).clamp(0.0, 1.0))
                .collect();
            // The page whose section holds `at` (0..1 along the bar).
            let page_at = |at: f32| marks.iter().rposition(|m| *m <= at).unwrap_or(0);
            let seg_start = seg.start;
            let skip_dup = self.library.as_ref().is_some_and(|l| l.skip_duplicates());
            let cache_hit = self
                .hud_cache
                .as_ref()
                .is_some_and(|c| c.open_id == open_id && c.path == seg_path && c.skip_duplicates == skip_dup);
            if !cache_hit {
                let series_title = seg
                    .row
                    .as_ref()
                    .and_then(|r| self.library.as_ref().and_then(|l| db::series(&l.conn, r.series_id).ok().flatten()))
                    .map(|s| s.title);
                let prev = self
                    .neighbour_of(seg, false)
                    .map(|(p, r)| r.map_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), |r| r.title));
                let next = self
                    .neighbour_of(seg, true)
                    .map(|(p, r)| r.map_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), |r| r.title));
                self.hud_cache = Some(super::HudCache {
                    open_id,
                    path: seg_path,
                    skip_duplicates: skip_dup,
                    series_title,
                    prev,
                    next,
                });
            }
            let (series_title, prev, next) = match &self.hud_cache {
                Some(c) => (c.series_title.clone(), c.prev.clone(), c.next.clone()),
                None => (None, None, None),
            };
            let fill = Color32::from_rgba_unmultiplied(16, 17, 20, (242.0 * t) as u8);
            let mut back = false;
            let mut toggle_bookmark = false;
            egui::Area::new(egui::Id::unique("hud_top")).order(Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
                ui.set_opacity(t);
                let bar = Rect::from_min_size(rect.min, vec2(rect.width(), TOP_H));
                ui.painter().rect_filled(bar, CornerRadius::ZERO, fill);
                ui.painter().line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, theme::BORDER));
                if !fullscreen {
                    chrome::drag_area(ui, bar);
                }
                // The controls on the right first, then the names on the left
                // cut to fit what is left (a long chapter title used to run
                // under the controls).
                let inner = bar.shrink2(vec2(10.0, 0.0));
                // In a narrow window the width slider (also in Reading
                // options) goes, and auto-scroll is just its icon.
                let compact = inner.width() < 820.0;
                let right = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(inner).layout(Layout::right_to_left(Align::Center)), |ui| {
                        ui.set_height(TOP_H);
                        if !fullscreen {
                            chrome::window_buttons(ui);
                            ui.add_space(4.0);
                        }
                        let (icon, tip) = if fullscreen { (Icon::Fullscreen, "Leave fullscreen (Esc)") } else { (Icon::Fullscreen, "Fullscreen (F11)") };
                        if theme::icon_button_colored(ui, icon, tip, theme::TEXT2, 34.0).clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
                        }
                        let opts = theme::icon_button_colored(ui, Icon::Sliders, "Reading options", theme::TEXT2, 34.0);
                        if opts.clicked() {
                            if self.reader_panel == Some(ReaderPanel::Options) {
                                self.reader_panel = None;
                                self.save_settings();
                            } else {
                                self.reader_panel = Some(ReaderPanel::Options);
                            }
                        }
                        if let Some(b) = bookmarked {
                            let icon = if b { Icon::BookmarkFilled } else { Icon::Bookmark };
                            let color = if b { theme::NEW } else { theme::TEXT2 };
                            if theme::icon_button_colored(ui, icon, if b { "Remove bookmark" } else { "Bookmark this chapter" }, color, 34.0).clicked() {
                                toggle_bookmark = true;
                            }
                        }
                        let auto_clicked = if compact {
                            let color = if self.auto_scroll { theme::ACCENT_TEXT } else { theme::TEXT2 };
                            theme::icon_button_colored(ui, Icon::AutoScroll, "Auto-scroll (A)", color, 34.0).clicked()
                        } else {
                            let auto = if self.auto_scroll { Kind::Selected } else { Kind::Ghost };
                            theme::button(ui, Some(Icon::AutoScroll), "Auto-scroll", auto).on_hover_text("A").clicked()
                        };
                        if auto_clicked {
                            self.run_command(ctx, Command::AutoScroll, egui::Key::Escape, false, 0.0, 0.0);
                        }
                        if let Some(mut percent) = self.shown_percent(ctx).filter(|_| !compact) {
                            // Back to the default width, which follows the window
                            // (a series' own width is a share of the window).
                            if self.series_zoom.is_some()
                                && theme::icon_button_colored(ui, Icon::Refresh, "Use the default width (follows the window)", theme::TEXT2, 28.0).clicked()
                            {
                                self.reset_zoom();
                            }
                            ui.label(RichText::new(format!("{percent:.0}%")).color(theme::TEXT2).small());
                            let slider = egui::Slider::new(&mut percent, 10.0..=100.0).show_value(false);
                            let tip = if self.series_zoom.is_some() {
                                "Page width, saved for this series (double-click: the default)"
                            } else {
                                "Page width (changing it saves one for this series)"
                            };
                            let resp = ui.add_sized(vec2(110.0, 20.0), slider).on_hover_text(tip);
                            if resp.double_clicked() {
                                self.reset_zoom();
                            } else if resp.changed() {
                                self.zoom_to(percent);
                            }
                            let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                            theme::paint_icon(ui.painter(), r, Icon::Width, theme::MUTED);
                        }
                    })
                    .response
                    .rect;
                let left = Rect::from_min_max(inner.min, pos2((right.left() - 12.0).max(inner.left()), inner.bottom()));
                ui.scope_builder(egui::UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)), |ui| {
                    ui.set_height(TOP_H);
                    ui.set_clip_rect(left);
                    let font = FontId::proportional(13.5);
                    let page_text = format!("Page {} of {pages}", page + 1);
                    let page_w = ui.painter().layout_no_wrap(page_text.clone(), font.clone(), theme::MUTED).size().x;
                    // A button is its text plus about 44 points of icon and
                    // padding. The page number goes first when space is short.
                    let mut room = left.width() - page_w - 2.0 * ui.spacing().item_spacing.x - 88.0;
                    let show_page = room >= 140.0;
                    if !show_page {
                        room += page_w + ui.spacing().item_spacing.x;
                    }
                    let back_label = series_title.as_deref().unwrap_or("Library");
                    let back_w = (room * 0.4).min(text_width(ui, back_label, &font));
                    let back_label = fit(ui, back_label, &font, back_w);
                    if self.library.is_some() && theme::button(ui, Some(Icon::ChevronLeft), &back_label, Kind::Ghost).on_hover_text("Back (Esc)").clicked() {
                        back = true;
                    }
                    let picker_label = fit(ui, &title, &font, room - back_w);
                    let picker = theme::button(ui, Some(Icon::ChevronDown), &picker_label, Kind::Secondary).on_hover_text(format!("Chapters: {title}"));
                    if picker.clicked() {
                        if self.reader_panel == Some(ReaderPanel::Options) {
                            self.save_settings();
                        }
                        self.reader_panel = if self.reader_panel == Some(ReaderPanel::Chapters) { None } else { Some(ReaderPanel::Chapters) };
                    }
                    if show_page {
                        ui.label(RichText::new(page_text).color(theme::MUTED));
                    }
                });
            });
            if toggle_bookmark
                && let (Some(id), Some(b), Some(lib)) = (row_id, bookmarked, &self.library)
            {
                let _ = db::set_bookmarked(&lib.conn, id, !b);
                if let Some(row) = self.open.as_mut().and_then(|o| o.segments[k].row.as_mut()) {
                    row.bookmarked = !b;
                }
            }
            if back {
                self.close_reader();
                return;
            }

            // The bottom bar: the chapters either side, and where in this one.
            let mut jump = None;
            let mut sibling = None;
            let bar = Rect::from_min_size(pos2(rect.left(), rect.bottom() - BOTTOM_H), vec2(rect.width(), BOTTOM_H));
            egui::Area::new(egui::Id::unique("hud_bottom")).order(Order::Foreground).fixed_pos(bar.min).show(ctx, |ui| {
                ui.set_opacity(t);
                ui.painter().rect_filled(bar, CornerRadius::ZERO, fill);
                ui.painter().line_segment([bar.left_top(), bar.right_top()], Stroke::new(1.0, theme::BORDER));
                ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(14.0, 8.0))), |ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let short = |t: &str| {
                            let n = crate::library::chapter_number(t);
                            n.map_or_else(|| t.chars().take(14).collect(), |n| format!("Ch. {n}"))
                        };
                        let prev_label = prev.as_deref().map_or("No earlier".to_owned(), short);
                        ui.add_enabled_ui(prev.is_some(), |ui| {
                            if theme::button(ui, Some(Icon::ChevronLeft), &prev_label, Kind::Secondary).on_hover_text("Previous chapter (P)").clicked() {
                                sibling = Some(false);
                            }
                        });
                        let next_label = next.as_deref().map_or("Last chapter".to_owned(), short);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_enabled_ui(next.is_some(), |ui| {
                                let kind = if next.is_some() { Kind::Primary } else { Kind::Secondary };
                                if theme::button(ui, Some(Icon::ChevronRight), &next_label, kind).on_hover_text("Next chapter (N)").clicked() {
                                    sibling = Some(true);
                                }
                            });
                            ui.add_space(8.0);
                            let w = ui.available_width();
                            ui.allocate_ui_with_layout(vec2(w, BOTTOM_H - 16.0), Layout::top_down(Align::Min), |ui| {
                                let (track, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click_and_drag());
                                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                                let line = Rect::from_center_size(track.center(), vec2((track.width() - 16.0).max(1.0), 4.0));
                                let at_x = |f: f32| line.left() + line.width() * f;
                                let along = |x: f32| ((x - line.left()) / line.width()).clamp(0.0, 1.0);
                                let painter = ui.painter();
                                painter.rect_filled(line, CornerRadius::same(2), theme::BORDER2);
                                let x = at_x(frac);
                                painter.rect_filled(Rect::from_min_max(line.min, pos2(x, line.bottom())), CornerRadius::same(2), theme::ACCENT_TEXT);
                                // The page section under the pointer.
                                let hovered = resp.hover_pos().filter(|_| !resp.dragged()).map(|p| page_at(along(p.x)));
                                if let Some(i) = hovered {
                                    let end = marks.get(i + 1).copied().unwrap_or(1.0);
                                    let r = Rect::from_min_max(pos2(at_x(marks[i]), line.top() - 3.0), pos2(at_x(end).max(at_x(marks[i]) + 4.0), line.bottom() + 3.0));
                                    painter.rect_filled(r, CornerRadius::same(3), Color32::from_white_alpha(70));
                                }
                                // A tick where each page starts, but none within 3 points
                                // of the last one drawn: one short page used to hide them
                                // all. (The last pages can't reach the top of the screen,
                                // so they all start at the very end: no ticks for those.)
                                let mut last_x = at_x(0.0);
                                for (i, m) in marks.iter().enumerate().skip(1).filter(|(_, m)| **m < 1.0) {
                                    let mx = at_x(*m);
                                    if mx - last_x < 3.0 {
                                        continue;
                                    }
                                    last_x = mx;
                                    let c = if Some(i) == hovered || Some(i - 1) == hovered { Color32::WHITE } else if mx <= x { theme::BG } else { theme::FAINT };
                                    painter.line_segment([pos2(mx, line.top() - 4.0), pos2(mx, line.bottom() + 4.0)], Stroke::new(1.5, c));
                                }
                                painter.circle_filled(pos2(x, line.center().y), if resp.hovered() || resp.dragged() { 8.0 } else { 6.5 }, Color32::WHITE);
                                // A click goes to the start of the page clicked; a drag
                                // goes exactly where the pointer is.
                                if let Some(p) = resp.interact_pointer_pos() {
                                    if resp.dragged() {
                                        jump = Some(along(p.x));
                                    } else if resp.clicked() {
                                        jump = Some(marks[page_at(along(p.x))]);
                                    }
                                }
                                if let Some(i) = hovered {
                                    resp.on_hover_text_at_pointer(format!("Page {} of {pages}", i + 1));
                                }
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if ui.add(egui::Button::new(RichText::new("Start").small()).frame(false)).on_hover_text("Home").clicked() {
                                        jump = Some(0.0);
                                    }
                                    ui.add_space(10.0);
                                    ui.label(RichText::new("Arrow step").color(theme::FAINT).small());
                                    let current = self.settings.step_percent;
                                    let mut steps: Vec<f32> = STEP_PRESETS.to_vec();
                                    if !steps.iter().any(|p| (p - current).abs() < 0.5) {
                                        steps.push(current);
                                        steps.sort_by(f32::total_cmp);
                                    }
                                    for p in steps {
                                        let on = (current - p).abs() < 0.5;
                                        let b = egui::Button::new(RichText::new(format!("{p:.0}%")).small().color(if on { Color32::WHITE } else { theme::TEXT2 }))
                                            .fill(if on { theme::ACCENT } else { theme::RAISED })
                                            .corner_radius(CornerRadius::same(5))
                                            .min_size(vec2(36.0, 18.0));
                                        if ui.add(b).on_hover_text("How far one arrow-key press scrolls (keys 1–4)").clicked() {
                                            self.settings.step_percent = p;
                                        }
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.add(egui::Button::new(RichText::new("End").small()).frame(false)).on_hover_text("End").clicked() {
                                            jump = Some(1.0);
                                        }
                                    });
                                });
                            });
                        });
                    });
                });
            });
            if let Some(f) = jump
                && let Some(open) = &self.open
                && let Some(layout) = &open.layout
            {
                let span = (ch_bottom - ch_top - view_h_px).max(0) as f64;
                let y = ch_top as f64 + span * f as f64;
                let _ = (layout, seg_start);
                self.scroll.jump_to(y / ppp as f64);
            }
            if let Some(next) = sibling {
                self.open_sibling(next);
                return;
            }
        }

        if self.auto_scroll {
            let y = if t > 0.0 { BOTTOM_H + 14.0 } else { 18.0 };
            egui::Area::new(egui::Id::unique("hud_auto")).order(Order::Foreground).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -y)).show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(theme::RAISED)
                    .stroke(Stroke::new(1.0, theme::BORDER2))
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(egui::Margin { left: 14, right: 6, top: 5, bottom: 5 })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            theme::paint_icon(ui.painter(), r, Icon::AutoScroll, theme::ACCENT_TEXT);
                            ui.label(RichText::new("Auto-scroll").color(theme::TEXT));
                            if ui.add(egui::Button::new("−").corner_radius(CornerRadius::same(14)).min_size(vec2(28.0, 28.0))).on_hover_text("Slower ([)").clicked() {
                                self.run_command(ctx, Command::AutoScrollSlower, egui::Key::Escape, false, 0.0, 0.0);
                            }
                            ui.label(RichText::new(format!("{:.0} px/s", self.settings.auto_scroll_speed)).strong().color(theme::TEXT));
                            if ui.add(egui::Button::new("+").corner_radius(CornerRadius::same(14)).min_size(vec2(28.0, 28.0))).on_hover_text("Faster (])").clicked() {
                                self.run_command(ctx, Command::AutoScrollFaster, egui::Key::Escape, false, 0.0, 0.0);
                            }
                            if theme::button(ui, None, "Stop", Kind::Primary).on_hover_text("A").clicked() {
                                self.auto_scroll = false;
                            }
                        });
                    });
            });
        }

        self.retry_buttons(ctx, rect, ppp);
        self.reader_side_panel(ctx, rect);
    }

    /// A "Retry" button on each page on screen that failed to load.
    fn retry_buttons(&mut self, ctx: &egui::Context, rect: Rect, ppp: f32) {
        let Some(open) = &self.open else { return };
        let Some(layout) = &open.layout else { return };
        let scroll_px = (self.scroll.pos() * ppp as f64).round() as i64;
        let view_h_px = (rect.height() * ppp) as i64;
        let first = layout.page_at(scroll_px);
        let last = layout.page_at(scroll_px + view_h_px - 1);
        let failed: Vec<(usize, Rect)> = (first..=last)
            .filter(|&p| open.pages[p].error.is_some() && open.pages[p].tiles.is_empty())
            .map(|p| {
                let top = ((layout.top(p) - scroll_px) as f32 / ppp + rect.top()).max(rect.top());
                let bottom = ((layout.bottom(p) - scroll_px) as f32 / ppp + rect.top()).min(rect.bottom());
                (p, Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom)))
            })
            .collect();
        let mut retry: Option<Option<usize>> = None;
        for (p, r) in failed {
            if r.height() < 80.0 {
                continue;
            }
            egui::Area::new(egui::Id::unique(("retry", p))).order(Order::Middle).fixed_pos(pos2(r.center().x - 130.0, r.center().y + 44.0)).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if theme::button(ui, Some(Icon::Refresh), "Retry page", Kind::Primary).clicked() {
                        retry = Some(Some(p));
                    }
                    if theme::button(ui, None, "Retry all failed (R)", Kind::Secondary).clicked() {
                        retry = Some(None);
                    }
                });
            });
        }
        match retry {
            Some(Some(p)) => {
                if let Some(open) = &mut self.open {
                    let page = &mut open.pages[p];
                    page.error = None;
                    page.failures = 0;
                    page.failed_at = None;
                }
            }
            Some(None) => self.run_command(ctx, Command::RetryPages, egui::Key::Escape, false, 0.0, 0.0),
            None => {}
        }
    }

    /// The side panel: reading options, or the series' chapters.
    fn reader_side_panel(&mut self, ctx: &egui::Context, rect: Rect) {
        let Some(panel) = self.reader_panel else {
            ctx.memory_mut(|m| m.data.insert_temp(egui::Id::unique("chapters_scrolled"), false));
            return;
        };
        let w = PANEL_W.min(rect.width());
        let area = Rect::from_min_size(pos2(rect.right() - w, rect.top() + TOP_H), vec2(w, rect.height() - TOP_H - BOTTOM_H));
        let mut close = false;
        let before = self.settings.clone();
        egui::Area::new(egui::Id::unique("reader_panel")).order(Order::Foreground).fixed_pos(area.min).show(ctx, |ui| {
            ui.painter().rect(area, CornerRadius::ZERO, theme::SURFACE, Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
            ui.scope_builder(egui::UiBuilder::new().max_rect(area.shrink(16.0)), |ui| {
                ui.set_width(area.width() - 32.0);
                ui.horizontal(|ui| {
                    let mut p = panel;
                    if theme::segmented(ui, &mut p, &[(ReaderPanel::Options, "Display & scrolling"), (ReaderPanel::Chapters, "Chapters")]).changed() {
                        self.reader_panel = Some(p);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Close, "Close (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(10.0);
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 6.0);
                    match panel {
                        ReaderPanel::Options => self.options_panel(ui, ctx),
                        ReaderPanel::Chapters => self.chapters_panel(ui),
                    }
                });
            });
        });
        if before.linear_filter != self.settings.linear_filter {
            self.drop_all_textures();
        }
        if before.anim_ms != self.settings.anim_ms {
            self.scroll.set_animation_ms(self.settings.anim_ms as f64);
        }
        if close {
            self.reader_panel = None;
            self.save_settings();
        }
    }

    fn options_panel(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        theme::section_label(ui, "Display");
        ui.add_space(6.0);
        let series = self.current_series().is_some();
        if let Some(mut percent) = self.shown_percent(ctx) {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Page width").color(theme::TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{percent:.0}% of window")).color(theme::TEXT2));
                });
            });
            ui.spacing_mut().slider_width = ui.available_width() - 10.0;
            if ui.add(egui::Slider::new(&mut percent, 10.0..=100.0).show_value(false)).changed() {
                self.zoom_to(percent);
            }
            ui.horizontal_wrapped(|ui| {
                let z = self.current_zoom();
                if theme::chip(ui, "Fit window", z.width_mode == WidthMode::Window && !z.no_upscale && z.width_percent >= 99.5).clicked() {
                    self.set_zoom(Some(Zoom { width_mode: WidthMode::Window, width_percent: 100.0, no_upscale: false }));
                }
                if theme::chip(ui, "Image's own width", z.width_mode == WidthMode::Window && z.no_upscale).clicked() {
                    self.set_zoom(Some(Zoom { width_mode: WidthMode::Window, width_percent: 100.0, no_upscale: true }));
                }
                if theme::chip(ui, "1:1 pixels", z.width_mode == WidthMode::Native).clicked() {
                    self.set_zoom(Some(Zoom { width_mode: WidthMode::Native, width_percent: 100.0, no_upscale: false }));
                }
            });
            let note = if series {
                if self.series_zoom.is_some() { "Saved for this series." } else { "Changing it saves a width for this series." }
            } else {
                "Not a library series: this changes the default."
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(note).color(theme::FAINT).small());
                if self.series_zoom.is_some() && ui.link(RichText::new("Use the default").small()).clicked() {
                    self.reset_zoom();
                }
            });
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Background").color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.color_edit_button_srgb(&mut self.settings.background);
                for (name, c) in [("White", [255, 255, 255]), ("Gray", [32, 32, 32]), ("Black", [0, 0, 0])] {
                    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                    let on = self.settings.background == c;
                    ui.painter().circle(r.center(), 11.0, Color32::from_rgb(c[0], c[1], c[2]), Stroke::new(2.0, if on { theme::ACCENT_TEXT } else { theme::BORDER2 }));
                    if resp.on_hover_text(name).on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        self.settings.background = c;
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Smooth scaling").color(theme::TEXT)).on_hover_text("Off: sharp pixels (nearest neighbour)");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::switch(ui, &mut self.settings.linear_filter);
            });
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Chapter position marker").color(theme::TEXT)).on_hover_text("The thin bar at the right edge");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::switch(ui, &mut self.settings.show_progress);
            });
        });

        ui.add_space(16.0);
        theme::section_label(ui, "Scrolling");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Arrow-key step").color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{:.0}% of window", self.settings.step_percent)).color(theme::TEXT2));
            });
        });
        ui.horizontal(|ui| {
            for p in STEP_PRESETS {
                if theme::chip(ui, &format!("{p:.0}%"), (self.settings.step_percent - p).abs() < 0.5).on_hover_text("Keys 1–4").clicked() {
                    self.settings.step_percent = p;
                }
            }
        });
        ui.add(egui::Slider::new(&mut self.settings.step_percent, 5.0..=100.0).show_value(false).step_by(1.0));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Scroll animation").color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(if self.settings.anim_ms == 0.0 { "off".to_owned() } else { format!("{:.0} ms", self.settings.anim_ms) }).color(theme::TEXT2));
            });
        });
        ui.add(egui::Slider::new(&mut self.settings.anim_ms, 0.0..=600.0).show_value(false));
        ui.add_space(8.0);
        ui.label(RichText::new("Holding an arrow key").color(theme::TEXT));
        theme::segmented(ui, &mut self.settings.hold, &[(HoldPolicy::RepeatSteps, "Scrolls smoothly"), (HoldPolicy::IgnoreRepeats, "One step per press")]);
        if self.settings.hold == HoldPolicy::RepeatSteps {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Speed limit").color(theme::MUTED).small());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let v = self.settings.hold_speed;
                    ui.label(RichText::new(if v == 0.0 { "none".to_owned() } else { format!("{v:.1} screens/s") }).color(theme::TEXT2).small());
                });
            });
            ui.add(egui::Slider::new(&mut self.settings.hold_speed, 0.0..=15.0).show_value(false));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Auto-scroll speed").color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{:.0} px/s", self.settings.auto_scroll_speed)).color(theme::TEXT2));
            });
        });
        ui.add(egui::Slider::new(&mut self.settings.auto_scroll_speed, 10.0..=1000.0).logarithmic(true).show_value(false));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Mouse wheel step").color(theme::TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{:.0} px", self.settings.wheel_px)).color(theme::TEXT2));
            });
        });
        ui.add(egui::Slider::new(&mut self.settings.wheel_px, 20.0..=800.0).show_value(false));
        ui.add_space(14.0);
        ui.label(RichText::new("These apply to every series; the page width can be one series' own.").color(theme::FAINT).small());
        if theme::button(ui, Some(Icon::Gear), "All settings", Kind::Ghost).clicked() {
            self.show_settings = true;
        }
    }

    fn chapters_panel(&mut self, ui: &mut Ui) {
        let current_info = self
            .current()
            .and_then(|(s, _)| s.row.as_ref().map(|r| (r.series_id, r.id, library::chapter_group(&r.title).map(|g| g.to_owned()))));
        let Some((series_id, current, current_group)) = current_info else {
            ui.label(RichText::new("This chapter isn't in the library, so there is no chapter list.").color(theme::MUTED));
            return;
        };
        let Some(lib) = &mut self.library else { return };
        // Re-read at most once a second while the panel is open (it was every
        // frame), and at once for another series.
        let fresh = self.hud_chapters.as_ref().is_some_and(|(id, at, _)| *id == series_id && at.elapsed() < Duration::from_secs(1));
        if !fresh {
            self.hud_chapters = Some((series_id, Instant::now(), db::chapters(&lib.conn, series_id).unwrap_or_default()));
        }
        let chapters = self.hud_chapters.as_ref().map(|(_, _, c)| c.clone()).unwrap_or_default();
        let downloaded = |c: &db::ChapterRow| lib.downloads.status(&c.path.to_string_lossy()) == Status::Done;
        let session_group = self.open.as_ref().and_then(|o| o.preferred_group.as_deref());
        let active_group = session_group.or(current_group.as_deref());
        let duplicates = library::duplicate_chapters_with_group(&chapters, downloaded, active_group);
        let has_duplicates = !duplicates.is_empty();

        if has_duplicates || lib.skip_duplicates() {
            let mut skip = lib.skip_duplicates();
            ui.horizontal(|ui| {
                if ui.checkbox(&mut skip, "Hide duplicates").changed() {
                    lib.set_skip_duplicates(skip);
                }
            });
            ui.add_space(6.0);
        }

        let mut open = None;
        for c in chapters.iter().rev() {
            let on = c.id == current;
            if lib.skip_duplicates() && duplicates.contains(&c.id) && !on {
                continue;
            }
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            if on {
                ui.painter().rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(38, 50, 79));
                if ui.memory(|m| !m.data.get_temp::<bool>(egui::Id::unique("chapters_scrolled")).unwrap_or(false)) {
                    ui.scroll_to_rect(rect, Some(Align::Center));
                    ui.memory_mut(|m| m.data.insert_temp(egui::Id::unique("chapters_scrolled"), true));
                }
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(8), theme::SURFACE2);
            }
            let color = if c.read && !on { theme::FAINT } else { theme::TEXT };
            ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, &c.title, FontId::proportional(14.0), color);
            let state = if on {
                "Reading".to_owned()
            } else if c.read {
                "Read".to_owned()
            } else if let (Some(_), Some(n)) = (c.last_read_at, c.page_count) {
                format!("p. {}/{n}", c.progress.0 + 1)
            } else {
                String::new()
            };
            ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, state, FontId::proportional(12.0), theme::FAINT);
            if resp.clicked() && !on {
                open = Some(c.clone());
            }
        }
        if let Some(c) = open {
            self.reader_panel = None;
            self.open_row(c);
        }
    }
}

fn text_width(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE).size().x
}

/// `text` cut with an ellipsis to at most `width` points (at least a
/// couple of letters).
fn fit(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    if text_width(ui, text, font) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (2.min(chars.len()), chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "…";
        if text_width(ui, &s, font) <= width { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_owned() + "…"
}
