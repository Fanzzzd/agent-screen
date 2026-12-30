use crate::held::Transfer;

use super::*;

fn intent(purpose: &str, secs: u64) -> Intent {
    Intent {
        purpose: Some(purpose.into()),
        expect_secs: Some(secs),
    }
}

fn add_display(d: &mut Displays<()>, id: DisplayId, name: &str, who: Owner) {
    d.add(id, name.into(), (1280.0, 800.0), Some(who), ());
}

fn replace_display(d: &mut Displays<()>, id: DisplayId, name: &str, who: Owner) {
    d.end(id, EndReason::Finished);
    d.remove(id);
    add_display(d, id, name, who);
}

fn waiter_in_flight(d: &Displays<()>, w: WindowId, display: DisplayId) -> bool {
    d.turns
        .slot(w)
        .unwrap()
        .waiters
        .iter()
        .find(|wt| wt.display == display)
        .unwrap()
        .in_flight
}

fn claim_free(
    d: &mut Displays<()>,
    holder: DisplayId,
    w: WindowId,
    origin: Origin,
    app: &str,
) -> WindowTarget {
    let t = WindowTarget {
        pid: 30,
        window_id: w,
    };
    d.get_mut(holder).unwrap().claim(t, origin, None);
    d.turns.set_turn(holder, w, 30, app, Turn::Free);
    t
}

fn end_dest_and_commit(
    d: &mut Displays<()>,
    w: WindowId,
    dest: DisplayId,
    moved: &Transfer,
    now: u64,
) -> bool {
    d.finish_transfer(moved);
    d.end(dest, EndReason::Finished);
    d.turns.display_ended(dest);
    d.turn_moved_if(
        w,
        dest,
        Why::Free,
        None,
        now,
        moved.move_token,
        Some(moved.from_lifetime),
    )
}

#[test]
fn stale_transfer_cleanup_never_mutates_replaced_source_or_newer_turn_moving() {
    let mut d = sessions();
    // Transfer `wecom` from display 7 to display 8.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 100).unwrap();
    let old_tok = moved.move_token.expect("turn_transfer issues move token");
    assert!(d.turns.slot(123).unwrap().moving);

    // Display 7 is removed and replaced by a new display with the same id (new lifetime).
    replace_display(
        &mut d,
        7,
        "Replacement 7",
        owner("other", "Codex", "Fresh", 99),
    );

    // Take Back forgets the old turn slot; a new turn starts moving for the same window.
    d.turns.forget(123);
    d.turn_join(123, 8, 30, "WeCom", 7, 200);
    let new_tok = d.turns.start_moving_to_with_origin(123, 7, None).unwrap();
    assert_ne!(old_tok, new_tok);
    assert!(d.turns.slot(123).unwrap().moving);

    // Stale rollback + stale stop_moving + stale turn_moved_if must NOT
    // restore `wecom` onto replaced display 7, must NOT clear the new
    // turn's `moving` flag, and must NOT overwrite the newer turn's holder.
    assert!(!d.turns.is_moving_token(123, old_tok));
    assert!(d.turns.is_moving_token(123, new_tok));
    assert!(
        !d.turn_moved_if(123, 8, Why::User, None, 250, Some(old_tok), None),
        "stale move token must not complete a newer turn"
    );
    d.undo_transfer(moved);
    d.turns.stop_moving(123, old_tok);
    assert!(
        !d.get(7).unwrap().records.contains_key(&123),
        "replacement source display must not be mutated by stale rollback"
    );
    assert!(
        d.turns.slot(123).unwrap().moving,
        "stale move token must not clear newer turn's moving flag"
    );
    assert!(d.turn_moved_if(123, 8, Why::User, None, 300, Some(new_tok), None));
    assert!(!d.turns.slot(123).unwrap().moving);
}

