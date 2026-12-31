//! The modern layout's library screens: the title bar with search, the side
//! menu (screens, categories and genres), the library and a series.
//! Updates, history, downloads and browse are in `modern_feeds`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, TextureId, Ui, pos2, vec2,
};

use super::{Action, Library, Show, Sort, Tab, ago};
use crate::db::{self, ChapterRow, Id, SeriesRow};
use crate::downloads::Status;
use crate::source::Chapter;
use crate::sources;
use crate::theme::{self, Icon, Kind};

/// Width of the side menu.
pub(super) const RAIL_W: f32 = 220.0;

/// What sits at the right end of a side menu item.
pub(super) enum Trailing {
    None,
    Faint(String),
    Badge(String, Color32, Color32),
    Accent(String),
    Key(String),
}

/// What sits at the left end of a side menu item.
pub(super) enum Lead {
    None,
    Icon(Icon),
    Dot(Color32),
    /// A site's icon; its first letter until the icon has loaded (or when
    /// it has none).
    Site(Option<TextureId>),
}

/// One side menu item: an icon (or a coloured dot), a label and a count.
pub(super) fn nav_item(ui: &mut Ui, icon: Option<Icon>, dot: Option<Color32>, label: &str, trailing: Trailing, selected: bool) -> Response {
    let lead = match (icon, dot) {
        (Some(i), _) => Lead::Icon(i),
        (None, Some(c)) => Lead::Dot(c),
        (None, None) => Lead::None,
    };
    nav_row(ui, lead, label, trailing, selected)
}

pub(super) fn nav_row(ui: &mut Ui, lead: Lead, label: &str, trailing: Trailing, selected: bool) -> Response {
    let icon = match lead {
        Lead::Icon(i) => Some(i),
        _ => None,
    };
    let h = if icon.is_some() { 38.0 } else { 32.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(8), theme::RAISED);
    } else if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), theme::SURFACE2);
    }
    let fg = if selected { Color32::WHITE } else { theme::TEXT2 };
    let mut x = rect.left() + 12.0;
    if let Some(i) = icon {
        theme::paint_icon(painter, Rect::from_center_size(pos2(x + 9.0, rect.center().y), vec2(18.0, 18.0)), i, fg);
        x += 30.0;
    } else if let Lead::Dot(c) = lead {
        painter.circle_filled(pos2(x + 4.0, rect.center().y), 4.0, c);
        x += 18.0;
    } else if let Lead::Site(tex) = lead {
        let r = Rect::from_center_size(pos2(x + 9.0, rect.center().y), vec2(18.0, 18.0));
        match tex {
            Some(t) => {
                egui::Image::new((t, r.size())).corner_radius(4).paint_at(ui, r);
            }
            None => {
                painter.rect_filled(r, CornerRadius::same(4), theme::ACCENT_SOFT);
                let letter = label.chars().next().unwrap_or('?').to_uppercase().to_string();
                painter.text(r.center(), egui::Align2::CENTER_CENTER, letter, FontId::proportional(11.0), theme::ACCENT_TEXT);
            }
        }
        x += 28.0;
    }
    let font = FontId::proportional(if icon.is_some() { 14.0 } else { 13.0 });
    let right = match &trailing {
        Trailing::None => rect.right() - 10.0,
        Trailing::Faint(t) | Trailing::Accent(t) => {
            let color = if matches!(trailing, Trailing::Accent(_)) { theme::ACCENT_TEXT } else { theme::FAINT };
            let g = painter.layout_no_wrap(t.clone(), FontId::proportional(12.0), color);
            let at = pos2(rect.right() - 10.0 - g.size().x, rect.center().y - g.size().y / 2.0);
            let left = at.x;
            painter.galley(at, g, color);
            left - 8.0
        }
        Trailing::Badge(t, fill, text) => {
            let g = painter.layout_no_wrap(t.clone(), FontId::proportional(11.5), *text);
            let r = Rect::from_min_size(pos2(rect.right() - 10.0 - g.size().x - 14.0, rect.center().y - 10.0), vec2(g.size().x + 14.0, 20.0));
            painter.rect_filled(r, CornerRadius::same(10), *fill);
            painter.galley(r.center() - g.size() / 2.0, g, *text);
            r.left() - 8.0
        }
        Trailing::Key(k) => {
            let g = painter.layout_no_wrap(k.clone(), FontId::monospace(11.0), theme::TEXT2);
            let r = Rect::from_min_size(pos2(rect.right() - 10.0 - g.size().x - 10.0, rect.center().y - 10.0), vec2(g.size().x + 10.0, 20.0));
            painter.rect(r, CornerRadius::same(4), theme::RAISED, Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
            painter.galley(r.center() - g.size() / 2.0, g, theme::TEXT2);
            r.left() - 8.0
        }
    };
    let g = truncated(painter, label, font, fg, right - x);
    painter.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
    resp
}

/// One line of text cut to `width` with an ellipsis.
pub(super) fn truncated(painter: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    painter.layout_job(job)
}

/// A band across a cover for a series completed, on hiatus or cancelled, a little below
/// the middle (clear of the badges at the top and the buttons and progress
/// bar at the bottom).
pub(super) fn paint_status_banner(painter: &egui::Painter, cover: Rect, status: db::SeriesStatus) {
    if !status.banner() {
        return;
    }
    let h = (cover.width() * 0.14).clamp(16.0, 30.0);
    let band = Rect::from_center_size(pos2(cover.center().x, cover.top() + cover.height() * 0.72), vec2(cover.width(), h));
    let fill = match status {
        db::SeriesStatus::Completed => Color32::from_rgba_unmultiplied(38, 128, 74, 234),
        db::SeriesStatus::Hiatus => Color32::from_rgba_unmultiplied(58, 82, 150, 232),
        _ => Color32::from_rgba_unmultiplied(172, 44, 44, 236),
    };
    painter.rect_filled(band, CornerRadius::ZERO, fill);
    // Dark edges keep it apart from a cover of the same colour.
    let edge = egui::Stroke::new(1.0, Color32::from_black_alpha(150));
    painter.hline(band.x_range(), band.top(), edge);
    painter.hline(band.x_range(), band.bottom(), edge);
    painter.text(band.center(), egui::Align2::CENTER_CENTER, status.name().to_uppercase(), FontId::proportional(h * 0.56), Color32::WHITE);
}

/// A cover, or a coloured card with the title's initials when there is none.
pub(super) fn paint_cover(ui: &Ui, rect: Rect, tex: Option<TextureId>, id: Id, title: &str, radius: u8) {
    match tex {
        Some(t) => {
            egui::Image::new((t, rect.size())).corner_radius(radius).paint_at(ui, rect);
        }
        None => {
            ui.painter().rect_filled(rect, CornerRadius::same(radius), theme::placeholder(id));
            let initials: String = title
                .split_whitespace()
                .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
                .take(2)
                .flat_map(char::to_uppercase)
                .collect();
            let size = (rect.width() * 0.28).clamp(10.0, 44.0);
            ui.painter().text(
                rect.left_bottom() + vec2(rect.width() * 0.08, -rect.height() * 0.04),
                egui::Align2::LEFT_BOTTOM,
                initials,
                FontId::proportional(size),
                Color32::from_white_alpha(80),
            );
        }
    }
}

/// A small clickable icon at `rect` inside a painted row.
pub(super) fn row_icon(ui: &mut Ui, rect: Rect, id: egui::Id, icon: Icon, tip: &str, color: Color32) -> Response {
    let resp = ui.interact(rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(7), theme::RAISED);
    }
    let c = if resp.hovered() { theme::TEXT } else { color };
    theme::paint_icon(ui.painter(), Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), icon, c);
    resp.on_hover_text(tip)
}

/// A check box painted at `rect` (a list's selection).
pub(super) fn paint_check(painter: &egui::Painter, rect: Rect, on: bool, on_dark: bool) {
    if on {
        painter.rect_filled(rect, CornerRadius::same(5), theme::ACCENT);
        theme::paint_icon(painter, rect.shrink(2.0), Icon::Check, Color32::WHITE);
    } else {
        let c = if on_dark { Color32::WHITE } else { theme::MUTED };
        painter.rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.6, c), StrokeKind::Inside);
    }
}

fn source_name(s: &SeriesRow) -> String {
    match s.source.as_deref() {
        Some(id) => sources::get(id).map_or(id.to_owned(), |x| x.name().to_owned()),
        None => "Local".to_owned(),
    }
}

impl Library {
    /// The modern layout's library screens. `series` is the series screen's
    /// series, if it is open.
    pub fn modern_ui(&mut self, ui: &mut Ui, series: Option<Id>) -> Vec<Action> {
        let mut actions = Vec::new();
        self.migration_window(&ui.ctx().clone());
        self.cover_editor_window(&ui.ctx().clone());
        self.duplicate_window(&ui.ctx().clone(), &mut actions);
        if let Some(id) = self.show.take() {
            actions.push(Action::ShowSeries(id));
            if series.is_some() {
                return actions;
            }
        }
        if let Some(id) = series
            && !self.prepare_series(id)
        {
            actions.push(Action::ShowLibrary);
            return actions;
        }
        self.modern_top_bar(ui, &mut actions);
        self.status_toast(&ui.ctx().clone());
        self.rail(ui, &mut actions, series.is_some());
        let frame = egui::Frame::NONE.fill(theme::BG).inner_margin(egui::Margin { left: 28, right: 20, top: 18, bottom: 0 });
        egui::CentralPanel::no_frame().frame(frame).show(ui, |ui| match series {
            Some(id) => self.modern_series(ui, id, &mut actions),
            None => match self.tab {
                Tab::Library => self.modern_library(ui, &mut actions),
                Tab::Updates => self.modern_updates(ui, &mut actions),
                Tab::History => self.modern_history(ui, &mut actions),
                Tab::Browse => self.modern_browse(ui, &mut actions),
                Tab::Downloads => self.modern_downloads(ui, &mut actions),
            },
        });
        actions
    }

