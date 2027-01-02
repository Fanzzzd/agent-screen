//! Where a new window the catch may take goes (#702): onto the catch's
//! display, or nowhere, because the app put it where it belongs.

use crate::model::Rect;
use crate::open_menu::{is_popup, keep_popup_frame, may_be_popup};
use core::time::Duration;

/// How often to look again at a pop-up that isn't in place yet.
pub const LOOK_EVERY: Duration = Duration::from_millis(10);

/// How many times to look again, `SETTLE_BY` in all. As an app opens a pop-up,
/// Accessibility reports it before `WindowServer` lists it with its level
/// and frame, as Qt's completer and combo box on macOS 26, and some apps
/// anchor it only after. One still off the display after the last look is
/// stuck there, and is moved.
pub const LOOKS_AGAIN: u32 = 15;

/// When the last look comes, however long the app takes to answer each.
pub const SETTLE_BY: Duration = Duration::from_millis(150);

/// A new window as one look finds it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub frame: Option<Rect>,
    /// None until `WindowServer` lists the window.
    pub layer: Option<i64>,
}

/// What one look at a new window says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caught {
    /// It is on another display of the session: the app opened it beside
    /// its window there.
    Stays,
    /// A pop-up, or what may be one, not in place yet.
    NotYet,
    /// It goes to the catch's display. A pop-up that is there already
    /// keeps its frame (`keep_popup_frame`).
    Goes,
}

/// What to do with the new window of one `look` for a catch of `display`.
/// `siblings` are the session's other live Agent Displays. `kept` is a
/// catch past its launch: a launch asked for its window on `display`, so
/// it takes one that opened beside the app's window on a sibling, but
/// never that window's pop-up.
pub fn caught(
    display: Rect,
    siblings: &[Rect],
    kept: bool,
    subrole: Option<&str>,
    look: Look,
) -> Caught {
    let on_sibling = look
        .frame
        .filter(|f| f.width > 0.0 && f.height > 0.0)
        .is_some_and(|f| siblings.iter().any(|s| s.contains(f.mid())));
    if on_sibling && (kept || is_popup(subrole, look.layer)) {
        Caught::Stays
    } else if may_be_popup(subrole, look.layer)
        && !keep_popup_frame(display, look.frame, subrole, look.layer)
    {
        Caught::NotYet
    } else {
        Caught::Goes
    }
}

/// What the wait between two looks says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    Again,
    /// `SETTLE_BY` passed, as with a busy app that takes long to answer:
    /// the next look is the last.
    Enough,
    /// The catch ended, or its app went on to another display.
    Over,
}

impl Waited {
    /// After a wait that ended `elapsed` after the first look, with the
    /// catch still `holding` the display it caught the window for.
    pub fn after(elapsed: Duration, holding: bool) -> Self {
        if !holding {
            Self::Over
        } else if elapsed >= SETTLE_BY {
            Self::Enough
        } else {
            Self::Again
        }
    }
}

/// Where a new window goes once it settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// Onto the catch's display.
    Goes,
    /// Nowhere: it is where the app put it, on a sibling.
    Stays,
    /// Nowhere: the catch has no say in it any more.
    Over,
}

