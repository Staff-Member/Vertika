//! Vertika's own time-based scroll controller.
//!
//! Position, target and velocity are in logical pixels. Motion toward the
//! target follows a critically damped spring solved analytically per frame,
//! so the result depends only on elapsed time (60 Hz and 240 Hz displays
//! trace the same curve) and velocity stays continuous when the target moves:
//! key repeats and reversals bend the motion instead of restarting it.

/// What a held key's auto-repeat events do.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum HoldPolicy {
    /// Each repeat aims one step past the *current* position, like
    /// Suwayomi's `scroll({top: scrollTop + step, behavior: 'smooth'})`.
    RepeatSteps,
    /// Repeats are ignored: one step per physical key press.
    IgnoreRepeats,
}

/// Remaining distance fraction (1 + ωt)e^(-ωt) reaches 5% at ωt ≈ 4.74.
const SETTLE_95: f64 = 4.744;

#[derive(Debug)]
pub struct ScrollController {
    pos: f64,
    target: f64,
    vel: f64,
    /// Spring angular frequency (1/s). `None` means instant jumps.
    omega: Option<f64>,
    max: f64,
    /// While a key is held the target itself moves at this speed (px/s).
    target_vel: f64,
    /// How long the current hold has lasted, and the target its press set.
    hold_time: f64,
    hold_floor: Option<(f64, f64)>,
    /// Where a held key's moving target has to stop for now (a page still
    /// loading), in the direction of the hold.
    hold_limit: Option<f64>,
}

impl Default for ScrollController {
    fn default() -> Self {
        Self {
            pos: 0.0,
            target: 0.0,
            vel: 0.0,
            omega: Some(SETTLE_95 / 0.2),
            max: 0.0,
            target_vel: 0.0,
            hold_time: 0.0,
            hold_floor: None,
            hold_limit: None,
        }
    }
}

impl ScrollController {
    pub fn pos(&self) -> f64 {
        self.pos
    }

    pub fn max(&self) -> f64 {
        self.max
    }

    pub fn target(&self) -> f64 {
        self.target
    }

    /// How far ahead of the position a target must stay for the spring to
    /// travel at `speed` px/s steadily (a critically damped spring following
    /// a moving target lags it by 2v/ω). Infinite when animation is off.
    /// The speed whose steady-state lag is `lead` (inverse of `lead_for_speed`).
    pub fn speed_for_lead(&self, lead: f64) -> Option<f64> {
        self.omega.map(|w| lead * w / 2.0)
    }

    #[cfg(test)]
    pub fn lead_for_speed(&self, speed: f64) -> f64 {
        self.omega.map_or(f64::INFINITY, |w| 2.0 * speed / w)
    }

    pub fn is_animating(&self) -> bool {
        self.pos != self.target || self.vel != 0.0 || self.target_vel != 0.0
    }

    /// `ms` is roughly how long a single step takes to cover 95% of its
    /// distance. 0 disables animation.
    pub fn set_animation_ms(&mut self, ms: f64) {
        self.omega = (ms > 0.0).then(|| SETTLE_95 / (ms / 1000.0));
    }

    /// Sets the largest valid scroll position (content height − viewport).
    pub fn set_max(&mut self, max: f64) {
        self.max = max.max(0.0);
        self.target = self.target.clamp(0.0, self.max);
        if self.pos > self.max {
            self.pos = self.max;
            self.vel = 0.0;
        }
    }

