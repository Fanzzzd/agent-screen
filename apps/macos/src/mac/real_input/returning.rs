use super::turn::{associate, lock_turn, warp};
use super::{UserStill, cursor_location};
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

/// Wait for a display change under way to finish, for up to `SETTLE`: one
/// that ends a grant would otherwise leave no screen to return to.
fn settle() {
    let until = Instant::now() + SETTLE;
    while cg::display_change_state().reconfiguring && Instant::now() < until {
        std::thread::sleep(RETRY_DELAY);
    }
}

/// The caller retains Saved through both attempts. Leave TURN free during
/// the delay so the observer can revoke the grant.
pub(super) fn grant(id: Grant, by_mode: bool) -> bool {
    let still = UserStill::capture();
    settle();
    let run = |attempt, allow_touch: bool| {
        let (change, users) = user_displays();
        let turn = lock_turn();
        execute(&turn, attempt, change, &users, cursor_location(), || {
            allow_touch || still.untouched()
        })
    };
    run(PointerReturn::grant(id, by_mode), by_mode)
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
