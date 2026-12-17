use super::turn::{associate, lock_turn, warp};
use super::{cursor_location, observer_token, user_input_seq};
use crate::mac::cg::{self, DisplayChangeState};
use agent_screen_model::model::Rect;
use agent_screen_model::pointer_turn::{
    Grant, PointerLayout, PointerReturn, PointerTurn, ReturnResult,
};
use std::time::Duration;

type Point = (f64, f64);
pub(super) const RETRY_DELAY: Duration = Duration::from_millis(16);

pub(super) fn user_displays() -> (DisplayChangeState, Vec<Rect>) {
    let change = cg::display_change_state();
    let users = if change.reconfiguring {
        Vec::new()
    } else {
        cg::physical_displays()
            .into_iter()
            .map(cg::display_bounds)
            .collect()
    };
    (change, users)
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

pub(super) fn viewer(turn: &PointerTurn, attempt: PointerReturn) -> ReturnResult {
    let (change, users) = user_displays();
    execute(turn, attempt, change, &users, cursor_location(), || true)
}

/// The caller retains Saved through both attempts. Leave TURN free during
/// the delay so the observer can revoke the grant.
pub(super) fn grant(id: Grant, by_mode: bool) -> bool {
    let seq = user_input_seq();
    let token = observer_token();
    let run = |attempt, allow_touch: bool| {
        let (change, users) = user_displays();
        let turn = lock_turn();
        execute(&turn, attempt, change, &users, cursor_location(), || {
            allow_touch || (token.is_some() && token == observer_token() && seq == user_input_seq())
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
