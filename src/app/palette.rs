//! The command palette (Ctrl+K by default): one searchable list of every
//! command, with its keys, and of the library's series, so nothing is
//! reachable only by a key someone has to know about. Both layouts have it.

use eframe::egui::{self, Align2, Color32, CornerRadius, Event, FontId, Key, Modifiers, Order, Rect, Sense, Stroke, StrokeKind, vec2};

use super::{ReaderApp, View};
use crate::db::{ChapterRow, Id};
use crate::keys::Command;
use crate::library::{self, Tab};
use crate::theme;

#[derive(Default)]
pub struct Palette {
    query: String,
    selected: usize,
}

enum Item {
    /// What a key does.
    Key(Command),
    Go(Tab),
    CheckNow,
    AppUpdates,
    Trace,
    SaveTrace,
    OpenLog,
    Rescan,
    CheckSources,
    Continue(ChapterRow),
    Series(Id),
    ReadingOptions,
    Library(fn() -> library::Action),
}

struct Entry {
    group: &'static str,
    label: String,
    hint: String,
    keys: Vec<String>,
    item: Item,
}

impl ReaderApp {
    pub(super) fn open_palette(&mut self) {
        self.palette = Some(Palette::default());
    }

    /// Opens or closes the palette when its key is pressed (taking the key
    /// press away from everything else).
    pub(super) fn palette_key(&mut self, ctx: &egui::Context) {
        if self.capturing.is_some() {
            return;
        }
        let bindings = self.settings.keys.bindings(Command::Palette);
        let hit = |e: &Event| matches!(e, Event::Key { key, pressed: true, repeat: false, modifiers, .. } if bindings.iter().any(|b| b.matches(*key, *modifiers)));
        if ctx.input(|i| i.events.iter().any(hit)) {
            ctx.input_mut(|i| i.events.retain(|e| !hit(e)));
            self.palette = if self.palette.is_some() { None } else { Some(Palette::default()) };
        }
    }

    fn reading(&self) -> bool {
        self.open.is_some() && self.view == View::Reader
    }

    fn entries(&self) -> Vec<Entry> {
        let keys = |c: Command| self.settings.keys.bindings(c).iter().map(|b| b.to_string()).collect::<Vec<_>>();
        let key = |group, c: Command, label: &str, hint: &str| Entry {
            group,
            label: label.to_owned(),
            hint: hint.to_owned(),
            keys: keys(c),
            item: Item::Key(c),
        };
        let plain = |group, label: &str, hint: &str, item| Entry { group, label: label.to_owned(), hint: hint.to_owned(), keys: Vec::new(), item };
        let mut out = Vec::new();
        if self.reading() {
            let g = "Reading";
            out.push(key(g, Command::NextChapter, "Next chapter", ""));
            out.push(key(g, Command::PrevChapter, "Previous chapter", ""));
            out.push(key(g, Command::ChapterStart, "Start of chapter", ""));
            out.push(key(g, Command::ChapterEnd, "End of chapter", ""));
            out.push(key(g, Command::AutoScroll, if self.auto_scroll { "Stop auto-scroll" } else { "Auto-scroll" }, ""));
            out.push(key(g, Command::AutoScrollFaster, "Auto-scroll faster", ""));
            out.push(key(g, Command::AutoScrollSlower, "Auto-scroll slower", ""));
            out.push(key(g, Command::RetryPages, "Retry pages that failed", ""));
            out.push(key(g, Command::ZoomIn, "Wider pages", "zoom in"));
            out.push(key(g, Command::ZoomOut, "Narrower pages", "zoom out"));
            out.push(key(g, Command::ZoomReset, "Default page width", "reset zoom"));
            for (c, p) in [(Command::Step1, 10), (Command::Step2, 25), (Command::Step3, 75), (Command::Step4, 95)] {
                out.push(key(g, c, &format!("Arrow-key step {p}%"), "how far one press scrolls"));
            }
            out.push(plain(g, "Reading options", "width, background, scrolling, chapters", Item::ReadingOptions));
            out.push(key(g, Command::Back, "Back to the series", ""));
        } else if let Some(row) = self.library.as_ref().and_then(|l| l.recent_first()) {
            let hint = match row.page_count {
                Some(n) if !row.read => format!("{}, page {} of {n}", row.title, row.progress.0 + 1),
                _ => row.title.clone(),
            };
            out.push(Entry { group: "Reading", label: "Continue reading".into(), hint, keys: keys(Command::Continue), item: Item::Continue(row) });
        }
        if self.library.is_some() {
            let g = "Go to";
            for (tab, name) in [
                (Tab::Library, "Library"),
                (Tab::Updates, "Updates"),
                (Tab::History, "History"),
                (Tab::Browse, "Browse online sources"),
                (Tab::Downloads, "Downloads"),
            ] {
                out.push(plain(g, name, "", Item::Go(tab)));
            }
            let g = "Library";
            out.push(plain(g, "Check for new chapters", "every online series in the library but completed ones", Item::CheckNow));
            out.push(plain(g, "Rescan library folders", "", Item::Rescan));
            out.push(plain(g, "Add a library folder", "", Item::Library(|| library::Action::AddFolder)));
            out.push(plain(g, "Import a Suwayomi or Mihon backup", "", Item::Library(|| library::Action::ImportBackup)));
            out.push(plain(g, "Back up library now", "", Item::Library(|| library::Action::BackUpNow)));
            out.push(plain(g, "Restore from a backup", "", Item::Library(|| library::Action::RestoreBackup)));
            out.push(plain(g, "Open the backups folder", "", Item::Library(|| library::Action::OpenBackups)));
            out.push(plain(g, "Check sources for site changes", "", Item::CheckSources));
        }
        let g = "Vertika";
        out.push(key(g, Command::OpenFile, "Open an archive or image", ""));
        out.push(key(g, Command::OpenFolder, "Open a chapter folder", ""));
        out.push(key(g, Command::Settings, "Settings", ""));
        out.push(key(g, Command::Keys, "Keyboard shortcuts", ""));
        out.push(key(g, Command::Fullscreen, "Fullscreen", ""));
        out.push(key(g, Command::Stats, "Performance overlay", ""));
        out.push(plain(g, "Check for Vertika updates", &format!("this is {}", crate::updates::VERSION), Item::AppUpdates));
        let trace = if super::tracing() { "Stop recording scroll timing" } else { "Record scroll timing" };
        out.push(plain(g, trace, "to find stutter: Settings › Advanced", Item::Trace));
        out.push(plain(g, "Save the last 20 seconds of scroll timing", "right after a stutter", Item::SaveTrace));
        out.push(plain(g, "Open the chapter-open log", "where the time went opening the last 50 chapters", Item::OpenLog));
        out.push(plain(g, "Quit Vertika", "instead of closing to the tray", Item::Library(|| library::Action::Quit)));
        out
    }

