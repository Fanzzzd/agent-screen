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

use std::time::Duration;

/// How long after the agent's input a menu it opened may take to show.
pub const OPENS_WITHIN: Duration = Duration::from_millis(1500);

/// How often the guard looks at the menu and the held input.
pub const LOOK_EVERY: Duration = Duration::from_millis(40);

/// How long the guard waits for the menu it closed to go before it sends
/// the held input on anyway: a menu that stays would take it, but the
/// user's keys can't wait longer.
pub const CLOSE_WAIT: Duration = Duration::from_millis(600);

/// The longest the guard holds the user's input, from the menu opening:
/// an agent that leaves its menu open this long has moved on. The menu
/// is closed then too, as the user's next key would only reach it.
pub const GUARD_MAX: Duration = Duration::from_secs(30);

/// Whether a menu of `menu_app` on an Agent Display takes the keys of the
/// user, whose front app is `front`: only when that is another app, not
/// Agent Screen itself (`own`), whose Viewer sends its own keys to the
/// display.
pub fn guards(menu_app: i32, front: Option<i32>, own: i32) -> bool {
    front.is_some_and(|f| f != menu_app && f != own)
}

/// What the guard sees on one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The agent's menu is still open (opaque, on its display).
    pub menu_open: bool,
    /// The user's front app now.
    pub front: Option<i32>,
    /// The hold took a key down or a press of the user's.
    pub user_input: bool,
    /// Since the menu opened.
    pub since_open: Duration,
    /// Since the guard asked the menu to close, once it has.
    pub since_close: Option<Duration>,
}

/// Why the guard ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The menu closed without the user: the agent chose or escaped.
    MenuClosed,
    /// The user brought the menu's app to the front: their input goes
    /// there, as they mean it to.
    UserInApp,
    /// The guard closed the menu for the user's input, and it went.
    Closed,
    /// The menu it closed stayed past `CLOSE_WAIT`.
    CloseTimedOut,
    /// `GUARD_MAX` went by.
    Limit,
}

/// The guard's next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keep holding and look again.
    Keep,
    /// Close the agent's menu, then keep holding until it is gone.
    Close,
    /// End the hold: the held input goes out.
    Release(End),
}

/// The step for the guard of `menu_app`'s menu after look `l`.
pub fn step(menu_app: i32, l: Look) -> Step {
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
    if l.user_input || l.since_open >= GUARD_MAX {
        return Step::Close;
    }
    Step::Keep
}

/// Why a closing guard ended, when it closed the menu at `GUARD_MAX`
/// rather than for the user's input.
pub fn closing_end(end: End, user_input: bool) -> End {
    match (end, user_input) {
        (End::Closed, false) => End::Limit,
        _ => end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const CURSOR: i32 = 200;
    const OWN: i32 = 100;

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
            menu_open,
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
        assert_eq!(step(FINDER, look(true, true, ms(900), None)), Step::Close);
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

    #[test]
    fn a_menu_left_open_past_the_limit_closes() {
        assert_eq!(
            step(FINDER, look(true, false, GUARD_MAX, None)),
            Step::Close
        );
        assert_eq!(
            closing_end(End::Closed, false),
            End::Limit,
            "closed at the limit, not for the user"
        );
        assert_eq!(closing_end(End::Closed, true), End::Closed);
    }
}
