//! Motion at emission: the clocks, the schedule, and the settings of moving
//! cells.
//!
//! Frames publish at rest. The scheduler evaluates moving cells on the driver
//! clock, and the adapter emits when their colors change, with no layout or
//! render.

use std::time::{Duration, Instant};

use super::Canopy;
use crate::{
    NodeId,
    geom::Point,
    style::{MotionClocks, Rest},
};

/// Global motion settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionSettings {
    /// Whether cells move. With `false`, every cell stays at rest.
    pub enabled: bool,
    /// Most samples a second of motion that changes continuously. The least
    /// rate is 1, so 0 counts as 1.
    pub max_fps: u32,
    /// Time without input after which repeating motion pauses at rest, so an
    /// application left open wakes for nothing. It is long, because an
    /// operator who reads or thinks gives no input and still watches.
    pub idle_pause: Duration,
    /// Time without input after which the primary cursor stops blinking and
    /// shows steady, as desktop cursors do.
    pub blink_pause: Duration,
}

impl Default for MotionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_fps: 30,
            idle_pause: Duration::from_secs(300),
            blink_pause: Duration::from_secs(10),
        }
    }
}

impl MotionSettings {
    /// Return the time between two samples of continuous motion.
    fn sample(&self) -> Duration {
        Duration::from_secs(1) / self.max_fps.max(1)
    }
}

/// The identity of the primary cursor, whose change restarts its motion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PrimaryCursor {
    /// Node that declared it.
    pub node: NodeId,
    /// Screen location.
    pub location: Point,
    /// Role.
    pub role: String,
}

/// Motion state held by the driver.
#[derive(Debug, Default)]
pub(super) struct MotionState {
    /// Global settings.
    pub settings: MotionSettings,
    /// Whether an adapter emits motion. Headless runs stay at rest.
    pub live: bool,
    /// Shared start of epoch animations, set at the first frame.
    epoch: Option<Instant>,
    /// Time of the last input event.
    last_input: Option<Instant>,
    /// Time the primary cursor last changed, or the terminal regained focus.
    cursor_since: Option<Instant>,
    /// Whether the terminal lacks focus.
    unfocused: bool,
    /// Primary cursor of the last published frame.
    primary: Option<PrimaryCursor>,
    /// Next time a moving cell can change.
    next_sample: Option<Instant>,
}

impl MotionState {
    /// Return whether an adapter emits motion.
    pub fn active(&self) -> bool {
        self.live && self.settings.enabled
    }

    /// Return the clocks at `now`.
    pub fn clocks(&mut self, now: Instant) -> MotionClocks {
        let epoch = *self.epoch.get_or_insert(now);
        let last_input = self.last_input.unwrap_or(epoch);
        let cursor = last_input.max(self.cursor_since.unwrap_or(epoch));
        let quiet = now.saturating_duration_since(last_input);
        let rest = if self.unfocused {
            Rest::Unfocused
        } else if quiet >= self.settings.idle_pause {
            Rest::Idle
        } else if quiet >= self.settings.blink_pause {
            Rest::CursorResting
        } else {
            Rest::Moving
        };
        MotionClocks {
            now,
            epoch,
            last_input,
            cursor,
            rest,
        }
    }

    /// Record an input event. Input ends a pause and restarts the cursor even
    /// when no frame follows it, so a sample falls due at once.
    pub fn input(&mut self, now: Instant) {
        self.last_input = Some(now);
        self.next_sample = Some(now);
    }

    /// Record a change of terminal focus. Regaining focus restarts the
    /// cursor's motion.
    pub fn focus(&mut self, focused: bool, now: Instant) {
        self.unfocused = !focused;
        if focused {
            self.cursor_since = Some(now);
        }
    }

    /// Record the primary cursor of a published frame, restarting its motion
    /// when it changed.
    pub fn primary(&mut self, primary: Option<PrimaryCursor>, now: Instant) {
        if primary != self.primary {
            self.cursor_since = Some(now);
            self.primary = primary;
        }
    }
}

impl Canopy {
    /// Return the motion settings.
    pub fn motion(&self) -> MotionSettings {
        self.motion.settings
    }

    /// Replace the motion settings.
    pub fn set_motion(&mut self, settings: MotionSettings) {
        self.motion.settings = settings;
        self.sync_motion_active();
    }

    /// Emit motion. The terminal adapter enables it. Headless runs and tests
    /// keep every cell at rest unless they enable it.
    pub fn set_motion_live(&mut self, live: bool) {
        self.motion.live = live;
        self.sync_motion_active();
    }

