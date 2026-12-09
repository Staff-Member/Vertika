//! The modern layout's settings: a full page with sections and a search
//! over every setting, instead of one long window. The keyboard section
//! groups the keys by where they work and asks before taking a key from
//! another command.

use eframe::egui::{self, Align, Color32, CornerRadius, CursorIcon, FontId, Layout, Order, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::{CACHE_SIZES, DOWNLOAD_AHEAD, ReaderApp, STEP_PRESETS, UPDATE_HOURS, WidthMode, prune_cache};
use crate::chrome;
use crate::db;
use crate::keys::Command;
use crate::library;
use crate::scroll::HoldPolicy;
use crate::sources;
use crate::theme::{self, Icon, Kind};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Reading,
    Display,
    Library,
    Downloads,
    Backups,
    Keyboard,
    Sources,
    Updates,
    Advanced,
}

impl Section {
    const ALL: [Section; 9] = [
        Section::Reading,
        Section::Display,
        Section::Library,
        Section::Downloads,
        Section::Backups,
        Section::Keyboard,
        Section::Sources,
        Section::Updates,
        Section::Advanced,
    ];

    fn name(self) -> &'static str {
        match self {
            Section::Reading => "Reading",
            Section::Display => "Display",
            Section::Library => "Library & updates",
            Section::Downloads => "Downloads & storage",
            Section::Backups => "Backups",
            Section::Keyboard => "Keyboard",
            Section::Sources => "Sources",
            Section::Updates => "Vertika updates",
            Section::Advanced => "Advanced",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Section::Reading => "How scrolling feels: arrow keys, the wheel, held keys and auto-scroll.",
            Section::Display => "How Vertika and its pages look.",
            Section::Library => "Where your series come from, and how Vertika keeps them current.",
            Section::Downloads => "Chapters kept for reading offline, and the cache of pages read online.",
            Section::Backups => "Copies of your library, reading progress and settings.",
            Section::Keyboard => "Every action also has a button or a command-palette entry. Esc always closes or goes back.",
            Section::Sources => "The online sites Vertika reads from.",
            Section::Updates => "New versions of Vertika itself, from its GitHub releases.",
            Section::Advanced => "Memory, preloading and frame timing. The defaults suit most computers.",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Section::Reading => Icon::AutoScroll,
            Section::Display => Icon::Width,
            Section::Library => Icon::Grid,
            Section::Downloads => Icon::Download,
            Section::Backups => Icon::Refresh,
            Section::Keyboard => Icon::Keyboard,
            Section::Sources => Icon::Compass,
            Section::Updates => Icon::Download,
            Section::Advanced => Icon::Sliders,
        }
    }
}

/// Draws settings rows, skipping the ones a search leaves out. With `dry`
/// it only counts the rows that would show (to leave out empty sections).
struct Rows {
    query: String,
    dry: bool,
    hits: std::cell::Cell<usize>,
}

impl Rows {
    fn hit(&self, text: &str) -> bool {
        self.query.is_empty() || self.query.split_whitespace().all(|w| text.to_lowercase().contains(w))
    }

    /// Whether a row shows and should be drawn (counting it).
    fn shows(&self, label: &str, description: &str) -> bool {
        if !self.hit(&format!("{label} {description}")) {
            return false;
        }
        self.hits.set(self.hits.get() + 1);
        !self.dry
    }

    /// A row: label and description on the left, `control` on the right.
    fn row(&self, ui: &mut Ui, label: &str, description: &str, control: impl FnOnce(&mut Ui)) {
        if !self.shows(label, description) {
            return;
        }
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            let text_w = (ui.available_width() - 300.0).max(200.0);
            ui.vertical(|ui| {
                ui.set_width(text_w);
                ui.label(RichText::new(label).size(14.0).color(theme::TEXT));
                if !description.is_empty() {
                    ui.label(RichText::new(description).size(12.0).color(theme::FAINT));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), control);
        });
        ui.add_space(4.0);
    }

    /// A row whose control sits under its text (sliders, lists).
    fn wide(&self, ui: &mut Ui, label: &str, description: &str, control: impl FnOnce(&mut Ui)) {
        if !self.shows(label, description) {
            return;
        }
        ui.label(RichText::new(label).size(14.0).color(theme::TEXT));
        if !description.is_empty() {
            ui.label(RichText::new(description).size(12.0).color(theme::FAINT));
        }
        ui.add_space(4.0);
        control(ui);
        ui.add_space(10.0);
    }
}

