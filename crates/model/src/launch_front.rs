//! A launch of a running app keeps the user's front app (ADR 0001).
//! Asked for a window, through its New Window item, a reopen event or
//! `open -g` with a file, an app may activate itself as the window shows:
//! Finder does. It then stayed the active app, and the user's next keys
//! went to it. While the launch runs, and `TAIL` after, Agent Screen gives
//! the front back to the app the user had in front, unless the user
//! brought the launched app forward themselves.

use std::time::Duration;

/// How long after a launch returns an activation of its app is still the
/// launch's: an app given a file may show its window, and activate, after
/// the launch stopped waiting for it.
pub const TAIL: Duration = Duration::from_secs(5);

/// How long the give-back waits for the user's app to come to the front
/// before it gives up.
pub const GIVE_BACK: Duration = Duration::from_millis(1_000);

/// After this long without the front, the give-back also activates the
/// user's app, as an Electron app that ignores the first request needs.
pub const ACTIVATE_AFTER: Duration = Duration::from_millis(200);

/// The launches of running apps now guarded, one entry per launch: its
/// app, when it began, and when it ended, while it lasts and `TAIL` after.
#[derive(Clone, Debug)]
pub struct Guards<T> {
    held: Vec<(u64, i32, T, Option<T>)>,
    next: u64,
}

impl<T> Default for Guards<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Guards<T> {
    pub const fn new() -> Self {
        Guards {
            held: Vec::new(),
            next: 0,
        }
    }
}

impl<T> Guards<T>
where
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    /// Guard a launch of `pid` beginning at `now`. Returns the launch's id.
    pub fn begin(&mut self, pid: i32, now: T) -> u64 {
        self.held
            .retain(|&(_, _, _, ended)| ended.is_none_or(|e| e + TAIL > now));
        let id = self.next;
        self.next += 1;
        self.held.push((id, pid, now, None));
        id
    }

    /// The launch ended at `now`: its guard lasts `TAIL` more.
    pub fn end(&mut self, launch: u64, now: T) {
        if let Some(entry) = self.held.iter_mut().find(|(id, ..)| *id == launch) {
            entry.3 = Some(now);
        }
    }

    /// When the earliest launch of `pid` guarded at `now` began, if any.
    pub fn since(&self, pid: i32, now: T) -> Option<T> {
        self.held
            .iter()
            .filter(|&&(_, p, _, ended)| p == pid && ended.is_none_or(|e| e + TAIL > now))
            .map(|&(_, _, began, _)| began)
            .min()
    }
}

/// The app to give the front back to when `pid` came to the front after
/// `previous`, Agent Screen being `own`: `previous`, while a launch of
/// `pid` is `guarded`, unless Agent Screen itself brings `pid` forward
/// (`ours`, an Input Loan, a Keyboard Borrow or a front hold), or the user
/// did (`user_chose`). Never Agent Screen: an app over it, as after a click
/// in the Viewer, stays (#41).
pub fn give_back_to(
    previous: Option<i32>,
    pid: i32,
    own: i32,
    guarded: bool,
    ours: bool,
    user_chose: bool,
) -> Option<i32> {
    if !guarded || ours || user_chose {
        return None;
    }
    previous.filter(|&p| p != pid && p != own && p > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const CURSOR: i32 = 400;
    const OWN: i32 = 100;

    #[test]
    fn an_app_that_activates_itself_during_its_launch_gives_the_front_back() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, false, false),
            Some(CURSOR)
        );
    }

    #[test]
    fn the_user_bringing_the_app_forward_keeps_it_in_front() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, false, true),
            None
        );
    }

    #[test]
    fn agent_screen_bringing_it_forward_keeps_it() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, true, false),
            None
        );
    }

    #[test]
    fn no_guard_no_give_back() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, false, false, false),
            None
        );
    }

    #[test]
    fn never_to_agent_screen_the_app_itself_or_nothing() {
        assert_eq!(
            give_back_to(Some(OWN), FINDER, OWN, true, false, false),
            None
        );
        assert_eq!(
            give_back_to(Some(FINDER), FINDER, OWN, true, false, false),
            None
        );
        assert_eq!(give_back_to(None, FINDER, OWN, true, false, false), None);
        assert_eq!(give_back_to(Some(0), FINDER, OWN, true, false, false), None);
    }

    #[test]
    fn a_guard_lasts_while_the_launch_runs_and_its_tail() {
        let s = |n: u64| Duration::from_secs(n);
        let mut guards: Guards<Duration> = Guards::new();
        let id = guards.begin(FINDER, s(10));
        assert_eq!(guards.since(FINDER, s(100)), Some(s(10)), "while it runs");
        assert_eq!(guards.since(CURSOR, s(11)), None, "only its own app");
        guards.end(id, s(20));
        assert_eq!(guards.since(FINDER, s(24)), Some(s(10)), "in its tail");
        assert_eq!(guards.since(FINDER, s(25)), None, "after its tail");
    }

    #[test]
    fn two_launches_of_one_app_each_hold_their_own_guard() {
        let s = |n: u64| Duration::from_secs(n);
        let mut guards: Guards<Duration> = Guards::new();
        let first = guards.begin(FINDER, s(10));
        let second = guards.begin(FINDER, s(12));
        guards.end(first, s(13));
        assert_eq!(guards.since(FINDER, s(30)), Some(s(12)), "the second runs");
        guards.end(second, s(31));
        assert_eq!(guards.since(FINDER, s(35)), Some(s(12)));
        assert_eq!(guards.since(FINDER, s(36)), None);
        // Ended guards are dropped as the next begins.
        guards.begin(CURSOR, s(40));
        assert_eq!(guards.held.len(), 1);
    }
}
