//! "End of chapter": scrolling on at the end of the last chapter there is
//! (no next one yet) counts down and goes back to the series.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Key, RichText, vec2};

use super::{AfterLast, ReaderApp, View, trace};
use crate::db;
use crate::theme::{self, Kind};

/// How long the countdown runs.
const COUNTDOWN: Duration = Duration::from_secs(3);

impl ReaderApp {
    /// At the very end of the last chapter there is.
    pub(super) fn at_end(&self) -> bool {
        self.open.as_ref().is_some_and(|o| o.no_next) && self.scroll.pos() >= self.scroll.max() - 0.5
    }

    /// Scrolling down was asked for: at the end, that starts the countdown.
    pub(super) fn scroll_down_asked(&mut self) {
        if let Some(open) = &mut self.open {
            if open.next_failed {
                open.next_failed = false;
            }
        }
        if self.end_countdown.is_none() && self.at_end() {
            trace(format_args!("end of chapter countdown"));
            self.end_countdown = Some(Instant::now());
        }
    }

    fn leave_at_end(&mut self) {
        self.end_countdown = None;
        self.close_reader();
        if self.settings.after_last_chapter == AfterLast::Library {
            self.view = View::Library;
        }
    }

    /// The countdown card, while it runs; going back when it ends.
    pub(super) fn end_splash(&mut self, ctx: &egui::Context) {
        let Some(started) = self.end_countdown else { return };
        // Scrolling back up (or a new chapter turning up) stays.
        if !self.at_end() {
            self.end_countdown = None;
            return;
        }
        let left = COUNTDOWN.saturating_sub(started.elapsed());
        let go_now = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
        if left.is_zero() || go_now {
            self.leave_at_end();
            return;
        }
        let place = match self.settings.after_last_chapter {
            AfterLast::Library => None,
            AfterLast::Series => self
                .current()
                .and_then(|(s, _)| s.row.as_ref().map(|r| r.series_id))
                .and_then(|id| self.library.as_ref().and_then(|l| db::series(&l.conn, id).ok().flatten()))
                .map(|s| s.title),
        }
        .unwrap_or_else(|| "the library".to_owned());
        let seconds = left.as_secs_f32().ceil() as u32;
        let mut stay = false;
        let mut go = false;
        egui::Area::new(egui::Id::unique("end_splash")).order(egui::Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            let frame = egui::Frame::NONE.fill(theme::RAISED).stroke(egui::Stroke::new(1.0, theme::BORDER2)).corner_radius(14).inner_margin(28);
            frame.show(ui, |ui| {
                ui.set_width(340.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("End of chapter").size(22.0).strong());
                    ui.add_space(4.0);
                    ui.label(RichText::new("There's no next chapter yet.").weak());
                    ui.add_space(14.0);
                    ui.label(RichText::new(format!("Back to {place} in {seconds}")).size(15.0));
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        // Two buttons of one width, centred.
                        let w = 2.0 * 96.0 + ui.spacing().item_spacing.x;
                        ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                        let button = |ui: &mut egui::Ui, text: &str, primary: bool| {
                            ui.allocate_ui_with_layout(vec2(96.0, 34.0), egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                                theme::sized_button(ui, None, text, if primary { Kind::Primary } else { Kind::Secondary }, 34.0)
                            })
                            .inner
                        };
                        stay = button(ui, "Stay", false).on_hover_text("Esc, or scroll up").clicked();
                        go = button(ui, "Go now", true).on_hover_text("Enter").clicked();
                    });
                });
            });
        });
        if stay {
            self.end_countdown = None;
        } else if go {
            self.leave_at_end();
        } else {
            ctx.request_repaint_after(Duration::from_millis(100).min(left));
        }
    }
}
