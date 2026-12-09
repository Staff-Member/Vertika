//! The modern layout's updates, history, downloads and browse screens.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Align, Color32, CornerRadius, CursorIcon, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::modern::{Lead, Trailing, nav_item, nav_row, paint_cover, row_icon, truncated};
use super::{Action, Done, Library, SearchAll, Tab, ago, with_source};
use crate::db::{self, Id, SeriesRow};
use crate::downloads::Status;
use crate::source::Chapter;
use crate::sources::{self, SeriesInfo};
use crate::theme::{self, Icon, Kind};

impl Library {
    // -------------------------------------------------------------- updates

    pub(super) fn modern_updates(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        if ui.available_width() > 980.0 {
            let side = 340.0;
            ui.horizontal_top(|ui| {
                let h = ui.available_height();
                let feed_w = ui.available_width() - side - 28.0;
                ui.allocate_ui_with_layout(vec2(feed_w, h), Layout::top_down(Align::Min), |ui| {
                    egui::ScrollArea::vertical().id_salt("updates_feed").auto_shrink([false, false]).show(ui, |ui| {
                        ui.set_width(ui.available_width() - 6.0);
                        self.updates_feed(ui, actions);
                    });
                });
                ui.add_space(20.0);
                ui.allocate_ui_with_layout(vec2(side, h), Layout::top_down(Align::Min), |ui| {
                    egui::ScrollArea::vertical().id_salt("updates_side").auto_shrink([false, false]).show(ui, |ui| {
                        ui.set_width(side - 12.0);
                        self.downloads_panel(ui, actions, true);
                    });
                });
            });
        } else {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(ui.available_width() - 8.0);
                self.updates_feed(ui, actions);
                ui.add_space(20.0);
                self.downloads_panel(ui, actions, true);
            });
        }
    }

    fn updates_feed(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let seen_before = self.updates_seen_before;
        let fresh = self.updates.iter().filter(|u| u.added_at > seen_before && !u.chapter.read).count();
        let unread: Vec<String> = self
            .updates
            .iter()
            .filter(|u| !u.chapter.read && Chapter::is_remote_path(&u.chapter.path))
            .map(|u| u.chapter.path.to_string_lossy().into_owned())
            .filter(|p| matches!(self.downloads.status(p), Status::None | Status::Failed(_)))
            .collect();
        ui.horizontal_wrapped(|ui| {
            theme::title(ui, "Updates");
            if fresh > 0 {
                ui.label(RichText::new(format!("{fresh} new since you last looked")).strong().color(theme::NEW));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Some(Icon::Download), &format!("Download all unread ({})", unread.len()), Kind::Primary)
                    .on_hover_text("Downloads every unread chapter in this list that isn't downloaded yet")
                    .clicked()
                {
                    self.downloads.enqueue(unread.iter().rev().cloned());
                }
                match self.updating {
                    Some((done, total)) => {
                        ui.label(RichText::new(format!("Checking {done}/{total}")).color(theme::MUTED));
                        ui.spinner();
                    }
                    None => {
                        if theme::button(ui, Some(Icon::Refresh), "Check now", Kind::Secondary).clicked() {
                            self.update_library();
                        }
                    }
                }
            });
        });
        let hours = self.background.update_hours.load(Ordering::Relaxed);
        let last = self.last_update_check();
        ui.horizontal(|ui| {
            let mut text = match last {
                Some(t) => format!("Last checked {}", ago(Some(t))),
                None => "Not checked yet".to_owned(),
            };
            text.push_str(&match hours {
                0 => " · only when you press Check now".to_owned(),
                1 => " · checks every hour while open or in the tray".to_owned(),
                h => format!(" · checks every {h} hours while open or in the tray"),
            });
            ui.label(RichText::new(text).color(theme::FAINT).small());
            if ui.link(RichText::new("Change").small()).clicked() {
                actions.push(Action::Settings);
            }
        });
        if !self.update_failures.is_empty() {
            ui.add_space(12.0);
            warning(ui, |ui| {
                ui.vertical(|ui| {
                    let n = self.update_failures.len();
                    let title = if n == 1 { "1 series couldn't be checked".to_owned() } else { format!("{n} series couldn't be checked") };
                    ui.label(RichText::new(title).strong().color(theme::WARN_TEXT));
                    for f in &self.update_failures {
                        ui.label(RichText::new(f).color(theme::WARN_DETAIL).small());
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if theme::button(ui, None, "Try again", Kind::Primary).clicked() {
                        self.update_library();
                    }
                    if theme::button(ui, None, "View details", Kind::Secondary).clicked() {
                        self.open_update_failures_log();
                    }
                });
            });
        }
        ui.add_space(10.0);
        if self.updates.is_empty() {
            ui.add_space(30.0);
            ui.label(RichText::new("New chapters show up here when Check now (or an automatic check) finds them.").color(theme::MUTED));
            return;
        }
        let (today, yesterday) = db::today_and_yesterday(&self.conn);
        let updates = self.updates.clone();
        let mut days: Vec<(String, Vec<&db::UpdateRow>)> = Vec::new();
        for u in &updates {
            match days.last_mut() {
                Some((d, rows)) if *d == u.day => rows.push(u),
                _ => days.push((u.day.clone(), vec![u])),
            }
        }
        for (day, rows) in days {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let heading = if day == today {
                    "Today".to_owned()
                } else if day == yesterday {
                    "Yesterday".to_owned()
                } else {
                    day.clone()
                };
                theme::section_label(ui, &heading);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ids: Vec<Id> = rows.iter().filter(|u| !u.chapter.read).map(|u| u.chapter.id).collect();
                    if !ids.is_empty() && theme::button(ui, None, "Mark day read", Kind::Ghost).clicked() {
                        let _ = db::set_read(&self.conn, &ids, true);
                        self.reload();
                    }
                });
            });
            for u in rows {
                self.modern_update_row(ui, u, u.added_at > seen_before, actions);
            }
        }
        ui.add_space(24.0);
    }

    fn modern_update_row(&mut self, ui: &mut Ui, u: &db::UpdateRow, new: bool, actions: &mut Vec<Action>) {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let c = &u.chapter;
        let fresh = new && !c.read;
        let fill = if ui.rect_contains_pointer(rect) {
            theme::SURFACE2
        } else if fresh {
            Color32::from_rgb(22, 24, 28)
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
        if fresh {
            ui.painter().circle_filled(pos2(rect.left() + 14.0, rect.center().y), 4.0, theme::NEW);
        }
        let thumb = Rect::from_min_size(pos2(rect.left() + 28.0, rect.top() + 7.0), vec2(35.0, 52.0));
        let series = self.series_by_id(c.series_id);
        let tex = series.as_ref().and_then(|s| self.cover(s).map(|t| t.id()));
        paint_cover(ui, thumb, tex, c.series_id, &u.series_title, 5);
        let x = thumb.right() + 14.0;
        let right = rect.right() - 260.0;
        let title_color = if c.read { theme::FAINT } else { theme::TEXT };
        let painter = ui.painter();
        painter.galley(pos2(x, rect.top() + 13.0), truncated(painter, &u.series_title, FontId::proportional(14.5), title_color, right - x), title_color);
        let detail = format!("{} · found {}", c.title, ago(Some(u.added_at)));
        painter.galley(pos2(x, rect.top() + 36.0), truncated(painter, &detail, FontId::proportional(12.0), theme::MUTED, right - x), theme::MUTED);
        let path = c.path.to_string_lossy().into_owned();
        let status = self.downloads.status(&path);
        let (state, color) = match &status {
            Status::Done => ("Downloaded".to_owned(), theme::OK),
            Status::Queued => ("Queued".to_owned(), theme::ACCENT_TEXT),
            Status::Active(d, t) if *t > 0 => (format!("Downloading {d}/{t}"), theme::ACCENT_TEXT),
            Status::Active(..) => ("Downloading".to_owned(), theme::ACCENT_TEXT),
            Status::Failed(_) => ("Download failed".to_owned(), theme::ERR),
            Status::None if c.read => ("Read".to_owned(), theme::FAINT),
            Status::None => (String::new(), theme::FAINT),
        };
        painter.text(pos2(rect.right() - 160.0, rect.center().y), egui::Align2::RIGHT_CENTER, state, FontId::proportional(12.0), color);
        let remote = Chapter::is_remote_path(&c.path);
        let mut bx = rect.right() - 150.0;
        let dl = remote.then(|| {
            let r = Rect::from_min_size(pos2(bx, rect.center().y - 16.0), vec2(32.0, 32.0));
            let tip = if matches!(status, Status::None | Status::Failed(_)) { "Download" } else { "Cancel or delete the download" };
            row_icon(ui, r, ui.scope_id().with(("udl", c.id)), Icon::Download, tip, theme::MUTED)
        });
        bx += 34.0;
        let r = Rect::from_min_size(pos2(bx, rect.center().y - 16.0), vec2(32.0, 32.0));
        let read = row_icon(ui, r, ui.scope_id().with(("urd", c.id)), Icon::Check, if c.read { "Mark unread" } else { "Mark read" }, theme::MUTED);
        let open = Rect::from_min_size(pos2(rect.right() - 76.0, rect.center().y - 16.0), vec2(66.0, 32.0));
        let open_resp = ui.interact(open, ui.scope_id().with(("uopen", c.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let of = if open_resp.hovered() { Color32::from_rgb(48, 51, 60) } else { theme::RAISED };
        ui.painter().rect_filled(theme::press_rect(open, &open_resp), CornerRadius::same(8), theme::press_fill(of, &open_resp));
        ui.painter().text(open.center(), egui::Align2::CENTER_CENTER, "Read", FontId::proportional(13.0), theme::TEXT);
        if dl.as_ref().is_some_and(|d| d.clicked()) {
            match status {
                Status::None | Status::Failed(_) => self.downloads.enqueue([path]),
                _ => self.downloads.remove(std::slice::from_ref(&path)),
            }
        } else if read.clicked() {
            let _ = db::set_read(&self.conn, &[c.id], !c.read);
            self.reload();
        } else if open_resp.clicked() || resp.clicked() {
            actions.push(Action::OpenChapter(c.clone()));
        }
        resp.context_menu(|ui| {
            if ui.button("Open series").clicked() {
                actions.push(Action::ShowSeries(c.series_id));
                ui.close();
            }
            self.chapter_menu(ui, c);
        });
    }

    // -------------------------------------------------------------- history

    pub(super) fn modern_history(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width() - 8.0);
            theme::title(ui, "History");
            ui.add_space(10.0);
            if self.recent.is_empty() {
                ui.label(RichText::new("Chapters you read show up here.").color(theme::MUTED));
                return;
            }
            for r in self.recent.clone() {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::click());
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(10), theme::press_fill(theme::SURFACE2, &resp));
                }
                let thumb = Rect::from_min_size(rect.min + vec2(10.0, 7.0), vec2(37.0, 56.0));
                let series = self.series_by_id(r.chapter.series_id);
                let tex = series.as_ref().and_then(|s| self.cover(s).map(|t| t.id()));
                paint_cover(ui, thumb, tex, r.chapter.series_id, &r.series_title, 5);
                let x = thumb.right() + 14.0;
                let w = rect.right() - 140.0 - x;
                let painter = ui.painter();
                painter.galley(pos2(x, rect.top() + 14.0), truncated(painter, &r.series_title, FontId::proportional(14.5), theme::TEXT, w), theme::TEXT);
                let progress = match (r.chapter.read, r.chapter.page_count) {
                    (true, _) => "read".to_owned(),
                    (false, Some(n)) => format!("page {} of {n}", r.chapter.progress.0 + 1),
                    _ => String::new(),
                };
                let detail = format!("{} · {progress} · {}", r.chapter.title, ago(r.chapter.last_read_at));
                painter.galley(pos2(x, rect.top() + 38.0), truncated(painter, &detail, FontId::proportional(12.0), theme::MUTED, w), theme::MUTED);
                let label = if r.chapter.read { "Read again" } else { "Continue" };
                let b = Rect::from_min_size(pos2(rect.right() - 112.0, rect.center().y - 16.0), vec2(100.0, 32.0));
                painter.rect(theme::press_rect(b, &resp), CornerRadius::same(8), theme::press_fill(theme::SURFACE2, &resp), Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
                painter.text(b.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::TEXT);
                let over = ui.rect_contains_pointer(rect);
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if forget_button(ui, Rect::from_center_size(pos2(b.left() - 22.0, rect.center().y), vec2(28.0, 28.0)), over, ("hforget", r.chapter.series_id)) {
                    self.forget_history(r.chapter.series_id, &r.series_title);
                } else if resp.clicked() {
                    actions.push(Action::OpenChapter(r.chapter.clone()));
                }
                resp.context_menu(|ui| {
                    if ui.button("Remove from history").clicked() {
                        self.forget_history(r.chapter.series_id, &r.series_title);
                        ui.close();
                    }
                });
            }
        });
    }

    // ------------------------------------------------------------ downloads

    pub(super) fn modern_downloads(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width().min(820.0));
            self.downloads_panel(ui, actions, false);
            let snap = self.downloads.snapshot();
            if !snap.done.is_empty() {
                ui.add_space(20.0);
                theme::section_label(ui, &format!("On this computer · {} chapters", snap.done.len()));
                ui.add_space(6.0);
                let mut by_series: std::collections::BTreeMap<String, Vec<String>> = Default::default();
                for path in &snap.done {
                    by_series.entry(self.label(path).0).or_default().push(path.clone());
                }
                theme::card(ui, |ui| {
                    for (series, paths) in by_series {
                        ui.horizontal(|ui| {
                            ui.set_min_height(34.0);
                            let name = if series.is_empty() { "Other" } else { series.as_str() };
                            ui.label(RichText::new(name).color(theme::TEXT));
                            let n = paths.len();
                            ui.label(RichText::new(if n == 1 { "1 chapter".to_owned() } else { format!("{n} chapters") }).color(theme::FAINT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::button(ui, None, "Delete", Kind::Ghost).on_hover_text("Removes the offline copies; chapters and progress stay").clicked() {
                                    self.downloads.remove(&paths);
                                }
                            });
                        });
                    }
                });
            }
        });
    }

    /// The queue: running, waiting and failed downloads, with the switches
    /// for automatic downloading. `compact` for the updates screen's side.
    fn downloads_panel(&mut self, ui: &mut Ui, actions: &mut Vec<Action>, compact: bool) {
        let snap = self.downloads.snapshot();
        self.load_labels(&snap);
        let label = |this: &Self, p: &str| {
            let (s, c) = this.label(p);
            if s.is_empty() { c } else { format!("{s} · {c}") }
        };
        let body = |ui: &mut Ui, this: &mut Self, actions: &mut Vec<Action>| {
            ui.horizontal(|ui| {
                if compact {
                    ui.label(RichText::new("Downloads").size(16.0).strong().color(theme::TEXT));
                } else {
                    theme::title(ui, "Downloads");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let busy = snap.active.is_some() || !snap.queue.is_empty();
                    if busy && theme::button(ui, None, "Stop all", Kind::Ghost).on_hover_text("Cancel every download still to do").clicked() {
                        this.downloads.cancel_all();
                    }
                    let paused = this.downloads.paused();
                    let (icon, text) = if paused { (Icon::Play, "Resume") } else { (Icon::Pause, "Pause") };
                    if (busy || paused)
                        && theme::button(ui, Some(icon), text, Kind::Secondary)
                            .on_hover_text("Pausing lets the chapter downloading now finish")
                            .clicked()
                    {
                        this.downloads.set_paused(!paused);
                    }
                });
            });
            ui.add_space(8.0);
            if this.downloads.paused() {
                ui.label(RichText::new("Paused: nothing new starts until you resume.").color(theme::NEW).small());
                ui.add_space(6.0);
            }
            match &snap.active {
                Some((path, done, total)) => {
                    egui::Frame::NONE.fill(theme::SURFACE2).corner_radius(CornerRadius::same(10)).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label(this, path)).strong().color(theme::TEXT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let t = if *total > 0 { format!("{done} / {total} pages") } else { "Starting".to_owned() };
                                ui.label(RichText::new(t).color(theme::ACCENT_TEXT).small());
                            });
                        });
                        let p = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                        ui.painter().rect_filled(bar, CornerRadius::same(3), theme::BORDER);
                        ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * p, 6.0)), CornerRadius::same(3), theme::ACCENT_TEXT);
                        if theme::button(ui, None, "Cancel", Kind::Ghost).clicked() {
                            this.downloads.remove(std::slice::from_ref(path));
                        }
                    });
                }
                None if snap.queue.is_empty() && snap.failed.is_empty() => {
                    ui.label(RichText::new("Nothing downloading. A series' Download unread button, or a chapter's menu, saves chapters for reading offline.").color(theme::MUTED).small());
                }
                None => {}
            }
            if !snap.queue.is_empty() {
                ui.add_space(10.0);
                theme::section_label(ui, &format!("Waiting · {}", snap.queue.len()));
                let limit = if compact { 6 } else { usize::MAX };
                for path in snap.queue.iter().take(limit) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label(this, path)).color(theme::TEXT2));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::icon_button_colored(ui, Icon::Close, "Remove from the queue", theme::FAINT, 24.0).clicked() {
                                this.downloads.remove(std::slice::from_ref(path));
                            }
                        });
                    });
                }
                if snap.queue.len() > limit {
                    ui.label(RichText::new(format!("and {} more", snap.queue.len() - limit)).color(theme::FAINT).small());
                }
            }
            if !snap.failed.is_empty() {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("FAILED · {}", snap.failed.len())).size(11.5).strong().color(theme::ERR));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, None, "Retry all", Kind::Ghost).clicked() {
                            this.downloads.enqueue(snap.failed.iter().map(|f| f.0.clone()));
                        }
                    });
                });
                for (path, error) in &snap.failed {
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(42, 23, 22))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(90, 42, 39)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(label(this, path)).strong().color(theme::TEXT));
                            ui.label(RichText::new(error).color(Color32::from_rgb(230, 178, 170)).small());
                            ui.horizontal(|ui| {
                                if theme::button(ui, None, "Retry", Kind::Secondary).clicked() {
                                    this.downloads.enqueue([path.clone()]);
                                }
                                if theme::button(ui, None, "Dismiss", Kind::Ghost).clicked() {
                                    this.downloads.remove(std::slice::from_ref(path));
                                }
                            });
                        });
                    ui.add_space(4.0);
                }
            }
            ui.add_space(12.0);
            theme::rule(ui);
            ui.add_space(8.0);
            if compact {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("On this computer: {} chapters", snap.done.len())).color(theme::MUTED).small());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.link(RichText::new("Manage").small()).clicked() {
                            this.switch_tab(Tab::Downloads);
                        }
                    });
                });
            }
            let mut auto = this.auto_download_new;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Download new chapters that checks find").color(theme::TEXT2));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::switch(ui, &mut auto).changed() {
                        actions.push(Action::ToggleAutoDownload);
                    }
                });
            });
            let mut delete = this.delete_after_read;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Delete downloads once read").color(theme::TEXT2));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::switch(ui, &mut delete).changed() {
                        actions.push(Action::ToggleDeleteAfterRead);
                    }
                });
            });
        };
        if compact {
            theme::card(ui, |ui| body(ui, self, actions));
        } else {
            body(ui, self, actions);
        }
    }

    // --------------------------------------------------------------- browse

    pub(super) fn modern_browse(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let side = 210.0;
        ui.horizontal_top(|ui| {
            let h = ui.available_height();
            ui.allocate_ui_with_layout(vec2(side, h), Layout::top_down(Align::Min), |ui| {
                ui.set_width(side);
                self.sources_list(ui);
            });
            ui.add_space(20.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::top_down(Align::Min), |ui| {
                if self.search_all.is_some() {
                    self.search_all_ui(ui, actions);
                } else {
                    self.browse_results(ui, actions);
                }
            });
        });
    }

    fn sources_list(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let searching = self.search_all.is_some();
        if nav_item(ui, Some(Icon::Search), None, "Search every source", Trailing::None, searching).clicked() && !searching {
            self.search_all = Some(SearchAll { query: String::new(), request: 0, found: Vec::new() });
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            theme::section_label(ui, "Sources");
        });
        let broken = crate::health::current();
        for (i, s) in sources::all().iter().enumerate() {
            // A breakage the user hasn't dismissed (here or on its banner).
            let issue = broken
                .iter()
                .find(|b| (b.source == s.name() || b.source == s.id()) && !self.dismissed.contains(&(b.source.clone(), b.at)));
            let trailing = if issue.is_some() { Trailing::Badge("Not working".into(), Color32::from_rgb(74, 34, 30), theme::ERR) } else { Trailing::None };
            let on = !searching && self.browse.source == i;
            let icon = sources::icons::get(ui.ctx(), s).map(|t| t.id());
            let mut resp = nav_row(ui, Lead::Site(icon), s.name(), trailing, on);
            if let Some(b) = issue {
                resp = resp.on_hover_text(format!(
                    "Vertika couldn't read this site the last time it tried, so the site may have changed                      and Vertika may need an update for it.

{}

Right-click to hide this.",
                    b.error
                ));
                let key = (b.source.clone(), b.at);
                resp.context_menu(|ui| {
                    if ui.button("Hide this warning").clicked() {
                        self.dismissed.insert(key);
                        ui.close();
                    }
                });
            }
            if resp.clicked() {
                self.search_all = None;
                if self.browse.source != i {
                    self.browse.source = i;
                    self.browse.query.clear();
                    self.browse_load(None);
                }
            }
        }
        ui.add_space(10.0);
        if theme::button(ui, Some(Icon::Refresh), "Check all sources", Kind::Ghost)
            .on_hover_text("Tries each site's list, search, a series and a chapter, to spot sites that changed")
            .clicked()
            && !self.checking_sources
        {
            self.checking_sources = true;
            self.status = Some("Checking sources".to_owned());
            self.spawn_request(|| Done::SourceCheck(sources::check_all()));
        }
    }

    fn browse_results(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let all = sources::all();
        let source = all[self.browse.source].clone();
        ui.horizontal(|ui| {
            theme::title(ui, source.name());
            ui.add_space(8.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.browse.query).id_salt("browse_query")
                    .hint_text(format!("Search {}", source.name()))
                    .desired_width((ui.available_width() - 260.0).clamp(160.0, 420.0))
                    .margin(vec2(10.0, 8.0)),
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let query = self.browse.query.trim().to_owned();
            if (enter || theme::button(ui, Some(Icon::Search), "Search", Kind::Secondary).clicked()) && !query.is_empty() {
                self.browse_load(Some(query));
            }
            if let Some(q) = self.browse.shown_query.clone() {
                let entry = (source.id().to_owned(), q);
                if !self.browse.saved.contains(&entry) && theme::button(ui, None, "Save search", Kind::Ghost).clicked() {
                    self.browse.saved.push(entry);
                    self.save_searches();
                }
            }
            if self.browse.loading {
                ui.spinner();
            }
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            if theme::chip(ui, source.popular_label(), self.browse.shown_query.is_none()).clicked() {
                self.browse.query.clear();
                self.browse_load(None);
            }
            let source_id = source.id().to_owned();
            let mine: Vec<String> = self.browse.saved.iter().filter(|(s, _)| *s == source_id).map(|(_, q)| q.clone()).collect();
            if !mine.is_empty() {
                ui.label(RichText::new("Saved:").color(theme::FAINT).small());
            }
            for q in mine {
                let on = self.browse.shown_query.as_deref() == Some(q.as_str());
                let chip = theme::chip(ui, &q, on).on_hover_text("Right-click to forget");
                if chip.clicked() {
                    self.browse.query = q.clone();
                    self.browse_load(Some(q.clone()));
                }
                chip.context_menu(|ui| {
                    if ui.button("Forget this search").clicked() {
                        self.browse.saved.retain(|e| *e != (source_id.clone(), q.clone()));
                        self.save_searches();
                        ui.close();
                    }
                });
            }
            ui.add_space(12.0);
            if ui.checkbox(&mut self.browse.hide_in_library, "Hide series in my library").changed() {
                let _ = db::set_setting(&self.conn, "browse_hide_in_library", if self.browse.hide_in_library { "1" } else { "0" });
            }
        });
        if !self.browse.loaded && !self.browse.loading {
            self.browse_load(None);
        }
        ui.add_space(12.0);
        if let Some(e) = self.browse.error.clone() {
            warning(ui, |ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("This source could not be reached").strong().color(theme::WARN_TEXT));
                    ui.label(RichText::new(e).color(theme::WARN_DETAIL).small());
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if theme::button(ui, None, "Try again", Kind::Primary).clicked() {
                        let q = self.browse.shown_query.clone();
                        self.browse_load(q);
                    }
                });
            });
            return;
        }
        if self.browse.loaded && !self.browse.loading && self.browse.results.is_empty() {
            ui.label(RichText::new("Nothing found.").color(theme::MUTED));
            return;
        }
        if self.browse.loading && self.browse.results.is_empty() {
            // Blank cards where the results will be, rather than the last
            // source's.
            let gap = 16.0;
            let avail = ui.available_width() - 8.0;
            let cols = ((avail + gap) / (140.0 + gap)).floor().max(2.0) as usize;
            let w = ((avail - gap * (cols - 1) as f32) / cols as f32).floor();
            let rows = ((ui.available_height() / (w * 1.5 + 42.0)).ceil() as usize).clamp(1, 4);
            for _ in 0..rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for _ in 0..cols {
                        let (r, _) = ui.allocate_exact_size(vec2(w, w * 1.5 + 30.0), Sense::hover());
                        let cover = Rect::from_min_size(r.min, vec2(w, w * 1.5));
                        ui.painter().rect_filled(cover, CornerRadius::same(8), theme::SURFACE);
                        let line = Rect::from_min_size(pos2(r.left(), cover.bottom() + 10.0), vec2(w * 0.7, 10.0));
                        ui.painter().rect_filled(line, CornerRadius::same(4), theme::SURFACE);
                    }
                });
                ui.add_space(12.0);
            }
            return;
        }
        let results: Vec<SeriesInfo> = self
            .browse
            .results
            .iter()
            .filter(|r| !self.browse.hide_in_library || !self.browse.in_library.contains(&r.key))
            .cloned()
            .collect();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let gap = 16.0;
            let avail = ui.available_width() - 8.0;
            let cols = ((avail + gap) / (140.0 + gap)).floor().max(2.0) as usize;
            let w = ((avail - gap * (cols - 1) as f32) / cols as f32).floor();
            for row in results.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for r in row {
                        self.modern_result_card(ui, r, w, actions);
                    }
                });
                ui.add_space(12.0);
            }
            if self.browse.has_next && !self.browse.results.is_empty() {
                ui.vertical_centered(|ui| {
                    if self.browse.loading {
                        ui.spinner();
                    } else {
                        let more = theme::button(ui, None, "Load more", Kind::Secondary);
                        if more.clicked() || ui.is_rect_visible(more.rect) {
                            self.browse_page(self.browse.page + 1);
                        }
                    }
                });
            }
            ui.add_space(24.0);
        });
    }

    fn modern_result_card(&mut self, ui: &mut Ui, r: &SeriesInfo, w: f32, actions: &mut Vec<Action>) {
        let cover_h = (w * 1.5).round();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, cover_h + 30.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let cover = Rect::from_min_size(rect.min, vec2(w, cover_h));
        let tex = r.cover.as_deref().and_then(|url| self.thumb(url));
        let id = r.key.bytes().fold(0i64, |h, b| h.wrapping_mul(31).wrapping_add(b as i64));
        paint_cover(ui, cover, tex, id, &r.title, 8);
        let inside = self.browse.in_library.contains(&r.key);
        let busy = self.browse.opening.as_deref() == Some(r.key.as_str()) || self.browse.adding.contains(&r.key);
        let painter = ui.painter_at(rect.expand(3.0));
        if ui.rect_contains_pointer(cover) {
            painter.rect_stroke(cover, CornerRadius::same(8), Stroke::new(2.0, theme::ACCENT), StrokeKind::Outside);
        }
        if inside {
            let at = cover.min + vec2(8.0, 8.0);
            let b = theme::paint_badge(&painter, at, "    In library", Color32::from_black_alpha(190), Color32::from_rgb(159, 217, 182));
            theme::paint_icon(&painter, Rect::from_center_size(pos2(b.left() + 12.0, b.center().y), vec2(11.0, 11.0)), Icon::Check, theme::OK);
        }
        let (icon, text) = if inside { (Icon::Close, "Remove") } else { (Icon::Plus, "Add") };
        let label = painter.layout_no_wrap(text.to_owned(), FontId::proportional(12.5), Color32::WHITE);
        let pill_w = (27.0 + label.size().x + 12.0).ceil();
        let add = Rect::from_min_size(pos2(cover.right() - pill_w - 8.0, cover.bottom() - 40.0), vec2(pill_w, 30.0));
        let add_resp = ui.interact(add, ui.scope_id().with(("radd", &r.key)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        if busy {
            painter.rect_filled(cover, CornerRadius::same(8), Color32::from_black_alpha(140));
            egui::Spinner::new().paint_at(ui, Rect::from_center_size(cover.center(), vec2(28.0, 28.0)));
        } else {
            let fill = if add_resp.hovered() { Color32::from_black_alpha(250) } else { Color32::from_black_alpha(200) };
            painter.rect_filled(add, CornerRadius::same(15), fill);
            theme::paint_icon(&painter, Rect::from_center_size(pos2(add.left() + 16.0, add.center().y), vec2(12.0, 12.0)), icon, Color32::WHITE);
            painter.galley(pos2(add.left() + 27.0, add.center().y - label.size().y / 2.0), label, Color32::WHITE);
        }
        painter.galley(pos2(rect.left(), cover.bottom() + 8.0), truncated(&painter, &r.title, FontId::proportional(13.0), theme::TEXT, w), theme::TEXT);
        if add_resp.on_hover_text(if inside { "Remove from library" } else { "Add to library" }).clicked() {
            self.toggle_result(r);
        } else if resp.clicked() {
            self.open_result(r, actions);
        }
    }

    /// Searching every source at once: one block of results per source.
    fn search_all_ui(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let all = sources::all();
        let mut start = None;
        ui.horizontal(|ui| {
            theme::title(ui, "Search every source");
            ui.add_space(8.0);
            if let Some(s) = &mut self.search_all {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut s.query).id_salt("sources_search")
                        .hint_text("A title")
                        .desired_width((ui.available_width() - 120.0).clamp(160.0, 420.0))
                        .margin(vec2(10.0, 8.0)),
                );
                if s.request == 0 && s.query.is_empty() {
                    r.request_focus();
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (enter || theme::button(ui, Some(Icon::Search), "Search", Kind::Primary).clicked()) && !s.query.trim().is_empty() {
                    start = Some(s.query.trim().to_owned());
                }
            }
        });
        if let Some(q) = start {
            self.start_search_all(q);
        }
        ui.add_space(12.0);
        let Some(s) = &self.search_all else { return };
        if s.request == 0 {
            ui.label(RichText::new("Every source is searched at once; results appear as each site answers.").color(theme::MUTED));
            return;
        }
        let found = s.found.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width() - 8.0);
            for (i, f) in found.iter().enumerate() {
                let source = all[i].clone();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(source.name()).size(15.0).strong().color(theme::TEXT));
                    match f {
                        None => {
                            ui.spinner();
                        }
                        Some(Err(e)) => {
                            ui.add(egui::Label::new(RichText::new(e).color(theme::ERR).small()).truncate()).on_hover_text(e);
                        }
                        Some(Ok(list)) if list.is_empty() => {
                            ui.label(RichText::new("Not found").color(theme::FAINT).small());
                        }
                        Some(Ok(list)) => {
                            ui.label(RichText::new(format!("{} found", list.len())).color(theme::FAINT).small());
                        }
                    }
                });
                if let Some(Ok(list)) = f {
                    for r in list.iter().take(6) {
                        self.search_all_row(ui, i, r, actions);
                    }
                }
                ui.add_space(12.0);
            }
        });
    }

    fn start_search_all(&mut self, query: String) {
        let all = sources::all();
        let request = self.search_all.as_ref().map_or(1, |s| s.request + 1);
        self.search_all = Some(SearchAll { query: query.clone(), request, found: vec![None; all.len()] });
        for (i, source) in all.iter().enumerate() {
            let (source, query) = (source.clone(), query.clone());
            self.spawn_request(move || {
                let res = source.search(&query, 1).map(|l| l.series).map_err(|e| with_source(source.name(), &e));
                if res.is_ok() {
                    crate::health::resolve(source.name());
                }
                Done::SearchAll {
                    request,
                    source: i,
                    result: res,
                }
            });
        }
    }

    fn search_all_row(&mut self, ui: &mut Ui, source_index: usize, r: &SeriesInfo, actions: &mut Vec<Action>) {
        let source = sources::all()[source_index].clone();
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(8), theme::SURFACE2);
        }
        let thumb = Rect::from_min_size(rect.min + vec2(8.0, 5.0), vec2(35.0, 52.0));
        let tex = r.cover.as_deref().and_then(|url| self.thumb_from(source.clone(), url));
        let id = r.key.bytes().fold(0i64, |h, b| h.wrapping_mul(31).wrapping_add(b as i64));
        paint_cover(ui, thumb, tex, id, &r.title, 5);
        let known = db::series_by_path(&self.conn, &sources::path_for(source.id(), &r.key)).ok().flatten();
        let in_library = known.and_then(|id| self.series_by_id(id)).is_some_and(|s: SeriesRow| s.in_library);
        let x = thumb.right() + 14.0;
        let painter = ui.painter();
        painter.galley(pos2(x, rect.top() + 12.0), truncated(painter, &r.title, FontId::proportional(14.0), theme::TEXT, rect.right() - 120.0 - x), theme::TEXT);
        let sub = if in_library { "In your library" } else { "Click to open" };
        painter.text(pos2(x, rect.top() + 36.0), egui::Align2::LEFT_TOP, sub, FontId::proportional(12.0), if in_library { theme::OK } else { theme::FAINT });
        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            match known {
                Some(id) => actions.push(Action::ShowSeries(id)),
                None if self.browse.opening.is_none() => {
                    self.browse.opening = Some(r.key.clone());
                    self.fetch_details(source, r.key.clone(), true);
                }
                None => {}
            }
        }
    }
}

/// An amber notice box: `add` lays out its text and buttons in a row.
fn warning(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(theme::WARN_BG)
        .stroke(Stroke::new(1.0, theme::WARN_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                theme::paint_icon(ui.painter(), r, Icon::Alert, theme::NEW);
                add(ui);
            });
        });
}

/// The × that takes a series out of the history, shown while the pointer is
/// over its row or card. True when clicked.
pub(super) fn forget_button(ui: &mut Ui, r: Rect, row_hovered: bool, id: (&'static str, Id)) -> bool {
    let resp = ui.interact(r, ui.scope_id().with(id), Sense::click());
    if !(row_hovered || resp.hovered()) {
        return false;
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Remove from history (until you read it again)");
    if resp.hovered() {
        ui.painter().circle_filled(r.center(), r.width() / 2.0, theme::RAISED);
    }
    theme::paint_icon(ui.painter(), r.shrink(r.width() * 0.28), Icon::Close, if resp.hovered() { theme::TEXT } else { theme::FAINT });
    resp.clicked()
}
