use super::*;
use crate::model::EndReason;

fn target(pid: i32, window_id: WindowId) -> WindowTarget {
    WindowTarget { pid, window_id }
}

fn review(window_id: WindowId, app: &str, disposition: Option<Disposition>) -> ReviewWindow {
    ReviewWindow {
        window_id,
        app: Some(app.into()),
        origin: "launched".into(),
        disposition,
        off_screen: None,
    }
}

#[test]
fn state_tags_round_trip_and_terminal_flags_hold() {
    let all = [
        (EndDisplayState::Returning, "returning", false),
        (EndDisplayState::Returned, "returned", true),
        (EndDisplayState::Transit, "transit", true),
        (EndDisplayState::Failed, "failed", true),
        (EndDisplayState::Review, "review", true),
    ];
    for (state, tag, terminal) in all {
        let wire = serde_json::json!(tag);
        assert_eq!(serde_json::json!(state), wire);
        assert_eq!(serde_json::from_value(wire).ok(), Some(state));
        assert_eq!(state.is_terminal(), terminal);
    }
}

#[test]
fn empty_display_settles_immediately_as_returned() {
    let tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(tx.state(), EndDisplayState::Returned);
    assert!(tx.is_settled());
    assert!(!tx.has_returning());
    let summary = tx.summary();
    assert_eq!(
        summary.note(),
        "The display closed: none of your windows was left on it."
    );
}

#[test]
fn handover_starts_returning_and_only_becomes_returned_after_confirmation() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [(target(10, 100), Some("Notes".into()), false)],
    );
    assert_eq!(tx.state(), EndDisplayState::Returning);
    assert!(!tx.is_settled());
    assert!(tx.has_returning());
    assert_eq!(tx.returning_ids(), vec![100]);
    assert!(tx.returned_ids().is_empty());
    let returning_note = tx.summary().note();
    assert!(
        returning_note.contains("still returning"),
        "{returning_note}"
    );
    assert!(
        returning_note.contains("Call end_display again"),
        "{returning_note}"
    );

    tx.confirm_returned(100).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returned);
    assert!(tx.is_settled());
    assert!(!tx.has_returning());
    assert_eq!(tx.returned_ids(), vec![100]);
    assert!(tx.returning_ids().is_empty());
    let done_note = tx.summary().note();
    assert!(done_note.contains("returned to them"), "{done_note}");
}

#[test]
fn transit_parking_sets_transit_state_never_returned() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (target(10, 100), Some("Notes".into()), false),
            (target(11, 101), Some("Safari".into()), false),
        ],
    );
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.confirm_all_parked_in_transit(&[target(10, 100), target(11, 101)], 7)
        .unwrap();
    assert_eq!(tx.state(), EndDisplayState::Transit);
    assert!(tx.parked_in_place_transit);
    assert_eq!(tx.transit_display(), Some(7));
    assert_eq!(tx.transit_ids(), vec![100, 101]);
    assert!(tx.returned_ids().is_empty());
    let note = tx.summary().note();
    assert!(
        note.contains("2 handed-over windows wait on the Transit Display"),
        "{note}"
    );
}

#[test]
fn partial_failure_never_collapses_into_returned_or_transit_or_review() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        vec![review(200, "Login", Some(Disposition::Keep))],
        [
            (target(10, 100), Some("Notes".into()), false),
            (target(11, 101), Some("Field".into()), false),
            (target(12, 102), Some("Slack".into()), false),
        ],
    );
    tx.confirm_returned(100).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.confirm_transit(101, 9).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.fail(102, "window did not leave display").unwrap();

    assert_eq!(tx.state(), EndDisplayState::Failed);
    assert!(tx.is_settled());
    assert!(!tx.has_returning());
    let summary = tx.summary();
    assert_eq!(summary.returned, vec![100]);
    assert_eq!(summary.transit, vec![101]);
    assert_eq!(summary.transit_display, Some(9));
    assert_eq!(summary.review.len(), 1);
    assert_eq!(
        summary.failed,
        vec![FailedHandover {
            window_id: 102,
            app: Some("Slack".into()),
            reason: "window did not leave display".into(),
        }]
    );
    let note = summary.note();
    assert!(
        note.contains("1 handed-over window failed to return; see failed for details."),
        "{note}"
    );
    assert!(
        !note.contains("remains on the display"),
        "failure note must remain location-neutral across display removal and Transit failures: {note}"
    );
    assert!(
        note.contains("1 handed-over window returned to the user"),
        "{note}"
    );
    assert!(
        note.contains("1 handed-over window waits on the Transit Display"),
        "{note}"
    );
}