#[test]
fn stale_waiter_token_and_replaced_source_display_are_never_mutated() {
    let mut d = sessions();
    let old_src_lt = d.get(7).unwrap().lifetime;
    let saved_record = d.get(7).unwrap().records.get(&123).cloned();
    let old_wait_tok = d.turn_join(123, 7, 30, "WeCom", 8, 100);
    // Take Back replaces the turn slot and a fresh waiter joins for display 8.
    d.turns.forget(123);
    let new_wait_tok = d.turn_join(123, 7, 30, "WeCom", 8, 150);
    assert_ne!(old_wait_tok, new_wait_tok);
    assert!(
        !d.turns.leave_call_token(123, 8, old_wait_tok, 160),
        "stale waiter token must not mark a newer waiter inactive"
    );
    assert!(waiter_in_flight(&d, 123, 8));

    // Start a visit transfer: `turn_transfer` must preserve `new_wait_tok`
    // so rollback/mover failure cleanup with that token marks the waiter
    // inactive instead of missing due to token rotation.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 200).expect("transfer starts");
    assert_eq!(moved.from_lifetime, old_src_lt);
    assert_eq!(
        d.turns.waiter_token(123, 8),
        Some(new_wait_tok),
        "turn_transfer must not rotate an existing waiter's call_token"
    );
    // Simulate failure rollback with the captured token, then re-join and
    // run the source-replacement completion check.
    assert!(d.turns.leave_call_token(123, 8, new_wait_tok, 210));
    assert!(!waiter_in_flight(&d, 123, 8));
    d.undo_transfer(moved);
    d.turns
        .stop_moving(123, d.turns.slot(123).unwrap().move_token.unwrap());
    let retry_tok = d.turn_join(123, 7, 30, "WeCom", 8, 220);
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 230).expect("retry transfer starts");
    assert_eq!(d.turns.waiter_token(123, 8), Some(retry_tok));
    replace_display(
        &mut d,
        7,
        "Replacement 7",
        owner("new-src", "Claude", "FreshSrc", 99),
    );
    assert_ne!(d.get(7).unwrap().lifetime, old_src_lt);
    d.finish_transfer(&moved);
    assert!(d.turn_moved_if(
        123,
        8,
        Why::Free,
        saved_record,
        250,
        moved.move_token,
        Some(old_src_lt),
    ));
    assert!(
        d.turns.slot(123).unwrap().away.is_none(),
        "replacement display reusing source id must not become return destination"
    );
    assert!(
        d.turns.events.iter().all(|e| e.to != 7),
        "replacement display reusing source id must not receive departure events"
    );

    // If the destination also ends while the source was already removed,
    // stopping the move and forgetting the dead-source slot leaves no
    // stranded slot pointing at the removed source ID.
    add_display(&mut d, 9, "Dest 9", owner("dst9", "Codex", "Dest9", 3));
    let src8_lt = d.get(8).unwrap().lifetime;
    let tok9 = d.turn_join(123, 8, 30, "WeCom", 9, 300);
    let moved9 = transfer(&mut d, 8, 9, wecom(), "WeCom", 310).expect("transfer to 9 starts");
    assert_eq!(d.turns.waiter_token(123, 9), Some(tok9));
    d.end(8, EndReason::Finished);
    d.remove(8);
    d.end(9, EndReason::Finished);
    assert!(d.get(8).is_none_or(|disp| disp.lifetime != src8_lt));
    if let Some(mtok) = moved9.move_token {
        d.turns.stop_moving(123, mtok);
    }
    d.turns.forget(123);
    assert!(
        d.turns.slot(123).is_none(),
        "dead source + ended destination cleanup must leave no stranded slot"
    );
}

