//! A window lookup in a waiting `place_window` call may miss a window that a
//! move has off screen for a moment. A miss forgets the window's turn only
//! if nothing moved it since the lookup started (#501, #502).

use super::*;

/// `sessions()` plus display 10, a second display of display 7's session,
/// and display 8 in line for window 123.
fn waiting() -> Displays<()> {
    let mut d = sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
        (),
    );
    d.turn_join(123, 7, 30, "WeCom", 8, 100);
    d
}

fn in_line(d: &Displays<()>) -> Vec<DisplayId> {
    d.turns
        .slot(123)
        .map(|s| s.waiters.iter().map(|w| w.display).collect())
        .unwrap_or_default()
}

#[test]
fn a_guard_retry_invalidates_a_lookup_without_changing_the_holder() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let retry = d.turns.placing(123);
    assert_eq!(d.turns.look_start(123), None);
    d.turns.placed(123, retry);
    assert!(!d.turns.forget_unseen(123, look));
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    assert_eq!(in_line(&d), vec![8]);
    assert!(d.turns.look_start(123).is_some());
}

#[test]
fn overlapping_stray_claims_protect_the_line_through_failure_and_success() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let before = d.get(7).unwrap().records.get(&123).cloned();
    let (serial, first) = d.claim_stray(7, wecom()).unwrap();
    let (_, second) = d.claim_stray(7, wecom()).unwrap();
    d.restore_record_on_if(7, 123, Some(serial), before);
    d.turns.placed(123, first);
    assert_eq!(d.turns.look_start(123), None, "second claim still running");
    d.turns.placed(123, second);
    assert!(d.turns.look_start(123).is_some());
    assert!(!d.turns.forget_unseen(123, look));
    assert_eq!(in_line(&d), vec![8]);
}

#[test]
fn a_failed_stray_claim_releases_the_mark_and_keeps_the_turn() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let before = d.get(7).unwrap().records.get(&123).cloned();
    let (serial, token) = d.claim_stray(7, wecom()).unwrap();
    assert!(d.turns.look_start(123).is_none());
    d.restore_record_on_if(7, 123, Some(serial), before.clone());
    d.turns.placed(123, token);
    assert_eq!(d.get(7).unwrap().records.get(&123), before.as_ref());
    assert!(d.turns.look_start(123).is_some());
    assert!(!d.turns.forget_unseen(123, look));
    assert_eq!(in_line(&d), vec![8]);
}

#[test]
fn a_hidden_or_minimized_window_is_still_listed_for_its_process() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    assert!(!d.turns.forget_if_missing(123, look, Some(30)));
    assert_eq!(in_line(&d), vec![8]);
    // An id reused by a different process is not the window we waited for.
    assert!(d.turns.forget_if_missing(123, look, Some(31)));
}

#[test]
fn a_miss_forgets_the_turn_when_nothing_moved() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    assert!(d.turns.forget_unseen(123, look));
    assert!(d.turns.slot(123).is_none());
}

#[test]
fn no_lookup_starts_while_a_placement_within_a_session_runs() {
    let mut d = waiting();
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    assert_eq!(d.turns.slot(123).unwrap().holder, 10);
    assert_eq!(
        d.turns.look_start(123),
        None,
        "the window may be off screen"
    );
    d.placed(&moved);
    let look = d.turns.look_start(123).expect("the placement landed");
    assert!(d.turns.forget_unseen(123, look));
}

#[test]
fn a_placement_that_lands_during_a_lookup_keeps_the_turn() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    assert!(!d.turns.forget_unseen(123, look), "placing now");
    d.placed(&moved);
    assert!(
        !d.turns.forget_unseen(123, look),
        "it moved during the lookup"
    );
    assert_eq!(d.turns.slot(123).unwrap().holder, 10);
    assert_eq!(in_line(&d), vec![8]);
}

#[test]
fn a_placement_that_rolls_back_during_a_lookup_keeps_the_turn() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    d.undo_move(moved);
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    assert!(
        d.turns.look_start(123).is_some(),
        "the rollback ends the placement"
    );
    assert!(
        !d.turns.forget_unseen(123, look),
        "it moved during the lookup"
    );
    assert_eq!(in_line(&d), vec![8]);
}