#[test]
fn review_wins_over_returned_and_transit_once_returns_settle() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        vec![
            review(200, "Safari", Some(Disposition::Keep)),
            review(201, "TextEdit", None),
        ],
        [
            (target(10, 100), Some("Notes".into()), false),
            (target(11, 101), Some("Mail".into()), false),
        ],
    );
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.confirm_returned(100).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.confirm_transit(101, 12).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Review);

    let summary = tx.summary();
    assert_eq!(summary.returned, vec![100]);
    assert_eq!(summary.transit, vec![101]);
    assert_eq!(summary.transit_display, Some(12));
    assert!(summary.failed.is_empty());
    let note = summary.note();
    assert!(note.contains("review its 2 windows"), "{note}");
    assert!(note.contains("1 had no disposition"), "{note}");
    assert!(note.contains("returned to them"), "{note}");
    assert!(note.contains("Transit Display"), "{note}");
}

#[test]
fn mixed_dock_returned_and_transit_without_review_reports_transit() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (target(10, 100), Some("DockWin".into()), false),
            (target(11, 101), Some("NormalWin".into()), false),
        ],
    );
    tx.confirm_returned(100).unwrap();
    tx.confirm_transit(101, 9).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Transit);
    assert!(!tx.parked_in_place_transit);
    assert_eq!(tx.returned_ids(), vec![100]);
    assert_eq!(tx.transit_ids(), vec![101]);
    let note = tx.summary().note();
    assert!(note.contains("Transit Display"), "{note}");
    assert!(
        note.contains("1 handed-over window returned to the user"),
        "{note}"
    );
}

#[test]
fn terminal_handovers_reject_overwrite_and_empty_failure_reason() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (target(10, 100), None, false),
            (target(11, 101), None, false),
            (target(12, 102), None, false),
        ],
    );
    assert_eq!(
        tx.fail(100, "   "),
        Err(TransitionError::EmptyFailureReason)
    );
    assert_eq!(
        tx.fail_all_returning(""),
        Err(TransitionError::EmptyFailureReason)
    );
    assert_eq!(
        tx.confirm_returned(999),
        Err(TransitionError::UnknownWindow { window: 999 })
    );

    tx.fail(100, "AX denied").unwrap();
    assert_eq!(
        tx.confirm_returned(100),
        Err(TransitionError::AlreadyTerminal {
            window: 100,
            current: HandoverReturnState::Failed {
                reason: "AX denied".into()
            },
        })
    );

    tx.confirm_transit(101, 9).unwrap();
    assert_eq!(
        tx.confirm_returned(101),
        Err(TransitionError::AlreadyTerminal {
            window: 101,
            current: HandoverReturnState::Transit { display: 9 },
        })
    );

    // Atomic batch parking refuses without modifying window 102 when 101 is terminal.
    assert!(
        tx.confirm_all_parked_in_transit(&[target(12, 102), target(11, 101)], 7)
            .is_err()
    );
    assert!(tx.handovers[&102].state.is_returning());

    tx.confirm_returned(102).unwrap();
    assert_eq!(
        tx.fail(102, "late failure"),
        Err(TransitionError::AlreadyTerminal {
            window: 102,
            current: HandoverReturnState::Returned,
        })
    );
    assert_eq!(tx.state(), EndDisplayState::Failed);
}

#[test]
fn fail_all_returning_only_fails_in_flight_windows() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (target(10, 100), None, false),
            (target(11, 101), None, false),
            (target(12, 102), None, true),
        ],
    );
    tx.confirm_returned(100).unwrap();
    let failed = tx.fail_all_returning("runner unavailable").unwrap();
    assert_eq!(failed, 2);
    assert_eq!(tx.returned_ids(), vec![100]);
    assert_eq!(tx.failed_handovers().len(), 2);
    assert_eq!(tx.state(), EndDisplayState::Failed);
}

#[test]
fn window_turn_deferral_handles_handoff_and_rollback() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (target(10, 100), Some("Notes".into()), true),
            (target(11, 101), Some("Mail".into()), false),
        ],
    );
    assert_eq!(tx.state(), EndDisplayState::Returning);
    // Window 101 gets claimed by a late Window Turn, then rolls back and returns home.
    tx.defer_for_turn(101).unwrap();
    assert_eq!(
        tx.handovers[&101].state,
        HandoverReturnState::Returning {
            deferred_for_turn: true
        }
    );
    // Window 100 moves to another live session via Window Turn: never reported as returned.
    tx.mark_handed_off(100).unwrap();
    assert!(tx.handed_off.contains(&100));
    assert!(!tx.returned_ids().contains(&100));
    assert_eq!(tx.state(), EndDisplayState::Returning);

    tx.begin_returning(101).unwrap();
    tx.confirm_returned(101).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returned);
    assert_eq!(tx.returned_ids(), vec![101]);
}

