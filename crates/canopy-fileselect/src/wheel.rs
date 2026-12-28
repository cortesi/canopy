//! Wheel events that step through entries rather than scroll.

use std::time::{Duration, Instant};

/// Silence that ends one motion of the wheel. A trackpad sends an event on
/// each frame of a swipe, and some terminals send several for one notch, so
/// events closer than this belong together.
const MOTION_GAP: Duration = Duration::from_millis(100);

/// Time between the steps of one motion that goes on. It outlasts most of a
/// swipe's momentum, so a flick of the trackpad takes one step.
const MOTION_REPEAT: Duration = Duration::from_millis(600);

/// Times of the wheel motion in progress, which choose the events that step.
///
/// A terminal reports the direction of a wheel event and not its distance, so
/// only the timing tells a notch from a swipe.
#[derive(Debug, Default)]
pub(crate) struct WheelMotion {
    /// The last event, or the end of the step that it took.
    last_event: Option<Instant>,
    /// The end of the last step.
    last_step: Option<Instant>,
}

impl WheelMotion {
    /// Take an event at `now`, and return whether it steps. The caller
    /// reports the end of the step to [`Self::stepped`].
    pub(crate) fn event(&mut self, now: Instant) -> bool {
        let past = |at: Option<Instant>, wait| {
            at.is_none_or(|at| now.saturating_duration_since(at) >= wait)
        };
        let steps = past(self.last_event, MOTION_GAP) || past(self.last_step, MOTION_REPEAT);
        self.last_event = Some(now);
        steps
    }

    /// Record that a step ended at `now`. The events that waited while it
    /// opened a file then still belong to its motion.
    pub(crate) fn stepped(&mut self, now: Instant) {
        self.last_event = Some(now);
        self.last_step = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Return the steps that events at `times`, in milliseconds, take when
    /// each step lasts `cost` milliseconds and holds up the events after it.
    fn steps(times: impl IntoIterator<Item = u64>, cost: u64) -> Vec<u64> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut motion = WheelMotion::default();
        let mut free = 0;
        let mut taken = Vec::new();
        for time in times {
            let now = time.max(free);
            if motion.event(at(now)) {
                free = now + cost;
                motion.stepped(at(free));
                taken.push(time);
            }
        }
        taken
    }

    #[test]
    fn separate_notches_each_step_and_a_swipe_steps_once() {
        assert_eq!(steps([0, 150, 300, 450], 0), [0, 150, 300, 450]);
        // Several events for one notch, as some terminals send.
        assert_eq!(steps([0, 0, 0, 200, 200, 200], 0), [0, 200]);
        // An event on each frame for half a second.
        assert_eq!(steps((0..500).step_by(16), 0), [0]);
        // The next swipe steps again.
        let swipes = (0..400).step_by(16).chain((700..1100).step_by(16));
        assert_eq!(steps(swipes, 0), [0, 700]);
    }

    #[test]
    fn a_motion_that_goes_on_repeats_slowly() {
        assert_eq!(steps((0..2000).step_by(10), 0), [0, 600, 1200, 1800]);
    }

    #[test]
    fn events_that_wait_for_a_slow_step_stay_in_its_motion() {
        assert_eq!(steps((0..500).step_by(16), 250), [0]);
    }
}
