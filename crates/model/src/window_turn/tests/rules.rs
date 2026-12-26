use super::*;

// Rule 1: one holder; a new holder starts at use, and arrival is use.
#[test]
fn rule_1_a_new_holder_starts_at_use_and_arrival_counts_as_use() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Done, 1_000);
    let slot = d.turns.slot(123).unwrap();
    assert_eq!((slot.holder, slot.turn), (8, Turn::Use));
    assert_eq!(d.turn_avail(123, 1_000 + IDLE - 1), Some(Avail::Busy));
    assert_eq!(d.turn_avail(123, 1_000 + IDLE), Some(Avail::Visit));
}

// Rule 1: a call that names the window without reading or acting on
// it, as place_window or launch_app, counts as use.
#[test]
fn rule_1_a_call_that_names_the_window_counts_as_use() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert_eq!(d.turn_avail(123, IDLE), Some(Avail::Visit));
    d.turns.touch(7, 123, IDLE);
    assert_eq!(d.turn_avail(123, 2 * IDLE - 1), Some(Avail::Busy));
    assert_eq!(d.turn_avail(123, 2 * IDLE), Some(Avail::Visit));
}

// Rule 2: input in flight is Busy in every state.
#[test]
fn rule_2_input_in_flight_is_busy_in_every_state() {
    let mut u = free();
    u.start(Call::Input, 0);
    for turn in [Turn::Use, Turn::Free, Turn::Done] {
        for released in [false, true] {
            assert_eq!(
                avail(turn, &u, released, Holder::default(), IDLE, 10 * IDLE),
                Avail::Busy,
                "{turn:?}"
            );
        }
    }
}

// Rule 3: use is Busy while a read runs, for the first 30 s of a wait
// and for 30 s after the last call; Visit after that.
#[test]
fn rule_3_use_waits_for_reads_the_first_30_s_of_a_wait_and_30_s_after_a_call() {
    let h = Holder::default();
    let mut reading = free();
    reading.start(Call::Read, 0);
    assert_eq!(
        avail(Turn::Use, &reading, false, h, IDLE, IDLE * 5),
        Avail::Busy
    );
    let mut waiting = free();
    waiting.start(Call::Wait, 0);
    assert_eq!(
        avail(Turn::Use, &waiting, false, h, IDLE, IDLE - 1),
        Avail::Busy
    );
    assert_eq!(
        avail(Turn::Use, &waiting, false, h, IDLE, IDLE),
        Avail::Visit
    );
    assert_eq!(
        avail(Turn::Use, &at(100), false, h, IDLE, 100 + IDLE - 1),
        Avail::Busy
    );
    assert_eq!(
        avail(Turn::Use, &at(100), false, h, IDLE, 100 + IDLE),
        Avail::Visit
    );
    assert_eq!(avail(Turn::Use, &free(), false, h, IDLE, 0), Avail::Visit);
}

// Rule 4: free is Busy only for 30 s after the last input, and not at
// all once free came after it; reads and waits never block.
#[test]
fn rule_4_free_waits_only_for_30_s_after_input_unless_released() {
    let h = Holder::default();
    let mut u = free();
    u.start(Call::Input, 0);
    u.end(Call::Input, 1_000);
    u.start(Call::Read, 1_000);
    u.start(Call::Wait, 1_000);
    assert_eq!(avail(Turn::Free, &u, false, h, IDLE, 2_000), Avail::Busy);
    assert_eq!(avail(Turn::Free, &u, true, h, IDLE, 2_000), Avail::Visit);
    assert_eq!(
        avail(Turn::Free, &u, false, h, IDLE, 1_000 + IDLE),
        Avail::Visit
    );
}

