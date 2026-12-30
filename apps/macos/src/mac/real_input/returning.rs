use super::turn::{associate, lock_turn, warp};
use super::{UserStill, cursor_location};
use crate::mac::armed_hold;
use crate::mac::cg::{self, DisplayChangeState};
use agent_screen_model::model::Rect;
use agent_screen_model::pointer_turn::{
    Grant, PointerLayout, PointerReturn, PointerTurn, ReturnResult,
};
use std::time::{Duration, Instant};

type Point = (f64, f64);
pub(super) const RETRY_DELAY: Duration = Duration::from_millis(16);
/// Past the guard's 500 ms wait for a completion macOS never reports.
const SETTLE: Duration = Duration::from_millis(700);

/// Where a grant may put the user's pointer back: on their screens, or with
/// none connected, on the Agent Displays the Red Glow shows on, where the
/// pointer already was.
pub(super) fn user_displays() -> (DisplayChangeState, Vec<Rect>) {
    let change = cg::display_change_state();
    if change.reconfiguring {
        return (change, Vec::new());
    }
    let mut displays = cg::physical_displays();
    if displays.is_empty()
        && let Some(alone) = crate::mac::glow_place::agents_alone()
    {
        displays.extend(alone.displays);
    }
    (
        change,
        displays.into_iter().map(cg::display_bounds).collect(),
    )
}

fn execute(
    turn: &PointerTurn,
    attempt: PointerReturn,
    change: DisplayChangeState,
    users: &[Rect],
    current: Option<Point>,
    allowed: impl FnOnce() -> bool,
) -> ReturnResult {
    let stable = || !change.reconfiguring && cg::display_change_state() == change;
    let layout = PointerLayout {
        generation: change.generation,
        users: if stable() { users } else { &[] },
    };
    attempt.execute(
        turn,
        layout,
        current,
        |to| allowed() && stable() && warp(to),
        associate,
    )
}

/// One return of the user's pointer and front app, from its start.
pub(super) struct Return {
    still: UserStill,
    /// A touch may come before the return, and end the grant, but not after
    /// a wait for the displays: the user then uses the Mac again.
    touch_allowed: bool,
    /// `armed_hold::stop_chords` as the grant began. The chord can come
    /// before the return does.
    stop_chords: u64,
}

impl Return {
    /// Wait for a display change under way to finish, for up to `SETTLE`:
    /// one that ends a grant would otherwise leave no screen to return to.
    pub(super) fn begin(by_mode: bool, stop_chords: u64) -> Self {
        let still = UserStill::capture();
        let waited = settle(
            || cg::display_change_state().reconfiguring,
            || still.left_alone(true),
        );
        Self::after(still, by_mode, waited, stop_chords)
    }

    fn after(still: UserStill, by_mode: bool, waited: bool, stop_chords: u64) -> Self {
        Self {
            still,
            touch_allowed: by_mode && !waited,
            stop_chords,
        }
    }

    /// Whether the user took their Mac back since the return began, so
    /// nothing more of it may go ahead.
    pub(super) fn taken_back(&self) -> bool {
        !self.left_alone(self.touch_allowed)
    }

    fn left_alone(&self, touch_allowed: bool) -> bool {
        self.stop_chords == armed_hold::stop_chords() && self.still.left_alone(touch_allowed)
    }
}

/// Wait while `changing`, for up to `SETTLE` and while `go_on`. Whether it
/// waited at all.
pub(super) fn settle(changing: impl Fn() -> bool, go_on: impl Fn() -> bool) -> bool {
    let began = Instant::now();
    let mut waited = false;
    while changing() && go_on() && began.elapsed() < SETTLE {
        waited = true;
        std::thread::sleep(RETRY_DELAY);
    }
    waited
}