    fn matching(&self, query: &str) -> Vec<Entry> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut out: Vec<Entry> = self
            .entries()
            .into_iter()
            .filter(|e| {
                let hay = format!("{} {} {}", e.label, e.hint, e.group).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .collect();
        if !query.trim().is_empty()
            && let Some(lib) = &self.library
        {
            for (id, title) in lib.find_series(query.trim(), 8) {
                out.push(Entry { group: "Series", label: title, hint: "open".into(), keys: Vec::new(), item: Item::Series(id) });
            }
        }
        out
    }

    /// Draws the palette (when open) and runs what is picked.
    pub(super) fn palette_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.palette else { return };
        let mut close = false;
        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if esc {
            self.palette = None;
            return;
        }
        let query = p.query.clone();
        let entries = self.matching(&query);
        let p = self.palette.as_mut().unwrap();
        if down {
            p.selected = (p.selected + 1).min(entries.len().saturating_sub(1));
        }
        if up {
            p.selected = p.selected.saturating_sub(1);
        }
        p.selected = p.selected.min(entries.len().saturating_sub(1));
        let mut run = enter.then_some(p.selected).filter(|_| !entries.is_empty());

        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("palette_dim")).order(Order::Tooltip).fixed_pos(screen.min).show(ctx, |ui| {
            let r = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(150));
            if r.clicked() {
                close = true;
            }
        });
        let width = (screen.width() - 32.0).min(640.0);
        egui::Area::new(egui::Id::unique("palette")).order(Order::Tooltip).anchor(Align2::CENTER_TOP, vec2(0.0, 64.0)).show(ctx, |ui| {
            egui::Frame::NONE
                .fill(theme::SURFACE)
                .stroke(Stroke::new(1.0, theme::BORDER2))
                .corner_radius(CornerRadius::same(14))
                .shadow(egui::Shadow { offset: [0, 16], blur: 48, spread: 0, color: Color32::from_black_alpha(160) })
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(28.0, 36.0), Sense::hover());
                        theme::paint_icon(ui.painter(), Rect::from_center_size(r.center(), vec2(18.0, 18.0)), theme::Icon::Search, theme::MUTED);
                        let edit = egui::TextEdit::singleline(&mut p.query).id_salt("palette_query")
                            .hint_text("Run a command")
                            .font(FontId::proportional(16.0))
                            .frame(egui::Frame::NONE)
                            .desired_width(ui.available_width() - 50.0);
                        let resp = ui.add(edit);
                        resp.request_focus();
                        if resp.changed() {
                            p.selected = 0;
                        }
                        theme::kbd(ui, "Esc");
                    });
                    ui.add_space(4.0);
                    theme::rule(ui);
                    ui.add_space(4.0);
                    let max_h = (screen.height() - 220.0).clamp(160.0, 520.0);
                    egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                        if entries.is_empty() {
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new("Nothing matches.").color(theme::MUTED));
                            ui.add_space(10.0);
                        }
                        let mut group = "";
                        for (i, e) in entries.iter().enumerate() {
                            if e.group != group {
                                group = e.group;
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(10.0);
                                    theme::section_label(ui, group);
                                });
                                ui.add_space(2.0);
                            }
                            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                            if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                                p.selected = i;
                            }
                            let on = i == p.selected;
                            if on {
                                ui.painter().rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(38, 50, 79));
                                if down || up {
                                    ui.scroll_to_rect(rect, None);
                                }
                            }
                            let painter = ui.painter();
                            let label = painter.layout_no_wrap(e.label.clone(), FontId::proportional(14.0), theme::TEXT);
                            let lw = label.size().x;
                            painter.galley(egui::pos2(rect.left() + 10.0, rect.center().y - label.size().y / 2.0), label, theme::TEXT);
                            if !e.hint.is_empty() {
                                painter.text(egui::pos2(rect.left() + 20.0 + lw, rect.center().y), Align2::LEFT_CENTER, &e.hint, FontId::proportional(12.0), theme::FAINT);
                            }
                            let mut x = rect.right() - 10.0;
                            for k in e.keys.iter().rev() {
                                let g = painter.layout_no_wrap(k.clone(), FontId::monospace(11.0), theme::TEXT2);
                                let r = Rect::from_min_size(egui::pos2(x - g.size().x - 10.0, rect.center().y - 10.0), vec2(g.size().x + 10.0, 20.0));
                                painter.rect(r, CornerRadius::same(4), theme::RAISED, Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
                                painter.galley(r.center() - g.size() / 2.0, g, theme::TEXT2);
                                x = r.left() - 4.0;
                            }
                            if resp.clicked() {
                                run = Some(i);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    theme::rule(ui);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        theme::kbd(ui, "↑");
                        theme::kbd(ui, "↓");
                        ui.label(egui::RichText::new("move").color(theme::FAINT).small());
                        theme::kbd(ui, "Enter");
                        ui.label(egui::RichText::new("run").color(theme::FAINT).small());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(egui::RichText::new("Keys can be changed in Settings › Keyboard").color(theme::FAINT).small());
                        });
                    });
                });
        });
        if let Some(i) = run {
            self.palette = None;
            if let Some(e) = entries.into_iter().nth(i) {
                self.run_item(ctx, e.item);
            }
        } else if close {
            self.palette = None;
        }
    }

    fn close_settings_if_open(&mut self) {
        if self.show_settings {
            self.show_settings = false;
            self.capturing = None;
            self.key_conflict = None;
            self.save_settings();
        }
    }

    fn run_item(&mut self, ctx: &egui::Context, item: Item) {
        match item {
            Item::Key(cmd) => self.run_anywhere(ctx, cmd),
            Item::Go(tab) => {
                self.close_settings_if_open();
                if self.reading() {
                    self.close_reader();
                }
                if let Some(lib) = &mut self.library {
                    lib.show_tab(tab);
                }
                self.view = View::Library;
            }
            Item::Trace => self.toggle_trace(ctx),
            Item::SaveTrace => self.save_recent_trace(ctx),
            Item::OpenLog => self.open_open_log(),
            Item::AppUpdates => {
                self.show_settings = true;
                self.settings_section = super::settings_page::Section::Updates;
                self.settings_query.clear();
                self.updater.check();
            }
            Item::CheckNow => {
                if let Some(lib) = &mut self.library {
                    lib.update_library();
                }
            }
            Item::Rescan => {
                if let Some(lib) = &mut self.library {
                    lib.rescan();
                }
            }
            Item::CheckSources => {
                if let Some(lib) = &mut self.library {
                    lib.check_sources();
                }
            }
            Item::Continue(row) => {
                self.close_settings_if_open();
                self.open_row(row);
            }
            Item::Series(id) => {
                self.close_settings_if_open();
                if self.reading() {
                    self.close_reader();
                }
                self.view = View::Series(id);
            }
            Item::ReadingOptions => {
                self.close_settings_if_open();
                self.reader_panel = Some(super::ReaderPanel::Options);
            }
            Item::Library(make) => self.handle_action(ctx, make()),
        }
    }

    /// Runs a command whatever screen is showing.
    pub(super) fn run_anywhere(&mut self, ctx: &egui::Context, cmd: Command) {
        match cmd {
            Command::Keys => self.show_help = !self.show_help,
            Command::Settings => {
                if self.show_settings {
                    self.close_settings_if_open();
                } else {
                    self.show_settings = true;
                }
            }
            Command::Stats => self.settings.show_stats = !self.settings.show_stats,
            Command::OpenFile => self.pick_file(),
            Command::OpenFolder => self.pick_folder(),
            Command::Palette => self.open_palette(),
            Command::Fullscreen => {
                let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            }
            Command::Continue => {
                if let Some(row) = self.library.as_ref().and_then(|l| l.recent_first()) {
                    self.open_row(row);
                }
            }
            Command::Back if self.reading() && self.library.is_some() => self.close_reader(),
            cmd if self.reading() => {
                let view_h = ctx.content_rect().height() as f64;
                let step = view_h * self.settings.step_percent as f64 / 100.0;
                self.run_command(ctx, cmd, Key::Escape, false, step, view_h);
            }
            _ => {}
        }
    }
}