// Rule 5: done is Keep; input to a done window brings it back to use;
// free is sticky but input clears its release.
#[test]
fn rule_5_done_is_keep_input_reverts_done_and_free_stays_free() {
    let h = Holder::default();
    assert_eq!(avail(Turn::Done, &at(0), false, h, IDLE, 1), Avail::Keep);
    let mut t = Turns::default();
    t.set_turn(7, 123, 30, "WeCom", Turn::Done);
    t.call_start(7, Some(123), Call::Input, 0);
    assert_eq!(t.slot(123).unwrap().turn, Turn::Use);
    t.set_turn(7, 123, 30, "WeCom", Turn::Free);
    assert!(t.slot(123).unwrap().released);
    t.call_start(7, None, Call::Input, 0);
    let slot = t.slot(123).unwrap();
    assert_eq!((slot.turn, slot.released), (Turn::Free, false));
}

// Rule 6: a Takeover of the holder's display reads User.
#[test]
fn rule_6_a_takeover_of_the_holder_reads_user() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.get_mut(7).unwrap().takeover = true;
    assert_eq!(d.turn_avail(123, 0), Some(Avail::User));
    assert_eq!(d.turn_next(123, 0), Next::Stay);
    let e = d.turn_entries(8, Some(123), 0);
    assert_eq!(e[0].pst, Some(Pst::User));
}

// Rule 7: a display-wide call counts for every window on it.
#[test]
fn rule_7_a_display_wide_call_counts_for_every_window() {
    let mut t = Turns::default();
    t.call_start(7, None, Call::Read, 0);
    assert_eq!(t.usage_of(7, 123).reads, 1);
    assert_eq!(t.usage_of(7, 456).reads, 1);
    t.call_end(7, None, Call::Read, 5);
    t.call_start(7, Some(123), Call::Input, 6);
    assert_eq!(t.usage_of(7, 123).inputs, 1);
    assert_eq!(t.usage_of(7, 456).inputs, 0);
}

// Rule 8: first come first served, one place per session; the window
// moves only to a waiter in flight; a place outlives its call 120 s.
#[test]
fn rule_8_first_come_one_place_in_flight_only_and_places_last_120_s() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turn_join(123, 7, 30, "WeCom", 9, 10);
    d.turn_join(123, 7, 30, "WeCom", 8, 20);
    assert_eq!(d.turns.slot(123).unwrap().waiters.len(), 2);
    assert_eq!(d.turn_next(123, 30), Next::To(8, Why::Done));
    leave_waiter(&mut d.turns, 123, 8, 40);
    assert_eq!(d.turn_next(123, 50), Next::To(9, Why::Done));
    leave_waiter(&mut d.turns, 123, 9, 40);
    assert_eq!(d.turn_next(123, 50), Next::Stay);
    d.turns.prune(40 + PLACE_MS);
    assert_eq!(d.turns.slot(123).unwrap().waiters.len(), 2);
    d.turns.prune(41 + PLACE_MS);
    assert!(d.turns.slot(123).unwrap().waiters.is_empty());
}

// Rule 8, #481: a retry after its place expired is a new arrival, even
// when prune has not run yet, so it inherits none of its old wait.
#[test]
fn rule_8_a_retry_after_the_place_expired_starts_a_new_wait() {
    let mut d = sessions();
    let long = || Intent::from_raw(Some("send report"), Some(300));
    let short = Intent::from_raw(Some("read status"), Some(10));
    // A (7) holds the window with an operation in flight.
    d.turns.call_start(7, Some(123), Call::Input, 0);
    let tok = d.turn_join_with_intent(123, 7, 30, "WeCom", 8, long(), 0);
    assert!(d.turns.leave_call_token(123, 8, tok, 1_000));
    // 121 s away, then B (8) asks again; C (9) asks a second later.
    d.turn_join_with_intent(123, 7, 30, "WeCom", 8, long(), 122_000);
    d.turn_join_with_intent(123, 7, 30, "WeCom", 9, short, 123_000);
    d.turns.call_end(7, Some(123), Call::Input, 124_000);
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 124_000), Next::To(9, Why::Done));
    let b = d.turns.slot(123).unwrap().waiters[0].clone();
    assert_eq!((b.display, b.since_ms), (8, 122_000));
}

