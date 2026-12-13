//! The user's input held while an app an agent's input reached in the
//! background brings itself to the front. Finder activates itself for an
//! agent's Command-N, Go to Folder or Command-F (#466); `launch_front`
//! gives the front back about 0.1 to 0.5 s later, and the keys the user
//! typed meanwhile went to Finder, two or three per activation, and once
//! renamed an app in /Applications.
//!
//! For `ARMED_FOR` after an agent's input to an app that isn't the window
//! server's front process, the key hold's tap reads the process each of
//! the user's events goes to. Once it is that app, the user's
//! input bound for it or for the app the user had in front is held, until
//! the give-back ends or `key_hold::MAX_HOLD_MS` passes, then sent on in
//! order (`destination`). Input for other apps passes, and nothing is held
//! while the app stays in the background.

use crate::key_hold::Destination;
use std::time::Duration;

/// How long after an agent's input to an app its coming to the front is
/// that input's doing: as long as `launch_front` gives the front back for
/// it (`input_front::INPUT_AFTER`).
pub const ARMED_FOR: Duration = crate::input_front::INPUT_AFTER;

/// One app an agent's input reached in the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Armed<T> {
    app: i32,
    /// The window server's front process when the input went out.
    user: i32,
    until: T,
}

/// The apps whose coming to the front holds the user's input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch<T> {
    armed: Vec<Armed<T>>,
}

impl<T> Default for Watch<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Watch<T> {
    pub const fn new() -> Self {
        Self { armed: Vec::new() }
    }
}

impl<T> Watch<T>
where
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    /// An agent's input is about to reach `app` at `now`, while `front` is
    /// the window server's front process. False, and nothing armed, when `app`
    /// is in front already, as the user's input then reaches it because
    /// they chose it, when the front isn't known, or when it is Agent
    /// Screen, `own`: the user's keys in the Viewer go to the agent's app.
    pub fn arm(&mut self, app: i32, front: i32, own: i32, now: T) -> bool {
        self.armed.retain(|a| a.until > now);
        if app <= 0 || front <= 0 || app == front || front == own {
            return false;
        }
        let until = now + ARMED_FOR;
        match self.armed.iter_mut().find(|a| a.app == app) {
            Some(a) => {
                a.user = front;
                a.until = a.until.max(until);
            }
            None => self.armed.push(Armed {
                app,
                user: front,
                until,
            }),
        }
        true
    }

    /// Whether any app is armed at `now`: the tap must look.
    pub fn live(&self, now: T) -> bool {
        self.armed.iter().any(|a| a.until > now)
    }

    /// The user's event came at `now` with `front` the window server's front
    /// process. When `front` is an armed app, it is disarmed, and the
    /// answer is that app and the app the user had in front, whose input
    /// the hold then takes as well, so nothing overtakes what it holds.
    pub fn trigger(&mut self, front: i32, now: T) -> Option<(i32, i32)> {
        self.armed.retain(|a| a.until > now);
        let at = self.armed.iter().position(|a| a.app == front)?;
        let a = self.armed.swap_remove(at);
        Some((a.app, a.user))
    }

    /// `app`'s activation was dealt with, or the hold for it ended: keys
    /// to it pass from now on, until the next agent input arms it again.
    pub fn disarm(&mut self, app: i32) {
        self.armed.retain(|a| a.app != app);
    }
}

