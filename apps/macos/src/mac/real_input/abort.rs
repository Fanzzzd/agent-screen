//! Where the button of a press that has to stop goes up.

use super::returning::settle;
use super::{Poster, Release, cursor_location, touched};
use crate::mac::cg;
use agent_screen_model::real_drag::Held;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGEvent;

type Point = (f64, f64);

/// How often the screen is looked at again when a display changed or the
/// pointer moved under a look.
const LOOKS: u32 = 8;

/// What a look at the screen rests on: the last display change, and whether
/// the loan still holds the user's input under the Red Glow.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Footing {
    change: u64,
    may_move: bool,
}

impl Poster<'_> {
    /// Let the button of `release` up where `find` says from the screen as
    /// it is now, and `safe` still does. The pointer goes there first, with
    /// `drag`, but only while the loan holds it: after that the button goes
    /// up where the pointer is. False when it may go up nowhere, so its app
    /// alone gets the release.
    pub(super) fn back_out(
        &self,
        release: &mut Release,
        drag: impl Fn(Point) -> Option<CFRetained<CGEvent>>,
        find: impl Fn(Held) -> Option<Point>,
        safe: impl Fn(Point) -> bool,
    ) -> bool {
        let up = place(
            release.at,
            || {
                settle(|| cg::display_change_state().reconfiguring, || true);
                let now = cg::display_change_state();
                (!now.reconfiguring).then(|| Footing {
                    change: now.generation,
                    may_move: self.gate.holds() && !touched(),
                })
            },
            cursor_location,
            find,
            safe,
            |to| {
                drag(to).is_some_and(|event| {
                    super::post_in(&event, |send| self.gate.post_cancelled(send))
                })
            },
            |held, stands| {
                release.post(held.at, |send| {
                    if !stands() {
                        return false;
                    }
                    if held.may_move {
                        return self.gate.post_cancelled(send);
                    }
                    send();
                    true
                })
            },
        );
        release.pressed &= up.is_none();
        up.is_some()
    }
}

