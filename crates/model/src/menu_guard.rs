//! An agent's pop-up menu takes the user's keyboard. A menu an agent's
//! right-click or press opens in an app on its Agent Display runs a modal
//! tracking loop, and macOS sends that app the user's keys while it
//! tracks, though another app is in front. In a 10-agent benchmark an
//! agent right-clicked in Finder while the user typed code into Cursor:
//! Cursor lost what the user typed, the keys chose items of Finder's menu
//! by their letters and Return, and Finder's Get Info and View Options
//! windows opened on the user's screen. Finder then came to the front and
//! kept it for minutes.
//!
//! So while such a menu is open and the user's front app is another one,
//! the user's input for their app is held (`key_hold`). At the user's
//! first key or press, Agent Screen closes the agent's menu, as macOS
//! would close it at the user's click, and sends the held input on to
//! the user's app. A menu the agent closes itself, by a choice or Escape,
//! ends the guard with nothing held.
//!
//! The guard's hold yields: a hold that must run, a front hold's or a
//! launch's (#469, #110), takes it over with what it held, and the guard
//! then closes the menu, as nothing keeps the user's keys from it any
//! more, unless the user is in the menu's app.

use std::time::Duration;

/// How long after the agent's last input to an app a menu it opened may
/// take to show.
pub const OPENS_WITHIN: Duration = Duration::from_millis(1500);

/// How often the guard looks at the menu and the held input.
pub const LOOK_EVERY: Duration = Duration::from_millis(40);

/// How long the guard waits for the menu it closed to go before it sends
/// the held input on anyway: a menu that stays would take it, but the
/// user's keys can't wait longer.
pub const CLOSE_WAIT: Duration = Duration::from_millis(600);

/// The longest the guard watches a menu, from its opening. An agent may
/// think for a minute or more with its menu open, and holding costs the
/// user nothing until they type, when the menu closes anyway; so this
/// only ends a guard whose agent has gone. The menu is closed then too,
/// as the user's next key would only reach it.
pub const GUARD_MAX: Duration = Duration::from_mins(10);

/// Whether a menu of `menu_app` on an Agent Display takes the keys of the
/// user, whose front app is `front`: only when that is another app, not
/// Agent Screen itself (`own`), whose Viewer sends its own keys to the
/// display.
pub fn guards(menu_app: i32, front: Option<i32>, own: i32) -> bool {
    front.is_some_and(|f| f != menu_app && f != own)
}

/// Whether the guard still looks for a menu, `since_last` after the
/// agent's last input to the app. Each input moves the time on, so a
/// right-click soon after a left-click gets its full `OPENS_WITHIN`.
pub fn looking(since_last: Duration) -> bool {
    since_last < OPENS_WITHIN
}

/// What the guard sees on one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// Its hold still goes on: not taken over by another, nor ended.
    pub holding: bool,
    /// The agent's menu is still open (opaque, on its display).
    pub menu_open: bool,
    /// The user's front app when the guard began holding, which the hold
    /// holds the input of.
    pub started_front: i32,
    /// The user's front app now.
    pub front: Option<i32>,
    /// The hold took a key down or a press of the user's.
    pub user_input: bool,
    /// Since the menu opened.
    pub since_open: Duration,
    /// Since the guard asked the menu to close, once it has.
    pub since_close: Option<Duration>,
}

/// Why the guard closes the agent's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The user typed or pressed.
    UserInput,
    /// The user went to a third app (a Space swipe, Mission Control),
    /// whose input the hold doesn't hold, so the menu would take it.
    FrontMoved,
    /// `GUARD_MAX` went by.
    Limit,
}

/// Why the guard ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The menu closed without the user: the agent chose or escaped.
    MenuClosed,
    /// The user brought the menu's app to the front: their input goes
    /// there, as they mean it to.
    UserInApp,
    /// The guard closed the menu, and it went.
    Closed,
    /// The menu it closed stayed past `CLOSE_WAIT`.
    CloseTimedOut,
}

/// The guard's next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keep holding and look again.
    Keep,
    /// Close the agent's menu, then keep holding until it is gone.
    Close(Why),
    /// End the hold: the held input goes out.
    Release(End),
    /// The hold is gone, taken over by another: stop, closing the menu
    /// first when `close`.
    Stop { close: bool },
}