    /// An animated relative scroll (arrow key or wheel notch).
    ///
    /// * Same direction as the current motion: the target is pushed further,
    ///   so rapid presses accumulate rather than restart.
    /// * Opposite direction or at rest: the target is rebased on the current
    ///   position, and the spring reverses smoothly from its current velocity.
    /// * `repeat` (key auto-repeat): aim one step past the current position,
    ///   but never pull an already further target back.
    ///
    /// The target never leads the position by more than `max_lead`, so a held
    /// key cannot build up a backlog that keeps scrolling after release.
    pub fn step(&mut self, delta: f64, repeat: bool, max_lead: f64) {
        if delta == 0.0 {
            return;
        }
        let dir = delta.signum();
        let ahead = (self.target - self.pos) * dir;
        let mut target = if repeat {
            let from_pos = self.pos + delta;
            if (from_pos - self.target) * dir > 0.0 {
                from_pos
            } else {
                self.target
            }
        } else if ahead > 0.0 {
            self.target + delta
        } else {
            self.pos + delta
        };
        if (target - self.pos) * dir > max_lead {
            target = self.pos + dir * max_lead;
        }
        self.target = target.clamp(0.0, self.max);
        if self.omega.is_none() {
            self.pos = self.target;
        }
    }

    /// Continuous scrolling while a step key is held. Call it every frame
    /// the key is down, from the press on (after the press's `step`), and
    /// `release` when it comes up.
    ///
    /// The target moves at `speed` from the press on. On the first call it
    /// is placed so that the spring's speed goes from the current one to
    /// `speed` in a pure exponential: no overshoot and no lull. (The press's
    /// step on its own, with the target's speed ramped up over it, peaked
    /// and then had to catch up: a hitch where the press became a scroll.)
    /// A quick tap still moves one whole step: `release` never stops short
    /// of the press's own target. Within a frame the target speed is
    /// constant and the spring is solved exactly, so the motion is the same
    /// at any frame rate.
    pub fn hold(&mut self, dir: f64, speed: f64, dt: f64) {
        let first = self.hold_floor.is_none();
        self.hold_floor.get_or_insert((self.target, dir));
        self.hold_time += dt;
        match self.omega {
            Some(omega) => {
                if first {
                    // Moving relative to the target at (u − v) from x0 =
                    // (v − u)/ω behind the resting point (which trails the
                    // target by 2v/ω): the speed is v + (u − v)e^(−ωt).
                    let u = self.vel * dir;
                    self.target = (self.pos + dir * (speed + u) / omega).clamp(0.0, self.max);
                }
                if (dir > 0.0 && self.target >= self.max) || (dir < 0.0 && self.target <= 0.0) {
                    self.target_vel = 0.0;
                } else {
                    self.target_vel = dir * speed;
                }
            }
            None if self.hold_time > 0.15 => {
                self.pos = (self.pos + dir * speed * dt).clamp(0.0, self.max);
                self.target = self.pos;
            }
            None => {}
        }
    }

    /// Ends a hold. The strip eases to a stop from its current speed (a pure
    /// exponential slow-down, no backlog), but never short of the press's
    /// own step.
    pub fn release(&mut self) {
        if let (Some((floor, dir)), Some(omega)) = (self.hold_floor, self.omega) {
            let stop = self.pos + self.vel / omega;
            self.target = if (stop - floor) * dir > 0.0 { stop } else { floor }.clamp(0.0, self.max);
        }
        self.target_vel = 0.0;
        self.hold_time = 0.0;
        self.hold_floor = None;
        self.hold_limit = None;
    }

    /// Stops a held key's moving target at `at` (or lets it go on: `None`),
    /// so the strip eases to a stop there instead of overshooting it and
    /// being pulled back.
    pub fn limit_hold(&mut self, at: Option<f64>) {
        self.hold_limit = at;
    }

    /// An immediate relative move that keeps any running animation's shape
    /// (precise touchpad deltas, which are already smooth).
    pub fn shift(&mut self, delta: f64) {
        self.pos = (self.pos + delta).clamp(0.0, self.max);
        self.target = (self.target + delta).clamp(0.0, self.max);
    }

    /// Moves the current position to `pos` and the target with it (keeping
    /// any motion), after the content above changed. Sets a new maximum.
    pub fn rebase(&mut self, pos: f64, max: f64) {
        let delta = pos - self.pos;
        self.max = max.max(0.0);
        self.pos = pos.clamp(0.0, self.max);
        self.target = (self.target + delta).clamp(0.0, self.max);
        if let Some((ref mut floor, _)) = self.hold_floor {
            *floor = (*floor + delta).clamp(0.0, self.max);
        }
    }

