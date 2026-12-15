//! Which key hold goes on when another asks to start (`key_hold`). Only one
//! hold runs at a time, as one tap holds the input. The guard of an
//! agent's open menu holds the user's input for as long as the menu is
//! open (`menu_guard`), and yields: a front hold or a launch's hold, which
//! last a few seconds and must run, takes it over, with what it held. A
//! yielding hold never takes over another yielding one, as that would end
//! a guard with no input of the user's: one guard's hold serves every
//! open menu.

use crate::key_hold::{Destination, End, Kind};
use core::time::Duration;

/// How long after the user's first input a yielding hold ends by itself.
/// Its owner, the menu guard, ends it sooner, once it closed the menus
/// (`menu_guard::CLOSE_WAIT`); this only bounds the user's keys should
/// the guard stall.
pub const BACKSTOP: Duration = Duration::from_millis(1000);

/// What goes on when a new hold asks to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Current {
    /// No hold, or one that ended and still sends on late keys.
    Idle,
    /// A hold goes on; `yielding` when it is the menu guard's.
    Holding { yielding: bool },
}

/// What becomes of the new hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// It starts, with nothing held.
    Begin,
    /// It takes the current hold over, and starts with what it held.
    TakeOver,
    /// It doesn't start: input goes as it would without it.
    Refuse,
}

/// Whether a hold, `yielding` or not, may start beside `current`.
pub fn start(current: Current, yielding: bool) -> Start {
    match current {
        Current::Idle => Start::Begin,
        Current::Holding { yielding: true } if !yielding => Start::TakeOver,
        Current::Holding { .. } => Start::Refuse,
    }
}

/// What a hold that takes over does with the end the user's input asked
/// of the old one, a press or a full hold, which the old one's owner had
/// yet to act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Carried {
    /// Nothing was asked.
    Nothing,
    /// The new hold's owner ends it too (`owned`): it is asked the same.
    Ask(End),
    /// The new hold ends `CARRIED_END_AFTER` later, as it would had the
    /// press come during it, rather than holding the press up to its time
    /// limit. Not at once: the agent's menu the old hold guarded may still
    /// be tracking and take a replayed key until the guard closed it.
    EndNow(End),
}

/// How long a hold that took over a press waits before it ends: as long
/// as the menu guard waits for a menu to close.
pub const CARRIED_END_AFTER: Duration = crate::menu_guard::CLOSE_WAIT;

/// Whether a hold for `app` that takes over a yielding hold for `old_app`
/// adopts the keys it held. Keys held for another app would replay into
/// the new front app: they are dropped instead, key downs only, as a
/// guard's release does when the front moved (`yielding_destination`).
pub fn adopts(old_app: i32, app: i32) -> bool {
    old_app == app
}

/// What carries over to a hold, `owned` or not, from the old hold that
/// was asked to end for `asked`.
pub fn carried(asked: Option<End>, owned: bool) -> Carried {
    match (asked, owned) {
        (None, _) => Carried::Nothing,
        (Some(why), true) => Carried::Ask(why),
        (Some(why), false) => Carried::EndNow(why),
    }
}

/// Whether a held event of `kind` is the user's own input, which closes an
/// agent's open menu: a key down, a press, or the change that releases the
/// last modifier, as a tap of Shift or Command alone sends no key down.
pub fn is_user_input(kind: Kind) -> bool {
    matches!(kind, Kind::KeyDown | Kind::MouseDown | Kind::ModifiersUp)
}

/// Where a yielding hold's input goes when it ends. A yielding hold never
/// moves the focus: it started while the user's front app was theirs, and
/// the user may since have moved to another of its windows, by a Space
/// swipe or a window the app opened. Making the window key it started
/// with would raise that one, maybe switch the Space back, and send their
/// keys there. So the input goes to the app's focused window as it is,
/// when the app is still in front and that window, if accessibility
/// names one, is not on an Agent Display; a front hold takes over when
/// an agent's window takes the focus. Otherwise its key downs are
/// dropped. On a normal release check the front last, as the lookup can
/// take time.
///
/// Any other end, as the `BACKSTOP` when the guard thread stalls or an
/// abandoned hold, drops key downs only while an agent's menu is listed
/// (`menu_listed`): they could choose a menu command. With no menu listed
/// the user's typing goes on to their front app. Never wait for a window
/// lookup then.
pub fn yielding_destination(
    why: End,
    menu_listed: bool,
    focused_on_agent_display: impl FnOnce() -> Option<bool>,
    front_is_app: impl FnOnce() -> bool,
) -> Destination {
    let send = match why {
        End::HandedBack => focused_on_agent_display() != Some(true) && front_is_app(),
        _ => !menu_listed && front_is_app(),
    };
    if send {
        Destination::Send
    } else {
        Destination::Discard
    }
}