/// The step for the guard of `menu_app`'s menu after look `l`.
pub fn step(menu_app: i32, l: Look) -> Step {
    if !l.holding {
        return Step::Stop {
            close: l.menu_open && l.since_close.is_none() && l.front != Some(menu_app),
        };
    }
    if let Some(asked) = l.since_close {
        return match (l.menu_open, asked >= CLOSE_WAIT) {
            (false, _) => Step::Release(End::Closed),
            (true, true) => Step::Release(End::CloseTimedOut),
            (true, false) => Step::Keep,
        };
    }
    if !l.menu_open {
        return Step::Release(End::MenuClosed);
    }
    if l.front == Some(menu_app) {
        return Step::Release(End::UserInApp);
    }
    if l.user_input {
        return Step::Close(Why::UserInput);
    }
    if l.front.is_some_and(|f| f != l.started_front) {
        return Step::Close(Why::FrontMoved);
    }
    if l.since_open >= GUARD_MAX {
        return Step::Close(Why::Limit);
    }
    Step::Keep
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_hold::{self, KeyHold, Kind, Seen};

    const FINDER: i32 = 300;
    const CURSOR: i32 = 200;
    const OWN: i32 = 100;
    const SAFARI: i32 = 400;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn look(
        menu_open: bool,
        user_input: bool,
        since_open: Duration,
        since_close: Option<Duration>,
    ) -> Look {
        Look {
            holding: true,
            menu_open,
            started_front: CURSOR,
            front: Some(CURSOR),
            user_input,
            since_open,
            since_close,
        }
    }

    #[test]
    fn a_menu_in_a_background_app_is_guarded_and_one_in_the_users_app_or_ours_is_not() {
        assert!(guards(FINDER, Some(CURSOR), OWN));
        assert!(!guards(FINDER, Some(FINDER), OWN));
        assert!(!guards(FINDER, Some(OWN), OWN));
        assert!(!guards(FINDER, None, OWN));
    }

    /// The benchmark's interleaving: the agent right-clicks in Finder, the
    /// menu stays open, and the user, typing in Cursor, presses a key. The
    /// key is held, the menu closes, and only then does the key go out,
    /// to Cursor.
    #[test]
    fn the_users_key_while_an_agents_menu_is_open_closes_it_then_goes_to_their_app() {
        assert_eq!(step(FINDER, look(true, false, ms(800), None)), Step::Keep);
        assert_eq!(
            step(FINDER, look(true, true, ms(900), None)),
            Step::Close(Why::UserInput)
        );
        assert_eq!(
            step(FINDER, look(true, true, ms(940), Some(ms(40)))),
            Step::Keep
        );
        assert_eq!(
            step(FINDER, look(false, true, ms(1000), Some(ms(100)))),
            Step::Release(End::Closed)
        );
    }

    #[test]
    fn a_menu_the_agent_closes_itself_ends_the_guard_with_nothing_held() {
        assert_eq!(
            step(FINDER, look(false, false, ms(2000), None)),
            Step::Release(End::MenuClosed)
        );
    }

    #[test]
    fn the_user_switching_to_the_menus_app_gets_their_input_there() {
        let mut l = look(true, true, ms(500), None);
        l.front = Some(FINDER);
        assert_eq!(step(FINDER, l), Step::Release(End::UserInApp));
    }

    #[test]
    fn a_menu_that_wont_close_lets_the_input_go_after_the_wait() {
        assert_eq!(
            step(FINDER, look(true, true, ms(2000), Some(CLOSE_WAIT))),
            Step::Release(End::CloseTimedOut)
        );
    }

    /// An agent may think for minutes with its menu open; with no input
    /// of the user's, the menu stays open well past the old 30 s.
    #[test]
    fn a_menu_left_open_while_the_agent_thinks_stays_until_the_limit() {
        assert_eq!(
            step(FINDER, look(true, false, Duration::from_secs(120), None)),
            Step::Keep
        );
        assert_eq!(
            step(FINDER, look(true, false, GUARD_MAX, None)),
            Step::Close(Why::Limit)
        );
    }

    /// A Space swipe or Mission Control brings a third app to the front:
    /// the hold holds Cursor's input, not Safari's, so the menu would take
    /// the keys typed in Safari. The guard closes it.
    #[test]
    fn the_user_moving_to_a_third_app_closes_the_menu() {
        let mut l = look(true, false, ms(3000), None);
        l.front = Some(SAFARI);
        assert_eq!(step(FINDER, l), Step::Close(Why::FrontMoved));
        l.front = None;
        assert_eq!(step(FINDER, l), Step::Keep, "an unknown front is no move");
    }

    /// A front hold or a launch's hold takes over the guard's hold. The
    /// guard stops, and closes the menu nothing keeps the user's keys
    /// from any more, unless the user is in the menu's app.
    #[test]
    fn a_hold_taken_over_stops_the_guard_and_closes_the_menu_for_the_user() {
        let mut l = look(true, false, ms(5000), None);
        l.holding = false;
        assert_eq!(step(FINDER, l), Step::Stop { close: true });
        l.front = Some(FINDER);
        assert_eq!(step(FINDER, l), Step::Stop { close: false });
        let mut closing = look(true, true, ms(5000), Some(ms(80)));
        closing.holding = false;
        assert_eq!(
            step(FINDER, closing),
            Step::Stop { close: false },
            "already asked to close"
        );
        let mut gone = look(false, false, ms(5000), None);
        gone.holding = false;
        assert_eq!(step(FINDER, gone), Step::Stop { close: false });
    }

    /// The new hold takes what the guard's held first, and the release of
    /// a key pressed during the guard is held with it, so nothing goes out
    /// to the agent's menu in between.
    #[test]
    fn a_taken_over_hold_hands_its_input_to_the_new_one() {
        let seen = |kind, code| Seen {
            front: CURSOR,
            kind,
            code,
            ours: false,
        };
        let mut guard = KeyHold::new(CURSOR);
        guard.see(seen(Kind::KeyDown, 4), "a down");
        let mut front = KeyHold::new(CURSOR).also(OWN).take_over(&mut guard);
        assert_eq!(guard.ended(), Some(key_hold::End::HandedBack));
        assert!(!guard.is_open());
        assert!(front.typed());
        front.see(seen(Kind::KeyUp, 4), "a up");
        let held: Vec<_> = front
            .release(key_hold::End::HandedBack)
            .into_iter()
            .map(|(_, e)| e)
            .collect();
        assert_eq!(held, ["a down", "a up"]);
    }

    /// A left-click at 0 s starts a guard; a right-click at 1.3 s whose
    /// menu shows at 1.6 s is still looked for, as the time runs from the
    /// last input.
    #[test]
    fn close_together_inputs_look_from_the_last_one() {
        // Since the left-click at 0 s and since the right-click at 1.3 s,
        // when the menu shows at 1.6 s.
        assert!(!looking(ms(1600)), "from the first input it is missed");
        assert!(looking(ms(300)));
        assert!(!looking(OPENS_WITHIN));
    }
}