/// The caller retains Saved through both attempts. Leave TURN free during
/// the delay so the observer can revoke the grant.
pub(super) fn grant(id: Grant, by_mode: bool, back: &Return) -> bool {
    let run = |attempt, allow_touch: bool| {
        let (change, users) = user_displays();
        let turn = lock_turn();
        execute(&turn, attempt, change, &users, cursor_location(), || {
            back.left_alone(allow_touch)
        })
    };
    run(PointerReturn::grant(id, by_mode), back.touch_allowed)
        .finish(|retry| {
            std::thread::sleep(RETRY_DELAY);
            run(retry, false)
        })
        .is_some()
}

/// Both attempts share TURN. Retry only a failed warp after sampling the
/// live cursor again. Failed association never repeats a successful warp.
pub(in crate::mac) fn guard(
    turn: &PointerTurn,
    change: DisplayChangeState,
    users: &[Rect],
    at: Point,
    to: Point,
) -> Option<Point> {
    let run = |attempt, current| execute(turn, attempt, change, users, current, || true);
    run(PointerReturn::guard(to), Some(at)).finish(|retry| run(retry, cursor_location()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::real_input::ObserverToken;
    use agent_screen_model::autonomy::Mode;
    use std::cell::Cell;

    /// Whether a return goes ahead with `input` and `emergency` as counted
    /// now, from 10 and 2 as it began.
    fn goes_ahead(by_mode: bool, waited: bool, input: u64, emergency: u64) -> bool {
        let token = Some(ObserverToken::for_test(3));
        let still = UserStill {
            token,
            input_seq: 10,
            activity_seq: 20,
            emergency_seq: 2,
        };
        let back = Return::after(still, by_mode, waited, 0);
        back.still
            .left_alone_with(back.touch_allowed, || token, || input, || emergency)
    }

    #[test]
    fn a_wait_for_the_displays_gives_way_to_a_new_touch_or_an_emergency_unlock() {
        for by_mode in [true, false] {
            for waited in [true, false] {
                assert!(goes_ahead(by_mode, waited, 10, 2), "nothing new came");
                assert!(!goes_ahead(by_mode, waited, 10, 3), "an emergency unlock");
            }
        }
        assert!(
            goes_ahead(true, false, 11, 2),
            "the touch that ended the mode's grant goes on"
        );
        assert!(
            !goes_ahead(true, true, 11, 2),
            "the user moves their pointer after the wait"
        );
        assert!(!goes_ahead(false, false, 11, 2), "a touch after an Allow");
        assert!(!goes_ahead(false, true, 11, 2), "a touch after an Allow");
    }

    /// The grant's end reaches the main thread, and its return a worker,
    /// only after the lock went.
    #[test]
    fn the_stop_chord_ends_a_return_that_had_not_begun_and_a_timeout_does_not() {
        let _g = armed_hold::TEST_LOCK.lock();
        for by_mode in [true, false] {
            let at_start = armed_hold::stop_chords();
            let id = armed_hold::test_start_lock(Mode::Yolo);
            assert!(armed_hold::test_emergency_unlock(id));
            let back = Return::begin(true, at_start);
            assert!(!back.taken_back(), "nobody touched the Mac at the timeout");

            armed_hold::test_start_lock(Mode::Yolo);
            armed_hold::test_press_stop_chord();
            let back = Return::begin(by_mode, at_start);
            assert!(back.taken_back());
            assert!(!back.left_alone(true), "nor does a retry go");
            let next = Return::begin(true, armed_hold::stop_chords());
            assert!(!next.taken_back(), "the next grant returns as ever");
        }
    }

    #[test]
    fn a_return_waits_only_while_the_displays_change() {
        assert!(!settle(|| false, || true));
        assert!(!settle(|| true, || false));

        let left = Cell::new(3);
        assert!(settle(
            || {
                left.set(left.get() - 1);
                left.get() > 0
            },
            || true
        ));
        assert_eq!(left.get(), 0);

        let began = Instant::now();
        assert!(settle(|| true, || true));
        assert!(began.elapsed() >= SETTLE, "a change that never ends");
    }
}