    /// Switches screen, with what each screen does on entering or leaving.
    pub(super) fn switch_tab(&mut self, tab: Tab) {
        if self.tab == Tab::Browse && tab != Tab::Browse {
            self.drop_thumbs();
        }
        if tab == Tab::Updates && self.tab != Tab::Updates {
            self.updates_seen_before = self.updates_seen();
            self.mark_updates_seen();
        }
        self.tab = tab;
    }

    /// Loads a series for its screen (refreshing an online one's chapter
    /// list when it opens). False if it doesn't exist.
    fn prepare_series(&mut self, id: Id) -> bool {
        if self.open_series.as_ref().is_none_or(|(s, _, _)| s.id != id) {
            self.cancel_selection();
            self.chapter_query.clear();
            self.description_open = false;
            self.load_series(id);
            let online = self.open_series.as_ref().and_then(|(s, _, _)| {
                let source = sources::get(s.source.as_deref()?)?;
                let key = sources::parse_path(&s.path.to_string_lossy())?.1;
                Some((source, key))
            });
            if let Some((source, key)) = online {
                self.refreshing = Some(id);
                self.fetch_details(source, key);
            }
        }
        self.open_series.is_some()
    }

    // ------------------------------------------------------------ title bar

    fn modern_top_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let frame = egui::Frame::NONE.fill(theme::RAIL).inner_margin(egui::Margin { left: 10, right: 0, top: 0, bottom: 0 });
        egui::Panel::top("modern_top").frame(frame).show(ui, |ui| {
            let h = super::chrome::BAR_H + 4.0;
            let bar = Rect::from_min_size(ui.max_rect().min, vec2(ui.max_rect().width(), h));
            super::chrome::drag_area(ui, bar);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::left_to_right(Align::Center), |ui| {
                // The V: a click hides or shows the side menu, a right-click
                // opens Vertika's menu.
                let logo = super::chrome::logo(ui.ctx());
                let button = egui::Button::image(egui::Image::new(&logo).fit_to_exact_size(vec2(28.0, 28.0))).frame(false);
                let resp = ui.add(button).on_hover_text(if self.rail_hidden {
                    "Show the side menu (right-click: menu)"
                } else {
                    "Hide the side menu (right-click: menu)"
                });
                if resp.clicked() {
                    self.rail_hidden = !self.rail_hidden;
                    let _ = db::set_setting(&self.conn, "rail_hidden", if self.rail_hidden { "1" } else { "0" });
                }
                resp.context_menu(|ui| self.main_menu(ui, actions));
                ui.add_space(if self.rail_hidden { 12.0 } else { RAIL_W - 50.0 });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    super::chrome::window_buttons(ui);
                    ui.add_space(6.0);
                    if self.scanning {
                        ui.label(RichText::new("Scanning folders").color(theme::MUTED));
                        ui.spinner();
                    }
                });
            });
            self.breakage_banner(ui);
            if !crate::health::current().iter().all(|b| self.dismissed.contains(&(b.source.clone(), b.at))) {
                ui.add_space(6.0);
            }
        });
    }

    /// The last message (`status`) as a card at the bottom of the window
    /// that goes away by itself: after a few seconds, longer for problems,
    /// and not while the pointer is on it. × closes it at once.
    fn status_toast(&mut self, ctx: &egui::Context) {
        let Some(text) = self.status.clone() else {
            self.status_since = None;
            return;
        };
        let since = match &self.status_since {
            Some((shown, at)) if *shown == text => *at,
            _ => {
                let now = std::time::Instant::now();
                self.status_since = Some((text.clone(), now));
                now
            }
        };
        let failures = !self.update_failures.is_empty();
        let problem = failures || looks_like_problem(&text);
        let life = std::time::Duration::from_secs(if problem { 12 } else { 5 });
        let age = since.elapsed();
        if age >= life {
            self.status = None;
            self.status_since = None;
            return;
        }
        let (fill, border, color) =
            if problem { (theme::WARN_BG, theme::WARN_BORDER, theme::WARN_TEXT) } else { (theme::RAISED, theme::BORDER2, theme::TEXT2) };
        let mut close = false;
        let mut open_log = false;
        let area = egui::Area::new(egui::Id::unique("library_status_toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -22.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(fill)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin { left: 14, right: 6, top: 6, bottom: 6 })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.set_max_width(560.0);
                            let label = egui::Label::new(RichText::new(&text).color(color)).wrap();
                            if failures {
                                let resp = ui.add(label.sense(Sense::click())).on_hover_cursor(CursorIcon::PointingHand);
                                let tip = format!("{}\n\n(Click for details)", self.update_failures.join("\n"));
                                if resp.on_hover_text(tip).clicked() {
                                    open_log = true;
                                }
                            } else {
                                ui.add(label);
                            }
                            if theme::icon_button_colored(ui, Icon::Close, "Close", theme::FAINT, 24.0).clicked() {
                                close = true;
                            }
                        });
                    });
            });
        if open_log {
            self.open_update_failures_log();
        }
        if close {
            self.status = None;
            self.status_since = None;
        } else if area.response.contains_pointer() {
            self.status_since = Some((text, std::time::Instant::now()));
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        } else {
            ctx.request_repaint_after(life - age);
        }
    }

    // ------------------------------------------------------------ side menu

    fn rail(&mut self, ui: &mut Ui, actions: &mut Vec<Action>, in_series: bool) {
        if self.rail_hidden {
            return;
        }
        let frame = egui::Frame::NONE.fill(theme::RAIL).inner_margin(egui::Margin { left: 10, right: 10, top: 14, bottom: 12 });
        egui::Panel::left("modern_rail").resizable(false).exact_size(RAIL_W).frame(frame).show(ui, |ui| {
            let [settings_key, keys_key, open_key, _] = self.menu_keys.clone();
            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if nav_item(ui, Some(Icon::Gear), None, "Settings", Trailing::Key(settings_key), false).clicked() {
                    actions.push(Action::Settings);
                }
                if nav_item(ui, Some(Icon::Keyboard), None, "Shortcuts", Trailing::Key(keys_key), false).clicked() {
                    actions.push(Action::Keys);
                }
                let open = nav_item(ui, Some(Icon::Folder), None, "Open a file", Trailing::Key(open_key), false);
                egui::Popup::menu(&open).show(|ui| {
                    ui.set_min_width(200.0);
                    if ui.button("Archive or image").clicked() {
                        actions.push(Action::OpenFile);
                        ui.close();
                    }
                    if ui.button("Chapter folder").clicked() {
                        actions.push(Action::OpenFolder);
                        ui.close();
                    }
                    ui.label(RichText::new("Or drop one on the window").color(theme::FAINT).small());
                });
                ui.add_space(8.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        self.rail_nav(ui, actions, in_series);
                        // Categories filter the library, so they show with it
                        // (they took other screens back to the library).
                        if self.tab == Tab::Library {
                            ui.add_space(12.0);
                            theme::rule(ui);
                            ui.add_space(10.0);
                            self.rail_categories(ui, actions, in_series);
                        }
                    });
                });
            });
        });
    }

    fn rail_nav(&mut self, ui: &mut Ui, actions: &mut Vec<Action>, in_series: bool) {
        let (pending, _) = self.downloads.pending();
        let filtered = self.category.is_some() || self.genre.is_some();
        let items = [
            (Tab::Library, Icon::Grid, "Library", Trailing::Faint(self.library_count.to_string())),
            (
                Tab::Updates,
                Icon::Bell,
                "Updates",
                match self.updates_unseen {
                    0 => Trailing::None,
                    n => Trailing::Badge(format!("{n} new"), theme::NEW_FILL, theme::NEW_TEXT),
                },
            ),
            (Tab::History, Icon::Clock, "History", Trailing::None),
            (Tab::Browse, Icon::Compass, "Browse", Trailing::None),
            (
                Tab::Downloads,
                Icon::Download,
                "Downloads",
                match pending {
                    0 if self.downloads.paused() => Trailing::Faint("paused".into()),
                    0 => Trailing::None,
                    n => Trailing::Accent(format!("{n} left")),
                },
            ),
        ];
        for (tab, icon, label, trailing) in items {
            let selected = !in_series && self.tab == tab && !(tab == Tab::Library && filtered);
            if nav_item(ui, Some(icon), None, label, trailing, selected).clicked() {
                if tab == Tab::Library && filtered {
                    self.genre = None;
                    if self.category.take().is_some() {
                        self.reload();
                    }
                }
                self.switch_tab(tab);
                if in_series {
                    actions.push(Action::ShowLibrary);
                }
            }
        }
    }

    /// The user's categories, then genres from the series' sources and
    /// files (most series first).
    fn rail_categories(&mut self, ui: &mut Ui, actions: &mut Vec<Action>, in_series: bool) {
        let header = ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            let chevron = if self.categories_folded { Icon::ChevronRight } else { Icon::ChevronDown };
            theme::paint_icon(ui.painter(), r, chevron, theme::FAINT);
            theme::section_label(ui, "Categories");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.categories_folded && theme::icon_button_colored(ui, Icon::Plus, "New category", theme::FAINT, 24.0).clicked() {
                    self.new_category = Some(String::new());
                    self.new_category_focus = true;
                }
            });
        });
        // The heading (not its + button) folds the list away.
        let fold = Rect::from_min_max(header.response.rect.min, pos2(header.response.rect.right() - 30.0, header.response.rect.bottom()));
        let fold = ui.interact(fold, ui.scope_id().with("fold_categories"), Sense::click());
        if fold.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(if self.categories_folded { "Show categories" } else { "Hide categories" }).clicked() {
            self.categories_folded = !self.categories_folded;
            let _ = db::set_setting(&self.conn, "categories_folded", if self.categories_folded { "1" } else { "0" });
        }
        if self.categories_folded {
            // Folded away mid-name: drop it rather than keep it waiting to
            // grab the keyboard whenever the list is shown again.
            self.new_category = None;
            return;
        }
        if let Some(name) = &mut self.new_category {
            let r = ui.add(egui::TextEdit::singleline(name).id_salt("category_name").hint_text("Name, then Enter").desired_width(f32::INFINITY));
            if std::mem::take(&mut self.new_category_focus) {
                r.request_focus();
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let name = name.trim().to_owned();
                if !name.is_empty() {
                    let _ = db::add_category(&self.conn, &name);
                    self.status = Some(format!("Made the category {name}: add series from their menu"));
                }
                self.new_category = None;
                self.reload();
            } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) || r.lost_focus() {
                self.new_category = None;
            }
        }
        const DOTS: [Color32; 5] = [theme::ACCENT_TEXT, theme::OK, Color32::from_rgb(110, 205, 225), theme::ERR, Color32::from_rgb(190, 150, 255)];
        let mut pick: Option<(Option<Id>, Option<String>)> = None;
        for (i, c) in self.categories.clone().iter().enumerate() {
            let n = self.category_counts.get(&c.id).copied().unwrap_or(0);
            let on = self.category == Some(c.id) && !in_series && self.tab == Tab::Library;
            let resp = nav_item(ui, None, Some(DOTS[i % DOTS.len()]), &c.name, Trailing::Faint(n.to_string()), on);
            if resp.clicked() {
                pick = Some((if on { None } else { Some(c.id) }, None));
            }
            resp.context_menu(|ui| {
                if ui.button("Delete category").on_hover_text("Its series stay in the library").clicked() {
                    let _ = db::remove_category(&self.conn, c.id);
                    if self.category == Some(c.id) {
                        self.category = None;
                    }
                    self.reload();
                    ui.close();
                }
            });
        }
        let limit = if self.all_genres { usize::MAX } else { 10 };
        for (g, ids) in self.genres.clone().iter().take(limit) {
            let on = self.genre.as_deref() == Some(g) && !in_series && self.tab == Tab::Library;
            if nav_item(ui, None, Some(theme::BORDER2), g, Trailing::Faint(ids.len().to_string()), on).clicked() {
                pick = Some((None, if on { None } else { Some(g.clone()) }));
            }
        }
        if self.genres.len() > 10 {
            let text = if self.all_genres { "Fewer".to_owned() } else { format!("All {} genres", self.genres.len()) };
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                if theme::button(ui, None, &text, Kind::Ghost).clicked() {
                    self.all_genres = !self.all_genres;
                }
            });
        }
        if self.categories.is_empty() && self.genres.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(12.0);
                ui.set_max_width(RAIL_W - 34.0);
                ui.label(
                    RichText::new("Genres show up here as series are checked for new chapters or scanned (from ComicInfo.xml).")
                        .color(theme::FAINT)
                        .small(),
                );
            });
        }
        if let Some((category, genre)) = pick {
            self.genre = genre;
            if self.category != category {
                self.category = category;
                self.reload();
            }
            self.switch_tab(Tab::Library);
            if in_series {
                actions.push(Action::ShowLibrary);
            }
        }
    }

    // -------------------------------------------------------------- library

    fn shows(&self, s: &SeriesRow, f: Show) -> bool {
        match f {
            Show::All => true,
            Show::Unread => s.unread > 0,
            Show::Downloaded => self.downloaded_series.1.contains(&s.id),
            Show::Online => s.source.is_some(),
            Show::Local => s.source.is_none(),
            Show::Duplicates => self.duplicate_ids.contains(&s.id),
        }
    }

    fn modern_library(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        if self.library_count == 0 {
            self.welcome(ui, actions);
            return;
        }
        // Keyed by what's downloaded, not how many: one chapter deleted and
        // another finished leaves the count alone but not the series.
        let v = self.downloads.done_version();
        if self.downloaded_series.0 != v {
            let snap = self.downloads.snapshot();
            self.downloaded_series = (v, db::series_of_paths(&self.conn, &snap.done).unwrap_or_default());
        }
        let needle = self.search.to_lowercase();
        let in_genre: Option<HashSet<Id>> = self
            .genre
            .as_ref()
            .map(|g| self.genres.iter().find(|x| &x.0 == g).map(|x| x.1.iter().copied().collect()).unwrap_or_default());
        // Borrowed: only the series actually shown are copied below.
        let base: Vec<&SeriesRow> = self
            .series
            .iter()
            .filter(|s| needle.is_empty() || s.title.to_lowercase().contains(&needle))
            .filter(|s| in_genre.as_ref().is_none_or(|ids| ids.contains(&s.id)))
            .collect();
        let counts: Vec<usize> = Show::ALL.iter().map(|f| base.iter().filter(|s| self.shows(s, *f)).count()).collect();
        let n_downloaded = counts[2];
        let n_online = counts[3];
        let n_local = counts[4];
        let n_duplicates = counts[5];

        let is_show_visible = |f: Show| -> bool {
            match f {
                Show::All | Show::Unread => true,
                Show::Downloaded => n_downloaded > 0,
                Show::Online => n_online > 0 && n_local > 0,
                Show::Local => n_local > 0,
                Show::Duplicates => n_duplicates > 0,
            }
        };

        // A choice with nothing under it right now (say, a search matching no
        // downloaded series) shows everything for the moment, but stays the
        // choice: it comes back once there is something to show again.
        let show = if is_show_visible(self.show_filter) { self.show_filter } else { Show::All };

        let mut shown: Vec<SeriesRow> = base.iter().filter(|s| self.shows(s, show)).map(|s| (*s).clone()).collect();
        match self.sort {
            Sort::Title => {}
            Sort::Recent => shown.sort_by_key(|s| std::cmp::Reverse(s.last_read_at)),
            Sort::Updated => shown.sort_by_key(|s| std::cmp::Reverse(s.updated_at)),
        }
        if show == Show::Duplicates {
            // Each series next to its match (stable, so the sort above
            // still orders the copies within a pair).
            shown.sort_by_cached_key(|s| super::title_key(&s.title));
        }
        self.grid_order = shown.iter().map(|s| s.id).collect();
        // Only what's on screen stays picked, so a bulk action never reaches
        // series a filter or search has hidden.
        let on_screen: HashSet<Id> = self.grid_order.iter().copied().collect();
        self.picked.retain(|id| on_screen.contains(id));
        if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) && !ui.ctx().egui_wants_keyboard_input() {
            self.picked.extend(self.grid_order.iter().copied());
        }
        let heading = match (&self.genre, self.category) {
            (Some(g), _) => g.clone(),
            (None, Some(c)) => self.categories.iter().find(|k| k.id == c).map_or("Library".into(), |k| k.name.clone()),
            _ => "Library".to_owned(),
        };
        // Typing a filter keeps the row (its going made the page jump under
        // the filter box); a genre or category is somewhere else to look.
        let filtered = self.genre.is_some() || self.category.is_some();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width() - 8.0);
            if !filtered {
                self.continue_row(ui, actions);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                theme::title(ui, &heading);
                ui.add_space(8.0);
                for (i, f) in Show::ALL.into_iter().enumerate() {
                    if !is_show_visible(f) {
                        continue;
                    }
                    let text = if f == Show::Online || f == Show::Local {
                        f.name().to_owned()
                    } else {
                        format!("{} {}", f.name(), counts[i])
                    };
                    if theme::chip(ui, &text, show == f).clicked() {
                        self.show_filter = f;
                        let _ = db::set_setting(&self.conn, "library_show", f.key());
                    }
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add(
                    egui::TextEdit::singleline(&mut self.search).id_salt("library_filter")
                        .hint_text("Filter by title")
                        .desired_width(220.0)
                        .margin(vec2(10.0, 7.0)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let add = theme::button(ui, Some(Icon::Plus), "Add series", Kind::Primary);
                    egui::Popup::menu(&add).show(|ui| {
                        ui.set_min_width(240.0);
                        if ui.button("Add a library folder").clicked() {
                            actions.push(Action::AddFolder);
                            ui.close();
                        }
                        if ui.button("Find series online (Browse)").clicked() {
                            self.switch_tab(Tab::Browse);
                            ui.close();
                        }
                        if ui.button("Import a Suwayomi or Mihon backup").clicked() {
                            actions.push(Action::ImportBackup);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Open an archive or image").clicked() {
                            actions.push(Action::OpenFile);
                            ui.close();
                        }
                        if ui.button("Open a chapter folder").clicked() {
                            actions.push(Action::OpenFolder);
                            ui.close();
                        }
                        if ui.button("Rescan library folders").clicked() {
                            self.rescan();
                            ui.close();
                        }
                    });
                    match self.updating {
                        Some((done, total)) => {
                            ui.label(RichText::new(format!("Checking {done}/{total}")).color(theme::MUTED));
                            ui.spinner();
                        }
                        None => {
                            let tip = match self.last_update_check() {
                                Some(t) => format!(
                                    "Check every online series for new chapters (completed ones are skipped). Last checked {}.",
                                    ago(Some(t))
                                ),
                                None => "Check every online series for new chapters (completed ones are skipped)".to_owned(),
                            };
                            if theme::button(ui, Some(Icon::Refresh), "Check for new chapters", Kind::Secondary)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                self.update_library();
                            }
                        }
                    }
                    let picking = !self.picked.is_empty();
                    if theme::button(ui, Some(Icon::Check), "Select", if picking { Kind::Selected } else { Kind::Secondary })
                        .on_hover_text("Or Ctrl-click covers; Shift-click selects a range")
                        .clicked()
                    {
                        if picking {
                            self.cancel_selection();
                        } else if let Some(first) = self.grid_order.first() {
                            self.picked.insert(*first);
                            self.pick_anchor = Some(*first);
                        }
                    }
                    let (icon, tip) = if self.list_view { (Icon::Grid, "Show covers") } else { (Icon::List, "Show a list") };
                    if theme::icon_button(ui, icon, tip).clicked() {
                        self.list_view = !self.list_view;
                        let _ = db::set_setting(&self.conn, "library_view", if self.list_view { "list" } else { "grid" });
                    }
                    let before = self.sort;
                    egui::ComboBox::from_id_salt("modern_sort")
                        .selected_text(format!("Sort: {}", self.sort.name()))
                        .show_ui(ui, |ui| {
                            for s in Sort::ALL {
                                ui.selectable_value(&mut self.sort, s, s.name());
                            }
                        });
                    if self.sort != before {
                        let _ = db::set_setting(&self.conn, "library_sort", self.sort.key());
                    }
                });
            });
            if !self.picked.is_empty() {
                ui.add_space(10.0);
                self.modern_picked_bar(ui);
            }
            ui.add_space(14.0);
            if shown.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    let text = match show {
                        Show::Unread => "All caught up: nothing unread here.",
                        Show::Downloaded => "Nothing downloaded here. A series' Download unread button, or a chapter's menu, saves chapters for offline reading.",
                        _ => "No series here.",
                    };
                    ui.label(RichText::new(text).color(theme::MUTED));
                });
                return;
            }
            if self.list_view {
                for s in &shown {
                    self.modern_list_row(ui, s, actions);
                }
            } else {
                let gap = 16.0;
                let avail = ui.available_width();
                let cols = ((avail + gap) / (150.0 + gap)).floor().max(2.0) as usize;
                let w = ((avail - gap * (cols - 1) as f32) / cols as f32).floor();
                for row in shown.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for s in row {
                            self.modern_card(ui, s, w, actions);
                        }
                    });
                    ui.add_space(14.0);
                }
            }
            ui.add_space(24.0);
        });
    }

    /// First run: what Vertika can do, as buttons.
    fn welcome(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(520.0);
            ui.label(RichText::new("Welcome to Vertika").size(26.0).strong().color(theme::TEXT));
            ui.add_space(6.0);
            ui.label(
                RichText::new("Add the folder where your manga and webtoons are kept, or find series on the ten online sources.")
                    .color(theme::MUTED),
            );
            ui.add_space(20.0);
            if theme::sized_button(ui, Some(Icon::Folder), "Add a library folder", Kind::Primary, 42.0).clicked() {
                actions.push(Action::AddFolder);
            }
            ui.add_space(8.0);
            if theme::sized_button(ui, Some(Icon::Compass), "Find series online", Kind::Secondary, 40.0).clicked() {
                self.switch_tab(Tab::Browse);
            }
            ui.add_space(8.0);
            if theme::sized_button(ui, Some(Icon::Download), "Import a Suwayomi or Mihon backup", Kind::Secondary, 40.0).clicked() {
                actions.push(Action::ImportBackup);
            }
            ui.add_space(8.0);
            if theme::sized_button(ui, None, "Open one archive or image", Kind::Ghost, 36.0).clicked() {
                actions.push(Action::OpenFile);
            }
            ui.add_space(16.0);
            ui.label(
                RichText::new("Chapters can be folders of images or comic archives (CBZ, CBR, CB7). You can also drop one on this window.")
                    .color(theme::FAINT)
                    .small(),
            );
        });
    }

    /// The page (counting from 1) and page count of the series' chapter
    /// being read, when it is part-way through one.
    fn reading_progress(&self, series: Id) -> Option<(usize, usize)> {
        let c = &self.recent.get(*self.recent_by_series.get(&series)?)?.chapter;
        let pages = c.page_count? as usize;
        (!c.read && pages > 0).then(|| ((c.progress.0 + 1).min(pages), pages))
    }

    /// Up to four unfinished chapters read within the last week, latest first, one per series.
    fn continue_row(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let items = self.continue_items();
        for r in &items {
            self.ahead.likely(&r.chapter);
        }
        if items.is_empty() {
            return;
        }
        let continue_key = self.menu_keys[3].clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Continue reading").size(16.0).strong().color(theme::TEXT));
            ui.add_space(6.0);
            if !continue_key.is_empty() {
                theme::kbd(ui, &continue_key);
                ui.label(RichText::new("resumes the first one").color(theme::FAINT).small());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, None, "History", Kind::Ghost).clicked() {
                    self.switch_tab(Tab::History);
                }
            });
        });
        ui.add_space(8.0);
        let gap = 12.0;
        let avail = ui.available_width();
        let cols = (((avail + gap) / (250.0 + gap)).floor() as usize).clamp(1, 4);
        let w = ((avail - gap * (cols - 1) as f32) / cols as f32).floor();
        for row in items.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for r in row {
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 84.0), Sense::click());
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let fill = if resp.hovered() { theme::SURFACE2 } else { theme::SURFACE };
                    ui.painter().rect(theme::press_rect(rect, &resp), CornerRadius::same(10), theme::press_fill(fill, &resp), Stroke::new(1.0, Color32::from_rgb(37, 39, 44)), StrokeKind::Inside);
                    let thumb = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(46.0, 64.0));
                    let series = self.series_by_id(r.chapter.series_id);
                    let tex = series.as_ref().and_then(|s| self.cover(s).map(|t| t.id()));
                    paint_cover(ui, thumb, tex, r.chapter.series_id, &r.series_title, 6);
                    let x = thumb.right() + 12.0;
                    let text_w = rect.right() - 54.0 - x;
                    let painter = ui.painter();
                    painter.galley(pos2(x, rect.top() + 14.0), truncated(painter, &r.series_title, FontId::proportional(14.0), theme::TEXT, text_w), theme::TEXT);
                    let (detail, frac) = match r.chapter.page_count {
                        Some(n) if n > 0 => (
                            format!("{} · page {} of {n}", r.chapter.title, r.chapter.progress.0 + 1),
                            (r.chapter.progress.0 + 1) as f32 / n as f32,
                        ),
                        _ => (r.chapter.title.clone(), 0.0),
                    };
                    painter.galley(pos2(x, rect.top() + 36.0), truncated(painter, &detail, FontId::proportional(12.0), theme::MUTED, text_w), theme::MUTED);
                    let bar = Rect::from_min_size(pos2(x, rect.top() + 60.0), vec2(text_w, 4.0));
                    painter.rect_filled(bar, CornerRadius::same(2), theme::BORDER);
                    painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * frac.clamp(0.0, 1.0), 4.0)), CornerRadius::same(2), theme::ACCENT_TEXT);
                    let play = Rect::from_center_size(pos2(rect.right() - 28.0, rect.center().y), vec2(32.0, 32.0));
                    painter.circle_filled(play.center(), if theme::pressed(&resp) { 14.5 } else { 16.0 }, theme::press_fill(theme::ACCENT, &resp));
                    theme::paint_icon(painter, play.shrink(9.0), Icon::Play, Color32::WHITE);
                    let over = ui.rect_contains_pointer(rect);
                    let forget = Rect::from_center_size(pos2(rect.right() - 14.0, rect.top() + 14.0), vec2(20.0, 20.0));
                    if super::modern_feeds::forget_button(ui, forget, over, ("cforget", r.chapter.series_id)) {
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
            ui.add_space(gap);
        }
        ui.add_space(16.0);
    }

    /// What clicking a series does: select it (Ctrl / Shift, or while some
    /// are selected), else open it.
    fn series_clicked(&mut self, s: &SeriesRow, actions: &mut Vec<Action>) {
        let m = self.ctx.input(|i| i.modifiers);
        if m.command || m.shift || !self.picked.is_empty() {
            self.pick(s.id, m);
        } else {
            actions.push(Action::ShowSeries(s.id));
        }
    }

    /// The chapter a series' Continue button opens.
    fn continue_chapter(&self, s: &SeriesRow) -> Option<ChapterRow> {
        let chapters = db::chapters(&self.conn, s.id).unwrap_or_default();
        Self::next_to_read(&chapters).or(chapters.last()).cloned()
    }

    fn continue_series(&self, s: &SeriesRow, actions: &mut Vec<Action>) {
        actions.extend(self.continue_chapter(s).map(Action::OpenChapter));
    }

    /// The pointer is on a series' card: the chapter its Continue button
    /// opens is got ready once the pointer rests.
    fn hover_series(&mut self, s: &SeriesRow) {
        // Series and chapter ids overlap; negative ones are series.
        match self.ahead.rested(-s.id, std::time::Instant::now()) {
            Ok(true) => {
                if let Some(c) = self.continue_chapter(s) {
                    self.ahead.now(&c);
                }
            }
            Ok(false) => {}
            Err(left) => self.ctx.request_repaint_after(left),
        }
    }

    fn modern_card(&mut self, ui: &mut Ui, s: &SeriesRow, w: f32, actions: &mut Vec<Action>) {
        let cover_h = (w * 1.5).round();
        let extra_h = if self.show_titles { 30.0 } else { 0.0 };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, cover_h + extra_h), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let cover = Rect::from_min_size(rect.min, vec2(w, cover_h));
        let tex = self.cover(s).map(|t| t.id());
        paint_cover(ui, cover, tex, s.id, &s.title, 8);
        if let Some(status) = s.shown_status() {
            paint_status_banner(&ui.painter_at(cover), cover, status);
        }
        let over = ui.rect_contains_pointer(cover);
        let picked = self.picked.contains(&s.id);
        let picking = !self.picked.is_empty();
        let painter = ui.painter_at(rect.expand(4.0));
        // How far into the chapter being read (none when no chapter is
        // part-way through).
        if let Some((page, pages)) = self.reading_progress(s.id) {
            let frac = page as f32 / pages as f32;
            let bar = Rect::from_min_max(pos2(cover.left() + 6.0, cover.bottom() - 7.0), pos2(cover.right() - 6.0, cover.bottom() - 4.0));
            painter.rect_filled(bar, CornerRadius::same(2), Color32::from_black_alpha(140));
            painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height())), CornerRadius::same(2), theme::ACCENT_TEXT);
        }
        let check = Rect::from_min_size(cover.min + vec2(8.0, 8.0), vec2(22.0, 22.0));
        let dots = Rect::from_min_size(pos2(cover.right() - 36.0, cover.top() + 6.0), vec2(30.0, 30.0));
        let play = Rect::from_min_max(pos2(cover.left() + 8.0, cover.bottom() - 46.0), pos2(cover.right() - 8.0, cover.bottom() - 12.0));
        let check_resp = ui.interact(check, ui.scope_id().with(("pick", s.id)), Sense::click());
        let dots_resp = ui.interact(dots, ui.scope_id().with(("dots", s.id)), Sense::click());
        let play_resp = if over && !picking { Some(ui.interact(play, ui.scope_id().with(("play", s.id)), Sense::click())) } else { None };
        let menu_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&dots_resp));
        if picked {
            painter.rect_stroke(cover, CornerRadius::same(8), Stroke::new(2.5, theme::ACCENT), StrokeKind::Outside);
        }
        if over || menu_open || picking {
            if !picking {
                painter.rect_filled(cover, CornerRadius::same(8), Color32::from_black_alpha(110));
            }
            painter.rect_filled(check.expand(2.0), CornerRadius::same(6), Color32::from_black_alpha(120));
            paint_check(&painter, check, picked, true);
        } else if s.unread > 0 {
            theme::paint_badge(&painter, cover.min + vec2(8.0, 8.0), &s.unread.to_string(), theme::NEW_FILL, theme::NEW_TEXT);
        }
        if over || menu_open {
            let fill = if dots_resp.hovered() || menu_open { Color32::from_black_alpha(230) } else { Color32::from_black_alpha(160) };
            painter.circle_filled(dots.center(), 14.0, fill);
            theme::paint_icon(&painter, dots.shrink(8.0), Icon::Dots, Color32::WHITE);
        } else if self.downloaded_series.1.contains(&s.id) {
            let c = pos2(cover.right() - 18.0, cover.top() + 18.0);
            painter.circle_filled(c, 11.0, Color32::from_black_alpha(160));
            theme::paint_icon(&painter, Rect::from_center_size(c, vec2(13.0, 13.0)), Icon::Download, theme::OK);
        }
        if let Some(p) = &play_resp {
            let fill = if p.hovered() { Color32::from_rgb(74, 118, 245) } else { theme::ACCENT };
            painter.rect_filled(theme::press_rect(play, p), CornerRadius::same(8), theme::press_fill(fill, p));
            let label = if s.unread == s.chapters { "Start" } else { "Continue" };
            let g = painter.layout_no_wrap(label.to_owned(), FontId::proportional(13.0), Color32::WHITE);
            let total = 12.0 + 6.0 + g.size().x;
            let x = play.center().x - total / 2.0;
            theme::paint_icon(&painter, Rect::from_center_size(pos2(x + 6.0, play.center().y), vec2(12.0, 12.0)), Icon::Play, Color32::WHITE);
            painter.galley(pos2(x + 18.0, play.center().y - g.size().y / 2.0), g, Color32::WHITE);
        }
        if self.show_titles {
            painter.galley(pos2(rect.left(), cover.bottom() + 8.0), truncated(&painter, &s.title, FontId::proportional(13.5), theme::TEXT, w), theme::TEXT);
        }
        egui::Popup::menu(&dots_resp).show(|ui| self.series_menu(ui, s, actions));
        if ui.rect_contains_pointer(cover) {
            self.hover_series(s);
        }
        if check_resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            self.pick(s.id, m);
        } else if play_resp.as_ref().is_some_and(|p| p.clicked()) {
            self.continue_series(s, actions);
        } else if resp.clicked() && !menu_open && !dots_resp.clicked() {
            self.series_clicked(s, actions);
        }
        resp.on_hover_cursor(CursorIcon::PointingHand).context_menu(|ui| self.series_menu(ui, s, actions));
    }

    fn modern_list_row(&mut self, ui: &mut Ui, s: &SeriesRow, actions: &mut Vec<Action>) {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 68.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let picked = self.picked.contains(&s.id);
        let fill = if picked {
            Color32::from_rgb(23, 30, 48)
        } else if resp.hovered() {
            theme::SURFACE2
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        let mut x = rect.left() + 10.0;
        if !self.picked.is_empty() {
            paint_check(ui.painter(), Rect::from_center_size(pos2(x + 9.0, rect.center().y), vec2(18.0, 18.0)), picked, false);
            x += 28.0;
        }
        let thumb = Rect::from_min_size(pos2(x, rect.top() + 6.0), vec2(37.0, 56.0));
        let tex = self.cover(s).map(|t| t.id());
        paint_cover(ui, thumb, tex, s.id, &s.title, 5);
        let x = thumb.right() + 14.0;
        let right = rect.right() - 230.0;
        let painter = ui.painter();
        painter.galley(pos2(x, rect.top() + 14.0), truncated(painter, &s.title, FontId::proportional(14.5), theme::TEXT, right - x), theme::TEXT);
        let mut sub = format!("{} · {} chapters", source_name(s), s.chapters);
        if let Some(status) = s.shown_status().filter(|st| *st != db::SeriesStatus::Ongoing) {
            sub.push_str(&format!(" · {}", status.name()));
        }
        if let Some((page, pages)) = self.reading_progress(s.id) {
            sub.push_str(&format!(" · page {page} of {pages}"));
        }
        if s.last_read_at.is_some() {
            sub.push_str(&format!(" · read {}", ago(s.last_read_at)));
        }
        painter.galley(pos2(x, rect.top() + 38.0), truncated(painter, &sub, FontId::proportional(12.0), theme::FAINT, right - x), theme::FAINT);
        if s.unread > 0 {
            theme::paint_badge(painter, pos2(right + 8.0, rect.center().y - 10.0), &format!("{} unread", s.unread), theme::NEW_FILL, theme::NEW_TEXT);
        }
        let play = Rect::from_min_size(pos2(rect.right() - 128.0, rect.center().y - 16.0), vec2(84.0, 32.0));
        let play_resp = ui.interact(play, ui.scope_id().with(("lplay", s.id)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let pf = if play_resp.hovered() { theme::RAISED } else { theme::SURFACE2 };
        ui.painter().rect(theme::press_rect(play, &play_resp), CornerRadius::same(8), theme::press_fill(pf, &play_resp), Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
        ui.painter().text(play.center(), egui::Align2::CENTER_CENTER, if s.unread == s.chapters { "Start" } else { "Continue" }, FontId::proportional(13.0), theme::TEXT);
        let dots = Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(30.0, 30.0));
        let dots_resp = row_icon(ui, dots, ui.scope_id().with(("ldots", s.id)), Icon::Dots, "More", theme::MUTED);
        egui::Popup::menu(&dots_resp).show(|ui| self.series_menu(ui, s, actions));
        if ui.rect_contains_pointer(rect) {
            self.hover_series(s);
        }
        if play_resp.clicked() {
            self.continue_series(s, actions);
        } else if resp.clicked() {
            self.series_clicked(s, actions);
        }
        resp.context_menu(|ui| self.series_menu(ui, s, actions));
    }

    /// The bar for series selected in the library.
    fn modern_picked_bar(&mut self, ui: &mut Ui) {
        let ids: Vec<Id> = self.picked.iter().copied().collect();
        let rows: Vec<SeriesRow> = self.series.iter().filter(|s| self.picked.contains(&s.id)).cloned().collect();
        selection_frame(ui, |ui| {
            selection_label(ui, ids.len());
            ui.add_space(6.0);
            let chapters = |conn: &rusqlite::Connection| -> Vec<ChapterRow> {
                ids.iter().flat_map(|id| db::chapters(conn, *id).unwrap_or_default()).collect()
            };
            for (label, read) in [("Mark read", true), ("Mark unread", false)] {
                if theme::button(ui, None, label, Kind::Ghost).clicked() {
                    let all: Vec<Id> = chapters(&self.conn).iter().map(|c| c.id).collect();
                    let _ = db::set_read(&self.conn, &all, read);
                    self.cancel_selection();
                    self.reload();
                    return;
                }
            }
            if rows.iter().any(|s| s.source.is_some()) && theme::button(ui, Some(Icon::Download), "Download unread", Kind::Ghost).clicked() {
                let paths: Vec<String> = chapters(&self.conn)
                    .into_iter()
                    .filter(|c| !c.read && Chapter::is_remote_path(&c.path))
                    .map(|c| c.path.to_string_lossy().into_owned())
                    .collect();
                self.status = Some(format!("Downloading {} unread chapters", paths.len()));
                self.downloads.enqueue(paths);
            }
            self.categories_menu(ui, &ids);
            if ids.len() == 1
                && let Some(s) = rows.first()
                && let Some(url) = sources::web_url(&s.path.to_string_lossy())
            {
                if theme::button(ui, None, "View on Browser", Kind::Ghost).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                }
            }
            if theme::button(ui, None, "Remove from library", Kind::Ghost)
                .on_hover_text("Reading progress is kept if you add them again. Files on disk are not touched.")
                .clicked()
            {
                self.remove_from_library(&ids);
                self.status = Some(format!("Removed {} series from the library", ids.len()));
                self.cancel_selection();
                self.reload();
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon_button_colored(ui, Icon::Close, "Done (Esc)", Color32::from_rgb(220, 229, 255), 30.0).clicked() {
                    self.cancel_selection();
                }
                if theme::button(ui, None, "Select all", Kind::Ghost).on_hover_text("Ctrl+A").clicked() {
                    self.picked.extend(self.grid_order.iter().copied());
                }
            });
        });
    }

    // --------------------------------------------------------------- series

    fn modern_series(&mut self, ui: &mut Ui, id: Id, actions: &mut Vec<Action>) {
        let Some((series, chapters, cats)) = self.open_series.clone() else { return };
        let genres = self.open_genres.clone();
        let next = Self::next_to_read(&chapters).cloned();
        if let Some(c) = &next {
            self.ahead.likely(c);
        }
        let paths: Vec<_> = chapters.iter().map(|c| c.path.to_string_lossy()).collect();
        let statuses: Vec<Status> = self.downloads.statuses(paths.iter().map(|p| p.as_ref()));
        let status_by_id: HashMap<Id, usize> = chapters.iter().enumerate().map(|(i, c)| (c.id, i)).collect();
        let downloaded = |c: &ChapterRow| status_by_id.get(&c.id).is_some_and(|&i| statuses[i] == Status::Done);
        let n_downloaded = statuses.iter().filter(|s| **s == Status::Done).count();
        let n_bookmarked = chapters.iter().filter(|c| c.bookmarked).count();
        let filter = self.filter;
        let filter_downloaded = filter.downloaded && n_downloaded > 0;
        let duplicates = if filter.no_duplicates { super::duplicate_chapters(&chapters, downloaded) } else { HashSet::new() };
        let query = self.chapter_query.trim().to_lowercase();
        let number_query = super::chapter_number(&query);
        let mut order: Vec<&ChapterRow> = chapters
            .iter()
            .filter(|c| !filter.unread || !c.read)
            .filter(|c| !filter_downloaded || downloaded(c))
            .filter(|c| !filter.bookmarked || c.bookmarked)
            .filter(|c| !duplicates.contains(&c.id))
            .filter(|c| {
                query.is_empty()
                    || c.title.to_lowercase().contains(&query)
                    || number_query.is_some() && super::chapter_number(&c.title) == number_query
            })
            .collect();
        if self.newest_first {
            order.reverse();
        }
        if self.selecting && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) && !ui.ctx().egui_wants_keyboard_input() {
            self.selected = order.iter().map(|c| c.id).collect();
        }
        let online = series.source.is_some();
        let unread_online: Vec<String> = chapters
            .iter()
            .zip(&statuses)
            .filter(|(c, _)| !filter.no_duplicates || !duplicates.contains(&c.id))
            .filter(|(c, st)| !c.read && online && matches!(st, Status::None | Status::Failed(_)))
            .map(|(c, _)| c.path.to_string_lossy().into_owned())
            .collect();
        egui::ScrollArea::vertical().id_salt(("modern_series", id)).auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width() - 8.0);
            ui.horizontal(|ui| {
                if theme::button(ui, Some(Icon::ChevronLeft), "Library", Kind::Ghost).on_hover_text("Esc").clicked() {
                    actions.push(Action::ShowLibrary);
                }
                ui.label(RichText::new("›").color(theme::FAINT));
                ui.label(RichText::new(&series.title).color(theme::TEXT2));
            });
            ui.add_space(14.0);
            ui.horizontal_top(|ui| {
                let (cover, _) = ui.allocate_exact_size(vec2(172.0, 258.0), Sense::hover());
                let tex = self.cover(&series).map(|t| t.id());
                paint_cover(ui, cover, tex, series.id, &series.title, 10);
                if let Some(status) = series.shown_status() {
                    paint_status_banner(ui.painter(), cover, status);
                }
                let over_cover = ui.rect_contains_pointer(cover);
                let btn_size = 32.0;
                let edit_rect = egui::Rect::from_min_size(
                    egui::pos2(cover.right() - btn_size - 10.0, cover.top() + 10.0),
                    vec2(btn_size, btn_size),
                );
                let edit_resp = ui.interact(edit_rect, ui.scope_id().with(("edit_cover_modern", series.id)), Sense::click());
                if over_cover || edit_resp.hovered() {
                    let fill = if edit_resp.hovered() {
                        Color32::from_black_alpha(220)
                    } else {
                        Color32::from_black_alpha(160)
                    };
                    ui.painter().circle_filled(edit_rect.center(), btn_size / 2.0, fill);
                    crate::theme::paint_icon(ui.painter(), edit_rect.shrink(7.0), crate::theme::Icon::Edit, Color32::WHITE);
                }
                if edit_resp.clicked() {
                    self.open_cover_editor(series.id, series.title.clone(), series.custom_cover.clone());
                }
                let _ = edit_resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Change cover art");
                ui.add_space(20.0);
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        theme::badge(ui, &source_name(&series), Color32::from_rgb(31, 37, 51), Color32::from_rgb(185, 200, 240));
                        let (fill, fg) = match series.shown_status() {
                            None | Some(db::SeriesStatus::Ongoing) => (theme::SURFACE2, theme::TEXT2),
                            Some(db::SeriesStatus::Completed) => (Color32::from_rgb(30, 52, 40), theme::OK),
                            Some(db::SeriesStatus::Hiatus) => (Color32::from_rgb(36, 48, 84), Color32::from_rgb(170, 192, 255)),
                            Some(db::SeriesStatus::Cancelled) => (Color32::from_rgb(70, 30, 30), Color32::from_rgb(255, 150, 140)),
                        };
                        theme::badge(ui, db::status_name(series.shown_status()), fill, fg);
                        if self.refreshing == Some(series.id) && !chapters.is_empty() {
                            theme::badge(ui, "Checking for new chapters", theme::SURFACE2, theme::MUTED);
                        }
                        for cat in &cats {
                            if let Some(c) = self.categories.iter().find(|c| c.id == *cat) {
                                theme::badge(ui, &c.name, theme::ACCENT_SOFT, Color32::from_rgb(220, 229, 255));
                            }
                        }
                        for g in &genres {
                            theme::badge(ui, g, theme::RAISED, theme::TEXT2);
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new(&series.title).size(28.0).strong().color(theme::TEXT));
                    let mut meta = format!("{} chapters · {} unread", series.chapters, series.unread);
                    if online {
                        meta.push_str(&format!(" · {n_downloaded} downloaded"));
                    }
                    ui.label(RichText::new(meta).color(theme::MUTED));
                    if !online {
                        ui.label(RichText::new(series.path.display().to_string()).color(theme::FAINT).small());
                    }
                    if let Some(d) = series.description.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                        ui.add_space(4.0);
                        let long = d.chars().count() > 260;
                        let shown: String = if long && !self.description_open { d.chars().take(260).collect::<String>() + "…" } else { d.to_owned() };
                        ui.label(RichText::new(shown).color(theme::MUTED));
                        if long && theme::button(ui, None, if self.description_open { "Less" } else { "More" }, Kind::Ghost).clicked() {
                            self.description_open = !self.description_open;
                        }
                    }
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        if let Some(c) = &next {
                            let started = c.last_read_at.is_some() && !c.read;
                            let label = match (started, c.page_count) {
                                (true, Some(n)) => format!("Continue · {}, page {} of {n}", c.title, c.progress.0 + 1),
                                (true, None) => format!("Continue · {}", c.title),
                                _ => format!("Start · {}", c.title),
                            };
                            if theme::sized_button(ui, Some(Icon::Play), &label, Kind::Primary, 40.0).clicked() {
                                actions.push(Action::OpenChapter(c.clone()));
                            }
                        } else if !chapters.is_empty() {
                            theme::sized_button(ui, Some(Icon::Check), "All caught up", Kind::Secondary, 40.0);
                        }
                        if !series.in_library && theme::sized_button(ui, Some(Icon::Plus), "Add to library", Kind::Secondary, 40.0).clicked() {
                            self.add_series_checked(&series);
                        }
                        if online && !unread_online.is_empty()
                            && theme::sized_button(ui, Some(Icon::Download), &format!("Download unread ({})", unread_online.len()), Kind::Secondary, 40.0).clicked()
                        {
                            self.downloads.enqueue(unread_online.clone());
                        }
                        if online
                            && self.refreshing != Some(series.id)
                            && theme::sized_button(ui, Some(Icon::Refresh), "Check for new chapters", Kind::Secondary, 40.0).clicked()
                            && let Some((source, key)) = sources::parse_path(&series.path.to_string_lossy())
                        {
                            self.refreshing = Some(series.id);
                            self.fetch_details(source, key);
                        }
                        if online && let Some(url) = sources::web_url(&series.path.to_string_lossy()) {
                            if theme::sized_button(ui, None, "View on Browser", Kind::Secondary, 40.0)
                                .on_hover_text("Open series page in browser")
                                .clicked()
                            {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                            }
                        }
                        if theme::sized_button(ui, None, "Move to another source", Kind::Secondary, 40.0)
                            .on_hover_text("For when a site closes or another has newer chapters")
                            .clicked()
                        {
                            self.migration_search(series.id, series.title.clone());
                        }
                        let status_button = theme::sized_button(ui, None, &format!("Status: {}", db::status_name(series.shown_status())), Kind::Secondary, 40.0)
                            .on_hover_text(if series.status.is_some() { "Set by you" } else { "As the site says" });
                        egui::Popup::menu(&status_button).show(|ui| {
                            ui.set_min_width(160.0);
                            self.status_choices(ui, &series);
                        });
                        let more = theme::sized_button(ui, Some(Icon::Dots), "", Kind::Secondary, 40.0).on_hover_text("More");
                        egui::Popup::menu(&more).show(|ui| {
                            ui.set_min_width(220.0);
                            let ids: Vec<Id> = chapters.iter().map(|c| c.id).collect();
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
                            self.categories_menu(ui, &[series.id]);
                            if ui.button("Change cover art").clicked() {
                                self.open_cover_editor(series.id, series.title.clone(), series.custom_cover.clone());
                                ui.close();
                            }
                            if let Some(url) = sources::web_url(&series.path.to_string_lossy()) {
                                if ui.button("View on Browser").clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                                    ui.close();
                                }
                            }
                            if !online && ui.button("Open its folder").clicked() {
                                super::open_folder(&series.path);
                                ui.close();
                            }
                            if online && n_downloaded > 0 && ui.button("Delete its downloads").clicked() {
                                let paths: Vec<String> = chapters
                                    .iter()
                                    .zip(&statuses)
                                    .filter(|(_, st)| **st == Status::Done)
                                    .map(|(c, _)| c.path.to_string_lossy().into_owned())
                                    .collect();
                                self.downloads.remove(&paths);
                                ui.close();
                            }
                            if series.in_library && ui.button("Remove from library").on_hover_text("Reading progress is kept if you add it again").clicked() {
                                self.set_series_in_library(&series, false);
                                ui.close();
                            }
                        });
                    });
                });
            });
            ui.add_space(22.0);

            // The chapter list's tools.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                ui.label(RichText::new("Chapters").size(16.0).strong().color(theme::TEXT));
                ui.add_space(6.0);
                let none = !self.filter.unread && !filter_downloaded && !self.filter.bookmarked;
                let before = self.filter;
                if theme::chip(ui, &format!("All {}", chapters.len()), none).clicked() {
                    (self.filter.unread, self.filter.downloaded, self.filter.bookmarked) = (false, false, false);
                }
                if theme::chip(ui, &format!("Unread {}", series.unread), self.filter.unread).clicked() {
                    (self.filter.unread, self.filter.downloaded, self.filter.bookmarked) = (!before.unread, false, false);
                }
                if online && n_downloaded > 0 && theme::chip(ui, &format!("Downloaded {n_downloaded}"), self.filter.downloaded).clicked() {
                    (self.filter.unread, self.filter.downloaded, self.filter.bookmarked) = (false, !before.downloaded, false);
                }
                if theme::chip(ui, &format!("Bookmarked {n_bookmarked}"), self.filter.bookmarked).clicked() {
                    (self.filter.unread, self.filter.downloaded, self.filter.bookmarked) = (false, false, !before.bookmarked);
                }
                ui.checkbox(&mut self.filter.no_duplicates, "Hide duplicates")
                    .on_hover_text("One chapter per chapter number; reading on skips the others too");
                if self.filter != before {
                    let _ = db::set_setting(&self.conn, "chapter_filter", &self.filter.key());
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.chapter_query).id_salt("chapter_query").hint_text("Go to chapter").desired_width(180.0).margin(vec2(10.0, 7.0)));
                if !self.selecting
                    && theme::button(ui, Some(Icon::Check), "Select", Kind::Secondary)
                        .on_hover_text("Or Ctrl-click a chapter; Shift-click selects a range")
                        .clicked()
                {
                    self.selecting = true;
                }
                let (pending, active) = self.downloads.pending();
                if pending > 0 {
                    ui.spinner();
                    let chapters = if pending == 1 { "1 chapter".to_owned() } else { format!("{pending} chapters") };
                    let text = match active {
                        Some((done, total)) if total > 0 => format!("Downloading {chapters} ({done}/{total} pages)"),
                        _ => format!("Downloading {chapters}"),
                    };
                    ui.label(RichText::new(text).color(theme::MUTED));
                    if theme::button(ui, None, "Stop", Kind::Ghost).clicked() {
                        self.downloads.cancel_all();
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let text = if self.newest_first { "Newest first" } else { "Oldest first" };
                    if theme::button(ui, Some(Icon::Sort), text, Kind::Secondary).clicked() {
                        self.newest_first = !self.newest_first;
                        let _ = db::set_setting(&self.conn, "chapters_oldest_first", if self.newest_first { "0" } else { "1" });
                    }
                });
            });
            if self.selecting {
                ui.add_space(8.0);
                self.chapter_selection_bar(ui, &chapters, &order, online);
            }
            ui.add_space(10.0);
            if order.is_empty() {
                let text = match (chapters.is_empty(), self.refreshing == Some(series.id)) {
                    (true, true) => "Loading chapters…",
                    (true, false) => "No chapters yet.",
                    _ => "No chapters match.",
                };
                ui.label(RichText::new(text).color(theme::MUTED));
            }
            // Rows are all one height: only the ones in view are laid out,
            // the rest are spaces of the same size (a long series has
            // thousands of chapters).
            let row_h = 54.0 + ui.spacing().item_spacing.y;
            let list_top = ui.cursor().top();
            let clip = ui.clip_rect();
            let first = (((clip.top() - list_top) / row_h).floor().max(0.0) as usize).min(order.len());
            let last = ((((clip.bottom() - list_top) / row_h).ceil().max(0.0) as usize) + 1).clamp(first, order.len());
            if first > 0 {
                ui.add_space(first as f32 * row_h);
            }
            for c in &order[first..last] {
                let st = status_by_id.get(&c.id).map_or(Status::None, |&i| statuses[i].clone());
                if let Some(m) = self.modern_chapter_row(ui, c, &st) {
                    self.chapter_clicked(c, m, &order, actions);
                }
            }
            if last < order.len() {
                ui.add_space((order.len() - last) as f32 * row_h);
            }
            ui.add_space(30.0);
        });
    }

    /// The series page's Add to library: asks first when the title matches
    /// a series already in the library.
    fn add_series_checked(&mut self, series: &SeriesRow) {
        let existing = self.library_matches(&series.title, Some(series.id));
        if existing.is_empty() {
            self.set_series_in_library(series, true);
        } else {
            self.duplicate_add =
                Some(super::DuplicateAdd { title: series.title.clone(), existing, then: super::AddThen::Series(series.clone()) });
        }
    }

    pub(super) fn set_series_in_library(&mut self, series: &SeriesRow, on: bool) {
        let _ = db::set_in_library(&self.conn, series.id, on);
        if let Some((_, k)) = sources::parse_path(&series.path.to_string_lossy()) {
            if on {
                self.browse.in_library.insert(k);
            } else {
                self.browse.in_library.remove(&k);
            }
        }
        self.status = Some(if on { format!("Added {} to the library", series.title) } else { format!("Removed {} from the library", series.title) });
        self.reload();
    }

    fn chapter_selection_bar(&mut self, ui: &mut Ui, chapters: &[ChapterRow], order: &[&ChapterRow], online: bool) {
        let ids: Vec<Id> = self.selected.iter().copied().collect();
        selection_frame(ui, |ui| {
            selection_label(ui, ids.len());
            ui.add_space(6.0);
            ui.add_enabled_ui(!ids.is_empty(), |ui| {
                if theme::button(ui, None, "Mark read", Kind::Ghost).clicked() {
                    let _ = db::set_read(&self.conn, &ids, true);
                    self.cancel_selection();
                    self.reload();
                }
                if theme::button(ui, None, "Mark unread", Kind::Ghost).clicked() {
                    let _ = db::set_read(&self.conn, &ids, false);
                    self.cancel_selection();
                    self.reload();
                }
                if theme::button(ui, None, "Mark read up to here", Kind::Ghost)
                    .on_hover_text("These chapters and every one before them")
                    .clicked()
                    && let Some(last) = chapters.iter().rposition(|c| self.selected.contains(&c.id))
                {
                    let all: Vec<Id> = chapters[..=last].iter().map(|c| c.id).collect();
                    let _ = db::set_read(&self.conn, &all, true);
                    self.cancel_selection();
                    self.reload();
                }
                if online {
                    let paths: Vec<String> = chapters
                        .iter()
                        .filter(|c| self.selected.contains(&c.id))
                        .map(|c| c.path.to_string_lossy().into_owned())
                        .collect();
                    if theme::button(ui, Some(Icon::Download), "Download", Kind::Ghost).clicked() {
                        self.downloads.enqueue(paths.clone());
                        self.cancel_selection();
                    }
                    if theme::button(ui, None, "Delete download", Kind::Ghost).clicked() {
                        self.downloads.remove(&paths);
                        self.cancel_selection();
                    }
                }
                if ids.len() == 1 {
                    let single = chapters.iter().find(|c| self.selected.contains(&c.id));
                    if let Some(c) = single
                        && let Some(url) = sources::web_url(&c.path.to_string_lossy())
                    {
                        if theme::button(ui, None, "View on Browser", Kind::Ghost).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                        }
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::icon_button_colored(ui, Icon::Close, "Done (Esc)", Color32::from_rgb(220, 229, 255), 30.0).clicked() {
                    self.cancel_selection();
                }
                if theme::button(ui, None, "Select all", Kind::Ghost).on_hover_text("Ctrl+A").clicked() {
                    self.selected = order.iter().map(|c| c.id).collect();
                }
            });
        });
    }

    /// A chapter row: check box, status, title and progress, and its
    /// actions. Returns the modifiers held if the row was clicked.
    fn modern_chapter_row(&mut self, ui: &mut Ui, c: &ChapterRow, status: &Status) -> Option<egui::Modifiers> {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return None;
        }
        let selected = self.selected.contains(&c.id);
        let over = ui.rect_contains_pointer(rect);
        if over {
            self.hover_chapter(c);
        }
        let fill = if selected {
            Color32::from_rgb(23, 30, 48)
        } else if over {
            theme::SURFACE2
        } else {
            Color32::from_rgb(20, 21, 24)
        };
        ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
        ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, Color32::from_rgb(31, 33, 37)));
        let check = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(18.0, 18.0));
        let check_resp = ui.interact(check.expand(4.0), ui.scope_id().with(("ccheck", c.id)), Sense::click());
        paint_check(ui.painter(), check, selected, false);
        let started = c.last_read_at.is_some() && !c.read;
        let dot = if c.read {
            None
        } else if started {
            Some(theme::ACCENT_TEXT)
        } else {
            Some(theme::NEW)
        };
        if let Some(d) = dot {
            ui.painter().circle_filled(pos2(rect.left() + 46.0, rect.center().y), 4.0, d);
        }
        let mut x = rect.left() + 60.0;
        if c.bookmarked {
            theme::paint_icon(ui.painter(), Rect::from_center_size(pos2(x + 7.0, rect.top() + 18.0), vec2(14.0, 14.0)), Icon::BookmarkFilled, theme::NEW);
            x += 20.0;
        }
        let right = rect.right() - 300.0;
        let title_color = if c.read { theme::FAINT } else { theme::TEXT };
        let painter = ui.painter();
        painter.galley(pos2(x, rect.top() + 9.0), truncated(painter, &c.title, FontId::proportional(14.5), title_color, right - x), title_color);
        let meta = match (c.read, c.last_read_at, c.page_count) {
            (true, t, _) => format!("Read {}", if t.is_some() { ago(t) } else { String::new() }),
            (false, Some(t), Some(n)) => format!("Page {} of {n} · {}", c.progress.0 + 1, ago(Some(t))),
            _ => "Unread".to_owned(),
        };
        painter.galley(pos2(rect.left() + 60.0, rect.top() + 31.0), truncated(painter, meta.trim(), FontId::proportional(12.0), theme::FAINT, right - rect.left() - 60.0), theme::FAINT);
        let (state, color) = match status {
            Status::Queued => ("Download queued".to_owned(), theme::ACCENT_TEXT),
            Status::Active(d, t) if *t > 0 => (format!("Downloading {d}/{t}"), theme::ACCENT_TEXT),
            Status::Active(..) => ("Downloading".to_owned(), theme::ACCENT_TEXT),
            Status::Failed(_) => ("Download failed".to_owned(), theme::ERR),
            Status::Done => ("Downloaded".to_owned(), theme::OK),
            Status::None if c.read => ("Read".to_owned(), theme::FAINT),
            Status::None if started => ("Reading".to_owned(), theme::ACCENT_TEXT),
            Status::None => ("New".to_owned(), theme::NEW),
        };
        let state_right = rect.right() - 148.0;
        if let Some(date_str) = c.date.as_deref().map(crate::sources::util::display_date) {
            painter.text(pos2(state_right, rect.top() + 18.0), egui::Align2::RIGHT_CENTER, &state, FontId::proportional(12.0), color);
            painter.text(pos2(state_right, rect.top() + 38.0), egui::Align2::RIGHT_CENTER, &date_str, FontId::proportional(12.0), theme::FAINT);
        } else {
            painter.text(pos2(state_right, rect.center().y), egui::Align2::RIGHT_CENTER, &state, FontId::proportional(12.0), color);
        }
        if let (true, Some(n)) = (started, c.page_count) {
            let bar = Rect::from_min_size(pos2(state_right - 160.0, rect.center().y - 2.0), vec2(70.0, 4.0));
            painter.rect_filled(bar, CornerRadius::same(2), theme::BORDER);
            let f = ((c.progress.0 + 1) as f32 / n.max(1) as f32).clamp(0.0, 1.0);
            painter.rect_filled(Rect::from_min_size(bar.min, vec2(70.0 * f, 4.0)), CornerRadius::same(2), theme::ACCENT_TEXT);
        }
        let idle = if over { theme::MUTED } else { Color32::from_rgb(78, 81, 90) };
        let at = |i: f32| Rect::from_min_size(pos2(rect.right() - 140.0 + i * 34.0, rect.center().y - 16.0), vec2(32.0, 32.0));
        let bookmark = row_icon(
            ui,
            at(0.0),
            ui.scope_id().with(("cbm", c.id)),
            if c.bookmarked { Icon::BookmarkFilled } else { Icon::Bookmark },
            if c.bookmarked { "Remove bookmark" } else { "Bookmark" },
            idle,
        );
        let path = c.path.to_string_lossy().into_owned();
        let remote = Chapter::is_remote_path(&c.path);
        let download = remote.then(|| {
            let tip = match status {
                Status::None | Status::Failed(_) => "Download",
                Status::Done => "Delete download",
                _ => "Cancel download",
            };
            let icon = if matches!(status, Status::Done) { Icon::Close } else { Icon::Download };
            row_icon(ui, at(1.0), ui.scope_id().with(("cdl", c.id)), icon, tip, idle)
        });
        let read = row_icon(ui, at(2.0), ui.scope_id().with(("crd", c.id)), Icon::Check, if c.read { "Mark unread" } else { "Mark read" }, idle);
        let dots = row_icon(ui, at(3.0), ui.scope_id().with(("cmore", c.id)), Icon::Dots, "More", idle);
        egui::Popup::menu(&dots).show(|ui| self.chapter_menu(ui, c));
        if bookmark.clicked() {
            let _ = db::set_bookmarked(&self.conn, c.id, !c.bookmarked);
            self.reload();
            return None;
        }
        if download.as_ref().is_some_and(|d| d.clicked()) {
            match status {
                Status::None | Status::Failed(_) => self.downloads.enqueue([path]),
                _ => self.downloads.remove(std::slice::from_ref(&path)),
            }
            return None;
        }
        if read.clicked() {
            let _ = db::set_read(&self.conn, &[c.id], !c.read);
            self.reload();
            return None;
        }
        if check_resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            return Some(egui::Modifiers { command: !m.shift, ..m });
        }
        resp.context_menu(|ui| self.chapter_menu(ui, c));
        (resp.clicked() && !dots.clicked()).then(|| ui.input(|i| i.modifiers))
    }
}

/// The blue bar holding a selection's actions.
pub(super) fn selection_label(ui: &mut Ui, count: usize) {
    let font = FontId::proportional(14.0);
    let text = format!("{count} selected");
    let color = Color32::from_rgb(220, 229, 255);
    let galley = ui.painter().layout_no_wrap(text, font, color);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 8.0, 32.0), Sense::hover());
    ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, color);
}

pub(super) fn selection_frame(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(theme::ACCENT_SOFT)
        .stroke(Stroke::new(1.0, Color32::from_rgb(52, 80, 143)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 32.0;
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 32.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    add(ui);
                },
            );
        });
}

/// Whether a message reports something that went wrong (shown longer, and
/// in the warning colours).
fn looks_like_problem(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    ["couldn't", "could not", "failed", "refused", "error", "showing the list from before", "not found", "http "]
        .iter()
        .any(|w| t.contains(w))
}