// Rule 8, #481: a place expires one millisecond past PLACE_MS, through
// Turns::join_with_intent as well as Displays::turn_join.
#[test]
fn rule_8_a_place_expires_one_ms_past_place_ms_without_prune() {
    let mut t = Turns::default();
    t.set_turn(7, 123, 30, "WeCom", Turn::Done);
    let tok = t.join_with_intent(123, 7, 30, "WeCom", 8, Intent::default(), 0);
    assert!(t.leave_call_token(123, 8, tok, 1_000));
    t.join_with_intent(123, 7, 30, "WeCom", 8, Intent::default(), 1_001 + PLACE_MS);
    assert_eq!(t.slot(123).unwrap().waiters[0].since_ms, 1_001 + PLACE_MS);
}

// Rule 8: a retry within PLACE_MS keeps its place and its wait.
#[test]
fn rule_8_a_retry_within_120_s_keeps_its_place() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turns.call_start(7, Some(123), Call::Input, 0);
    let tok = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(d.turns.leave_call_token(123, 8, tok, 1_000));
    d.turn_join(123, 7, 30, "WeCom", 9, 2_000);
    d.turn_join(123, 7, 30, "WeCom", 8, 1_000 + PLACE_MS);
    let line: Vec<_> = d
        .turns
        .slot(123)
        .unwrap()
        .waiters
        .iter()
        .map(|w| (w.display, w.since_ms))
        .collect();
    assert_eq!(line, vec![(8, 0), (9, 2_000)]);
    d.turns
        .call_end(7, Some(123), Call::Input, 1_000 + PLACE_MS);
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 1_000 + PLACE_MS), Next::To(8, Why::Done));
}

// Rule 9: a visit records the session it goes back to, once.
#[test]
fn rule_9_a_visit_records_one_from() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert_eq!(d.turn_next(123, 0), Next::To(8, Why::Free));
    mv(&mut d, 8, Why::Free, 0);
    d.turn_join(123, 8, 30, "WeCom", 9, IDLE);
    assert_eq!(d.turn_next(123, IDLE), Next::To(9, Why::Idle));
    mv(&mut d, 9, Why::Idle, IDLE);
    assert_eq!(d.turns.slot(123).unwrap().away.as_ref().unwrap().from, 7);
}

// Rule 10: when the taker is done or idle the window goes to the first
// waiter in flight, else back to from, with no call from it.
#[test]
fn rule_10_after_the_taker_it_goes_to_a_waiter_else_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    assert_eq!(d.turn_next(123, IDLE - 1), Next::Stay);
    assert_eq!(d.turn_next(123, IDLE), Next::Back(7, Why::Idle));
    d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 1), Next::Back(7, Why::Done));
    d.turn_join(123, 8, 30, "WeCom", 9, 1);
    assert_eq!(d.turn_next(123, 1), Next::To(9, Why::Done));
}

// Rule 11: from asking takes a normal place; arriving there is back.
#[test]
fn rule_11_from_asking_takes_a_place_and_gets_it_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    d.turn_join(123, 8, 30, "WeCom", 9, 1);
    d.turn_join(123, 8, 30, "WeCom", 7, 2);
    d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 3), Next::To(9, Why::Done));
    leave_waiter(&mut d.turns, 123, 9, 3);
    assert_eq!(d.turn_next(123, 3), Next::To(7, Why::Done));
    mv(&mut d, 7, Why::Done, 3);
    let slot = d.turns.slot(123).unwrap();
    assert_eq!(
        (slot.holder, slot.turn, slot.away.is_none()),
        (7, Turn::Free, true)
    );
}

// Rule 12: done with nobody waiting and no from stays; from saying done
// while away clears from.
#[test]
fn rule_12_done_alone_stays_and_from_done_clears_from() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    assert_eq!(d.turn_next(123, 0), Next::Stay);
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    assert!(d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done));
    assert!(d.turns.slot(123).unwrap().away.is_none());
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
}

