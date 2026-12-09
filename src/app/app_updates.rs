//! Updating Vertika itself: the settings for it (both layouts), the notice
//! in the library when a new version is out, and installing it.

use eframe::egui::{self, Align2, RichText, Ui, vec2};

use super::ReaderApp;
use crate::library;
use crate::theme::{self, Kind};
use crate::updates::{self, State};

impl ReaderApp {
    /// Follows the setting, and installs a downloaded update.
    pub(super) fn poll_app_update(&mut self, ctx: &egui::Context) {
        self.check_app_updates.store(self.settings.check_app_updates, std::sync::atomic::Ordering::Relaxed);
        self.updater.auto_install.store(self.settings.auto_install_updates, std::sync::atomic::Ordering::Relaxed);
        let State::Ready(path) = self.updater.state() else { return };
        self.updater.reset();
        // Installed now, so not again at quit.
        updates::forget_staged();
        if updates::portable() {
            if let Some(dir) = path.parent() {
                library::open_folder(dir);
            }
            self.notify(format!("Downloaded {}: unzip it over this Vertika folder", path.file_name().unwrap_or_default().to_string_lossy()));
            return;
        }
        self.save_progress();
        self.save_settings();
        match updates::run_installer(&path) {
            // The installer waits for Vertika to close, then starts it again.
            Ok(()) => self.handle_action(ctx, library::Action::Quit),
            Err(e) => self.notify(format!("Couldn't start the update: {e}")),
        }
    }

    /// A card at the bottom of the library while an update is available or
    /// downloading.
    pub(super) fn app_update_notice(&mut self, ctx: &egui::Context) {
        let state = self.updater.state();
        let hidden = self.updater.notice_hidden.load(std::sync::atomic::Ordering::Relaxed);
        let shows = match &state {
            State::Available(_) => true,
            State::Downloading(..) => !self.updater.staging(),
            State::Staged(_) => !hidden,
            _ => false,
        };
        if self.show_settings || !shows {
            return;
        }
        egui::Area::new(egui::Id::unique("app update"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let frame = egui::Frame::NONE
                    .fill(theme::RAISED)
                    .stroke(egui::Stroke::new(1.0, theme::BORDER2))
                    .corner_radius(10)
                    .inner_margin(14);
                frame.show(ui, |ui| {
                    ui.set_max_width(320.0);
                    match &state {
                        State::Available(r) => {
                            ui.label(RichText::new(format!("Vertika {} is out", r.version)).strong().size(15.0));
                            ui.label(RichText::new(format!("You have {}.", updates::VERSION)).size(12.5).weak());
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let label = if updates::portable() { "Download" } else { "Update and restart" };
                                if button(ui, label, true).clicked() {
                                    self.updater.download(r);
                                }
                                if button(ui, "Later", false).clicked() {
                                    self.updater.reset();
                                }
                                if !r.page.is_empty() && button(ui, "What's new", false).clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&r.page));
                                }
                            });
                        }
                        State::Downloading(done, total) => downloading(ui, *done, *total),
                        State::Staged(version) => {
                            ui.label(RichText::new(format!("Vertika {version} is ready")).strong().size(15.0));
                            ui.label(RichText::new("It installs when you quit Vertika.").size(12.5).weak());
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if button(ui, "Restart now", true).clicked() {
                                    self.updater.install_staged_now();
                                }
                                if button(ui, "Hide", false).clicked() {
                                    self.updater.notice_hidden.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                            });
                        }
                        _ => {}
                    }
                });
            });
    }

    /// The update settings: Check now and Update, and (with
    /// `daily`) the daily check's on/off.
    pub(super) fn app_updates_ui(&mut self, ui: &mut Ui, daily: bool) {
        let weak = theme::FAINT;
        let faint = |t: &str| RichText::new(t).size(12.0).color(weak);
        if daily {
            ui.checkbox(&mut self.settings.check_app_updates, "Check for a new Vertika once a day");
            ui.checkbox(&mut self.settings.auto_install_updates, "Install new versions automatically (when you quit Vertika)");
            ui.add_space(6.0);
        }

        let state = self.updater.state();
        ui.horizontal(|ui| {
            let busy = matches!(state, State::Checking | State::Downloading(..));
            if ui.add_enabled_ui(!busy, |ui| button(ui, "Check now", false)).inner.clicked() {
                self.updater.check();
            }
            if let State::Staged(_) = &state
                && button(ui, "Restart now", true).clicked()
            {
                self.updater.install_staged_now();
            }
            if let State::Available(r) = &state {
                let label = if updates::portable() { "Download" } else { "Update and restart" };
                if button(ui, label, true).clicked() {
                    self.updater.download(r);
                }
            }
        });
        let (text, color) = match &state {
            State::Idle => (String::new(), None),
            State::Checking => ("Checking".into(), None),
            State::UpToDate => (format!("Vertika {} is the newest version.", updates::VERSION), Some(theme::OK)),
            State::Available(r) => (format!("Vertika {} is out (you have {}).", r.version, updates::VERSION), Some(theme::NEW)),
            State::Downloading(..) if self.updater.staging() => ("Downloading the new version in the background".into(), None),
            State::Downloading(..) => (String::new(), None),
            State::Ready(_) => ("Starting the update".into(), None),
            State::Staged(v) => (format!("Vertika {v} is downloaded and installs when you quit Vertika (or Restart now)."), Some(theme::OK)),
            State::Failed(e) => (capitalized(e), Some(theme::ERR)),
        };
        if let (State::Downloading(done, total), false) = (&state, self.updater.staging()) {
            let (done, total) = (*done, *total);
            downloading(ui, done, total);
        } else if !text.is_empty() {
            ui.label(RichText::new(text).color(color.unwrap_or(ui.visuals().text_color())));
        }
        if updates::portable() {
            ui.label(faint("This copy is portable: an update is downloaded to your Downloads folder, to unzip over this one."));
        }
    }
}

fn button(ui: &mut Ui, text: &str, primary: bool) -> egui::Response {
    theme::button(ui, None, text, if primary { Kind::Primary } else { Kind::Secondary })
}

fn downloading(ui: &mut Ui, done: u64, total: u64) {
    let mb = |b: u64| b as f32 / (1024.0 * 1024.0);
    ui.label(format!("Downloading the update: {:.1} of {:.1} MB", mb(done), mb(total)));
    if total > 0 {
        ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_width(280.0).fill(theme::ACCENT));
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}
