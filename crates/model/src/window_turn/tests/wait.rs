use super::*;
use crate::window_turn::wait::{Seen, Wake, left_secs, wait_secs, wake};

/// A call still in line, with time left.
fn in_line() -> Seen {
    Seen {
        live: true,
        known: true,
        ..Seen::default()
    }
}

#[test]
fn a_failure_recorded_for_the_call_beats_its_timeout() {
    // #503: a move fails and rolls back while the call's last lookup runs,
    // and the timeout passed meanwhile. The call answers the error.
    let seen = Seen {
        failed: true,
        due: true,
        ..in_line()
    };
    assert_eq!(wake(seen), Wake::Failed);
}

#[test]
fn the_timeout_beats_a_protected_app() {
    // #509: protection turned on and the deadline passed before the call
    // woke. It answers window_pending; no card opens a new wait.
    let seen = Seen {
        protected: true,
        due: true,
        ..in_line()
    };
    assert_eq!(wake(seen), Wake::Pending);
    let seen = Seen {
        protected: true,
        ..in_line()
    };
    assert_eq!(wake(seen), Wake::Protected);
}

#[test]
fn the_commit_time_decides_whether_a_landing_met_the_deadline() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 100).unwrap();
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 2100, moved.move_token, None));
    d.finish_transfer(&moved);
    let check = |deadline| {
        wake(Seen {
            due: true,
            arrived: d.turn_landed_by(123, 8, deadline),
            ..in_line()
        })
    };
    assert_eq!(check(2000), Wake::Pending);
    assert_eq!(check(2100), Wake::Arrived);
    assert_eq!(check(2200), Wake::Arrived);
}

#[test]
fn a_window_that_landed_is_a_success_even_at_the_timeout() {
    let seen = Seen {
        arrived: true,
        due: true,
        protected: true,
        ..in_line()
    };
    assert_eq!(wake(seen), Wake::Arrived);
    let ended = Seen {
        live: false,
        ..seen
    };
    assert_eq!(wake(ended), Wake::Ended);
}

#[test]
fn a_move_to_the_call_holds_off_replacement_and_protection() {
    let moving = Seen {
        moving_to_us: true,
        superseded: true,
        protected: true,
        ..in_line()
    };
    assert_eq!(wake(moving), Wake::Wait);
    assert_eq!(
        wake(Seen {
            due: true,
            ..moving
        }),
        Wake::Pending
    );
    assert_eq!(
        wake(Seen {
            moving_to_us: false,
            ..moving
        }),
        Wake::Replaced
    );
}

#[test]
fn a_window_with_no_turn_left_is_not_a_timeout() {
    let gone = Seen {
        known: false,
        due: true,
        ..in_line()
    };
    assert_eq!(wake(gone), Wake::Unknown);
    assert_eq!(wake(in_line()), Wake::Wait);
}

#[test]
fn past_the_timeout_an_ended_or_replaced_request_says_so() {
    // #509: the Protected App fallback found the time gone after its
    // holder lookup. A display that ended or asked for another window in
    // that lookup answers that; otherwise the call times out.
    let expired = Seen {
        due: true,
        ..in_line()
    };
    assert_eq!(wake(expired), Wake::Pending);
    assert_eq!(
        wake(Seen {
            live: false,
            superseded: true,
            ..expired
        }),
        Wake::Ended
    );
    assert_eq!(
        wake(Seen {
            superseded: true,
            ..expired
        }),
        Wake::Replaced
    );
}

#[test]
fn the_protected_app_card_waits_only_the_time_left() {
    assert!((wait_secs(None) - 120.0).abs() < 1e-9);
    assert!((wait_secs(Some(900.0)) - 600.0).abs() < 1e-9);
    assert_eq!(left_secs(Some(30.0), 12.5), Some(17.5));
    assert_eq!(left_secs(None, 20.0), Some(100.0));
    assert_eq!(left_secs(Some(30.0), 30.0), None);
    assert_eq!(left_secs(Some(30.0), 31.0), None);
    assert_eq!(left_secs(Some(0.0), 0.0), None);
}