// Rule 13: from's display ends: from clears.
#[test]
fn rule_13_froms_display_ending_clears_from() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    d.end(7, EndReason::Finished);
    d.turns.display_ended(7);
    assert!(d.turns.slot(123).unwrap().away.is_none());
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
}

// Rule 14: the holder's display ends with a waiter in flight: it goes to
// the waiter, unless its Disposition is keep.
#[test]
fn rule_14_the_holders_end_passes_it_to_a_waiter_unless_kept() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.end(7, EndReason::Finished);
    assert_eq!(d.turn_next(123, 0), Next::To(8, Why::End));
    d.get_mut(7)
        .unwrap()
        .records
        .get_mut(&123)
        .unwrap()
        .disposition = Some(Disposition::Keep);
    assert_eq!(d.turn_next(123, 0), Next::Stay);
}

// Rule 10 with an end: the taker's display ends, it goes back.
#[test]
fn rule_10_the_takers_end_sends_it_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    d.end(8, EndReason::Finished);
    d.turns.display_ended(8);
    assert_eq!(d.turn_next(123, 1), Next::Back(7, Why::End));
}

// Rule 15: the moved record goes back to from as it was.
#[test]
fn rule_15_from_gets_its_record_back() {
    let mut d = sessions();
    let record = d.get(7).unwrap().records.get(&123).cloned();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(d.turn_moved_if(123, 8, Why::Free, record.clone(), 0, None, None));
    assert_eq!(
        d.turns
            .slot(123)
            .and_then(|s| s.away.as_ref())
            .and_then(|a| a.record.clone()),
        record
    );
    assert_eq!(record.unwrap().origin, Origin::Launched);
}

// Rule 17: the user's words move it with no from.
#[test]
fn rule_17_the_users_words_leave_no_from() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    mv(&mut d, 9, Why::User, 1);
    assert!(d.turns.slot(123).unwrap().away.is_none());
}

// Rule 18: arrival is use, so a pull back needs idle or a stated turn.
#[test]
fn rule_18_no_pulling_without_end() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Done, 0);
    d.turn_join(123, 8, 30, "WeCom", 7, 1);
    assert_eq!(d.turn_next(123, 1), Next::Stay);
}

// Rule 19: a waiter whose session ends leaves every line; a holder in
// its Disconnect Grace is Busy.
#[test]
fn rule_19_an_ended_waiter_leaves_and_a_holder_in_grace_is_busy() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.display_ended(8);
    assert!(d.turns.slot(123).unwrap().waiters.is_empty());
    let grace = Holder {
        grace: true,
        ..Holder::default()
    };
    assert_eq!(
        avail(Turn::Done, &free(), false, grace, IDLE, 0),
        Avail::Busy
    );
}

// Rule 20: one move at a time per window.
#[test]
fn rule_20_one_move_at_a_time() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let tok = d.turns.start_moving_to_with_origin(123, 8, None).unwrap();
    assert_eq!(d.turn_next(123, 0), Next::Stay);
    d.turns.stop_moving(123, tok);
    assert_eq!(d.turn_next(123, 0), Next::To(8, Why::Done));
}

