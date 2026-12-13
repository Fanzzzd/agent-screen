use super::*;

/// The queue timeout of display 8's call, in ms since start.
const DEADLINE: u64 = 1_000;

/// The call token of display 8's call in [`waiting`].
const CALL: u64 = 1;

/// Display 8 waits in line for display 7's window, call in flight.
fn waiting() -> Displays<()> {
    let mut d = sessions();
    let call = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.set_call_until(123, 8, call, DEADLINE);
    d
}

#[test]
fn in_line_past_the_timeout_is_pending() {
    let d = waiting();
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, DEADLINE - 1, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, DEADLINE, DEADLINE),
        Wait::Pending
    );
}

#[test]
fn a_move_to_another_display_past_the_timeout_is_pending() {
    let mut d = waiting();
    d.turn_transfer(7, 9, wecom(), "WeCom", 900).unwrap();
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 900, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, DEADLINE, DEADLINE),
        Wait::Pending
    );
}

#[test]
fn a_move_to_the_caller_outlasts_the_timeout_until_the_grace_runs_out() {
    let mut d = waiting();
    d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, DEADLINE, DEADLINE),
        Wait::Keep
    );
    // A normal delivery confirms about 1.5 s after it starts.
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 2_500, DEADLINE),
        Wait::Keep
    );
    let cap = DEADLINE + DELIVERY_GRACE_MS;
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, cap - 1, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, cap, DEADLINE),
        Wait::Stuck
    );
}

#[test]
fn arrival_after_the_timeout_is_arrived() {
    let mut d = waiting();
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token;
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 2_500, tok, None));
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 2_500, DEADLINE),
        Wait::Arrived
    );
    let cap = DEADLINE + DELIVERY_GRACE_MS;
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, cap, DEADLINE),
        Wait::Arrived
    );
}

#[test]
fn a_rolled_back_move_past_the_timeout_is_pending() {
    let mut d = waiting();
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    let tok = moved.move_token.unwrap();
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 900, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 2_000, DEADLINE),
        Wait::Pending
    );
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
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, 1_000, DEADLINE),
        Wait::Arrived
    );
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
    assert_eq!(d.turns.waiting_call(123, 7, 11_300), Some(call));
    // The return starts before display 7's timeout and runs past it.
    let moved = d.turn_transfer(9, 7, wecom(), "WeCom", 11_900).unwrap();
    let tok = moved.move_token.unwrap();
    let deadline = 12_000;
    assert_eq!(
        d.turns.wait_verdict(123, 7, call, 12_500, deadline),
        Wait::Keep
    );
    // The placement fails and rolls back: the call's own token still
    // names it, so the mover can answer it with the failure.
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert_eq!(d.turns.waiting_call(123, 7, 11_300), Some(call));
    assert!(d.turns.leave_call_token(123, 7, call, 12_600));
    assert_eq!(d.turns.waiting_call(123, 7, 11_300), None);
    assert_eq!(
        d.turns.wait_verdict(123, 7, call, 12_600, deadline),
        Wait::Pending
    );
}

#[test]
fn no_move_starts_to_a_call_past_its_timeout() {
    let mut d = sessions();
    let call = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.set_call_until(123, 8, call, DEADLINE);
    // Display 8's call is busy looking the window up across its timeout,
    // and display 7 frees the window meanwhile.
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    assert_eq!(d.turn_next(123, DEADLINE - 1), Next::To(8, Why::Free));
    assert_eq!(d.turn_next(123, DEADLINE), Next::Stay);
    assert!(
        d.turn_still_due(123, 7, Some(Next::To(8, Why::Free)), DEADLINE)
            .is_err()
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, DEADLINE, DEADLINE),
        Wait::Pending
    );
    // A new call by display 8 waits in line again.
    d.turn_join(123, 7, 30, "WeCom", 8, 5_000);
    assert_eq!(d.turn_next(123, 5_000), Next::To(8, Why::Free));
}

#[test]
fn another_window_moving_during_a_lookup_leaves_it_valid() {
    let mut d = waiting();
    let other = WindowTarget {
        pid: 31,
        window_id: 456,
    };
    d.get_mut(7).unwrap().claim(other, Origin::Launched, None);
    let look = d.turns.look_start(123).unwrap();
    let moved = d.turn_transfer(7, 9, other, "Notes", 900).unwrap();
    assert!(d.turn_moved_if(456, 9, Why::Done, None, 1_000, moved.move_token, None));
    assert!(d.turns.forget_unseen(123, look));
    assert!(d.turns.slot(123).is_none());
}

