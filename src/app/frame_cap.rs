//! Noticing frames held back below the display's refresh rate while
//! scrolling, which no setting in Vertika does: on a laptop the graphics
//! driver can do it (NVIDIA's frame-rate limit for background apps, or
//! Battery Boost), and it has been seen to stick at 30 fps on a 240 Hz
//! screen until the window was switched away from and back. When the rate
//! stays well under the refresh for a moment while the window is in front,
//! the window is nudged the way switching back does (see
//! `display::nudge`), and the scroll trace says what happened.

use std::time::{Duration, Instant};

use super::{ReaderApp, trace};
use crate::display;

/// How long frames must be held back before the window is nudged.
const HELD_FOR: Duration = Duration::from_secs(1);
/// The least time between nudges.
const NUDGE_EVERY: Duration = Duration::from_secs(30);
/// How often the display's refresh rate is asked for again.
const ASK_EVERY: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct FrameCap {
    hz: Option<f64>,
    asked: Option<Instant>,
    held_since: Option<Instant>,
    nudged: Option<Instant>,
    /// After a nudge: when, and the frame rate before it.
    checking: Option<(Instant, f64)>,
}

impl ReaderApp {
    /// While scrolling: compares the steady frame rate with the display's
    /// refresh rate, and nudges the window when frames are held back.
    pub(super) fn watch_frame_cap(&mut self, focused: bool) {
        let now = Instant::now();
        let hwnd = self.hwnd;
        let fc = &mut self.frame_cap;
        if fc.asked.is_none_or(|t| now - t > ASK_EVERY) {
            fc.hz = display::refresh_hz(hwnd);
            fc.asked = Some(now);
        }
        // The pacer has no steady rate yet (just after a nudge, say).
        let (Some(hz), Some(period)) = (fc.hz, self.pacer.period()) else { return };
        let fps = 1.0 / period;
        let held = focused && fps < 0.6 * hz;
        if let Some((at, before)) = fc.checking {
            if !held {
                trace(format_args!("frame rate back to {fps:.0} fps after the nudge (was {before:.0})"));
                fc.checking = None;
            } else if now - at > 2 * HELD_FOR {
                trace(format_args!("still {fps:.0} fps after the nudge"));
                fc.checking = None;
            }
        }
        if !held {
            fc.held_since = None;
            return;
        }
        let since = *fc.held_since.get_or_insert(now);
        if now - since > HELD_FOR && fc.checking.is_none() && fc.nudged.is_none_or(|t| now - t > NUDGE_EVERY) {
            trace(format_args!(
                "frames held at {fps:.0} fps on a {hz:.0} Hz display (window in front: {:?}): nudging the window",
                display::in_front(hwnd)
            ));
            display::nudge(hwnd);
            fc.nudged = Some(now);
            fc.checking = Some((now, fps));
            fc.held_since = None;
            self.pacer.forget();
        }
    }
}