#[test]
fn avail_over_every_turn_and_usage() {
    let h = Holder::default();
    let mut input = free();
    input.start(Call::Input, 0);
    let mut read = free();
    read.start(Call::Read, 0);
    let mut wait = free();
    wait.start(Call::Wait, 0);
    let mut typed = free();
    typed.start(Call::Input, 0);
    typed.end(Call::Input, 0);
    let now = 1_000;
    let table = [
        // (usage, use, free, free released, done)
        (
            &free(),
            Avail::Visit,
            Avail::Visit,
            Avail::Visit,
            Avail::Keep,
        ),
        (&input, Avail::Busy, Avail::Busy, Avail::Busy, Avail::Busy),
        (&read, Avail::Busy, Avail::Visit, Avail::Visit, Avail::Keep),
        (&wait, Avail::Busy, Avail::Visit, Avail::Visit, Avail::Keep),
        (&typed, Avail::Busy, Avail::Busy, Avail::Visit, Avail::Keep),
    ];
    for (u, use_, free_, released, done) in table {
        assert_eq!(avail(Turn::Use, u, false, h, IDLE, now), use_, "{u:?}");
        assert_eq!(avail(Turn::Free, u, false, h, IDLE, now), free_, "{u:?}");
        assert_eq!(avail(Turn::Free, u, true, h, IDLE, now), released, "{u:?}");
        assert_eq!(avail(Turn::Done, u, false, h, IDLE, now), done, "{u:?}");
    }
}

// Rules 2, 20: right before a move, the mover's pick still stands and
// no input call runs; the user's word waits only for input.
#[test]
fn rule_20_a_move_checks_again_in_its_own_step() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let due = d.turn_next(123, IDLE);
    assert_eq!(due, Next::To(8, Why::Free));
    assert_eq!(d.turn_still_due(123, 7, Some(due), IDLE), Ok(()));
    d.turns.call_start(7, Some(123), Call::Input, IDLE);
    assert!(d.turn_still_due(123, 7, Some(due), IDLE).is_err());
    assert!(d.turn_still_due(123, 7, None, IDLE).is_err());
    d.turns.call_end(7, Some(123), Call::Input, IDLE);
    // Input took the free back: the pick no longer stands.
    assert!(d.turn_still_due(123, 7, Some(due), IDLE).is_err());
    assert_eq!(d.turn_still_due(123, 7, None, IDLE), Ok(()));
    assert!(d.turn_still_due(123, 9, Some(due), IDLE * 3).is_err());
}

// Rule 15: the windows a display's end moves on by turn are the ones
// dismissing it leaves alone.
#[test]
fn rule_15_dismissal_leaves_a_visit_to_go_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
    assert_eq!(d.turn_leaving(8), vec![123]);
    d.end(8, EndReason::ClosedByUser);
    d.turns.display_ended(8);
    assert_eq!(d.turn_leaving(8), vec![123]);
    assert_eq!(d.turn_next(123, 0), Next::Back(7, Why::End));
    assert!(d.turn_leaving(7).is_empty());
}

// Rule 15: a window moving off a display when it is dismissed is left
// to its move, never sent home.
#[test]
fn rule_15_dismissal_leaves_a_window_mid_move() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
    let tok = d.turns.start_moving_to_with_origin(123, 8, None).unwrap();
    assert_eq!(d.turn_leaving(7), vec![123]);
    assert!(d.turn_waits_on(7));
    d.turns.stop_moving(123, tok);
    assert!(d.turn_leaving(7).is_empty());
    assert!(!d.turn_waits_on(7));
}

// Rule 8: one place per session, whichever of its displays asks.
#[test]
fn rule_8_one_place_per_session() {
    let mut d = sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("asker", "Codex", "Send report", 2)),
        (),
    );
    d.turn_join(123, 7, 30, "WeCom", 9, 0);
    d.turn_join(123, 7, 30, "WeCom", 8, 1_000);
    d.turn_join(123, 7, 30, "WeCom", 10, 2_000);
    let waiters: Vec<_> = d
        .turns
        .slot(123)
        .unwrap()
        .waiters
        .iter()
        .map(|w| (w.display, w.since_ms))
        .collect();
    assert_eq!(waiters, vec![(9, 0), (10, 1_000)]);
}

// A session moving the window between its own displays keeps its turn
// on the display that has it now.
#[test]
fn a_move_between_own_displays_takes_the_turn_along() {
    let mut d = sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
        (),
    );
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    assert_eq!(d.turns.slot(123).unwrap().holder, 10);
    d.undo_move(moved);
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
}