#[test]
fn an_automatic_return_to_an_expired_call_earns_no_grace() {
    let mut d = sessions();
    d.turns.touch(7, 123, 10_000);
    d.turn_join_with_intent(
        123,
        7,
        30,
        "WeCom",
        9,
        Intent::from_raw(Some("1 click"), Some(10)),
        11_000,
    );
    let visit = d.turn_transfer(7, 9, wecom(), "WeCom", 11_000).unwrap();
    assert!(d.turn_moved_if(
        123,
        9,
        Why::ShortVisit,
        None,
        11_100,
        visit.move_token,
        None
    ));
    d.finish_transfer(&visit);
    // Display 7 asks for it back with a 12 s deadline, then looks it up
    // past that deadline while display 9 finishes.
    let call = d.turn_join(123, 9, 30, "WeCom", 7, 11_200);
    d.turns.set_call_until(123, 7, call, 12_000);
    d.turns.set_turn(9, 123, 30, "WeCom", Turn::Done);
    // The return still happens on its own.
    assert_eq!(d.turn_next(123, 12_500), Next::Back(7, Why::Done));
    assert_eq!(d.turns.waiting_call(123, 7, 12_500), None);
    d.turn_transfer(9, 7, wecom(), "WeCom", 12_500).unwrap();
    assert_eq!(
        d.turns.wait_verdict(123, 7, call, 12_600, 12_000),
        Wait::Pending
    );
}

#[test]
fn a_rollback_before_the_call_returns_leaves_the_place_dated_by_the_return() {
    let mut d = sessions();
    let call = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    // The rollback takes the call out of the line at 5 s; the call, busy
    // with a lookup, returns at 9 s.
    assert!(d.turns.leave_call_token(123, 8, call, 5_000));
    assert!(d.turns.call_returned(123, 8, call, 9_000));
    let place = &d.turns.slot(123).unwrap().waiters[0];
    assert_eq!(place.last_call_ms, 9_000);
    assert!(!place.expired(9_000 + PLACE_MS));
}

#[test]
fn a_rollback_after_the_call_returns_keeps_the_return_time() {
    let mut d = sessions();
    let call = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(d.turns.call_returned(123, 8, call, 11_000));
    assert!(d.turns.leave_call_token(123, 8, call, 30_000));
    let place = &d.turns.slot(123).unwrap().waiters[0];
    assert_eq!(place.last_call_ms, 11_000);
    assert!(place.expired(11_000 + PLACE_MS + 1));
}

#[test]
fn a_rolled_back_call_keeps_its_place_until_it_returns() {
    let mut d = sessions();
    let call = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(d.turns.leave_call_token(123, 8, call, 1_000));
    assert_eq!(d.turns.waiting_call(123, 8, 1_000), None);
    // The call stays busy past PLACE_MS: its place is not pruned.
    d.turns.prune(1_000 + PLACE_MS + 1);
    assert_eq!(d.turns.waiter_token(123, 8), Some(call));
    // Its return starts the 120 s.
    assert!(d.turns.call_returned(123, 8, call, 200_000));
    d.turns.prune(200_000 + PLACE_MS);
    assert_eq!(d.turns.waiter_token(123, 8), Some(call));
}

#[test]
fn an_older_call_of_the_same_display_gets_neither_grace_nor_the_window() {
    let mut d = sessions();
    let old = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let new = d.turn_join(123, 7, 30, "WeCom", 8, 500);
    assert_ne!(old, new);
    let moved = d.turn_transfer(7, 8, wecom(), "WeCom", 900).unwrap();
    assert_eq!(d.turns.slot(123).unwrap().moving_call(), Some(new));
    assert_eq!(
        d.turns.wait_verdict(123, 8, old, DEADLINE, DEADLINE),
        Wait::Replaced
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, new, DEADLINE, DEADLINE),
        Wait::Keep
    );
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 2_500, moved.move_token, None));
    assert_eq!(
        d.turns.wait_verdict(123, 8, old, 2_500, DEADLINE),
        Wait::Replaced
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, new, 2_500, DEADLINE),
        Wait::Arrived
    );
}

#[test]
fn a_move_started_just_before_the_timeout_keeps_its_call_through_the_grace() {
    let mut d = waiting();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    assert_eq!(d.turn_next(123, DEADLINE - 1), Next::To(8, Why::Free));
    d.turn_transfer(7, 8, wecom(), "WeCom", DEADLINE - 1)
        .unwrap();
    assert_eq!(d.turns.slot(123).unwrap().moving_call(), Some(CALL));
    let cap = DEADLINE + DELIVERY_GRACE_MS;
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, cap - 1, DEADLINE),
        Wait::Keep
    );
    assert_eq!(
        d.turns.wait_verdict(123, 8, CALL, cap, DEADLINE),
        Wait::Stuck
    );
}

#[test]
fn a_call_past_its_timeout_does_not_hold_a_dismissed_display() {
    let mut d = waiting();
    // Display 7 ends; display 8's call has timed out but not yet left.
    d.end(7, EndReason::Finished);
    assert!(d.turn_waits_on(7, DEADLINE - 1));
    assert!(!d.turn_waits_on(7, DEADLINE));
    assert!(d.turn_leaving(7, DEADLINE).is_empty());
}
