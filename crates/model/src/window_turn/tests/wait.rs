use super::*;

/// The queue timeout of display 8's call, in ms since start.
const DEADLINE: u64 = 1_000;

/// Display 8 waits in line for display 7's window, call in flight.
fn waiting() -> Displays<()> {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d
}

#[test]
fn in_line_past_the_timeout_is_pending() {
    let d = waiting();
    assert_eq!(
        d.turns.wait_verdict(123, 8, DEADLINE - 1, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, DEADLINE, DEADLINE),
        Wait::Pending
    );
}

#[test]
fn a_move_to_another_display_past_the_timeout_is_pending() {
    let mut d = waiting();
    d.turn_transfer(7, 9, wecom(), "WeCom", 900).unwrap();
    assert_eq!(d.turns.wait_verdict(123, 8, 900, DEADLINE), Wait::Keep);
    assert_eq!(
        d.turns.wait_verdict(123, 8, DEADLINE, DEADLINE),
        Wait::Pending
    );
}

#[test]
fn a_move_to_the_caller_outlasts_the_timeout_until_the_grace_runs_out() {
    let mut d = waiting();
    d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    assert_eq!(d.turns.wait_verdict(123, 8, DEADLINE, DEADLINE), Wait::Keep);
    // A normal delivery confirms about 1.5 s after it starts.
    assert_eq!(d.turns.wait_verdict(123, 8, 2_500, DEADLINE), Wait::Keep);
    let cap = DEADLINE + DELIVERY_GRACE_MS;
    assert_eq!(d.turns.wait_verdict(123, 8, cap - 1, DEADLINE), Wait::Keep);
    assert_eq!(d.turns.wait_verdict(123, 8, cap, DEADLINE), Wait::Stuck);
}

#[test]
fn arrival_after_the_timeout_is_arrived() {
    let mut d = waiting();
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token;
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 2_500, tok, None));
    assert_eq!(d.turns.wait_verdict(123, 8, 2_500, DEADLINE), Wait::Arrived);
    let cap = DEADLINE + DELIVERY_GRACE_MS;
    assert_eq!(d.turns.wait_verdict(123, 8, cap, DEADLINE), Wait::Arrived);
}

#[test]
fn a_rolled_back_move_past_the_timeout_is_pending() {
    let mut d = waiting();
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token.unwrap();
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert_eq!(d.turns.wait_verdict(123, 8, 900, DEADLINE), Wait::Keep);
    assert_eq!(d.turns.wait_verdict(123, 8, 2_000, DEADLINE), Wait::Pending);
}

#[test]
fn no_lookup_starts_while_the_window_moves() {
    let mut d = waiting();
    assert!(d.turns.look_start(123).is_some());
    d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    assert_eq!(d.turns.look_start(123), None);
}

#[test]
fn a_window_unseen_while_still_is_forgotten() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    assert!(d.turns.forget_unseen(123, look));
    assert!(d.turns.slot(123).is_none());
}

#[test]
fn a_move_that_starts_during_a_lookup_keeps_its_slot_and_rollback() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    // The mover starts while the lookup runs; the window is off screen.
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token.unwrap();
    assert!(!d.turns.forget_unseen(123, look));
    // The mover's placement failed: its rollback still owns the move.
    assert!(d.turns.is_moving_token(123, tok));
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert!(d.get(7).unwrap().holds(wecom()));
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
}

#[test]
fn a_move_that_ends_during_a_lookup_keeps_the_slot() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token;
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 1_000, tok, None));
    assert!(!d.turns.forget_unseen(123, look));
    assert_eq!(d.turns.wait_verdict(123, 8, 1_000, DEADLINE), Wait::Arrived);
}

#[test]
fn a_replaced_slot_ignores_a_stale_lookup() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    d.turns.forget(123);
    d.turn_join(123, 7, 30, "WeCom", 8, 500);
    assert!(!d.turns.forget_unseen(123, look));
    assert!(d.turns.slot(123).is_some());
}

#[test]
fn a_failed_return_from_a_short_visit_answers_the_waiting_holder() {
    let mut d = sessions();
    // Display 7 used its window 1 s ago, so only a short visit jumps in.
    d.turns.touch(7, 123, 10_000);
    // Display 9 takes display 7's window for a short visit.
    d.turn_join_with_intent(
        123,
        7,
        30,
        "WeCom",
        9,
        Intent::from_raw(Some("1 click"), Some(10)),
        11_000,
    );
    assert_eq!(d.turn_next(123, 11_000), Next::To(9, Why::ShortVisit));
    let visit = d.turn_transfer(7, 9, wecom(), "WeCom", 11_000).unwrap();
    let tok = visit.move_token;
    assert!(d.turn_moved_if(123, 9, Why::ShortVisit, None, 11_100, tok, None));
    d.finish_transfer(&visit);
    // Display 7 asks for it back with a call in flight; display 9 is done.
    let call = d.turn_join(123, 9, 30, "WeCom", 7, 11_200);
    d.turns.set_turn(9, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 11_300), Next::Back(7, Why::Done));
    assert_eq!(d.turns.waiting_call(123, 7), Some(call));
    // The return starts before display 7's timeout and runs past it.
    let moved = d.turn_transfer(9, 7, wecom(), "WeCom", 11_900).unwrap();
    let tok = moved.move_token.unwrap();
    let deadline = 12_000;
    assert_eq!(d.turns.wait_verdict(123, 7, 12_500, deadline), Wait::Keep);
    // The placement fails and rolls back: the call's own token still
    // names it, so the mover can answer it with the failure.
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert_eq!(d.turns.waiting_call(123, 7), Some(call));
    assert!(d.turns.leave_call_token(123, 7, call, 12_600));
    assert_eq!(d.turns.waiting_call(123, 7), None);
    assert_eq!(
        d.turns.wait_verdict(123, 7, 12_600, deadline),
        Wait::Pending
    );
}
