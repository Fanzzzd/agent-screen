//! An app the agent's input brought to the front (#466). A key, click or
//! menu action of an agent's, posted to an app in the background, can make
//! the app activate itself: Command-F in Finder opens a search window and
//! makes Finder the active app. Finder then stayed in front for 10 minutes
//! while the user typed into Stickies on their screen, and their keys went
//! to Finder. Agent Screen gives the front back to the app the user had in
//! front, as for a launch (`launch_front`), when the app has a window new
//! since the input or its focused window sits on an Agent Display, unless
//! the user brought the app forward themselves or Agent Screen did.
//!
//! The keys the user typed while the app held the front went to it only
//! because it was in front: they count for the app the user had in front,
//! not as the user acting on the app (ADR 0007). Read as theirs, they left
//! the search window on the user's screen.

use std::time::Duration;

use crate::launch_front::{GIVE_BACK, RETURN_FRONT_WITHIN, give_back_to};

/// How long after the agent's last input to an app the app's activation is
/// still that input's doing: Finder activated about 0.7 s after Command-F.
/// As long as a display counts as just driven (`new_window::ACTION_WINDOW`).
pub const INPUT_AFTER: Duration = Duration::from_secs(3);

/// How long after the app came to the front its windows may take to show
/// the input brought it: an app may activate itself a moment before the
/// window its input opened shows.
pub const FOCUS_SETTLES: Duration = Duration::from_millis(500);

/// Whether the app's windows, once it came to the front, show the agent's
/// input brought it: one of its windows on screen, `windows`, didn't exist
/// at the input (`existed`), as Finder's search window, or its focused
/// window `focused` sits on an Agent Display (`on_agent_display`). The
/// focused window alone can't tell: after each agent key Agent Screen
/// hands the app's focus back to the user's window (ADR 0001), and Finder
/// came to the front after Command-F with the user's own window focused.
/// The user's Command-Tab, an `AeroSpace` focus key, a Notification Center
/// banner, Stage Manager or `open` from a terminal bring forward an app
/// whose windows were all there before: the app is theirs to keep in
/// front, though no event monitor sees them switch.
pub fn agents_window(
    focused: Option<u32>,
    windows: &[u32],
    existed: impl Fn(u32) -> bool,
    on_agent_display: impl Fn(u32) -> bool,
) -> bool {
    windows.iter().any(|&w| !existed(w)) || focused.is_some_and(on_agent_display)
}

/// An app's activation right after the agent's input to it, as
/// `give_back_after_input` weighs it.
#[derive(Clone, Copy, Debug)]
pub struct AfterInput<T> {
    /// The app that came to the front.
    pub pid: i32,
    /// The app the user had in front before it.
    pub previous: Option<i32>,
    /// `previous` is an agent's app too: one an agent started on its
    /// display, or the agents' browser instance.
    pub previous_agents: bool,
    /// Agent Screen's own pid.
    pub own: i32,
    /// When the agent's last input reached `pid`.
    pub input_at: Option<T>,
    /// When `pid` came to the front.
    pub activated_at: T,
    /// The app's windows show the input brought it (`agents_window`).
    pub agents_window: bool,
    /// Who else brought `pid` forward, if anyone did.
    pub brought: Option<Brought>,
}

/// Who brought an app forward, other than the agent's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brought {
    /// Agent Screen itself: an Input Loan, a Keyboard Borrow or a front
    /// hold.
    Ours,
    /// The user, with a click or launcher key the monitors saw.
    User,
}