/// A titled card (just its rows while searching).
fn group(ui: &mut Ui, searching: bool, title: &str, add: impl FnOnce(&mut Ui)) {
    if searching {
        add(ui);
        return;
    }
    theme::card(ui, |ui| {
        ui.label(RichText::new(title).size(15.0).strong().color(theme::TEXT));
        ui.add_space(8.0);
        add(ui);
    });
    ui.add_space(14.0);
}

fn slider_width(ui: &mut Ui) {
    ui.spacing_mut().slider_width = (ui.available_width() - 90.0).clamp(160.0, 520.0);
}

impl ReaderApp {
    /// The settings page, over everything else.
    pub(super) fn settings_page(&mut self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let before = self.settings.clone();
        let mut close = false;
        egui::Area::new(egui::Id::unique("settings_page")).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            ui.painter().rect_filled(screen, CornerRadius::ZERO, theme::BG);
            ui.allocate_rect(screen, Sense::click());
            let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            // The title bar.
            let bar = Rect::from_min_size(screen.min, vec2(screen.width(), chrome::BAR_H + 4.0));
            ui.painter().rect_filled(bar, CornerRadius::ZERO, theme::RAIL);
            ui.painter().line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, theme::BORDER));
            if !fullscreen {
                chrome::drag_area(ui, bar);
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(10.0, 0.0))), |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let logo = chrome::logo(ui.ctx());
                    ui.add(egui::Image::new(&logo).fit_to_exact_size(vec2(28.0, 28.0)));
                    ui.add_space(8.0);
                    if theme::button(ui, Some(Icon::ChevronLeft), "Settings", Kind::Ghost).on_hover_text("Close (Esc)").clicked() {
                        close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !fullscreen {
                            chrome::window_buttons(ui);
                        }
                    });
                });
            });
            // Sections on the left.
            let side = Rect::from_min_max(pos2(screen.left(), bar.bottom()), pos2(screen.left() + 230.0, screen.bottom()));
            ui.painter().rect_filled(side, CornerRadius::ZERO, theme::RAIL);
            ui.painter().line_segment([side.right_top(), side.right_bottom()], Stroke::new(1.0, theme::BORDER));
            ui.scope_builder(egui::UiBuilder::new().max_rect(side.shrink2(vec2(10.0, 14.0))), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_query).id_salt("settings_query")
                        .hint_text("Search settings")
                        .desired_width(f32::INFINITY)
                        .margin(vec2(10.0, 7.0)),
                );
                ui.add_space(10.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for s in Section::ALL {
                    let on = self.settings_query.is_empty() && self.settings_section == s;
                    if section_item(ui, s, on).clicked() {
                        self.settings_section = s;
                        self.settings_query.clear();
                    }
                }
            });
            // The section (or everything the search finds).
            let content = Rect::from_min_max(pos2(side.right(), bar.bottom()), screen.max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
                egui::ScrollArea::vertical().id_salt("settings_scroll").auto_shrink([false, false]).show(ui, |ui| {
                    egui::Frame::NONE.inner_margin(egui::Margin { left: 32, right: 32, top: 24, bottom: 40 }).show(ui, |ui| {
                        ui.set_max_width(ui.available_width().min(760.0));
                        let query = self.settings_query.trim().to_lowercase();
                        let rows = Rows { query: query.clone(), dry: false, hits: Default::default() };
                        if query.is_empty() {
                            let s = self.settings_section;
                            theme::title(ui, s.name());
                            ui.label(RichText::new(s.about()).color(theme::MUTED));
                            ui.add_space(18.0);
                            self.section(ui, ctx, s, &rows);
                        } else {
                            theme::title(ui, &format!("Settings matching “{}”", self.settings_query.trim()));
                            ui.add_space(14.0);
                            let mut any = false;
                            for s in Section::ALL {
                                let dry = Rows { query: query.clone(), dry: true, hits: Default::default() };
                                self.section(ui, ctx, s, &dry);
                                if dry.hits.get() == 0 {
                                    continue;
                                }
                                any = true;
                                theme::section_label(ui, s.name());
                                ui.add_space(4.0);
                                self.section(ui, ctx, s, &rows);
                                ui.add_space(12.0);
                            }
                            if !any {
                                ui.label(RichText::new("No setting matches. Keys are under Keyboard; actions are in the command palette (Ctrl+K).").color(theme::MUTED));
                            }
                        }
                    });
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
            self.show_settings = false;
            self.capturing = None;
            self.key_conflict = None;
        }
        if !self.show_settings {
            self.save_settings();
        }
    }

    fn section(&mut self, ui: &mut Ui, ctx: &egui::Context, s: Section, rows: &Rows) {
        let searching = !rows.query.is_empty();
        match s {
            Section::Reading => self.reading_section(ui, rows, searching),
            Section::Display => self.display_section(ui, ctx, rows, searching),
            Section::Library => self.library_section(ui, ctx, rows, searching),
            Section::Downloads => self.downloads_section(ui, rows, searching),
            Section::Backups => self.backups_section(ui, ctx, rows, searching),
            Section::Keyboard => self.keyboard_section(ui, rows),
            Section::Sources => self.sources_section(ui, rows, searching),
            Section::Updates => self.updates_section(ui, rows, searching),
            Section::Advanced => self.advanced_section(ui, ctx, rows, searching),
        }
    }

    fn reading_section(&mut self, ui: &mut Ui, rows: &Rows, searching: bool) {
        let s = &mut self.settings;
        group(ui, searching, "Arrow keys", |ui| {
            rows.wide(ui, "Arrow-key step", "How far one press scrolls, as a share of the window. Keys 1–4 pick the presets while reading.", |ui| {
                ui.horizontal(|ui| {
                    for p in STEP_PRESETS {
                        if theme::chip(ui, &format!("{p:.0}%"), (s.step_percent - p).abs() < 0.5).clicked() {
                            s.step_percent = p;
                        }
                    }
                });
                slider_width(ui);
                ui.add(egui::Slider::new(&mut s.step_percent, 5.0..=100.0).step_by(1.0).suffix("%"));
            });
            rows.wide(ui, "Scroll animation", "Time one step takes to cover most of its distance. 0 jumps at once.", |ui| {
                slider_width(ui);
                ui.add(egui::Slider::new(&mut s.anim_ms, 0.0..=600.0).suffix(" ms"));
            });
            rows.row(ui, "Holding an arrow key", "Scroll smoothly while held, or one step per press.", |ui| {
                theme::segmented(ui, &mut s.hold, &[(HoldPolicy::RepeatSteps, "Smooth"), (HoldPolicy::IgnoreRepeats, "One step")]);
            });
            if s.hold == HoldPolicy::RepeatSteps {
                rows.wide(ui, "Held-key speed limit", "Screens per second at most while a key is held (0: no limit).", |ui| {
                    slider_width(ui);
                    ui.add(egui::Slider::new(&mut s.hold_speed, 0.0..=15.0).suffix(" screens/s"));
                });
            }
        });
        group(ui, searching, "Mouse and auto-scroll", |ui| {
            rows.wide(ui, "Mouse wheel step", "How far one notch scrolls. Touchpads scroll by their own amounts.", |ui| {
                slider_width(ui);
                ui.add(egui::Slider::new(&mut s.wheel_px, 20.0..=800.0).suffix(" px"));
            });
            rows.wide(ui, "Auto-scroll speed", "A starts and stops auto-scroll; [ and ] change its speed.", |ui| {
                slider_width(ui);
                ui.add(egui::Slider::new(&mut s.auto_scroll_speed, 10.0..=1000.0).logarithmic(true).suffix(" px/s"));
            });
        });
        group(ui, searching, "End of the last chapter", |ui| {
            rows.row(
                ui,
                "Go back to",
                "Scrolling on at the end of the last chapter there is shows \"End of chapter\" and goes back here after 3 seconds.",
                |ui| {
                    theme::segmented(ui, &mut s.after_last_chapter, &[(super::AfterLast::Library, "Library"), (super::AfterLast::Series, "Series page")]);
                },
            );
        });
    }

    fn display_section(&mut self, ui: &mut Ui, ctx: &egui::Context, rows: &Rows, searching: bool) {
        let own = self.series_zoom.map(|(_, z)| z.width_percent);
        let reading_series = self.current_series().is_some() && self.open.is_some();
        let shown = self.shown_percent(ctx);
        let mut series_change = None;
        let mut series_reset = false;
        let s = &mut self.settings;
        group(ui, searching, "Layout", |ui| {
            rows.row(ui, "Titles on covers", "Series names under the library's covers.", |ui| {
                theme::switch(ui, &mut s.show_cover_titles);
            });
        });
        group(ui, searching, "Pages", |ui| {
            if reading_series && let Some(mut p) = shown {
                rows.wide(ui, "Page width for this series", "Also in the reader's options panel and its top bar.", |ui| {
                    ui.horizontal(|ui| {
                        slider_width(ui);
                        if ui.add(egui::Slider::new(&mut p, 10.0..=100.0).suffix("% of window").fixed_decimals(0)).changed() {
                            series_change = Some(p);
                        }
                        if own.is_some() && theme::button(ui, None, "Use the default", Kind::Ghost).clicked() {
                            series_reset = true;
                        }
                    });
                });
            }
            rows.row(ui, "Default page width", "For series without their own width.", |ui| {
                theme::segmented(ui, &mut s.width_mode, &[(WidthMode::Window, "Share of window"), (WidthMode::Native, "1:1 pixels")]);
            });
            if s.width_mode == WidthMode::Window {
                rows.wide(ui, "Share of the window", "", |ui| {
                    slider_width(ui);
                    ui.add(egui::Slider::new(&mut s.width_percent, 10.0..=100.0).suffix("%").fixed_decimals(0));
                });
                rows.row(ui, "Never wider than the image", "Like a browser: one image pixel per screen point (× the Windows display scale).", |ui| {
                    theme::switch(ui, &mut s.no_upscale);
                });
            }
            rows.row(ui, "Background", "Around and between pages.", |ui| {
                ui.color_edit_button_srgb(&mut s.background);
                for (name, c) in [("White", [255, 255, 255]), ("Gray", [32, 32, 32]), ("Black", [0, 0, 0])] {
                    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                    let on = s.background == c;
                    ui.painter().circle(r.center(), 11.0, Color32::from_rgb(c[0], c[1], c[2]), Stroke::new(2.0, if on { theme::ACCENT_TEXT } else { theme::BORDER2 }));
                    if resp.on_hover_text(name).on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        s.background = c;
                    }
                }
            });
            rows.row(ui, "Smooth scaling", "Off: sharp pixels when pages are scaled.", |ui| {
                theme::switch(ui, &mut s.linear_filter);
            });
            rows.row(ui, "Chapter position marker", "A thin bar at the reader's right edge.", |ui| {
                theme::switch(ui, &mut s.show_progress);
            });
        });
        if series_reset {
            self.reset_zoom();
        } else if let Some(p) = series_change {
            self.zoom_to(p);
        }
    }

    fn library_section(&mut self, ui: &mut Ui, ctx: &egui::Context, rows: &Rows, searching: bool) {
        let mut action = None;
        group(ui, searching, "Library folders", |ui| {
            rows.wide(ui, "Library folders", "Series are found up to six folders deep. Files are never changed.", |ui| {
                if let Some(lib) = &mut self.library {
                    let roots = lib.roots();
                    if roots.is_empty() {
                        ui.label(RichText::new("None yet.").color(theme::MUTED));
                    }
                    for (id, path) in roots {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                            theme::paint_icon(ui.painter(), r, Icon::Folder, theme::MUTED);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::button(ui, None, "Remove", Kind::Ghost).on_hover_text("Its series leave the library; files are not touched").clicked() {
                                    let _ = db::remove_root(&mut lib.conn, id);
                                    lib.reload();
                                }
                                if theme::button(ui, None, "Open", Kind::Ghost).clicked() {
                                    library::open_folder(&path);
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let text = path.display().to_string();
                                    ui.add(egui::Label::new(RichText::new(&text).monospace().color(theme::TEXT)).truncate()).on_hover_text(text);
                                });
                            });
                        });
                    }
                    ui.horizontal(|ui| {
                        if theme::button(ui, Some(Icon::Plus), "Add folder", Kind::Primary).clicked() {
                            action = Some(library::Action::AddFolder);
                        }
                        if theme::button(ui, Some(Icon::Refresh), "Rescan now", Kind::Secondary).clicked() {
                            lib.rescan();
                        }
                    });
                }
            });
            rows.row(ui, "Coming from Suwayomi or Mihon?", "Brings in library series from the ten sources with read marks, bookmarks, places and categories.", |ui| {
                if theme::button(ui, None, "Import a backup", Kind::Secondary).clicked() {
                    action = Some(library::Action::ImportBackup);
                }
            });
        });
        let s = &mut self.settings;
        group(ui, searching, "New chapters", |ui| {
            rows.row(ui, "Check online series automatically", "While Vertika is open or in the tray, and at start when a check is due.", |ui| {
                if theme::button(ui, Some(Icon::Refresh), "Check now", Kind::Secondary).clicked()
                    && let Some(lib) = &mut self.library
                {
                    lib.update_library();
                }
                let name = |h: u32| match h {
                    0 => "Only when I press Check now".to_owned(),
                    1 => "Every hour".to_owned(),
                    h => format!("Every {h} hours"),
                };
                egui::ComboBox::from_id_salt("modern_update_hours").selected_text(name(s.update_hours)).show_ui(ui, |ui| {
                    for h in UPDATE_HOURS {
                        ui.selectable_value(&mut s.update_hours, h, name(h));
                    }
                });
            });
            rows.row(ui, "Download chapters that checks find", "For reading offline.", |ui| {
                theme::switch(ui, &mut s.auto_download_new);
            });
        });
        group(ui, searching, "Starting and closing", |ui| {
            rows.row(ui, "Reopen the chapter I was reading", "At the exact spot, straight into the reader.", |ui| {
                theme::switch(ui, &mut s.resume_on_start);
            });
            rows.row(ui, "Closing keeps Vertika in the tray", "So checks for new chapters and daily backups keep running. Quit from the tray icon or the command palette.", |ui| {
                theme::switch(ui, &mut s.close_to_tray);
            });
        });
        if let Some(a) = action {
            self.handle_action(ctx, a);
        }
    }

    fn downloads_section(&mut self, ui: &mut Ui, rows: &Rows, searching: bool) {
        let s = &mut self.settings;
        group(ui, searching, "Downloads", |ui| {
            rows.row(ui, "Download ahead while reading", "The next unread online chapters, in the background.", |ui| {
                let name = |n: u32| match n {
                    0 => "Off".to_owned(),
                    1 => "Next chapter".to_owned(),
                    n => format!("Next {n} chapters"),
                };
                egui::ComboBox::from_id_salt("modern_ahead").selected_text(name(s.download_ahead)).show_ui(ui, |ui| {
                    for n in DOWNLOAD_AHEAD {
                        ui.selectable_value(&mut s.download_ahead, n, name(n));
                    }
                });
            });
            rows.row(ui, "Download chapters that checks find", "", |ui| {
                theme::switch(ui, &mut s.auto_download_new);
            });
            rows.row(ui, "Delete downloads once read", "When a downloaded chapter has been read to the end and you move on from it.", |ui| {
                theme::switch(ui, &mut s.delete_after_read);
            });
            let dir = s.download_folder.clone().unwrap_or_else(crate::downloads::default_root);
            rows.wide(ui, "Download folder", "Chapters go in Source \\ Series \\ Chapter. Ones already downloaded stay where they are and still open.", |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(dir.display().to_string()).monospace().color(theme::TEXT2));
                    if theme::button(ui, None, "Change", Kind::Ghost).clicked()
                        && let Some(p) = rfd::FileDialog::new().set_directory(&dir).pick_folder()
                    {
                        s.download_folder = Some(p);
                    }
                    if s.download_folder.is_some() && theme::button(ui, None, "Default", Kind::Ghost).clicked() {
                        s.download_folder = None;
                    }
                    if theme::button(ui, None, "Open", Kind::Ghost).clicked() {
                        let _ = std::fs::create_dir_all(&dir);
                        library::open_folder(&dir);
                    }
                });
            });
            rows.row(ui, "Save chapters as", "CBZ is one file per chapter that other comic readers open too.", |ui| {
                theme::segmented(ui, &mut s.download_format, &[(crate::downloads::Format::Folder, "Folder of images"), (crate::downloads::Format::Cbz, "CBZ")]);
            });
        });
        group(ui, searching, "Page cache", |ui| {
            rows.row(ui, "Page cache size", "Online pages kept for re-reading; the least recently read go first. Downloads don't count.", |ui| {
                let before = s.cache_mb;
                let name = |mb: u64| if mb >= 1024 { format!("{} GB", mb / 1024) } else { format!("{mb} MB") };
                egui::ComboBox::from_id_salt("modern_cache").selected_text(name(s.cache_mb)).show_ui(ui, |ui| {
                    for mb in CACHE_SIZES {
                        ui.selectable_value(&mut s.cache_mb, mb, name(mb));
                    }
                });
                if s.cache_mb != before {
                    prune_cache(s.cache_mb, std::time::Duration::ZERO);
                }
            });
        });
    }

    fn backups_section(&mut self, ui: &mut Ui, ctx: &egui::Context, rows: &Rows, searching: bool) {
        let mut action = None;
        let s = &mut self.settings;
        group(ui, searching, "Backups", |ui| {
            rows.row(ui, "Back up daily", &format!("While Vertika runs; the newest {} are kept.", library::BACKUPS_KEPT), |ui| {
                theme::switch(ui, &mut s.auto_backup);
            });
            let dir = s.backup_folder.clone().unwrap_or_else(library::default_backup_dir);
            rows.wide(ui, "Backup folder", "A synced folder (OneDrive and the like) keeps them safe elsewhere.", |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(dir.display().to_string()).monospace().color(theme::TEXT2));
                    if theme::button(ui, None, "Change", Kind::Ghost).clicked()
                        && let Some(p) = rfd::FileDialog::new().set_directory(&dir).pick_folder()
                    {
                        s.backup_folder = Some(p);
                    }
                    if s.backup_folder.is_some() && theme::button(ui, None, "Default", Kind::Ghost).clicked() {
                        s.backup_folder = None;
                    }
                });
            });
            rows.row(ui, "Back up now", "", |ui| {
                if theme::button(ui, None, "Back up now", Kind::Primary).clicked() {
                    action = Some(library::Action::BackUpNow);
                }
            });
            rows.row(ui, "Restore from a backup", "Takes effect when Vertika next starts; the current library is kept as a backup too.", |ui| {
                if theme::button(ui, None, "Restore", Kind::Secondary).clicked() {
                    action = Some(library::Action::RestoreBackup);
                }
                if theme::button(ui, None, "Open folder", Kind::Ghost).clicked() {
                    action = Some(library::Action::OpenBackups);
                }
            });
        });
        if let Some(a) = action {
            self.handle_action(ctx, a);
        }
    }

    fn keyboard_section(&mut self, ui: &mut Ui, rows: &Rows) {
        if rows.dry {
            for c in Command::ALL {
                let keys: Vec<String> = self.settings.keys.bindings(c).iter().map(|b| b.to_string()).collect();
                if rows.hit(&format!("{} {}", c.label(), keys.join(" "))) {
                    rows.hits.set(rows.hits.get() + 1);
                }
            }
            return;
        }
        let groups: [(&str, &[Command]); 3] = [
            (
                "While reading",
                &[
                    Command::StepDown,
                    Command::StepUp,
                    Command::ScreenDown,
                    Command::ScreenUp,
                    Command::ChapterStart,
                    Command::ChapterEnd,
                    Command::NextChapter,
                    Command::PrevChapter,
                    Command::Step1,
                    Command::Step2,
                    Command::Step3,
                    Command::Step4,
                    Command::ZoomIn,
                    Command::ZoomOut,
                    Command::ZoomReset,
                    Command::AutoScroll,
                    Command::AutoScrollFaster,
                    Command::AutoScrollSlower,
                    Command::RetryPages,
                    Command::Fullscreen,
                    Command::Back,
                ],
            ),
            ("In the library", &[Command::Continue, Command::OpenFile, Command::OpenFolder]),
            ("Anywhere", &[Command::Palette, Command::Settings, Command::Keys, Command::Stats]),
        ];
        let searching = !rows.query.is_empty();
        if !searching {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Click a key to remove it.").color(theme::MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, None, "Reset all keys", Kind::Secondary).clicked() {
                        self.settings.keys.reset_all();
                        self.save_settings();
                    }
                });
            });
            ui.add_space(10.0);
        }
        for (title, commands) in groups {
            let shown: Vec<Command> = commands
                .iter()
                .copied()
                .filter(|c| {
                    let keys: Vec<String> = self.settings.keys.bindings(*c).iter().map(|b| b.to_string()).collect();
                    rows.hit(&format!("{} {}", c.label(), keys.join(" ")))
                })
                .collect();
            if shown.is_empty() {
                continue;
            }
            group(ui, searching, title, |ui| {
                for c in shown {
                    self.key_row(ui, c);
                }
            });
        }
        if !searching {
            group(ui, false, "Mouse and touchpad", |ui| {
                for line in [
                    "Wheel or two fingers: scroll. Ctrl + wheel: page width.",
                    "Move the mouse over the reader: its controls show for a moment.",
                    "Right-click the page: the reader menu. Right-click a cover or chapter: its menu.",
                    "Ctrl-click / Shift-click covers or chapters: select them.",
                    "Drop a folder or archive on the window: open it.",
                ] {
                    ui.label(RichText::new(line).color(theme::TEXT2));
                }
            });
        }
    }

    fn key_row(&mut self, ui: &mut Ui, c: Command) {
        let capturing = self.capturing == Some(c);
        let fill = if capturing { Color32::from_rgb(23, 32, 58) } else { Color32::TRANSPARENT };
        egui::Frame::NONE.fill(fill).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.label(RichText::new(c.label()).color(theme::TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.settings.keys.is_default(c) && theme::button(ui, None, "Default", Kind::Ghost).on_hover_text("Back to its default keys").clicked() {
                        self.settings.keys.reset(c);
                        self.save_settings();
                    }
                    if capturing {
                        ui.label(RichText::new("Press a key (Esc cancels)").color(theme::ACCENT_TEXT));
                    } else if theme::button(ui, Some(Icon::Plus), "Add key", Kind::Ghost).clicked() {
                        self.capturing = Some(c);
                        self.key_conflict = None;
                    }
                    for b in self.settings.keys.bindings(c).into_iter().rev() {
                        if key_chip(ui, &b.to_string()).on_hover_text("Remove this key").clicked() {
                            self.settings.keys.remove(c, b);
                            self.save_settings();
                        }
                    }
                });
            });
            if let Some((cmd, b, other)) = self.key_conflict
                && cmd == c
            {
                egui::Frame::NONE.fill(theme::WARN_BG).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("{b} is already “{}”. Press Enter to move it here, or press another key.", other.label()))
                            .color(theme::WARN_TEXT),
                    );
                });
            }
        });
    }

    fn sources_section(&mut self, ui: &mut Ui, rows: &Rows, searching: bool) {
        let broken = crate::health::current();
        group(ui, searching, "Sources", |ui| {
            for s in sources::all() {
                let issue = broken.iter().find(|b| b.source == s.name() || b.source == s.id());
                let desc = match issue {
                    Some(b) => format!("May have changed its site: {}.", b.error),
                    None => "Working as far as Vertika knows".to_owned(),
                };
                rows.row(ui, s.name(), &desc, |ui| {
                    if let Some(b) = issue {
                        if theme::button(ui, None, "Save report", Kind::Secondary).on_hover_text("Saves and copies a report of what failed, with the page the site sent").clicked()
                            && let Ok((dir, text)) = crate::health::save_report(b)
                        {
                            ui.ctx().copy_text(text);
                            library::open_folder(&dir);
                        }
                        theme::badge(ui, "Changed?", theme::WARN_BG, theme::NEW);
                    } else {
                        theme::badge(ui, "OK", Color32::from_rgb(30, 42, 34), theme::OK);
                    }
                });
            }
            rows.row(ui, "Check all sources", "Tries each site's list, search, a series and a chapter, to spot sites that changed.", |ui| {
                if theme::button(ui, Some(Icon::Refresh), "Check all now", Kind::Secondary).clicked()
                    && let Some(lib) = &mut self.library
                {
                    lib.check_sources();
                }
            });
        });
    }

    fn updates_section(&mut self, ui: &mut Ui, rows: &Rows, searching: bool) {
        let title = format!("Version {}", crate::updates::VERSION);
        group(ui, searching, &title, |ui| {
            rows.row(ui, "Check for updates daily", "Half a minute after Vertika starts, then once a day.", |ui| {
                theme::switch(ui, &mut self.settings.check_app_updates);
            });
            rows.row(
                ui,
                "Install updates automatically",
                "A new version downloads by itself and installs when you quit Vertika (or when it next starts), never while you're reading. Not for portable copies.",
                |ui| {
                    theme::switch(ui, &mut self.settings.auto_install_updates);
                },
            );
            if rows.shows("Update Vertika", "check now, update and restart") {
                self.app_updates_ui(ui, false);
            }
        });
    }

    fn advanced_section(&mut self, ui: &mut Ui, ctx: &egui::Context, rows: &Rows, searching: bool) {
        let mut toggle_trace = false;
        let mut save_recent = false;
        let mut open_log = false;
        let mut graphics = None;
        let s = &mut self.settings;
        group(ui, searching, "Preloading", |ui| {
            rows.row(ui, "Pages decoded ahead", "Below the screen, ready before you reach them.", |ui| {
                ui.add(egui::DragValue::new(&mut s.preload_ahead).range(0..=10));
            });
            rows.row(ui, "Pages kept behind", "Above the screen, for scrolling back.", |ui| {
                ui.add(egui::DragValue::new(&mut s.keep_behind).range(0..=10));
            });
            rows.row(ui, "Preload limit", "Screens below the window at most, so very tall pages don't preload too far.", |ui| {
                ui.add(egui::DragValue::new(&mut s.preload_screens).range(0.5..=20.0).speed(0.1).suffix(" screens"));
            });
        });
        group(ui, searching, "Memory", |ui| {
            rows.row(ui, "Graphics memory for pages", "Older pages are dropped beyond it (decoded again when needed).", |ui| {
                ui.add(egui::DragValue::new(&mut s.gpu_budget_mb).range(64..=4096).suffix(" MB"));
            });
            rows.row(ui, "Decoded pages kept in memory", "0 keeps none once they are on the graphics card.", |ui| {
                ui.add(egui::DragValue::new(&mut s.cpu_budget_mb).range(0..=2048).suffix(" MB"));
            });
            rows.row(ui, "Texture upload per frame", "How much of a decoded page is sent to the graphics card each frame.", |ui| {
                ui.add(egui::DragValue::new(&mut s.upload_mb_per_frame).range(1..=64).suffix(" MB"));
            });
        });
        group(ui, searching, "Timing", |ui| {
            rows.row(ui, "Even out frame timing", "Animate by whole screen refreshes instead of measured frame times.", |ui| {
                theme::switch(ui, &mut s.even_frames);
            });
            if cfg!(windows) {
                let saved = crate::gpu::Graphics::saved();
                let mut choice = saved;
                rows.row(
                    ui,
                    "Graphics",
                    "Vulkan has the lowest overhead. If scrolling stutters now and then, try Direct3D 12. Takes effect when Vertika next starts.",
                    |ui| {
                        egui::ComboBox::from_id_salt("graphics_api").selected_text(choice.name()).show_ui(ui, |ui| {
                            for g in crate::gpu::Graphics::ALL {
                                ui.selectable_value(&mut choice, g, g.name());
                            }
                        });
                    },
                );
                if choice != saved {
                    graphics = Some(choice);
                }
            }
            rows.row(ui, "Performance overlay", "Frame times, decoding, memory and start-up timings (F3).", |ui| {
                theme::switch(ui, &mut s.show_stats);
            });
            rows.row(
                ui,
                "Record scroll timing",
                "For tracking down stutter: every frame's timing, key and page load go to scroll-trace.txt in the data folder until you turn it off.",
                |ui| {
                    let mut on = super::tracing();
                    toggle_trace = theme::switch(ui, &mut on).changed();
                    if theme::button(ui, Some(Icon::Folder), "Open folder", Kind::Ghost).on_hover_text("Where scroll-trace.txt is").clicked() {
                        library::open_folder(&library::data_dir());
                    }
                },
            );
            rows.row(
                ui,
                "Diagnostic logs",
                "Keeps the chapter-open log and the last 20 seconds of scroll timing, for tracking down slow openings and stutter.",
                |ui| {
                    theme::switch(ui, &mut s.diagnostics);
                },
            );
            if s.diagnostics {
                rows.row(
                    ui,
                    "Save the last 20 seconds",
                    "Right after a stutter, saves them to scroll-trace.txt (also in the command palette).",
                    |ui| {
                        save_recent = theme::button(ui, None, "Save", Kind::Secondary).clicked();
                    },
                );
            }
        });
        let mut open_failures_log = false;
        group(ui, searching, "Diagnostics & logs", |ui| {
            rows.row(
                ui,
                "Chapter-open log",
                "Where the time went for each of the last 50 chapter openings, step by step: the site's pacing, each request, the cache, decoding, drawing. Kept in open-log.txt in the data folder.",
                |ui| {
                    open_log = theme::button(ui, None, "Open", Kind::Secondary).on_hover_text("open-log.txt").clicked();
                },
            );
            rows.row(
                ui,
                "Update failure log",
                "Log of recent library update checks and any series that could not be updated, with error details.",
                |ui| {
                    open_failures_log = theme::button(ui, None, "View", Kind::Secondary).clicked();
                },
            );
        });
        if open_log {
            self.open_open_log();
        }
        if open_failures_log {
            self.open_update_failures_log();
        }
        if toggle_trace {
            self.toggle_trace(ctx);
        }
        if save_recent {
            self.save_recent_trace(ctx);
        }
        if let Some(g) = graphics {
            match g.save() {
                Ok(()) => self.notify(format!("{} from the next start: quit Vertika and open it again", g.name())),
                Err(e) => self.notify(format!("Couldn't save the graphics choice: {e}")),
            }
        }
    }
}

fn section_item(ui: &mut Ui, s: Section, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if on {
        ui.painter().rect_filled(rect, CornerRadius::same(8), theme::RAISED);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(8), theme::SURFACE2);
    }
    let fg = if on { Color32::WHITE } else { theme::TEXT2 };
    theme::paint_icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 21.0, rect.center().y), vec2(17.0, 17.0)), s.icon(), fg);
    ui.painter().text(pos2(rect.left() + 42.0, rect.center().y), egui::Align2::LEFT_CENTER, s.name(), FontId::proportional(14.0), fg);
    resp
}

fn key_chip(ui: &mut Ui, text: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::monospace(12.0), theme::TEXT);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 30.0, 26.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let fill = if resp.hovered() { Color32::from_rgb(60, 36, 36) } else { theme::RAISED };
    ui.painter().rect(rect, CornerRadius::same(6), fill, Stroke::new(1.0, theme::BORDER2), StrokeKind::Inside);
    ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, theme::TEXT);
    let x = Rect::from_center_size(pos2(rect.right() - 11.0, rect.center().y), vec2(10.0, 10.0));
    theme::paint_icon(ui.painter(), x, Icon::Close, if resp.hovered() { theme::ERR } else { theme::FAINT });
    resp
}
