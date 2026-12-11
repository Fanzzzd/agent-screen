//! An app the agent's input brought to the front (#466). A key, click or
//! menu action of an agent's, posted to an app in the background, can make
//! the app activate itself: Command-F in Finder opens a search window and
//! makes Finder the active app. Finder then stayed in front for 10 minutes
//! while the user typed into Stickies on their screen, and their keys went
//! to Finder. Agent Screen gives the front back to the app the user had in
//! front, as for a launch (`launch_front`), unless the user brought the app
//! forward themselves or Agent Screen did.
//!
//! The keys the user typed while the app held the front went to it only
//! because it was in front: they count for the app the user had in front,
//! not as the user acting on the app (ADR 0007). Read as theirs, they left
//! the search window on the user's screen.

use std::time::Duration;

use crate::launch_front::{GIVE_BACK, give_back_to};

/// How long after the agent's last input to an app the app's activation is
/// still that input's doing: Finder activated about 0.7 s after Command-F.
/// As long as a display counts as just driven (`new_window::ACTION_WINDOW`).
pub const INPUT_AFTER: Duration = Duration::from_secs(3);

/// The app to give the front back to when `pid` came to the front at `now`
/// after `previous`, Agent Screen being `own`: `previous`, when the agent's
/// last input to `pid` was at `input_at`, `INPUT_AFTER` or less before,
/// unless Agent Screen itself brought `pid` forward (`ours`) or the user
/// did (`user_chose`), as `launch_front::give_back_to` says. An app the
/// agent's input didn't reach keeps the front: the user may have switched
/// to it with Command-Tab, which no event monitor sees.
pub fn give_back_after_input<T>(
    previous: Option<i32>,
    pid: i32,
    own: i32,
    input_at: Option<T>,
    ours: bool,
    user_chose: bool,
    now: T,
) -> Option<i32>
where
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    let agents = input_at.is_some_and(|at| at + INPUT_AFTER >= now);
    give_back_to(previous, pid, own, agents, ours, user_chose)
}

/// How long after a give-back ends a key of the user's to the app still
/// counts for the app they had in front: the key monitor names the front app
/// as macOS last reported it, and macOS reports the activation late.
pub const KEYS_LAG: Duration = Duration::from_millis(500);

/// How long a span stays known after it ends: the launch's watch reads the
/// user's presses up to `new_window::RESOLVE_BY` back.
pub const KEEP: Duration = Duration::from_secs(60);

/// The spans in which an app held the front by an agent's doing, until
/// Agent Screen gave it back, with the app the user had in front. One
/// entry per give-back.
#[derive(Clone, Debug)]
pub struct Taken<T> {
    held: Vec<Span<T>>,
}

#[derive(Clone, Copy, Debug)]
struct Span<T> {
    pid: i32,
    previous: i32,
    from: T,
    until: Option<T>,
}

impl<T> Default for Taken<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Taken<T> {
    pub const fn new() -> Self {
        Self { held: Vec::new() }
    }
}