/// Look at the new window until it is in place or `SETTLE_BY`. `look`
/// reads its frame and level anew each time, and `wait` sleeps.
pub fn settle(
    decide: impl Fn(Look) -> Caught,
    mut look: impl FnMut() -> Look,
    mut wait: impl FnMut(Duration) -> Waited,
) -> Settled {
    for _ in 0..LOOKS_AGAIN {
        match decide(look()) {
            Caught::Stays => return Settled::Stays,
            Caught::Goes => return Settled::Goes,
            Caught::NotYet => {}
        }
        match wait(LOOK_EVERY) {
            Waited::Again => {}
            Waited::Enough => break,
            Waited::Over => return Settled::Over,
        }
    }
    if decide(look()) == Caught::Stays {
        Settled::Stays
    } else {
        Settled::Goes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_menu::MENU_LAYER;

    /// The display the app started on, and the one its window moved to.
    const FIRST: Rect = Rect::new(-2560.0, 0.0, 1280.0, 800.0);
    const SECOND: Rect = Rect::new(-1280.0, 0.0, 1280.0, 800.0);
    /// Where the pop-up opens under its field on `SECOND`.
    const ANCHOR: Rect = Rect::new(-1000.0, 200.0, 476.0, 23.0);

    fn popup(frame: Rect) -> Look {
        Look {
            frame: Some(frame),
            layer: Some(MENU_LAYER),
        }
    }

    /// Run the catch of `display` over successive looks at a new window,
    /// the last one repeating. Returns whether it moved the window from
    /// the frame the app last gave it, and how long it waited.
    fn run(display: Rect, siblings: &[Rect], kept: bool, looks: &[Look]) -> (bool, Duration) {
        let (mut at, mut waited) = (0, Duration::ZERO);
        let mut last = looks[0];
        let settled = settle(
            |look| caught(display, siblings, kept, None, look),
            || {
                last = looks[at.min(looks.len() - 1)];
                at += 1;
                last
            },
            |span| {
                waited += span;
                Waited::Again
            },
        );
        (
            settled == Settled::Goes && !keep_popup_frame(display, last.frame, None, last.layer),
            waited,
        )
    }

    #[test]
    fn a_popup_caught_before_its_anchor_keeps_the_anchor() {
        let unplaced = popup(Rect::new(0.0, 0.0, 476.0, 23.0));
        let empty = popup(Rect::new(0.0, 0.0, 0.0, 0.0));
        let unlisted = Look {
            frame: None,
            layer: Some(MENU_LAYER),
        };
        for first in [unplaced, empty, unlisted] {
            let (moved, waited) = run(SECOND, &[FIRST], true, &[first, first, popup(ANCHOR)]);
            assert!(!moved, "{first:?}");
            assert_eq!(waited, 2 * LOOK_EVERY);
        }
    }

    /// Qt 6 on macOS 26: at `AXWindowCreated` Accessibility has the anchor,
    /// and `WindowServer` doesn't list the window, so nothing says yet that
    /// it is a pop-up.
    #[test]
    fn a_popup_the_window_list_lacks_keeps_its_anchor() {
        let unlisted = Look {
            frame: Some(ANCHOR),
            layer: None,
        };
        let looks = [unlisted, unlisted, popup(ANCHOR)];
        assert!(!run(SECOND, &[FIRST], true, &looks).0);
        assert!(!run(FIRST, &[SECOND], true, &looks).0, "on a sibling");
        assert!(!run(FIRST, &[SECOND], false, &looks).0, "in a launch");
    }

    #[test]
    fn a_standard_window_the_window_list_lacks_goes_at_once() {
        let unlisted = Look {
            frame: Some(Rect::new(300.0, 300.0, 600.0, 400.0)),
            layer: None,
        };
        let decide = |subrole| caught(SECOND, &[FIRST], true, subrole, unlisted);
        assert_eq!(decide(Some("AXStandardWindow")), Caught::Goes);
        // A dialog may turn out to be a pop-up: Qt's say `AXDialog`.
        assert_eq!(decide(Some("AXDialog")), Caught::NotYet);
        assert_eq!(decide(None), Caught::NotYet);
    }

    #[test]
    fn a_popup_on_another_display_of_the_session_stays() {
        let unplaced = popup(Rect::new(0.0, 0.0, 476.0, 23.0));
        assert!(!run(FIRST, &[SECOND], true, &[popup(ANCHOR)]).0);
        assert!(!run(FIRST, &[SECOND], true, &[unplaced, popup(ANCHOR)]).0);
        // A launch asks for a window, never for another window's pop-up.
        assert!(!run(FIRST, &[SECOND], false, &[popup(ANCHOR)]).0);
    }

    #[test]
    fn a_window_on_another_display_of_the_session_stays_unless_launched() {
        let window = Look {
            frame: Some(Rect::new(-1200.0, 50.0, 600.0, 400.0)),
            layer: Some(0),
        };
        assert_eq!(
            run(FIRST, &[SECOND], true, &[window]),
            (false, Duration::ZERO)
        );
        assert!(run(FIRST, &[SECOND], false, &[window]).0, "launch_app's");
        assert!(run(FIRST, &[], true, &[window]).0, "another session's");
    }

    #[test]
    fn a_popup_stuck_on_the_users_screen_still_moves() {
        let stuck = popup(Rect::new(300.0, 300.0, 180.0, 90.0));
        let (moved, waited) = run(SECOND, &[FIRST], true, &[stuck]);
        assert!(moved);
        assert_eq!(waited, Duration::from_millis(150));
    }

    #[test]
    fn a_window_or_a_placed_popup_waits_for_nothing() {
        let window = Look {
            frame: Some(Rect::new(300.0, 300.0, 600.0, 400.0)),
            layer: Some(0),
        };
        assert_eq!(
            run(SECOND, &[FIRST], true, &[window]),
            (true, Duration::ZERO)
        );
        assert_eq!(
            run(SECOND, &[FIRST], true, &[popup(ANCHOR)]),
            (false, Duration::ZERO)
        );
    }

    #[test]
    fn a_stopped_catch_moves_nothing() {
        let stuck = popup(Rect::new(300.0, 300.0, 180.0, 90.0));
        let mut waits = 0;
        let settled = settle(
            |look| caught(SECOND, &[FIRST], true, None, look),
            || stuck,
            |_| {
                waits += 1;
                Waited::Over
            },
        );
        assert_eq!((settled, waits), (Settled::Over, 1));
    }

    /// A busy app answers each look late: the looks end by the clock, and
    /// the pop-up still off the display is moved (#626).
    #[test]
    fn a_slow_app_gets_no_more_than_its_span() {
        let stuck = popup(Rect::new(300.0, 300.0, 180.0, 90.0));
        let mut elapsed = Duration::ZERO;
        let mut looks = 0;
        let settled = settle(
            |look| caught(SECOND, &[FIRST], true, None, look),
            || {
                looks += 1;
                stuck
            },
            |span| {
                elapsed += span + Duration::from_millis(60);
                Waited::after(elapsed, true)
            },
        );
        assert_eq!((settled, looks), (Settled::Goes, 4));
        assert_eq!(
            Waited::after(SETTLE_BY, false),
            Waited::Over,
            "never after the catch ended"
        );
    }
}