/// Where the input held while `app` stood in front goes, the user's app
/// being `user` and the window server's front process `front` now.
/// `key_window_on_agent_display` says where the front app's key window
/// is, None when accessibility didn't say. Given back, the input goes to
/// the user's app unless its key window is known to be on an Agent
/// Display. Still in front, `app` gets it only where its key window is
/// known to be off the Agent Displays, as without the hold. A third app
/// the user brought forward meanwhile never gets keys typed for another.
/// Otherwise the key downs are dropped (`key_hold::sent_on_discard`).
pub fn destination(
    front: i32,
    app: i32,
    user: i32,
    key_window_on_agent_display: Option<bool>,
) -> Destination {
    match (front, key_window_on_agent_display) {
        (f, _) if f <= 0 => Destination::Discard,
        (f, Some(false)) if f == app => Destination::Send,
        (f, Some(true)) if f == user => Destination::Discard,
        (f, _) if f == user => Destination::Send,
        _ => Destination::Discard,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const CURSOR: i32 = 400;
    const NOTES: i32 = 500;
    const OWN: i32 = 600;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn arms_an_app_in_the_background_only() {
        let mut w = Watch::new();
        assert!(!w.arm(FINDER, FINDER, OWN, ms(0)), "already in front");
        assert!(!w.arm(FINDER, 0, OWN, ms(0)), "front unknown");
        assert!(!w.arm(FINDER, -1, OWN, ms(0)), "front unknown");
        assert!(!w.arm(FINDER, OWN, OWN, ms(0)), "the user is in the Viewer");
        assert!(!w.live(ms(0)));
        assert!(w.arm(FINDER, CURSOR, OWN, ms(0)));
        assert!(w.live(ms(0)));
    }

    #[test]
    fn holds_once_the_armed_app_is_in_front() {
        let mut w = Watch::new();
        w.arm(FINDER, CURSOR, OWN, ms(1_000));
        assert_eq!(w.trigger(CURSOR, ms(1_100)), None, "still in the back");
        assert_eq!(w.trigger(FINDER, ms(1_300)), Some((FINDER, CURSOR)));
        assert_eq!(w.trigger(FINDER, ms(1_350)), None, "one hold per input");
        assert!(!w.live(ms(1_350)));
    }

    #[test]
    fn expires_after_armed_for() {
        let mut w = Watch::new();
        w.arm(FINDER, CURSOR, OWN, ms(1_000));
        let end = ms(1_000) + ARMED_FOR;
        assert!(w.live(ms(999) + ARMED_FOR));
        assert!(!w.live(end));
        assert_eq!(w.trigger(FINDER, end), None);
    }

    #[test]
    fn a_later_input_extends_and_names_the_new_front() {
        let mut w = Watch::new();
        w.arm(FINDER, CURSOR, OWN, ms(0));
        w.arm(FINDER, NOTES, OWN, ms(2_000));
        assert!(w.live(ARMED_FOR + ms(1_000)));
        assert_eq!(
            w.trigger(FINDER, ARMED_FOR + ms(1_000)),
            Some((FINDER, NOTES))
        );
    }

    #[test]
    fn keeps_apps_apart_and_disarms_one() {
        let mut w = Watch::new();
        w.arm(FINDER, CURSOR, OWN, ms(0));
        w.arm(NOTES, CURSOR, OWN, ms(0));
        w.disarm(FINDER);
        assert_eq!(w.trigger(FINDER, ms(10)), None);
        assert_eq!(w.trigger(NOTES, ms(10)), Some((NOTES, CURSOR)));
    }

    #[test]
    fn held_input_follows_the_give_back() {
        use Destination::*;
        // Given back: to the user's app, unless its key window is the
        // agent's.
        assert_eq!(destination(CURSOR, FINDER, CURSOR, Some(false)), Send);
        assert_eq!(destination(CURSOR, FINDER, CURSOR, None), Send);
        assert_eq!(destination(CURSOR, FINDER, CURSOR, Some(true)), Discard);
        // Still in front: only where its key window is off the Agent
        // Displays, as the keys would have gone without the hold.
        assert_eq!(destination(FINDER, FINDER, CURSOR, Some(false)), Send);
        assert_eq!(destination(FINDER, FINDER, CURSOR, Some(true)), Discard);
        assert_eq!(destination(FINDER, FINDER, CURSOR, None), Discard);
        // The user brought a third app forward: keys typed for their
        // first app don't go to it.
        assert_eq!(destination(NOTES, FINDER, CURSOR, Some(false)), Discard);
        assert_eq!(destination(NOTES, FINDER, CURSOR, None), Discard);
        // No front known.
        assert_eq!(destination(0, FINDER, CURSOR, Some(false)), Discard);
        assert_eq!(destination(-1, FINDER, CURSOR, None), Discard);
    }
}