#[test]
fn incoming_transfer_and_target_input_are_mutually_exclusive() {
    let mut d = sessions();
    let w = 88;
    let t = claim_free(&mut d, 7, w, Origin::Launched, "Outlook");
    d.turn_join_with_intent(w, 7, 30, "Outlook", 8, Intent::default(), 1_000);
    let due = Next::To(8, Why::Free);
    assert_eq!(d.turn_next(w, 1_000), due);

    // While receiving display 8 runs a display-wide input call (e.g. queued
    // front replay), an incoming Window Turn onto 8 must be deferred.
    d.turns.call_start(8, None, Call::Input, 1_050);
    assert!(d.turn_still_due(w, 7, Some(due), 1_050).is_err());
    d.turns.call_end(8, None, Call::Input, 1_100);
    assert!(d.turn_still_due(w, 7, Some(due), 1_100).is_ok());

    // Once a transfer from 7 -> 8 is in flight, `moving_involving` flags
    // BOTH source 7 and destination 8 until the move completes or stops,
    // and per-display `move_epoch` advances on 7 and 8 without disturbing
    // unrelated display 9.
    let (epoch7_0, epoch8_0, epoch9_0) = (
        d.turns.move_epoch(7),
        d.turns.move_epoch(8),
        d.turns.move_epoch(9),
    );
    let moved = transfer(&mut d, 7, 8, t, "Outlook", 1_100).unwrap();
    let (epoch7_1, epoch8_1) = (d.turns.move_epoch(7), d.turns.move_epoch(8));
    assert!(epoch7_1 > epoch7_0 && epoch8_1 > epoch8_0);
    assert_eq!(d.turns.move_epoch(9), epoch9_0);
    assert!(d.turns.moving_involving(7) && d.turns.moving_involving(8));
    assert!(!d.turns.moving_involving(9));
    d.turns.stop_moving(w, moved.move_token.unwrap());
    assert!(!d.turns.moving_involving(7) && !d.turns.moving_involving(8));
    assert!(d.turn_moved_if(w, 8, Why::Free, None, 1_150, None, None));
    assert!(d.turns.move_epoch(7) > epoch7_1 && d.turns.move_epoch(8) > epoch8_1);
    assert_eq!(d.turns.move_epoch(9), epoch9_0);
}

#[test]
fn ending_destination_during_inflight_visit_keeps_window_on_turn() {
    let mut d = sessions();
    let w = 91;
    let t = claim_free(&mut d, 7, w, Origin::HandedOver, "WeCom");
    d.turn_join_with_intent(w, 7, 30, "WeCom", 8, Intent::default(), 1_000);
    let moved = transfer(&mut d, 7, 8, t, "WeCom", 1_100).unwrap();

    // While the visit transfer 7 -> 8 is settling, ending display 8 must
    // treat `w` as turn-leaving so `return_handovers` does not send it home
    // or erase its visit return obligation.
    assert!(d.turn_leaving(8).contains(&w));
    assert!(d.turn_waits_on(8));

    // Once `turn_moved_if` commits the landed visit onto ended display 8,
    // `turn_next` immediately schedules its return back to display 7.
    assert!(end_dest_and_commit(&mut d, w, 8, &moved, 1_200));
    assert_eq!(d.turn_next(w, 1_200), Next::Back(7, Why::End));
    assert!(d.turn_leaving(8).contains(&w));
    assert!(d.turn_waits_on(8));
}

#[test]
fn ending_destination_during_inflight_short_visit_preserves_return_priority() {
    let mut d = sessions();
    let w = 92;
    let t = claim_free(&mut d, 7, w, Origin::HandedOver, "WeCom");
    // Display 8 is a short-visit waiter; display 9 is a long waiter queued too.
    d.turn_join_with_intent(w, 7, 30, "WeCom", 8, intent("quick check", 10), 1_000);
    d.turn_join_with_intent(w, 7, 30, "WeCom", 9, intent("long work", 120), 1_010);
    // Selected as Why::Free (not Why::ShortVisit), then display 8 ends while
    // the transfer is settling (removing 8 from `slot.waiters`).
    let moved = transfer(&mut d, 7, 8, t, "WeCom", 1_100).unwrap();
    assert!(end_dest_and_commit(&mut d, w, 8, &moved, 1_200));
    // Must preserve short-visit priority and return to source 7 rather than
    // handing the window straight to long waiter 9.
    assert_eq!(d.turn_next(w, 1_200), Next::Back(7, Why::End));
}

#[test]
fn at_the_timeout_a_window_moving_to_the_call_is_arriving() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(!d.turns.moving_to(123, 8));
    // A move to another display leaves display 8 in line.
    let other = transfer(&mut d, 7, 9, wecom(), "WeCom", 100).unwrap();
    assert!(!d.turns.moving_to(123, 8));
    let tok = other.move_token.unwrap();
    d.undo_transfer(other);
    d.turns.stop_moving(123, tok);
    assert!(!d.turns.slot(123).unwrap().moving);
    // The move to display 8 runs: the window is arriving.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 200).unwrap();
    assert!(d.turns.moving_to(123, 8));
    assert!(!d.turns.moving_to(123, 9));
    // It rolls back: in line again.
    let tok = moved.move_token.unwrap();
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert!(!d.turns.moving_to(123, 8));
    // It lands by the call's last check: the call has it, no timeout.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 300).unwrap();
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 400, moved.move_token, None));
    d.finish_transfer(&moved);
    assert!(!d.turns.moving_to(123, 8));
    assert!(d.turn_landed(123, 8));
    assert!(!d.turn_landed(123, 7));
}

