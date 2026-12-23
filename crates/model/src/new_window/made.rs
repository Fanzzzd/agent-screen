//! The windows an app made since its catch began, for whoever reads the
//! window list meanwhile, as before the app goes on to another display.

use super::caught::{LOOK_EVERY, SETTLE_BY};
use crate::host::Instant;
use core::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Made {
    count: u64,
    last: Option<Instant>,
    /// Those the catch still looks at or moves: where they belong isn't
    /// known yet, nor is it where the window list has them.
    undecided: usize,
}

impl Made {
    /// The app made a window, and the catch begins to decide it.
    pub fn another(&mut self, now: Instant) {
        self.count += 1;
        self.last = Some(now);
        self.undecided += 1;
    }

    /// The catch moved a window or left it where it is.
    pub fn decided(&mut self) {
        self.undecided = self.undecided.saturating_sub(1);
    }

    /// How long to wait before asking again whether the window list has
    /// each window where it belongs, None once it does. It can list a
    /// window later than Accessibility tells of it.
    pub fn settles_in(&self, now: Instant) -> Option<Duration> {
        let unlisted = self
            .last
            .and_then(|last| SETTLE_BY.checked_sub(now.saturating_duration_since(last)))
            .filter(|rest| !rest.is_zero());
        if self.undecided > 0 {
            Some(unlisted.unwrap_or_default().max(LOOK_EVERY))
        } else {
            unlisted
        }
    }

    /// Whether what the window list said at `before` may be out of date
    /// `now`: the app made a window since, or the catch hadn't decided one.
    /// None is an app without a catch.
    pub fn moved_on(before: Option<Self>, now: Option<Self>) -> bool {
        before != now || now.is_some_and(|made| made.undecided > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATER: Duration = Duration::from_secs(1);

    #[test]
    fn a_window_settles_once_it_is_decided_and_listed() {
        let at = crate::test_instant();
        let mut made = Made::default();
        assert_eq!(made.settles_in(at), None);
        made.another(at);
        assert_eq!(made.settles_in(at), Some(SETTLE_BY));
        assert_eq!(
            made.settles_in(at + LATER),
            Some(LOOK_EVERY),
            "a busy app's window, still looked at"
        );
        made.decided();
        assert_eq!(made.settles_in(at), Some(SETTLE_BY), "not listed yet");
        assert_eq!(made.settles_in(at + SETTLE_BY), None);
    }

    #[test]
    fn a_window_still_undecided_makes_the_window_list_stale() {
        let mut made = Made::default();
        assert!(!Made::moved_on(Some(made), Some(made)));
        made.another(crate::test_instant());
        let undecided = Some(made);
        assert!(Made::moved_on(undecided, undecided));
        made.decided();
        assert!(Made::moved_on(undecided, Some(made)), "moved since");
        assert!(!Made::moved_on(Some(made), Some(made)));
        assert!(Made::moved_on(None, Some(made)), "its catch registered");
        assert!(!Made::moved_on(None, None));
    }

    #[test]
    fn every_window_counts_while_several_are_undecided() {
        let at = crate::test_instant();
        let mut made = Made::default();
        made.another(at);
        made.another(at);
        made.decided();
        assert!(made.settles_in(at + LATER).is_some());
        made.decided();
        assert_eq!(made.settles_in(at + LATER), None);
    }
}
