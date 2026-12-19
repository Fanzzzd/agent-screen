use super::turn::lock_turn;
use crate::mac::{
    clock::{Stamp, now},
    cursor_guard::with_pointer_layout,
    viewer_input::portal::preempt_and_lock_turn,
};
use agent_screen_model::pointer_turn::{Pause, PointerInput};
type Point = (f64, f64);

pub(crate) fn session_pause(reason: Pause, paused: bool) {
    let (mut turn, _) = preempt_and_lock_turn(lock_turn, false);
    turn.pause(reason, paused);
}

pub(super) fn for_loan() -> (super::turn::TurnGuard, Option<Point>) {
    preempt_and_lock_turn(lock_turn, true)
}

pub(crate) fn remap_after_exit(input: PointerInput, timestamp: Stamp, at: Point) -> Option<Point> {
    let mut turn = lock_turn();
    if !turn.has_returned() {
        return None;
    }
    let to = with_pointer_layout(|layout| turn.pointer_input(input, timestamp, at, layout))?;
    // Quartz applies the next physical delta to the warp origin, even
    // after delivering a queued move at its rewritten event location.
    if let Some(from) =
        with_pointer_layout(|layout| turn.queued_portal_origin(input, at, now(), layout))
        && let Some(live) = super::cursor_location()
        && (live.0 - from.0).abs() < 1.
        && (live.1 - from.1).abs() < 1.
    {
        super::warp_cursor_raw(to);
    }
    Some(to)
}