/// Display 7 lends `WeCom` to display 8 for a short visit, then asks for it
/// back with `place_window`: after a short visit the window goes back to 7,
/// not to the first waiter (`Next::Back`).
fn lent_and_asked_back() -> (Displays<()>, u64) {
    let mut d = sessions();
    // Display 7 uses WeCom: only a short visit steps in between its steps.
    d.turns.touch(7, 123, 0);
    let short = Intent::from_raw(None, Some(10));
    d.turn_join_with_intent(123, 7, 30, "WeCom", 8, short, 0);
    assert_eq!(d.turn_next(123, 0), Next::To(8, Why::ShortVisit));
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 0).unwrap();
    assert!(d.turn_moved_if(123, 8, Why::ShortVisit, None, 10, moved.move_token, None));
    d.finish_transfer(&moved);
    let tok = d.turn_join(123, 8, 30, "WeCom", 7, 20);
    d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 20), Next::Back(7, Why::Done));
    (d, tok)
}

#[test]
fn a_failed_return_is_for_the_original_holders_waiting_call() {
    // #503: the move back to display 7 fails and rolls back. The mover
    // publishes the failure under display 7's call token, which the
    // rollback leaves in line, so that call answers the error.
    let (mut d, tok) = lent_and_asked_back();
    assert_eq!(d.turns.waiter_token(123, 7), Some(tok));
    let back = transfer(&mut d, 8, 7, wecom(), "WeCom", 30).unwrap();
    let move_tok = back.move_token.unwrap();
    d.undo_transfer(back);
    d.turns.stop_moving(123, move_tok);
    assert!(d.turns.leave_call_token(123, 7, tok, 40));
    assert_eq!(d.turns.waiter_token(123, 7), Some(tok));
    assert_eq!(d.turns.slot(123).unwrap().holder, 8, "it stays with 8");
    // A newer call from display 7 has a token of its own.
    let newer = d.turn_join(123, 8, 30, "WeCom", 7, 45);
    assert_ne!(newer, tok);
    assert_eq!(d.turns.waiter_token(123, 7), Some(newer));
}

#[test]
fn a_window_whose_turn_was_pruned_is_no_timeout() {
    // #513: WeCom lands on display 8, both sessions read the news, and the
    // turn slot is pruned before display 8's call looks again. The call
    // says the window has no turn any more, not the in-line timeout text.
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 10).unwrap();
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 20, moved.move_token, None));
    d.finish_transfer(&moved);
    d.turn_entries(7, None, 30);
    d.turn_entries(8, None, 30);
    d.turns.prune(40);
    assert!(d.turns.slot(123).is_none(), "nothing left to say");
    assert!(!d.turn_landed(123, 8));
    let seen = Seen {
        known: false,
        due: true,
        ..in_line()
    };
    assert_eq!(wake(seen), Wake::Unknown);
}

#[test]
fn a_take_back_during_a_move_is_no_arrival() {
    // A move to display 8 puts WeCom's record there before the window
    // lands. A Take Back drops the turn mid-move: display 8's call has not
    // got the window, whatever its record says.
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let _moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 10).unwrap();
    assert!(d.get(8).unwrap().records.contains_key(&123));
    assert!(!d.turn_landed(123, 8), "still moving");
    d.turns.forget(123);
    assert!(!d.turn_landed(123, 8));
    assert!(!d.turn_landed(123, 7));
}

#[test]
fn a_place_taken_by_another_display_beats_the_timeout() {
    // #500: display 9 of the same session took this call's place, during
    // the call's last window check too. The call names display 9.
    let taken = Seen {
        replaced_by: Some(9),
        due: true,
        ..in_line()
    };
    assert_eq!(wake(taken), Wake::ReplacedBy(9));
    // A move to this display still runs: the call waits for it.
    let moving = Seen {
        moving_to_us: true,
        due: false,
        ..taken
    };
    assert_eq!(wake(moving), Wake::Wait);
}

#[test]
fn a_place_taken_by_another_display_beats_a_failed_move() {
    // A move to display 8 fails while display 9 of the same session takes
    // display 8's place: display 8's call names display 9, not the failure.
    let both = Seen {
        replaced_by: Some(9),
        failed: true,
        ..in_line()
    };
    assert_eq!(wake(both), Wake::ReplacedBy(9));
    assert_eq!(
        wake(Seen {
            replaced_by: None,
            ..both
        }),
        Wake::Failed
    );
}

#[test]
fn a_withdrawn_request_says_so_before_a_place_another_display_took() {
    // Display 8 asked for another window, and display 9 of the same
    // session took display 8's place for this one before display 8's call
    // looked again. The call says it was withdrawn, so the agent keeps its
    // newer request.
    let both = Seen {
        superseded: true,
        replaced_by: Some(9),
        failed: true,
        ..in_line()
    };
    assert_eq!(wake(both), Wake::Replaced);
    assert_eq!(
        wake(Seen {
            superseded: false,
            ..both
        }),
        Wake::ReplacedBy(9)
    );
}