    /// Jumps to a position with no animation.
    pub fn jump_to(&mut self, pos: f64) {
        self.pos = pos.clamp(0.0, self.max);
        self.target = self.pos;
        self.vel = 0.0;
        self.target_vel = 0.0;
        self.hold_time = 0.0;
        self.hold_floor = None;
        self.hold_limit = None;
    }

    /// Caps the position and target so continuous scrolling doesn't advance
    /// beyond an unloaded boundary.
    pub fn cap_target(&mut self, max: f64) {
        // Never pulls the view back: a position already past `max` stays.
        self.target = self.target.min(max.max(self.pos));
        if self.pos >= max && self.vel > 0.0 {
            self.vel = 0.0;
            self.target = self.pos;
        }
    }

    /// Floors the position and target so continuous scrolling doesn't advance
    /// before an unloaded boundary.
    pub fn floor_target(&mut self, min: f64) {
        self.target = self.target.max(min.min(self.pos));
        if self.pos <= min && self.vel < 0.0 {
            self.vel = 0.0;
            self.target = self.pos;
        }
    }

    /// Advances the animation by `dt` seconds. Returns true while it should
    /// keep repainting. `settle_px` is how close counts as "arrived" (use
    /// a fraction of one physical pixel).
    pub fn update(&mut self, dt: f64, settle_px: f64) -> bool {
        if !self.is_animating() {
            return false;
        }
        let Some(omega) = self.omega else {
            self.pos = self.target;
            self.vel = 0.0;
            return false;
        };
        // Solved relative to the resting point, which trails a moving target
        // by `lag` (zero when the target is still).
        let v = self.target_vel;
        let lag = 2.0 * v / omega;
        let x0 = self.pos - (self.target - lag);
        let v0 = self.vel - v;
        let c2 = v0 + omega * x0;
        let e = (-omega * dt).exp();
        let x = (x0 + c2 * dt) * e;
        self.vel = (c2 - omega * (x0 + c2 * dt)) * e + v;
        let unclamped = self.target + v * dt;
        let mut moved_target = unclamped.clamp(0.0, self.max);
        if let Some(limit) = self.hold_limit {
            moved_target = if v > 0.0 {
                moved_target.min(limit.max(self.target))
            } else if v < 0.0 {
                moved_target.max(limit.min(self.target))
            } else {
                moved_target
            };
        }
        let old = self.pos;
        // The spring was solved for a target still moving at `v`; where it
        // was stopped (an end, or a loading page), keep the position going
        // the way it went rather than stepping it back by the shortfall.
        let mut pos = unclamped - lag + x;
        if moved_target != unclamped {
            pos = if v > 0.0 { pos.max(old).min(moved_target.max(old)) } else { pos.min(old).max(moved_target.min(old)) };
            self.target_vel = 0.0;
            if (v > 0.0 && pos >= moved_target) || (v < 0.0 && pos <= moved_target) {
                self.vel = 0.0;
            }
        }
        self.pos = pos;
        self.target = moved_target;
        if (v > 0.0 && self.target >= self.max) || (v < 0.0 && self.target <= 0.0) {
            self.target_vel = 0.0;
        }
        if self.pos <= 0.0 || self.pos >= self.max {
            self.pos = self.pos.clamp(0.0, self.max);
            self.vel = 0.0;
        }
        if self.target_vel == 0.0
            && (self.pos - self.target).abs() < settle_px
            && self.vel.abs() < settle_px * 10.0
        {
            self.pos = self.target;
            self.vel = 0.0;
        }
        self.is_animating()
    }
}