/// Live input can overtake a held batch until the tap sees the batch
/// again. Only events from this replay count toward catching up.
#[derive(Debug)]
pub struct Replay {
    mark: i64,
    pending: usize,
}

impl Replay {
    pub fn new(mark: i64, count: usize) -> Self {
        Self {
            mark,
            pending: count,
        }
    }

    /// Whether a new event must be posted behind input still in flight.
    pub fn defer(&mut self, mark: i64, from_agent: bool) -> bool {
        if mark == self.mark {
            self.pending = self.pending.saturating_sub(1);
            return false;
        }
        !from_agent && self.pending > 0
    }

    /// A fresh event joined the tail. Its return must be observed too.
    pub fn queued(&mut self) -> i64 {
        self.pending = self.pending.saturating_add(1);
        self.mark
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_hold::{KeyHold, Seen, Verdict};

    #[test]
    fn live_keys_can_pass_as_soon_as_the_last_repost_has_returned() {
        let mut replay = Replay::new(17, 2);
        assert!(!replay.defer(17, true));
        assert!(!replay.defer(16, true), "older replay");
        assert!(replay.defer(0, false));
        assert_eq!(replay.queued(), 17);
        assert!(!replay.defer(17, true));
        assert!(replay.defer(0, false), "the new tail is still in flight");
        assert!(!replay.defer(17, true));
        assert!(!replay.defer(0, false), "no more copying live input");
        assert!(!replay.defer(17, true));
        assert!(!replay.defer(0, false));
        assert!(!Replay::new(18, 0).defer(0, false));
    }

    #[test]
    fn a_front_or_launch_hold_takes_over_the_guards_hold_and_nothing_else() {
        assert_eq!(start(Current::Idle, false), Start::Begin);
        assert_eq!(start(Current::Idle, true), Start::Begin);
        assert_eq!(
            start(Current::Holding { yielding: true }, false),
            Start::TakeOver
        );
        assert_eq!(
            start(Current::Holding { yielding: false }, false),
            Start::Refuse
        );
        assert_eq!(
            start(Current::Holding { yielding: false }, true),
            Start::Refuse
        );
    }

    /// Two agents' menus open in two apps: a second guard hold would take
    /// over the first and end its guard with no input of the user's.
    #[test]
    fn a_guards_hold_never_takes_over_another_guards() {
        assert_eq!(
            start(Current::Holding { yielding: true }, true),
            Start::Refuse
        );
    }

    /// The user clicked during the guard's hold, which only asks its owner
    /// to end. A launch's hold that takes it over ends at once, rather than
    /// holding the click for up to 3 s; a front hold, owned, is asked.
    #[test]
    fn a_press_the_guard_held_ends_the_hold_that_takes_it_over() {
        assert_eq!(
            carried(Some(End::Pressed), false),
            Carried::EndNow(End::Pressed)
        );
        assert_eq!(
            carried(Some(End::Pressed), true),
            Carried::Ask(End::Pressed)
        );
        assert_eq!(carried(Some(End::Full), false), Carried::EndNow(End::Full));
        assert_eq!(carried(None, false), Carried::Nothing);
        assert_eq!(carried(None, true), Carried::Nothing);
    }

    /// A tap of Shift alone is the user's input: its release counts, its
    /// press doesn't, nor does a key up.
    #[test]
    fn a_modifier_tap_counts_as_the_users_input() {
        assert!(is_user_input(Kind::KeyDown));
        assert!(is_user_input(Kind::MouseDown));
        assert!(is_user_input(Kind::ModifiersUp));
        assert!(!is_user_input(Kind::Modifiers));
        assert!(!is_user_input(Kind::KeyUp));
        assert!(!is_user_input(Kind::MouseUp));
        assert!(!is_user_input(Kind::MouseDragged));
    }

    #[test]
    fn a_modifier_release_is_held_and_types_nothing() {
        let mut hold = KeyHold::new(200);
        assert!(hold.holds_nothing());
        let seen = |kind| Seen {
            front: 200,
            kind,
            code: 56,
            ours: false,
        };
        assert_eq!(hold.see(seen(Kind::Modifiers), 1).0, Verdict::Hold);
        assert_eq!(hold.see(seen(Kind::ModifiersUp), 2).0, Verdict::Hold);
        assert!(!hold.typed(), "a front hold's typed counts key downs only");
        assert!(!hold.holds_nothing());
    }

    /// The user swiped from Cursor's window W1 to its W2 on another Space
    /// while a guard held Cursor's input. Their key goes to W2, the focused
    /// window now: nothing names W1, so nothing raises it.
    #[test]
    fn a_guards_hold_sends_to_the_focused_window_without_moving_focus() {
        let release =
            |front, agent| yielding_destination(End::HandedBack, false, || agent, || front);
        assert_eq!(release(true, Some(false)), Destination::Send);
        // No focused window, or accessibility didn't say: the keys go
        // where the app takes them, as without the hold.
        assert_eq!(release(true, None), Destination::Send);
        assert_eq!(release(true, Some(true)), Destination::Discard);
        assert_eq!(release(false, None), Destination::Discard);
        assert_eq!(release(false, Some(false)), Destination::Discard);
    }

    #[test]
    fn a_timeout_drops_only_key_downs_without_waiting_for_an_app() {
        use crate::key_hold::sent_on_discard;
        let mut queried = false;
        let to = yielding_destination(
            End::TimedOut,
            true,
            || {
                queried = true;
                Some(false)
            },
            || true,
        );
        assert_eq!(to, Destination::Discard);
        assert!(!queried);
        assert!(!sent_on_discard(Kind::KeyDown));
        for kind in [
            Kind::KeyUp,
            Kind::Modifiers,
            Kind::ModifiersUp,
            Kind::MouseDown,
            Kind::MouseUp,
        ] {
            assert!(sent_on_discard(kind));
        }
    }

    #[test]
    fn a_front_change_during_the_focus_read_prevents_replay() {
        let front = std::cell::Cell::new(true);
        assert_eq!(
            yielding_destination(
                End::HandedBack,
                false,
                || {
                    front.set(false);
                    Some(false)
                },
                || front.get()
            ),
            Destination::Discard
        );
    }

    /// A launch hold for Safari's window takes over the guard's hold of
    /// Cursor's keys after a Space swipe: Cursor's keys don't go to
    /// Safari. A press carried over waits for the guard's close.
    /// From the `CodeRabbit` review of #472.
    #[test]
    fn a_takeover_keeps_only_the_same_apps_keys_and_waits_to_end() {
        assert!(adopts(200, 200));
        assert!(!adopts(200, 400));
        assert!(CARRIED_END_AFTER >= crate::menu_guard::CLOSE_WAIT);
    }

    /// The guard thread stalled past `BACKSTOP` with no menu listed, or
    /// the hold was abandoned: the user's typing goes on to their app,
    /// without a window lookup. With a menu listed, key downs drop.
    #[test]
    fn a_stalled_guard_without_a_menu_keeps_the_users_typing() {
        for why in [End::TimedOut, End::Abandoned] {
            let mut queried = false;
            let to = yielding_destination(
                why,
                false,
                || {
                    queried = true;
                    Some(true)
                },
                || true,
            );
            assert_eq!(to, Destination::Send);
            assert!(!queried);
            assert_eq!(
                yielding_destination(why, true, || None, || true),
                Destination::Discard
            );
            assert_eq!(
                yielding_destination(why, false, || None, || false),
                Destination::Discard
            );
        }
    }

    /// The guard closes the menus at its next look and waits up to
    /// `CLOSE_WAIT` for them to go, after its next listing at the latest:
    /// the backstop ends the hold only after that.
    #[test]
    fn the_backstop_waits_for_the_guard_to_close_the_menus() {
        use crate::menu_guard::{CLOSE_WAIT, LIST_EVERY, LOOK_EVERY};
        assert!(BACKSTOP > LOOK_EVERY + LIST_EVERY + CLOSE_WAIT);
        assert!(BACKSTOP <= Duration::from_millis(1500));
    }
}