/// Where the button went up. `footing` waits for a display change under way,
/// None while it goes on. `up` asks its last argument right before the
/// release goes out, after everything that may block.
fn place(
    mut held_at: Point,
    footing: impl Fn() -> Option<Footing>,
    cursor: impl Fn() -> Option<Point>,
    find: impl Fn(Held) -> Option<Point>,
    safe: impl Fn(Point) -> bool,
    drag: impl Fn(Point) -> bool,
    up: impl Fn(Held, &dyn Fn() -> bool) -> bool,
) -> Option<Point> {
    for _ in 0..LOOKS {
        let on = footing()?;
        let may_move = on.may_move;
        let at = if may_move { held_at } else { cursor()? };
        let found = find(Held { at, may_move });
        if footing() != Some(on) {
            continue;
        }
        let to = found.filter(|&to| safe(to))?;
        if to != at {
            if !drag(to) {
                continue;
            }
            held_at = to;
            // A window can move there meanwhile.
            if !safe(to) {
                return None;
            }
        }
        let stands = || footing() == Some(on) && (may_move || cursor() == Some(to));
        if up(Held { at: to, may_move }, &stands) {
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
    const ELSEWHERE: Point = (70.0, 30.0);

    fn off_target(held: Held) -> Option<Point> {
        let to = if held.may_move { OFF_TARGET } else { held.at };
        Rect::new(0.0, 0.0, 100.0, 100.0).contains(to).then_some(to)
    }

    /// A Mac with the button down at `HELD`.
    struct Mac {
        change: Cell<Option<u64>>,
        holds: Cell<bool>,
        pointer: Cell<Option<Point>>,
        moves: RefCell<Vec<Point>>,
        ups: RefCell<Vec<Point>>,
    }

    impl Mac {
        fn new(holds: bool) -> Self {
            Self {
                change: Cell::new(Some(1)),
                holds: Cell::new(holds),
                pointer: Cell::new(Some(HELD)),
                moves: RefCell::default(),
                ups: RefCell::default(),
            }
        }

        fn drag(&self, to: Point) -> bool {
            if self.holds.get() {
                self.moves.borrow_mut().push(to);
                self.pointer.set(Some(to));
            }
            self.holds.get()
        }

        /// `meanwhile` happens while the release waits to go out.
        fn back_out(
            &self,
            find: impl Fn(Held) -> Option<Point>,
            safe: impl Fn(Point) -> bool,
            meanwhile: impl Fn(),
        ) -> Option<Point> {
            place(
                HELD,
                || {
                    let may_move = self.holds.get();
                    self.change.get().map(|change| Footing { change, may_move })
                },
                || self.pointer.get(),
                find,
                safe,
                |to| self.drag(to),
                |held, stands| {
                    meanwhile();
                    let up = stands();
                    if up {
                        self.ups.borrow_mut().push(held.at);
                    }
                    up
                },
            )
        }

        fn went(&self) -> (Vec<Point>, Vec<Point>) {
            (self.moves.take(), self.ups.take())
        }
    }

    #[test]
    fn a_cancelled_drag_leaves_its_target_first() {
        let mac = Mac::new(true);
        let at = mac.back_out(off_target, |_| true, || ());
        assert_eq!(at, Some(OFF_TARGET));
        assert_eq!(mac.went(), (vec![OFF_TARGET], vec![OFF_TARGET]));
    }

    /// The glow left, a display changed or the user stopped the loan.
    #[test]
    fn a_pointer_the_loan_no_longer_holds_is_not_moved() {
        let mac = Mac::new(false);
        mac.pointer.set(Some(ELSEWHERE));
        let at = mac.back_out(off_target, |_| true, || ());
        assert_eq!(at, Some(ELSEWHERE), "not where the drag once was");
        assert_eq!(mac.went(), (vec![], vec![ELSEWHERE]));

        let nowhere = mac.back_out(|_| None, |_| true, || ());
        assert_eq!(nowhere, None, "over a Protected App or the drop target");
        mac.pointer.set(None);
        assert_eq!(mac.back_out(off_target, |_| true, || ()), None);
        assert_eq!(mac.went(), (vec![], vec![]));
    }

    #[test]
    fn missing_or_stale_points_skip_both_drag_and_global_release() {
        for (found, safe) in [(None, true), (Some(OFF_TARGET), false)] {
            let mac = Mac::new(true);
            assert_eq!(mac.back_out(|_| found, |_| safe, || ()), None);
            assert_eq!(mac.went(), (vec![], vec![]));
        }
    }

    #[test]
    fn a_point_must_stay_safe_through_the_abort_move() {
        let mac = Mac::new(true);
        let until_the_move = |_| mac.moves.borrow().is_empty();
        assert_eq!(mac.back_out(off_target, until_the_move, || ()), None);
        assert_eq!(mac.went(), (vec![OFF_TARGET], vec![]));
    }

    #[test]
    fn a_failed_move_cannot_release_at_the_unreached_point() {
        let mac = Mac::new(true);
        let lock_goes = |_| {
            mac.holds.set(false);
            true
        };
        let at = mac.back_out(off_target, lock_goes, || ());
        assert_eq!(at, Some(HELD), "where the pointer still is");
        assert_eq!(mac.went(), (vec![], vec![HELD]));
    }

    /// The user moves or stops the loan, or a display changes, between the
    /// look and the release.
    #[test]
    fn a_release_waits_for_a_look_that_still_stands() {
        let mac = Mac::new(false);
        let moves = || mac.pointer.set(Some(ELSEWHERE));
        let at = mac.back_out(off_target, |_| true, moves);
        assert_eq!(at, Some(ELSEWHERE), "not where the user left");
        assert_eq!(mac.went(), (vec![], vec![ELSEWHERE]));

        let mac = Mac::new(false);
        let moves = || mac.pointer.set(Some(ELSEWHERE));
        let only_held = |held: Held| Some(held.at).filter(|&at| at == HELD);
        assert_eq!(mac.back_out(only_held, |_| true, moves), None);
        assert_eq!(mac.went(), (vec![], vec![]), "its app alone gets it");

        let mac = Mac::new(true);
        let stops = || {
            mac.holds.set(false);
            mac.pointer.set(Some(ELSEWHERE));
        };
        let at = mac.back_out(off_target, |_| true, stops);
        assert_eq!(at, Some(ELSEWHERE));
        assert_eq!(mac.went(), (vec![OFF_TARGET], vec![ELSEWHERE]));
    }

    #[test]
    fn a_place_found_before_a_display_change_is_looked_for_again() {
        let mac = Mac::new(false);
        let next = || mac.change.set(mac.change.get().map(|n| n + 1));
        let looks = Cell::new(0);
        let find = |held: Held| {
            looks.set(looks.get() + 1);
            if looks.get() == 1 {
                next();
            }
            Some(held.at)
        };
        assert_eq!(mac.back_out(find, |_| true, || ()), Some(HELD));
        assert_eq!((looks.get(), mac.went().1), (2, vec![HELD]));

        assert_eq!(mac.back_out(off_target, |_| true, next), None);
        mac.change.set(None);
        let look = |_: Held| panic!("nothing is where it seems");
        assert_eq!(mac.back_out(look, |_| true, || ()), None);
        assert_eq!(mac.went().1, []);
    }
}
