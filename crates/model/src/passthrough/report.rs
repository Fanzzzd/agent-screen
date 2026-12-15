//! What a Takeover's watch for Done Signals (ADR 0027) hears of the user's
//! input while it goes natively to the display. The Viewer forwards
//! nothing then, so the watch hears it here: every press and release at
//! once, motion, scrolls and keys at most every `REPORT_EVERY`, and
//! whether a button is still held after each.
//!
//! The buttons are tracked across events: a scroll or a key during a
//! drag, or the release of one of two buttons, leaves the press held. A
//! leave ends every press the display could still see, so a forced end
//! during a drag tells the watch the press is over: its release comes
//! after Passthrough went off, and never reaches the display.

use crate::host::Instant;
use core::time::Duration;

/// How often the watch hears of motion, scrolls and keys.
pub const REPORT_EVERY: Duration = Duration::from_millis(100);

/// One event of the user's that reached the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// A move or a drag.
    Motion,
    /// Mouse button `n` (0 left, 1 right, 2 and up the others) went down.
    Down(u32),
    Up(u32),
    Scroll,
    /// A key went down or up, or a modifier changed.
    Key,
}

/// The buttons the user holds on the display, and what the watch last
/// heard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reporter {
    buttons: u32,
    /// When the watch last heard, and whether a button was held then.
    last: Option<(Instant, bool)>,
}

fn bit(button: u32) -> u32 {
    1 << button.min(31)
}

impl Reporter {
    /// Whether a button of the user's is down on the display.
    pub fn held(&self) -> bool {
        self.buttons != 0
    }

    /// The user's `activity` at `now`. `Some(held)` when the watch hears
    /// of it now: a press, a release, a change of `held`, or the first
    /// event after `REPORT_EVERY`.
    pub fn note(&mut self, activity: Activity, now: Instant) -> Option<bool> {
        match activity {
            Activity::Down(b) => self.buttons |= bit(b),
            Activity::Up(b) => self.buttons &= !bit(b),
            Activity::Motion | Activity::Scroll | Activity::Key => {}
        }
        let held = self.held();
        let edge = matches!(activity, Activity::Down(_) | Activity::Up(_))
            || self.last.is_none_or(|(_, h)| h != held);
        if !edge
            && self
                .last
                .is_some_and(|(at, _)| now.saturating_duration_since(at) < REPORT_EVERY)
        {
            return None;
        }
        self.last = Some((now, held));
        Some(held)
    }

    /// Passthrough went off: no press of the user's reaches the display
    /// any more. `Some(false)` when the watch last heard one held, so it
    /// isn't held for ever; the next entry starts from nothing.
    pub fn leave(&mut self) -> Option<bool> {
        let was_held = self.last.is_some_and(|(_, held)| held);
        *self = Self::default();
        was_held.then_some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::takeover_end::{IDLE_DONE, Signal, Watch};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_press_is_held_until_its_release_whatever_comes_between() {
        let t = crate::test_instant();
        let mut r = Reporter::default();
        assert_eq!(r.note(Activity::Down(0), t), Some(true));
        // A scroll and a key during the drag, within the throttle: the
        // watch hears nothing new, and the press stays held.
        assert_eq!(r.note(Activity::Scroll, t + ms(10)), None);
        assert_eq!(r.note(Activity::Key, t + ms(20)), None);
        assert!(r.held());
        // Past the throttle a scroll is heard, still held.
        assert_eq!(r.note(Activity::Scroll, t + ms(150)), Some(true));
        assert_eq!(r.note(Activity::Up(0), t + ms(160)), Some(false));
        assert!(!r.held());
    }

    #[test]
    fn releasing_one_of_two_buttons_leaves_the_other_held() {
        let t = crate::test_instant();
        let mut r = Reporter::default();
        assert_eq!(r.note(Activity::Down(0), t), Some(true));
        assert_eq!(r.note(Activity::Down(1), t + ms(5)), Some(true));
        assert_eq!(r.note(Activity::Up(0), t + ms(10)), Some(true));
        assert_eq!(r.note(Activity::Motion, t + ms(15)), None);
        assert_eq!(r.note(Activity::Up(1), t + ms(20)), Some(false));
    }

    #[test]
    fn motion_and_keys_are_heard_every_report_interval() {
        let t = crate::test_instant();
        let mut r = Reporter::default();
        assert_eq!(r.note(Activity::Motion, t), Some(false));
        assert_eq!(r.note(Activity::Key, t + ms(50)), None);
        assert_eq!(r.note(Activity::Key, t + ms(100)), Some(false));
        assert_eq!(r.note(Activity::Motion, t + ms(150)), None);
    }

    #[test]
    fn a_forced_leave_during_a_drag_ends_the_press_for_the_watch() {
        let t = crate::test_instant();
        let mut r = Reporter::default();
        r.note(Activity::Down(0), t);
        r.note(Activity::Motion, t + ms(200));
        assert_eq!(r.leave(), Some(false), "the watch hears the press end");
        assert!(!r.held());
        // A leave after the release has nothing to end.
        r.note(Activity::Down(0), t + ms(300));
        r.note(Activity::Up(0), t + ms(400));
        assert_eq!(r.leave(), None);
        // Nor does a leave with nothing pressed, twice.
        assert_eq!(r.leave(), None);
    }

    /// The watch as the shell feeds it: each report is input, and a held
    /// press is never idle.
    fn feed(w: &mut Watch, r: &mut Reporter, activity: Activity, at: Instant) {
        if let Some(held) = r.note(activity, at) {
            w.press(at, held);
        }
    }

    #[test]
    fn typing_keeps_the_idle_signal_away_and_withdraws_one_that_stood() {
        let t = crate::test_instant();
        let mut w = Watch::default();
        let mut r = Reporter::default();
        // A click, then 30 s of typing, a key every 120 ms.
        feed(&mut w, &mut r, Activity::Down(0), t);
        feed(&mut w, &mut r, Activity::Up(0), t + ms(80));
        let mut at = t + ms(200);
        while at < t + Duration::from_secs(30) {
            feed(&mut w, &mut r, Activity::Key, at);
            assert_eq!(w.current(at + ms(60)), None, "no idle signal while typing");
            at += ms(120);
        }
        // Quiet for `IDLE_DONE`: the idle signal stands.
        let quiet = at + IDLE_DONE;
        let stood = w.current(quiet).expect("an idle signal after the quiet");
        assert_eq!(stood.signal, Signal::Idle);
        // One key withdraws it.
        feed(&mut w, &mut r, Activity::Key, quiet);
        assert_eq!(w.current(quiet), None, "typing withdrew the signal");
        assert!(
            w.current(quiet + IDLE_DONE)
                .is_some_and(|c| c.id != stood.id)
        );
    }

    #[test]
    fn a_forced_leave_during_a_drag_lets_the_watch_go_idle() {
        let t = crate::test_instant();
        let mut w = Watch::default();
        let mut r = Reporter::default();
        feed(&mut w, &mut r, Activity::Down(0), t);
        feed(&mut w, &mut r, Activity::Motion, t + ms(200));
        // Held: never idle.
        assert_eq!(w.current(t + IDLE_DONE + ms(500)), None);
        // A forced end, before the release.
        let left = t + ms(300);
        if let Some(held) = r.leave() {
            w.press(left, held);
        }
        assert!(w.current(left + IDLE_DONE).is_some());
    }
}