/// Turns measured frame times into the times frames are actually shown.
///
/// The frame loop measures time on the CPU, whose wake-ups wobble around
/// the display's refresh by a millisecond or so, while each frame stays on
/// screen for whole refresh periods. Animating by the raw measurement makes
/// a constant-speed scroll move a little too far on one frame and too
/// little on the next: a faint jitter that input-driven touchpad scrolling
/// doesn't have. Worse, a short stall (a frame measured at 7 ms, then the
/// next at 1 ms) is invisible on screen, since the swap chain still shows a
/// frame every refresh, but moving by the measured times turns it into a
/// visible lurch. Once the refresh period is clear from recent frames, each
/// frame advances by one period instead. The difference from measured time
/// is carried over and fed back a tenth at a time, so the animation never
/// drifts from real time. A genuine long stall (over three periods and at
/// least 35 ms, or a backlog over eight periods and 35 ms) is caught up at
/// once.
///
/// The 35 ms floor keeps high-refresh displays (240 Hz+) from snapping on a
/// 15–17 ms triple-buffered CPU wakeup stall that immediately drains back
/// to real time over the next few frames (zero dropped refreshes on screen):
/// snapping at `3 * t` (12.5 ms at 240 Hz) turned those bursts into a 3x
/// jump followed by ~80 ms of negative-debt slowdown.
///
/// The catch-up looks at the frame, not only the backlog: a display that
/// now and then measures a late frame keeps a backlog of a period or so,
/// and one more short stall on top of it used to count as a long one,
/// moving a frame by two periods (a visible hitch, ~1 a second at 240 Hz).
#[derive(Debug, Default)]
pub struct FramePacer {
    recent: std::collections::VecDeque<f64>,
    period: Option<f64>,
    /// Measured time not yet given out.
    debt: f64,
}

impl FramePacer {
    const SAMPLES: usize = 90;
    /// Minimum wall-clock stall (seconds) before snapping instead of bleeding
    /// debt back smoothly: well above a ~16 ms OS/swapchain wakeup burst on
    /// high-refresh displays, while still catching genuine multi-frame freezes.
    const LONG_STALL: f64 = 0.035;

    /// Coming out of idle: there is no previous frame to carry time from.
    pub fn reset(&mut self) {
        self.debt = 0.0;
    }

    /// Forgets the measured refresh period, to measure it afresh: frames
    /// drawn while the window was minimized or hidden don't come at the
    /// display's rate, and another monitor may refresh at another rate.
    pub fn forget(&mut self) {
        self.recent.clear();
        self.period = None;
        self.debt = 0.0;
    }

    pub fn period(&self) -> Option<f64> {
        self.period
    }