/// The app to give the front back to, deciding at `now`: `previous`, when
/// the agent's last input reached the app `INPUT_AFTER` or less before it
/// came to the front and its windows show that input's doing, unless
/// Agent Screen itself brought it forward or the user did, as
/// `launch_front::give_back_to` says. Never to another agent's app: the
/// front would only move from one agent's app to the next, and it kept
/// the user's keys (`launch_front::return_front_to`). Never once the
/// decision comes `RETURN_FRONT_WITHIN` after the activation: the user may
/// have moved on (`launch_front::return_front_stale`).
pub fn give_back_after_input<T>(a: &AfterInput<T>, now: T) -> Option<i32>
where
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    let input = a
        .input_at
        .is_some_and(|at| at + INPUT_AFTER >= a.activated_at);
    if a.previous_agents || now > a.activated_at + RETURN_FRONT_WITHIN {
        return None;
    }
    give_back_to(
        a.previous,
        a.pid,
        a.own,
        input && a.agents_window,
        a.brought == Some(Brought::Ours),
        a.brought == Some(Brought::User),
    )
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
    const NOTES: i32 = 500;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Command-F to Finder at 1 s; Finder came to the front at
    /// `activated` ms with its new search window focused.
    fn search(activated: u64) -> AfterInput<Duration> {
        AfterInput {
            pid: FINDER,
            previous: Some(STICKIES),
            previous_agents: false,
            own: OWN,
            input_at: Some(ms(1_000)),
            activated_at: ms(activated),
            agents_window: true,
            brought: None,
        }
    }

    #[test]
    fn an_app_that_activates_itself_after_the_agents_key_gives_the_front_back() {
        assert_eq!(
            give_back_after_input(&search(1_700), ms(1_750)),
            Some(STICKIES)
        );
        assert_eq!(
            give_back_after_input(&search(4_000), ms(4_100)),
            Some(STICKIES),
            "up to INPUT_AFTER after the input"
        );
    }

    #[test]
    fn an_app_the_agent_didnt_just_drive_keeps_the_front() {
        let none = AfterInput {
            input_at: None,
            ..search(1_700)
        };
        assert_eq!(give_back_after_input(&none, ms(1_750)), None);
        assert_eq!(give_back_after_input(&search(4_001), ms(4_050)), None);
    }

    #[test]
    fn an_existing_window_the_user_switched_to_keeps_the_front() {
        // Command-Tab to Finder 0.2 s after the agent's key: its focused
        // window is the user's, there before the key.
        let switched = AfterInput {
            agents_window: false,
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&switched, ms(1_250)), None);
    }

    #[test]
    fn the_users_choice_or_agent_screens_own_keeps_the_front() {
        let after = |brought| {
            give_back_after_input(
                &AfterInput {
                    brought: Some(brought),
                    ..search(1_200)
                },
                ms(1_250),
            )
        };
        assert_eq!(
            after(Brought::User),
            None,
            "the user clicked a Finder window"
        );
        assert_eq!(after(Brought::Ours), None, "an Input Loan brought it");
        // Never to Agent Screen, as after a click in the Viewer.
        let over_own = AfterInput {
            previous: Some(OWN),
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&over_own, ms(1_250)), None);
    }

    #[test]
    fn the_front_never_goes_back_to_another_agents_app() {
        // Notes, which an agent started, was in front: it would keep the
        // user's keys.
        let after_notes = AfterInput {
            previous: Some(NOTES),
            previous_agents: true,
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&after_notes, ms(1_250)), None);
    }

    #[test]
    fn a_late_decision_leaves_the_front() {
        assert_eq!(
            give_back_after_input(&search(1_200), ms(3_200)),
            Some(STICKIES)
        );
        assert_eq!(
            give_back_after_input(&search(1_200), ms(3_201)),
            None,
            "past RETURN_FRONT_WITHIN"
        );
    }

    #[test]
    fn a_new_window_or_one_on_an_agent_display_is_the_inputs_doing() {
        const SEARCH: u32 = 90;
        const USERS: u32 = 10;
        const ON_DISPLAY: u32 = 20;
        let existed = |w: u32| w == USERS || w == ON_DISPLAY;
        let on_display = |w: u32| w == ON_DISPLAY;
        assert!(
            agents_window(
                Some(SEARCH),
                &[USERS, ON_DISPLAY, SEARCH],
                existed,
                on_display
            ),
            "a new window, focused"
        );
        assert!(
            agents_window(
                Some(USERS),
                &[USERS, ON_DISPLAY, SEARCH],
                existed,
                on_display
            ),
            "a new window, with focus handed back to the user's window"
        );
        assert!(
            agents_window(Some(ON_DISPLAY), &[USERS, ON_DISPLAY], existed, on_display),
            "focus on an Agent Display, as after the agent's click in it"
        );
        assert!(
            !agents_window(Some(USERS), &[USERS, ON_DISPLAY], existed, on_display),
            "the user's own window, all there before, as after Command-Tab"
        );
        assert!(
            !agents_window(None, &[USERS], existed, on_display),
            "no focused window, none new"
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
