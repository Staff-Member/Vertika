//! The reader's touchpad clean-up (see `handle_input`) for every other
//! scrolling list: the library, history, settings and the rest scroll by
//! egui's own wheel handling, so their events are filtered before egui
//! sees them.
//!
//! Some laptop touchpads send a stray event on its own a moment after a
//! flick has come to rest, or one event the opposite way mid-flick, which
//! made lists jump. Touchpad events (fractional notches) come in bursts
//! every few ms, so the first one after a pause, or a reversal, is held
//! back until another one the same way confirms it, and dropped if none
//! comes within `WHEEL_CONFIRM`. Mouse wheels send whole notches and pass
//! straight through.

use std::time::{Duration, Instant};

use eframe::egui::{self, Event, MouseWheelUnit};

use super::{WHEEL_CONFIRM, trace};

#[derive(Default)]
pub struct WheelFilter {
    /// When the last touchpad event came, and its direction.
    last: Option<(Instant, f32)>,
    /// A touchpad event waiting for a second one to confirm it.
    pending: Option<(Instant, Event)>,
}

fn touchpad_dy(e: &Event) -> Option<f32> {
    match e {
        Event::MouseWheel { unit: MouseWheelUnit::Line, delta, modifiers, .. } if delta.y.fract() != 0.0 && !modifiers.command => Some(delta.y),
        _ => None,
    }
}

impl WheelFilter {
    pub fn filter(&mut self, ctx: &egui::Context, events: &mut Vec<Event>) {
        let now = Instant::now();
        if let Some((t, _)) = &self.pending
            && now - *t >= WHEEL_CONFIRM
        {
            trace(format_args!("dropped lone touchpad event (list)"));
            self.pending = None;
        }
        // Most frames carry no touchpad scrolling: leave them as they are.
        if self.pending.is_none() && !events.iter().any(|e| touchpad_dy(e).is_some()) {
            return;
        }
        let mut out = Vec::with_capacity(events.len());
        for e in events.drain(..) {
            let Some(dy) = touchpad_dy(&e) else {
                out.push(e);
                continue;
            };
            let paused = self.last.is_none_or(|(t, _)| now - t > Duration::from_millis(150));
            let reversing = !paused && self.last.is_some_and(|(_, last)| last.signum() != dy.signum());
            self.last = Some((now, dy));
            if let Some((_, held)) = self.pending.take() {
                if touchpad_dy(&held).is_some_and(|h| h.signum() == dy.signum()) {
                    out.push(held);
                } else {
                    trace(format_args!("dropped stray reverse touchpad event (list)"));
                }
            } else if paused || reversing {
                self.pending = Some((now, e));
                ctx.request_repaint_after(WHEEL_CONFIRM);
                continue;
            }
            out.push(e);
        }
        *events = out;
    }

    /// Forgets any held event (the reader filters its own).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Modifiers, vec2};

    fn wheel(dy: f32) -> Event {
        Event::MouseWheel { unit: MouseWheelUnit::Line, delta: vec2(0.0, dy), modifiers: Modifiers::NONE, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown }
    }

    fn dys(events: &[Event]) -> Vec<f32> {
        events.iter().filter_map(|e| if let Event::MouseWheel { delta, .. } = e { Some(delta.y) } else { None }).collect()
    }

    #[test]
    fn drops_stray_touchpad_events_only() {
        let ctx = egui::Context::default();
        let mut f = WheelFilter::default();
        let mut run = |events: Vec<Event>| {
            let mut events = events;
            f.filter(&ctx, &mut events);
            dys(&events)
        };
        // A flick: the first event waits for the second, then both go.
        assert!(run(vec![wheel(-0.4)]).is_empty());
        assert_eq!(run(vec![wheel(-0.6), wheel(-0.5)]), [-0.4, -0.6, -0.5]);
        // One event the other way mid-flick is dropped once the flick goes on.
        assert!(run(vec![wheel(0.3)]).is_empty());
        assert_eq!(run(vec![wheel(-0.5)]), [-0.5]);
        // A lone event after the flick has stopped never comes through.
        std::thread::sleep(Duration::from_millis(200));
        assert!(run(vec![wheel(0.2)]).is_empty());
        std::thread::sleep(WHEEL_CONFIRM + Duration::from_millis(20));
        assert!(run(vec![]).is_empty());
        // Mouse wheels (whole notches) pass straight through.
        assert_eq!(run(vec![wheel(-1.0)]), [-1.0]);
    }
}
