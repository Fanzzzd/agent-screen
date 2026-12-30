//! Where the button of a press that has to stop goes up.

use super::returning::settle;
use super::{Poster, cursor_location, touched};
use crate::mac::cg;
use agent_screen_model::real_drag::Held;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGEvent;

type Point = (f64, f64);

/// How often the screen is looked at again when a display changed under a
/// look.
const LOOKS: u32 = 3;

impl Poster<'_> {
    /// Where the button held at `held_at` goes up, which `find` says from
    /// the screen as it is now. The pointer goes there first, with `drag`,
    /// but only while the loan still holds the user's input under the Red
    /// Glow: after that the button goes up where the pointer is. None when
    /// it may go up nowhere, so its app alone gets the release.
    pub(super) fn release_place(
        &self,
        held_at: Point,
        drag: impl Fn(Point) -> Option<CFRetained<CGEvent>>,
        find: impl Fn(Held) -> Option<Point>,
    ) -> Option<Point> {
        place(
            held_at,
            || {
                settle(|| cg::display_change_state().reconfiguring, || true);
                let now = cg::display_change_state();
                (!now.reconfiguring).then_some(now.generation)
            },
            || self.gate.holds() && !touched(),
            cursor_location,
            find,
            |to| {
                drag(to).is_some_and(|event| {
                    super::post_in(&event, |send| self.gate.post_cancelled(send))
                })
            },
        )
    }
}

/// `steady` waits for a display change under way and gives the last one,
/// None while it goes on.
fn place(
    held_at: Point,
    steady: impl Fn() -> Option<u64>,
    may_move: impl Fn() -> bool,
    cursor: impl Fn() -> Option<Point>,
    find: impl Fn(Held) -> Option<Point>,
    drag: impl Fn(Point) -> bool,
) -> Option<Point> {
    for _ in 0..LOOKS {
        let change = steady()?;
        let may_move = may_move();
        let at = if may_move { held_at } else { cursor()? };
        let found = find(Held { at, may_move });
        if steady() != Some(change) {
            continue;
        }
        let to = found?;
        if to == at || drag(to) {
            return Some(to);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;
    use std::cell::{Cell, RefCell};

    const HELD: Point = (50.0, 20.0);
    const OFF_TARGET: Point = (10.0, 10.0);

    fn off_target(held: Held) -> Option<Point> {
        let to = if held.may_move { OFF_TARGET } else { held.at };
        Rect::new(0.0, 0.0, 100.0, 100.0).contains(to).then_some(to)
    }

    #[test]
    fn a_cancelled_drag_leaves_its_target_first() {
        let moves = RefCell::new(Vec::new());
        let drag = |to| {
            moves.borrow_mut().push(to);
            true
        };
        let no_cursor = || panic!("the pointer is the loan's");
        let at = place(HELD, || Some(1), || true, no_cursor, off_target, drag);
        assert_eq!(at, Some(OFF_TARGET));
        assert_eq!(*moves.borrow(), [OFF_TARGET]);
    }

    /// The glow left, a display changed or the user stopped the loan.
    #[test]
    fn a_pointer_the_loan_no_longer_holds_is_not_moved() {
        let now = (70.0, 30.0);
        let drag = |_| panic!("the pointer is the user's");
        let at = place(HELD, || Some(1), || false, || Some(now), off_target, drag);
        assert_eq!(at, Some(now), "not where the drag once was");
        let nowhere = place(HELD, || Some(1), || false, || Some(now), |_| None, drag);
        assert_eq!(nowhere, None, "over a Protected App or the drop target");
        let unread = place(HELD, || Some(1), || false, || None, off_target, drag);
        assert_eq!(unread, None);
    }

    #[test]
    fn a_move_refused_as_it_goes_out_leaves_the_pointer_in_place() {
        let holds = Cell::new(true);
        let drag = |_| {
            holds.set(false);
            false
        };
        let at = place(
            HELD,
            || Some(1),
            || holds.get(),
            || Some(HELD),
            off_target,
            drag,
        );
        assert_eq!(at, Some(HELD));
    }

    #[test]
    fn a_place_found_before_a_display_change_is_looked_for_again() {
        let change = Cell::new(1);
        let looks = Cell::new(0);
        let find = |_: Held| {
            looks.set(looks.get() + 1);
            if looks.get() == 1 {
                change.set(2);
                return Some(OFF_TARGET);
            }
            Some(HELD)
        };
        let drag = |_| panic!("found on the screens as they were");
        let steady = || Some(change.get());
        assert_eq!(
            place(HELD, steady, || false, || Some(HELD), find, drag),
            Some(HELD)
        );
        assert_eq!(looks.get(), 2);

        let never_still = |held| {
            change.set(change.get() + 1);
            off_target(held)
        };
        assert_eq!(
            place(HELD, steady, || false, || Some(HELD), never_still, drag),
            None
        );
        let changing = || None;
        let look = |_: Held| panic!("nothing is where it seems");
        assert_eq!(place(HELD, changing, || true, || None, look, drag), None);
    }
}
