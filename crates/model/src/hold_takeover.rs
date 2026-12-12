//! Which key hold goes on when another asks to start (`key_hold`). Only one
//! hold runs at a time, as one tap holds the input. The guard of an
//! agent's open menu holds the user's input for as long as the menu is
//! open (`menu_guard`), and yields: a front hold or a launch's hold, which
//! last a few seconds and must run, takes it over, with what it held. A
//! yielding hold never takes over another yielding one, as that would end
//! a guard with no input of the user's: one guard's hold serves every
//! open menu.

use crate::key_hold::{End, Kind};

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
    /// The new hold ends at once, as it would had the press come during
    /// it, rather than holding the press up to its time limit.
    EndNow(End),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_hold::{KeyHold, Seen, Verdict};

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
}
