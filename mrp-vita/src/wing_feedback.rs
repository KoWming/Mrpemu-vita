//! Presentation-only side-wing feedback for the native-owned input snapshot.
//!
//! Guest release edges must not wait for the visual minimum. The runtime may
//! redraw JS on a changed mask; held input alone does not require a JS frame.
use std::time::{Duration, Instant};

const MIN_PRESS_FEEDBACK: Duration = Duration::from_millis(75);

#[derive(Debug, Default)]
pub struct WingFeedback {
    previous_live: u32,
    visible_until: [Option<Instant>; 32],
}

impl WingFeedback {
    /// Clear pending flashes on pause, cancellation, or game replacement.
    pub fn clear(&mut self) {
        self.previous_live = 0;
        self.visible_until.fill(None);
    }

    /// Merge routed physical/touch guest keys with touch-only wing controls.
    /// Each new bit keeps its own 75ms deadline; another key cannot truncate it.
    /// `active = false` cancels all feedback, even before the minimum expires.
    pub fn update(
        &mut self,
        active: bool,
        held_key_mask: u32,
        wing_touch_mask: u32,
        now: Instant,
    ) -> u32 {
        if !active {
            self.clear();
            return 0;
        }
        let live = held_key_mask | wing_touch_mask;
        let rising = live & !self.previous_live;
        self.previous_live = live;
        let mut visible = live;
        for (bit, until) in self.visible_until.iter_mut().enumerate() {
            let mask = 1u32 << bit;
            if rising & mask != 0 {
                *until = Some(now + MIN_PRESS_FEEDBACK);
            }
            if until.is_some_and(|deadline| now < deadline) {
                visible |= mask;
            } else {
                *until = None;
            }
        }
        visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn physical_and_touch_feedback_are_unioned_without_delaying_guest_release() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let physical = 1 << 12;
        let touch = 1 << 5;
        assert_eq!(feedback.update(true, physical, touch, start), physical | touch);
        // This zero live snapshot is only retained by presentation, not input.
        assert_eq!(feedback.update(true, 0, 0, at(start, 1)), physical | touch);
        assert_eq!(feedback.update(true, 0, 0, at(start, 74)), physical | touch);
        assert_eq!(feedback.update(true, 0, 0, at(start, 75)), 0);
    }

    #[test]
    fn overlapping_taps_keep_independent_minimum_deadlines() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let first = 1 << 1;
        let second = 1 << 2;
        assert_eq!(feedback.update(true, 0, first, start), first);
        assert_eq!(feedback.update(true, 0, 0, at(start, 5)), first);
        assert_eq!(feedback.update(true, 0, second, at(start, 50)), first | second);
        assert_eq!(feedback.update(true, 0, 0, at(start, 51)), first | second);
        assert_eq!(feedback.update(true, 0, 0, at(start, 74)), first | second);
        assert_eq!(feedback.update(true, 0, 0, at(start, 75)), second);
        assert_eq!(feedback.update(true, 0, 0, at(start, 124)), second);
        assert_eq!(feedback.update(true, 0, 0, at(start, 125)), 0);
    }

    #[test]
    fn long_hold_release_has_no_added_delay() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let held = 1 << 20;
        assert_eq!(feedback.update(true, held, 0, start), held);
        assert_eq!(feedback.update(true, held, 0, at(start, 500)), held);
        assert_eq!(feedback.update(true, 0, 0, at(start, 501)), 0);
    }

    #[test]
    fn repeated_tap_restarts_only_its_own_minimum() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let first = 1 << 1;
        let second = 1 << 2;
        feedback.update(true, first | second, 0, start);
        feedback.update(true, 0, 0, at(start, 5));
        assert_eq!(feedback.update(true, first, 0, at(start, 60)), first | second);
        feedback.update(true, 0, 0, at(start, 61));
        assert_eq!(feedback.update(true, 0, 0, at(start, 75)), first);
        assert_eq!(feedback.update(true, 0, 0, at(start, 134)), first);
        assert_eq!(feedback.update(true, 0, 0, at(start, 135)), 0);
    }

    #[test]
    fn source_handoff_of_a_held_key_does_not_restart_its_deadline() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let key = 1 << 5;
        feedback.update(true, key, 0, start);
        assert_eq!(feedback.update(true, 0, key, at(start, 60)), key);
        assert_eq!(feedback.update(true, 0, 0, at(start, 76)), 0);
    }

    #[test]
    fn pause_or_cancel_clears_held_keys_and_flash_without_replaying_on_resume() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let key = 1 << 5;
        let footer = 1 << 25;
        feedback.update(true, key, footer, start);
        assert_eq!(feedback.update(false, key, footer, at(start, 1)), 0);
        assert_eq!(feedback.update(true, 0, 0, at(start, 2)), 0);
        assert_eq!(feedback.update(true, key, 0, at(start, 3)), key);
        assert_eq!(feedback.update(true, 0, 0, at(start, 77)), key);
        assert_eq!(feedback.update(true, 0, 0, at(start, 78)), 0);
    }

    #[test]
    fn explicit_reset_cancels_non_guest_wing_bits_as_well() {
        let start = Instant::now();
        let mut feedback = WingFeedback::default();
        let wings = (1 << 24) | (1 << 25) | (1 << 26) | (1 << 31);
        assert_eq!(feedback.update(true, 0, wings, start), wings);
        assert_eq!(feedback.update(true, 0, 0, at(start, 74)), wings);
        feedback.clear();
        assert_eq!(feedback.update(true, 0, 0, at(start, 74)), 0);
    }
}