    /// The animation time step for a frame whose measured interval is `real_dt`.
    pub fn tick(&mut self, real_dt: f64) -> f64 {
        if real_dt > 0.0 && real_dt < 0.05 {
            if self.recent.len() == Self::SAMPLES {
                self.recent.pop_front();
            }
            self.recent.push_back(real_dt);
            if self.recent.len() >= 30 {
                let mut buf = [0.0f64; Self::SAMPLES];
                let n = self.recent.len();
                for (dst, &src) in buf[..n].iter_mut().zip(self.recent.iter()) {
                    *dst = src;
                }
                let v = &mut buf[..n];
                v.sort_unstable_by(f64::total_cmp);
                let q = |f: f64| v[((n - 1) as f64 * f).round() as usize];
                let (lo, hi) = (q(0.25), q(0.75));
                // Mean of the middle half: unbiased by wobble, and missed
                // refreshes don't count.
                let (mut sum, mut count) = (0.0, 0usize);
                for &d in v.iter() {
                    if (lo..=hi).contains(&d) {
                        sum += d;
                        count += 1;
                    }
                }
                let mean = sum / count.max(1) as f64;
                // A steady refresh: the middle half of frames within half a period.
                self.period = (hi - lo < 0.5 * mean).then_some(mean);
            }
        }
        let Some(t) = self.period else { return real_dt };
        self.debt += real_dt;
        let dt = if real_dt > (3.0 * t).max(Self::LONG_STALL) || self.debt > (8.0 * t).max(Self::LONG_STALL) {
            ((self.debt / t).round() - 1.0).max(1.0) * t
        } else {
            t + 0.1 * (self.debt - t)
        };
        self.debt -= dt;
        dt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl(ms: f64) -> ScrollController {
        let mut c = ScrollController::default();
        c.set_animation_ms(ms);
        c.set_max(100_000.0);
        c
    }

    fn run(c: &mut ScrollController, hz: f64, secs: f64) {
        let n = (secs * hz).round() as usize;
        for _ in 0..n {
            c.update(1.0 / hz, 0.01);
        }
    }

    #[test]
    fn frame_rate_independent() {
        let (mut a, mut b) = (ctrl(200.0), ctrl(200.0));
        a.step(950.0, false, 1900.0);
        b.step(950.0, false, 1900.0);
        run(&mut a, 60.0, 0.1);
        run(&mut b, 240.0, 0.1);
        assert!(
            (a.pos() - b.pos()).abs() < 1e-6,
            "{} vs {}",
            a.pos(),
            b.pos()
        );
    }

    #[test]
    fn single_step_settles_on_target() {
        let mut c = ctrl(200.0);
        c.step(950.0, false, 1900.0);
        run(&mut c, 144.0, 0.2);
        assert!(c.pos() > 0.94 * 950.0 && c.pos() < 950.0);
        run(&mut c, 144.0, 1.0);
        assert_eq!(c.pos(), 950.0);
        assert!(!c.is_animating());
    }

    #[test]
    fn never_overshoots() {
        let mut c = ctrl(150.0);
        c.step(500.0, false, 1000.0);
        for _ in 0..200 {
            c.update(1.0 / 60.0, 0.01);
            assert!(c.pos() <= 500.0 + 1e-9);
        }
    }

    #[test]
    fn rapid_presses_accumulate() {
        let mut c = ctrl(200.0);
        c.step(100.0, false, 1000.0);
        run(&mut c, 60.0, 0.05);
        c.step(100.0, false, 1000.0);
        assert_eq!(c.target(), 200.0);
    }

    #[test]
    fn held_key_does_not_build_backlog() {
        let mut c = ctrl(200.0);
        c.step(950.0, false, 950.0);
        // 2 s of 30 Hz auto-repeat at 60 fps.
        for frame in 0..120 {
            if frame % 2 == 0 {
                c.step(950.0, true, 950.0);
            }
            c.update(1.0 / 60.0, 0.01);
            assert!(c.target() - c.pos() <= 950.0 + 1e-9);
        }
        let at_release = c.pos();
        run(&mut c, 60.0, 2.0);
        assert!(c.pos() - at_release <= 950.0);
    }

    #[test]
    fn hold_speed_cap() {
        let mut c = ctrl(200.0);
        let lead = c.lead_for_speed(3000.0);
        let mut start = 0.0;
        for frame in 0..240 {
            if frame == 120 {
                start = c.pos();
            }
            if frame % 2 == 0 {
                c.step(950.0, true, lead);
            }
            c.update(1.0 / 60.0, 0.01);
        }
        // Repeats arrive in bursts (30 Hz), so the average sits a bit below
        // the cap, never above it.
        let speed = (c.pos() - start) / 2.0;
        assert!(speed > 2200.0 && speed <= 3000.0, "{speed}");
    }

    #[test]
    fn reversal_is_continuous() {
        let mut c = ctrl(200.0);
        c.step(950.0, false, 1900.0);
        run(&mut c, 60.0, 0.05);
        let before = c.pos();
        c.step(-950.0, false, 1900.0);
        c.update(1.0 / 60.0, 0.01);
        // Still moving forward briefly (velocity is continuous), no teleport.
        assert!(c.pos() >= before && c.pos() - before < 200.0);
        run(&mut c, 60.0, 2.0);
        assert!((c.pos() - (before - 950.0).max(0.0)).abs() < 1e-9);
    }

    #[test]
    fn clamps_to_bounds() {
        let mut c = ctrl(200.0);
        c.set_max(300.0);
        c.step(950.0, false, 1900.0);
        assert_eq!(c.target(), 300.0);
        c.step(-5000.0, false, 10_000.0);
        assert_eq!(c.target(), 0.0);
    }

    #[test]
    fn zero_ms_is_instant() {
        let mut c = ctrl(0.0);
        c.step(400.0, false, 800.0);
        assert_eq!(c.pos(), 400.0);
        assert!(!c.update(1.0 / 60.0, 0.01));
    }

    #[test]
    fn hold_is_constant_velocity() {
        let mut c = ctrl(200.0);
        let speed = 2000.0;
        let hz = 240.0;
        for _ in 0..240 {
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
        }
        // After the ramp-up the per-frame movement is steady.
        let mut deltas = Vec::new();
        for _ in 0..60 {
            let before = c.pos();
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
            deltas.push(c.pos() - before);
        }
        let (lo, hi) = deltas.iter().fold((f64::MAX, 0.0f64), |(a, b), d| (a.min(*d), b.max(*d)));
        assert!(hi - lo < 1e-6, "{lo}..{hi}");
        assert!(((lo + hi) / 2.0 * hz - speed).abs() < 0.5, "{}", (lo + hi) / 2.0 * hz);
        // Release: eases out over at most the lead, no backlog.
        c.release();
        let at_release = c.pos();
        run(&mut c, hz, 2.0);
        assert!(c.pos() - at_release <= c.lead_for_speed(speed) + 1e-6);
        assert!(!c.is_animating());
    }

    #[test]
    fn hold_flows_from_the_step_without_a_dip() {
        let mut c = ctrl(200.0);
        let hz = 240.0;
        let step = 100.0;
        let speed = c.speed_for_lead(step).unwrap();
        c.step(step, false, step);
        let mut last_v = 0.0;
        for i in 0..240 {
            let before = c.pos();
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
            let v = (c.pos() - before) * hz;
            assert!(v >= last_v - 1e-6, "speed dipped: {last_v} -> {v}");
            assert!(v <= speed + 1e-6, "overshot: {v} > {speed}");
            // No lull either: the gap to full speed shrinks by a steady
            // share every frame (the step on its own used to peak and leave
            // the hold to catch up).
            if i > 0 && speed - last_v > 1.0 {
                assert!(speed - v < 0.95 * (speed - last_v), "frame {i}: {last_v} -> {v}");
            }
            last_v = v;
        }
    }

    #[test]
    fn hold_at_boundary_does_not_oscillate() {
        let mut c = ctrl(200.0);
        c.set_max(500.0);
        let speed = 2000.0;
        let hz = 60.0;
        for _ in 0..120 {
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
        }
        assert_eq!(c.pos(), 500.0);
        assert_eq!(c.vel, 0.0);
        for _ in 0..60 {
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
            assert_eq!(c.pos(), 500.0);
            assert_eq!(c.vel, 0.0);
        }
    }

    #[test]
    fn rebase_shifts_hold_floor() {
        let mut c = ctrl(200.0);
        c.set_max(2000.0);
        let speed = 500.0;
        c.hold(1.0, speed, 0.016);
        c.rebase(100.0, 2000.0);
        assert!(c.hold_floor.is_some());
        let (floor, dir) = c.hold_floor.unwrap();
        assert_eq!(dir, 1.0);
        assert_eq!(floor, 100.0);
    }

    #[test]
    fn tap_is_one_step() {
        let mut c = ctrl(200.0);
        let hz = 240.0;
        let step = 100.0;
        let speed = c.speed_for_lead(step).unwrap();
        c.step(step, false, step);
        for _ in 0..(0.06 * hz) as usize {
            c.hold(1.0, speed, 1.0 / hz);
            c.update(1.0 / hz, 0.01);
        }
        c.release();
        run(&mut c, hz, 1.0);
        assert!((c.pos() - step).abs() < 1.0, "{}", c.pos());
    }

    #[test]
    fn pacer_evens_out_wobbly_frame_times() {
        let mut p = FramePacer::default();
        let t = 1.0 / 240.0;
        let wobble = [0.0, 0.0008, -0.0006, 0.0011, -0.0009, -0.0004];
        let (mut real, mut given) = (0.0, 0.0);
        for i in 0..600 {
            let dt = t + wobble[i % wobble.len()];
            let out = p.tick(dt);
            real += dt;
            given += out;
            if i >= 60 {
                assert!((out - t).abs() < 0.0002, "frame {i}: {out}");
            }
            assert!((real - given).abs() <= 2.0 * t);
        }
        assert!((p.period().unwrap() - t).abs() < 0.001);
        // A stall made up by the next frame (7 ms, then 1 ms) moves evenly.
        for dt in [0.0073, 0.0010] {
            assert!((p.tick(dt) - t).abs() < 0.0003);
        }
        // A missed refresh is caught up within a few dozen frames.
        let (mut real, mut given) = (0.0, 0.0);
        for i in 0..60 {
            let dt = if i == 0 { 2.0 * t } else { t };
            real += dt;
            given += p.tick(dt);
        }
        assert!((real - given).abs() < 0.5 * t, "{}", (real - given) / t);
        // A long stall is caught up at once.
        assert!(p.tick(0.05) > 0.04);
    }

    #[test]
    fn pacer_keeps_short_stalls_even_with_a_backlog() {
        // Like a 240 Hz laptop in a user's trace: now and then a refresh is
        // really missed (building a backlog), and now and then a frame only
        // measures late, made up by the next. No frame should then move by
        // two periods (the old catch-up did, ~1 a second).
        let mut p = FramePacer::default();
        let t = 1.0 / 240.0;
        let wobble = [0.0002, -0.0003, 0.0001, 0.0004, -0.0002, 0.0, -0.0004, 0.0003];
        for i in 0..4000 {
            let dt = if i % 23 == 7 {
                2.0 * t
            } else if i % 37 == 20 {
                2.0 * t
            } else if i % 37 == 21 {
                0.0004
            } else {
                t + wobble[i % wobble.len()]
            };
            let out = p.tick(dt);
            if i > 100 {
                assert!(out < 1.5 * t && out > 0.6 * t, "frame {i}: {:.2} ms", out * 1000.0);
            }
        }
    }

    #[test]
    fn pacer_absorbs_triple_buffered_wakeup_bursts_at_240hz() {
        // Seen in a 240 Hz Vulkan trace: a 15–17 ms CPU wakeup stall (> 3 * t)
        // immediately followed by 3–4 sub-refresh frames that drain the swap
        // chain with zero dropped refreshes. Must neither jump 3x nor recoil
        // into slow frames afterward.
        let mut p = FramePacer::default();
        let t = 1.0 / 240.0;
        for _ in 0..90 {
            p.tick(t);
        }
        let burst = [0.0163, 0.0010, 0.0008, 0.0008, 0.0038, 0.0018];
        for (i, &dt) in burst.iter().chain(std::iter::repeat(&t).take(30)).enumerate() {
            let out = p.tick(dt);
            assert!(
                out > 0.9 * t && out < 1.5 * t,
                "frame {i}: {:.2} ms (measured {:.2} ms)",
                out * 1000.0,
                dt * 1000.0
            );
        }
        // A genuine > 35 ms stall still snaps immediately.
        assert!(p.tick(0.05) > 0.04);
    }

    #[test]
    fn pacer_measures_afresh_after_forgetting() {
        // Frames while the window was hidden came every 2 ms; the display
        // refreshes at 60 Hz.
        let mut p = FramePacer::default();
        for _ in 0..90 {
            p.tick(0.002);
        }
        assert!((p.period().unwrap() - 0.002).abs() < 1e-6);
        p.forget();
        assert_eq!(p.period(), None);
        let t = 1.0 / 60.0;
        for _ in 0..30 {
            p.tick(t);
        }
        assert!((p.period().unwrap() - t).abs() < 1e-6);
    }

    #[test]
    fn pacer_passes_through_irregular_frames() {
        let mut p = FramePacer::default();
        for i in 0..100 {
            let dt = [0.004, 0.012, 0.007, 0.016][i % 4];
            assert_eq!(p.tick(dt), dt);
        }
    }
}