#[test]
fn an_older_placements_end_leaves_a_newer_one_placing() {
    let mut d = waiting();
    let first = d.move_between(7, 10, wecom(), true).unwrap();
    d.placed(&first);
    let second = d.move_between(10, 7, wecom(), true).unwrap();
    d.placed(&first);
    assert_eq!(d.turns.look_start(123), None);
    d.placed(&second);
    assert!(d.turns.look_start(123).is_some());
}

#[test]
fn no_lookup_starts_while_the_mover_moves_the_window() {
    let mut d = waiting();
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 200).unwrap();
    assert_eq!(
        d.turns.look_start(123),
        None,
        "the window may be off screen"
    );
    let tok = moved.move_token.unwrap();
    assert!(d.turn_moved_if(123, 8, Why::User, None, 300, Some(tok), None));
    assert!(d.turns.look_start(123).is_some(), "the move landed");
}

#[test]
fn a_move_that_fails_during_a_lookup_keeps_the_turn_for_its_rollback() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 200).unwrap();
    let tok = moved.move_token.unwrap();
    // The lookup ends while the window is off screen: no forget.
    assert!(!d.turns.forget_unseen(123, look));
    // So the mover's rollback still finds its own move and restores it.
    assert!(d.turns.is_moving_token(123, tok));
    d.undo_transfer(moved);
    d.turns.stop_moving(123, tok);
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    assert!(
        !d.turns.forget_unseen(123, look),
        "it moved during the lookup"
    );
    assert!(d.turns.slot(123).is_some());
}

#[test]
fn a_move_that_starts_and_ends_during_a_lookup_keeps_the_turn() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    let tok = d.turns.start_moving_to_with_origin(123, 8, None).unwrap();
    d.turns.stop_moving(123, tok);
    assert!(!d.turns.forget_unseen(123, look));
    assert!(d.turns.slot(123).is_some());
}

#[test]
fn a_miss_leaves_a_newer_turn_of_the_window_alone() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    // Take Back ends the turn; a new one starts for the same window.
    d.turns.forget(123);
    d.turn_join(123, 7, 30, "WeCom", 9, 300);
    assert!(!d.turns.forget_unseen(123, look));
    assert_eq!(in_line(&d), vec![9]);
}

#[test]
fn a_placement_that_starts_before_anyone_waits_still_blocks_lookups() {
    let mut d = sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
        (),
    );
    // No turn yet: the placement starts, then display 8 joins the line.
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    d.turn_join(123, 10, 30, "WeCom", 8, 100);
    assert_eq!(
        d.turns.look_start(123),
        None,
        "the window may be off screen"
    );
    d.placed(&moved);
    assert!(d.turns.look_start(123).is_some());
}

#[test]
fn a_placement_outlives_a_pruned_turn() {
    let mut d = waiting();
    let moved = d.move_between(7, 10, wecom(), true).unwrap();
    // Display 8's place expires and the plain turn goes.
    leave_waiter(&mut d.turns, 123, 8, 200);
    d.turns.prune(200 + PLACE_MS + 1);
    assert!(d.turns.slot(123).is_none());
    // A new line starts while the placement still runs.
    d.turn_join(123, 10, 30, "WeCom", 9, 300 + PLACE_MS);
    assert_eq!(d.turns.look_start(123), None);
    d.placed(&moved);
    assert!(d.turns.look_start(123).is_some());
}

#[test]
fn overlapping_placements_block_lookups_until_the_last_one_ends() {
    let mut d = waiting();
    let older = d.turns.placing_within(123, 7, 10);
    let newer = d.turns.placing_within(123, 7, 10);
    d.turns.placed(123, newer);
    assert_eq!(d.turns.look_start(123), None, "the older one still runs");
    d.turns.placed(123, older);
    assert!(d.turns.look_start(123).is_some());
}

#[test]
fn a_placement_from_a_display_without_the_turn_still_counts_as_a_move() {
    let mut d = waiting();
    let look = d.turns.look_start(123).unwrap();
    // Display 10 recorded the window, while display 7 holds its turn.
    let token = d.turns.placing_within(123, 10, 9);
    d.turns.placed(123, token);
    assert_eq!(d.turns.slot(123).unwrap().holder, 7);
    assert!(
        !d.turns.forget_unseen(123, look),
        "it moved during the lookup"
    );
    assert_eq!(in_line(&d), vec![8]);
}