#[test]
fn closed_by_user_keeps_windows_for_review_and_never_auto_returns_handovers() {
    let tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::ClosedByUser,
        Some("s1".into()),
        vec![review(100, "Notes", None)],
        [(target(10, 100), Some("Notes".into()), false)],
    );
    assert!(tx.handovers.is_empty());
    assert_eq!(tx.state(), EndDisplayState::Review);
    assert!(tx.is_settled());
}

#[test]
fn registry_enforces_idempotency_session_isolation_and_spare_reuse_invalidation() {
    let mut reg = EndTransactions::new();
    let tx1 = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [(target(10, 100), Some("Notes".into()), false)],
    );
    assert!(reg.begin(tx1.clone()));
    // Duplicate begin for the same (display, lifetime) is a no-op.
    assert!(!reg.begin(tx1));
    assert!(reg.is_returning(7, 1));
    assert!(reg.idempotent_for_display(7, Some("s1"), false).is_some());
    assert!(reg.idempotent_for_display(7, Some("s2"), false).is_none());
    assert!(reg.idempotent_for_display(7, None, false).is_none());
    assert!(reg.idempotent_for_display(7, Some("s1"), true).is_none());

    reg.update(7, 1, |tx| {
        tx.confirm_all_parked_in_transit(&[target(10, 100)], 7)
    })
    .unwrap();
    assert!(!reg.is_returning(7, 1));
    let parked = reg.idempotent_for_display(7, Some("s1"), true).unwrap();
    assert_eq!(parked.state(), EndDisplayState::Transit);

    // Adopting a new live display on id 7 clears latest_by_display so a later
    // ClosedByUser end cannot resurrect lifetime 1's Finished transaction.
    reg.clear_latest_for_display(7);
    assert!(reg.idempotent_for_display(7, Some("s1"), false).is_none());
    assert!(reg.idempotent_for_display(7, Some("s1"), true).is_none());
    // Lifetime-keyed lookup still finds lifetime 1 until evicted.
    assert_eq!(reg.get(7, 1).unwrap().state(), EndDisplayState::Transit);

    let tx2 = EndDisplayTransaction::new(
        7,
        2,
        EndReason::ClosedByUser,
        Some("s1".into()),
        vec![review(200, "Safari", None)],
        Vec::new(),
    );
    assert!(reg.begin(tx2));
    // Non-Finished reason is never replayed by idempotent end_display.
    assert!(reg.idempotent_for_display(7, Some("s1"), false).is_none());
}

#[test]
fn registry_never_evicts_active_returning_transactions_even_past_keep_cap() {
    let mut reg = EndTransactions::new();
    let keep = u64::try_from(KEEP).unwrap();
    let total_active = keep + 16;

    for lt in 1..=total_active {
        let display = u32::try_from(lt).unwrap();
        assert!(reg.begin(EndDisplayTransaction::new(
            display,
            lt,
            EndReason::Finished,
            Some("s".into()),
            Vec::new(),
            [(target(10, u32::try_from(1000 + lt).unwrap()), None, false)],
        )));
    }

    assert_eq!(reg.active_len(), usize::try_from(total_active).unwrap());
    assert_eq!(reg.settled_len(), 0);
    // Every active transaction keeps sweep protection and idempotent lookup.
    for lt in 1..=total_active {
        let display = u32::try_from(lt).unwrap();
        assert!(reg.is_returning(display, lt), "active ({display}, {lt})");
        assert!(
            reg.idempotent_for_display(display, Some("s"), false)
                .is_some(),
            "idempotent ({display}, {lt})"
        );
    }

    // Adding settled entries beyond KEEP trims settled history only, never active.
    for offset in 1..=(keep + 5) {
        let lt = total_active + offset;
        let display = u32::try_from(lt).unwrap();
        assert!(reg.begin(EndDisplayTransaction::new(
            display,
            lt,
            EndReason::Finished,
            Some("s".into()),
            Vec::new(),
            Vec::new(),
        )));
    }
    assert_eq!(reg.active_len(), usize::try_from(total_active).unwrap());
    assert_eq!(reg.settled_len(), KEEP);
    assert!(reg.is_returning(1, 1));
    assert!(
        reg.get(u32::try_from(total_active + 1).unwrap(), total_active + 1)
            .is_none()
    );

    // Settling all active transactions transitions them into the bounded settled cap.
    for lt in 1..=total_active {
        let display = u32::try_from(lt).unwrap();
        let window = u32::try_from(1000 + lt).unwrap();
        reg.update(display, lt, |tx| tx.confirm_returned(window))
            .unwrap();
    }
    assert_eq!(reg.active_len(), 0);
    assert_eq!(reg.settled_len(), KEEP);
    assert!(reg.get(1, 1).is_none());
    assert!(
        reg.get(u32::try_from(total_active).unwrap(), total_active)
            .is_some()
    );
}