/// Display 10 is a second display of the asker's session (display 8's).
fn with_second_asker_display(d: &mut Displays<()>) {
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("asker", "Codex", "Send report", 2)),
        (),
    );
}

#[test]
fn pruning_keeps_the_replacement_until_the_first_call_reads_it() {
    let mut d = sessions();
    with_second_asker_display(&mut d);
    let first = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turn_join(123, 7, 30, "WeCom", 10, 100);
    d.turns.display_ended(10);
    d.turns.prune(200);
    assert_eq!(d.turns.replaced_by(123, first), Some(10));
    d.turns.call_done(123, first);
    d.turns.prune(300);
    assert!(d.turns.slot(123).is_none());
}

#[test]
fn a_second_display_of_the_session_replaces_the_running_call() {
    let mut d = sessions();
    with_second_asker_display(&mut d);
    let first = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert_eq!(d.turns.replaced_by(123, first), None);
    // Display 10 asks while display 8's call still waits: the session keeps
    // one place, now display 10's, and display 8's call hears it (#500).
    let second = d.turn_join(123, 7, 30, "WeCom", 10, 1_000);
    assert_eq!(d.turns.replaced_by(123, first), Some(10));
    assert_eq!(d.turns.replaced_by(123, second), None);
    let waiters = &d.turns.slot(123).unwrap().waiters;
    assert_eq!(waiters.len(), 1);
    assert_eq!(waiters[0].display, 10);
    assert_eq!(waiters[0].since_ms, 0, "the session keeps its place");
    // Display 8's call ends: its cleanup leaves display 10's place alone.
    assert!(!d.turns.leave_call_token(123, 8, first, 1_100));
    d.turns.call_done(123, first);
    assert_eq!(d.turns.replaced_by(123, first), None);
    assert!(d.turns.slot(123).unwrap().waiters[0].in_flight);
    // The window goes to display 10.
    assert_eq!(d.turn_next(123, IDLE + 2_000), Next::To(10, Why::Idle));
}

#[test]
fn a_returned_call_or_the_same_display_is_not_replaced() {
    let mut d = sessions();
    with_second_asker_display(&mut d);
    let first = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    // Display 8's call returned and kept its place: nothing to tell it.
    assert!(d.turns.leave_call_token(123, 8, first, 500));
    let second = d.turn_join(123, 7, 30, "WeCom", 10, 1_000);
    assert_eq!(d.turns.replaced_by(123, first), None);
    // A repeat from display 10 itself is a retry, not a replacement.
    let third = d.turn_join(123, 7, 30, "WeCom", 10, 2_000);
    assert_eq!(d.turns.replaced_by(123, second), None);
    assert_eq!(d.turns.waiter_token(123, 10), Some(third));
    // Another session's call never replaces display 10's.
    d.turn_join(123, 7, 30, "WeCom", 9, 3_000);
    assert_eq!(d.turns.replaced_by(123, third), None);
}

#[test]
fn a_window_moving_to_a_display_is_arriving_there_until_the_move_ends() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    // The move to display 8 runs and publishes display 8's record before
    // the placement is checked.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 100).unwrap();
    assert!(d.get(8).unwrap().records.contains_key(&123));
    assert!(d.turns.moving_to(123, 8));
    assert!(!d.turns.moving_to(123, 9));
    assert!(!d.turns.moving_to(123, 7));
    // The checks fail and the move rolls back: display 7 has it again.
    let tok = moved.move_token.unwrap();
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert!(!d.turns.moving_to(123, 8));
    assert!(!d.get(8).unwrap().records.contains_key(&123));
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    // A move that lands ends too, with display 8 the holder.
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 200).unwrap();
    assert!(d.turns.moving_to(123, 8));
    assert!(d.turn_moved_if(123, 8, Why::Done, None, 300, moved.move_token, None));
    assert!(!d.turns.moving_to(123, 8));
    assert_eq!(d.turns.slot(123).unwrap().holder, 8);
}