    /// Give widgets the motion policy, and repaint when it changes, so a
    /// widget that animates by itself can settle at rest. When motion turns on,
    /// poll each widget whose last poll found it off.
    ///
    /// A sample of the published frame falls due at once, because a change of
    /// the settings alone draws no frame that would schedule the next one.
    fn sync_motion_active(&mut self) {
        self.motion.next_sample = self.frame.snapshot.as_ref().map(|_| self.now());
        let active = self.motion.active();
        if self.core.motion_active != active {
            self.core.motion_active = active;
            self.core.invalidate(crate::Invalidation::Paint);
            if active {
                self.core.wake_motion_waiters();
            }
        }
    }

    /// Return the clocks of the current driver time.
    pub(super) fn motion_clocks(&mut self) -> MotionClocks {
        let now = self.now();
        self.motion.clocks(now)
    }

    /// Return the next time a moving cell can change, if motion is emitted.
    pub(super) fn motion_deadline(&self) -> Option<Instant> {
        if !self.motion.active() {
            return None;
        }
        self.motion.next_sample
    }

    /// Schedule the next sample after emitting the published frame at `now`.
    pub(super) fn schedule_motion(&mut self, now: Instant) {
        self.motion.next_sample = None;
        if !self.motion.active() {
            return;
        }
        let clocks = self.motion.clocks(now);
        let sample = self.motion.settings.sample();
        let Some(buffer) = self.published_buf().filter(|buf| buf.has_motion()) else {
            return;
        };
        let mut next = buffer.next_motion_change(&clocks, sample);
        // Repeating motion comes to rest when the idle pause begins, and a
        // blinking cursor when the blink pause begins.
        let settings = self.motion.settings;
        let pauses = [
            (!clocks.rest.paused(), settings.idle_pause),
            (
                !clocks.rest.cursor_rests() && buffer.has_cursor_motion(),
                settings.blink_pause,
            ),
        ];
        for (_, pause) in pauses.into_iter().filter(|(ahead, _)| *ahead) {
            // A pause past the clock's range never begins.
            let Some(rest) = clocks.last_input.checked_add(pause) else {
                continue;
            };
            next = Some(next.map_or(rest, |next| next.min(rest)));
        }
        // A deadline never lands in the past, so the driver cannot spin.
        self.motion.next_sample = next.map(|next| next.max(now + Duration::from_millis(1)));
    }

    /// Return whether a due sample changes the cells emitted last. A sample
    /// that changes nothing schedules the next one.
    pub(super) fn motion_due(&mut self) -> bool {
        if !self.motion.active() {
            return false;
        }
        let now = self.now();
        if self.motion.next_sample.is_none_or(|next| next > now) {
            return false;
        }
        let clocks = self.motion.clocks(now);
        let changed = match (self.published_buf(), self.frame.emitted_buf.as_deref()) {
            (Some(published), Some(emitted)) => published.motion_differs(emitted, &clocks),
            _ => false,
        };
        if !changed {
            self.schedule_motion(now);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_follows_focus_and_quiet_time() {
        let t0 = Instant::now();
        let settings = MotionSettings {
            idle_pause: Duration::from_secs(60),
            blink_pause: Duration::from_secs(10),
            ..MotionSettings::default()
        };
        let table = [
            (false, 0, Rest::Moving),
            (false, 9, Rest::Moving),
            (false, 10, Rest::CursorResting),
            (false, 59, Rest::CursorResting),
            (false, 60, Rest::Idle),
            (true, 0, Rest::Unfocused),
            (true, 60, Rest::Unfocused),
        ];
        for (unfocused, quiet, expected) in table {
            let mut state = MotionState {
                settings,
                ..MotionState::default()
            };
            state.clocks(t0);
            state.input(t0);
            state.unfocused = unfocused;
            let clocks = state.clocks(t0 + Duration::from_secs(quiet));
            assert_eq!(
                clocks.rest, expected,
                "unfocused {unfocused}, quiet {quiet}s"
            );
        }
        let queries = [
            (Rest::Moving, false, false),
            (Rest::CursorResting, false, true),
            (Rest::Idle, true, true),
            (Rest::Unfocused, true, true),
        ];
        for (rest, paused, cursor_rests) in queries {
            assert_eq!(rest.paused(), paused, "{rest:?}");
            assert_eq!(rest.cursor_rests(), cursor_rests, "{rest:?}");
        }
    }
}