#[test]
fn failure_note_is_location_neutral_for_removed_display_and_transit_failures() {
    let mut removed_tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s".into()),
        Vec::new(),
        [(target(10, 100), Some("Notes".into()), false)],
    );
    removed_tx
        .fail(100, "display was removed before handover return completed")
        .unwrap();
    let note = removed_tx.summary().note();
    assert!(
        note.contains("failed to return; see failed for details"),
        "{note}"
    );
    assert!(!note.contains("on the display"), "{note}");

    let mut partial_returning = EndDisplayTransaction::new(
        7,
        2,
        EndReason::Finished,
        Some("s".into()),
        Vec::new(),
        [
            (target(10, 100), Some("Notes".into()), false),
            (target(11, 101), Some("Mail".into()), false),
        ],
    );
    partial_returning
        .fail(100, "window did not leave the Transit Display")
        .unwrap();
    let partial_note = partial_returning.summary().note();
    assert!(partial_note.contains("still returning"), "{partial_note}");
    assert!(
        partial_note.contains("1 handed-over window failed to return; see failed for details."),
        "{partial_note}"
    );
    assert!(!partial_note.contains("on the display"), "{partial_note}");
}

fn bucket_ids(tx: &EndDisplayTransaction) -> (Vec<WindowId>, Vec<WindowId>) {
    (
        tx.review_windows.iter().map(|r| r.window_id).collect(),
        tx.handovers.keys().copied().collect(),
    )
}

#[test]
fn a_tracked_handover_leaves_the_review_windows() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        vec![review(10, "Preview", None), review(11, "Login", None)],
        [(target(1, 20), Some("Preview".into()), false)],
    );
    tx.track_deferred_handover(target(1, 10), Some("Preview".into()));
    assert_eq!(bucket_ids(&tx), (vec![11], vec![10, 20]));

    // Tracked again, returning or settled, the buckets stay apart.
    tx.track_deferred_handover(target(1, 10), None);
    tx.begin_returning(10).unwrap();
    tx.confirm_returned(20).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returning);
    tx.fail(10, "the panel stayed").unwrap();
    tx.track_deferred_handover(target(1, 10), None);
    assert_eq!(bucket_ids(&tx), (vec![11], vec![10, 20]));
    let summary = tx.summary();
    assert_eq!(summary.state, EndDisplayState::Failed);
    assert_eq!(summary.failed[0].app.as_deref(), Some("Preview"));
    assert_eq!(
        summary
            .review
            .iter()
            .map(|r| r.window_id)
            .collect::<Vec<_>>(),
        vec![11]
    );
}

#[test]
fn a_returned_panel_leaves_no_window_in_review() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        None,
        vec![review(10, "Preview", None)],
        [(target(1, 20), Some("Preview".into()), false)],
    );
    tx.track_deferred_handover(target(1, 10), Some("Preview".into()));
    tx.confirm_returned(20).unwrap();
    tx.confirm_returned(10).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Returned);
    assert_eq!(tx.returned_ids(), vec![10, 20]);
}

#[test]
fn a_display_the_user_closed_keeps_its_review_windows() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::ClosedByUser,
        None,
        vec![review(10, "Preview", None)],
        Vec::new(),
    );
    tx.track_deferred_handover(target(1, 10), Some("Preview".into()));
    assert_eq!(bucket_ids(&tx), (vec![10], vec![]));
}

#[test]
fn a_released_window_is_for_review_again() {
    let mut tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        None,
        vec![review(10, "Preview", None)],
        [(target(1, 20), Some("Preview".into()), false)],
    );
    let before = tx.clone();
    tx.track_deferred_handover(target(1, 10), Some("Preview".into()));
    tx.release(review(10, "Preview", None)).unwrap();
    assert_eq!(tx, before);
    // One the end didn't list is for review from now on.
    let late = || review(11, "Preview", None);
    tx.track_deferred_handover(target(1, 11), None);
    tx.release(late()).unwrap();
    assert_eq!(tx.review_windows, [review(10, "Preview", None), late()]);
    assert!(tx.release(late()).is_err());
    // Listed once, and a tracked or settled one isn't.
    tx.add_review(late());
    tx.add_review(review(20, "Notes", None));
    assert_eq!(tx.review_windows.len(), 2);
    tx.fail(20, "stayed").unwrap();
    assert!(tx.release(review(20, "Notes", None)).is_err());
    assert_eq!(tx.failed_handovers().len(), 1);
}