impl<T> Taken<T>
where
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    /// `pid` came to the front at `from` by an agent's doing, and the front
    /// goes back to `previous`.
    pub fn begin(&mut self, pid: i32, previous: i32, from: T) {
        self.held
            .retain(|s| s.until.unwrap_or(s.from + GIVE_BACK) + KEYS_LAG + KEEP > from);
        self.held.push(Span {
            pid,
            previous,
            from,
            until: None,
        });
    }

    /// The give-back from `pid` ended at `at`, whether `previous` came back
    /// to the front or not.
    pub fn end(&mut self, pid: i32, at: T) {
        for s in self.held.iter_mut().filter(|s| s.pid == pid) {
            s.until.get_or_insert(at);
        }
    }

    /// The app a key of the user's that went to `pid` at `at` was meant for:
    /// the app they had in front, while `pid` held the front by an agent's
    /// doing, through `KEYS_LAG` after the give-back ended. None for a key
    /// the user typed to `pid` itself.
    pub fn meant(&self, pid: i32, at: T) -> Option<i32> {
        self.held
            .iter()
            .rev()
            .find(|s| s.pid == pid && at >= s.from && s.until.is_none_or(|u| at <= u + KEYS_LAG))
            .map(|s| s.previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const STICKIES: i32 = 400;
    const OWN: i32 = 100;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn an_app_that_activates_itself_after_the_agents_key_gives_the_front_back() {
        // Command-F to Finder at 1 s; Finder came to the front 0.7 s later.
        assert_eq!(
            give_back_after_input(
                Some(STICKIES),
                FINDER,
                OWN,
                Some(ms(1_000)),
                false,
                false,
                ms(1_700)
            ),
            Some(STICKIES)
        );
        assert_eq!(
            give_back_after_input(
                Some(STICKIES),
                FINDER,
                OWN,
                Some(ms(1_000)),
                false,
                false,
                ms(4_000)
            ),
            Some(STICKIES),
            "up to INPUT_AFTER after the input"
        );
    }

    #[test]
    fn an_app_the_agent_didnt_just_drive_keeps_the_front() {
        // As after the user's Command-Tab to it.
        assert_eq!(
            give_back_after_input(Some(STICKIES), FINDER, OWN, None, false, false, ms(1_700)),
            None
        );
        assert_eq!(
            give_back_after_input(
                Some(STICKIES),
                FINDER,
                OWN,
                Some(ms(1_000)),
                false,
                false,
                ms(4_001)
            ),
            None
        );
    }

    #[test]
    fn the_users_choice_or_agent_screens_own_keeps_the_front() {
        let after = |ours, user| {
            give_back_after_input(
                Some(STICKIES),
                FINDER,
                OWN,
                Some(ms(1_000)),
                ours,
                user,
                ms(1_200),
            )
        };
        assert_eq!(after(false, true), None, "the user clicked a Finder window");
        assert_eq!(after(true, false), None, "an Input Loan brought it");
        // Never to Agent Screen, as after a click in the Viewer.
        assert_eq!(
            give_back_after_input(
                Some(OWN),
                FINDER,
                OWN,
                Some(ms(1_000)),
                false,
                false,
                ms(1_200)
            ),
            None
        );
    }

    #[test]
    fn keys_while_the_app_held_the_front_were_meant_for_the_users_app() {
        let mut taken: Taken<Duration> = Taken::new();
        taken.begin(FINDER, STICKIES, ms(1_000));
        assert_eq!(taken.meant(FINDER, ms(999)), None, "before it came");
        assert_eq!(taken.meant(FINDER, ms(1_050)), Some(STICKIES));
        assert_eq!(
            taken.meant(FINDER, ms(5_000)),
            Some(STICKIES),
            "while the give-back runs"
        );
        assert_eq!(taken.meant(STICKIES, ms(1_050)), None, "only that app");
        taken.end(FINDER, ms(1_100));
        assert_eq!(taken.meant(FINDER, ms(1_600)), Some(STICKIES), "KEYS_LAG");
        assert_eq!(
            taken.meant(FINDER, ms(1_601)),
            None,
            "the user's own key to Finder after it"
        );
    }

    #[test]
    fn spans_stay_known_while_the_watch_may_read_presses_and_no_longer() {
        let mut taken: Taken<Duration> = Taken::new();
        taken.begin(FINDER, STICKIES, ms(1_000));
        taken.end(FINDER, ms(1_100));
        taken.begin(FINDER, STICKIES, ms(30_000));
        assert_eq!(taken.meant(FINDER, ms(1_050)), Some(STICKIES));
        taken.end(FINDER, ms(30_100));
        taken.begin(STICKIES, FINDER, ms(70_000));
        assert_eq!(taken.meant(FINDER, ms(1_050)), None, "dropped after KEEP");
        assert_eq!(taken.meant(FINDER, ms(30_050)), Some(STICKIES));
        assert_eq!(taken.held.len(), 2);
    }
}
