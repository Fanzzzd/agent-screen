use super::*;
use std::cell::Cell;
use std::time::Instant;

pub(super) const PID: i32 = 42;

pub(super) fn observed(id: u32) -> (Listed, Rect) {
    let bounds = Rect::new(-800.0, -500.0, 600.0, 400.0);
    (
        Listed {
            window: id,
            pid: PID,
            layer: 0,
            alpha: 1.0,
            bounds,
        },
        bounds,
    )
}

#[test]
fn single_window_never_submits_or_verifies() {
    let origin = Origin {
        window: 1,
        point: CGPoint::new(-800.0, -500.0),
    };
    let mut attempts = 0;
    let outcome = place(
        Batch {
            pid: PID,
            origins: &[origin],
        },
        &|| true,
        |_| true,
        |_, _| unreachable!(),
        |_| unreachable!(),
        |_, _| unreachable!(),
        |_| {
            attempts += 1;
            Err(MoveError::Rejected)
        },
    );
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
    assert_eq!(attempts, 1);
}

#[test]
fn preflight_requires_a_matching_owner_standard_layer_and_consistent_frame() {
    let display = Rect::new(-1000.0, -600.0, 1000.0, 600.0);
    let (listed, frame) = observed(1);
    assert!(destination(PID + 1, display, listed, frame).is_none());
    assert!(
        destination(
            PID,
            display,
            Listed {
                layer: 101,
                ..listed
            },
            frame
        )
        .is_none()
    );
    assert!(destination(PID, display, listed, frame.offset(1.0, 0.0)).is_none());
    assert!(
        destination(
            PID,
            display,
            Listed {
                window: 0,
                ..listed
            },
            frame
        )
        .is_none()
    );
    assert_eq!(
        destination(PID, display, listed, frame).map(|o| o.point),
        Some(CGPoint::new(-800.0, -500.0))
    );
    let oversized = Rect::new(0.0, 0.0, 1400.0, 1200.0);
    let large = Listed {
        bounds: oversized,
        ..listed
    };
    assert_eq!(
        destination(PID, display, large, oversized).map(|o| o.point),
        Some(CGPoint::new(-960.0, -560.0))
    );
    assert_eq!(
        fitted_frame(display, CGSize::new(1400.0, 1200.0)),
        Rect::new(-960.0, -560.0, 920.0, 520.0)
    );
}

#[test]
fn verification_rejects_owner_or_id_changes_and_requires_both_positions() {
    let origin = Origin {
        window: 1,
        point: CGPoint::new(-800.0, -500.0),
    };
    let (listed, frame) = observed(1);
    assert!(!confirmed(PID + 1, &origin, listed, frame));
    assert!(!confirmed(PID, &origin, observed(2).0, frame));
    assert!(!confirmed(
        PID,
        &origin,
        Listed { layer: 1, ..listed },
        frame
    ));
    let old = frame.offset(0.0, -1.0);
    assert!(!confirmed(
        PID,
        &origin,
        Listed {
            bounds: old,
            ..listed
        },
        frame
    ));
    assert!(!confirmed(PID, &origin, listed, old));
    assert!(!confirmed(PID, &origin, listed, Rect::default()));
    assert!(confirmed(PID, &origin, listed, frame.offset(0.5, -0.5)));
}

#[test]
fn one_submission_for_three_origins_retries_only_unconfirmed_windows() {
    let origins = [1, 2, 3].map(|window| Origin {
        window,
        point: CGPoint::new(-800.0, -500.0),
    });
    let mut submissions = Vec::new();
    let mut writes = Vec::new();
    let mut run = |batch: bool, frames: [Option<(Listed, Rect)>; 3]| {
        let outcome = place(
            Batch {
                pid: PID,
                origins: &origins,
            },
            &|| true,
            |_| true,
            |moves, can_commit| {
                assert!(can_commit());
                if batch {
                    submissions.push(moves.len());
                }
                batch
            },
            |i| frames[i],
            |_, frame| {
                if frame == observed(1).1 {
                    Ok(())
                } else {
                    Err(MoveError::Rejected)
                }
            },
            |i| {
                writes.push(origins[i].window);
                Err(MoveError::Rejected)
            },
        );
        (
            outcome,
            std::mem::take(&mut submissions),
            std::mem::take(&mut writes),
        )
    };
    let all = [1, 2, 3].map(|id| Some(observed(id)));
    assert_eq!(
        run(false, all),
        (
            MoveAllOutcome {
                moved: vec![],
                failed: 3,
                unmade: 0,
                undescribed: 0,
                unapproved: 0,
                cancelled: false,
            },
            vec![],
            vec![1, 2, 3]
        )
    );
    assert_eq!(
        run(true, all),
        (
            MoveAllOutcome {
                moved: vec![1, 2, 3],
                failed: 0,
                unmade: 0,
                undescribed: 0,
                unapproved: 0,
                cancelled: false,
            },
            vec![3],
            vec![]
        )
    );
    let mut stale = observed(2);
    stale.1.x += 50.0;
    assert_eq!(
        run(true, [all[0], Some(stale), None]),
        (
            MoveAllOutcome {
                moved: vec![1],
                failed: 2,
                unmade: 0,
                undescribed: 0,
                unapproved: 0,
                cancelled: false,
            },
            vec![3],
            vec![2, 3]
        )
    );
    assert_eq!(
        run(true, [None; 3]),
        (
            MoveAllOutcome {
                moved: vec![],
                failed: 3,
                unmade: 0,
                undescribed: 0,
                unapproved: 0,
                cancelled: false,
            },
            vec![3],
            vec![1, 2, 3]
        )
    );
}

#[test]
fn cancellation_stops_immediately_while_internal_guard_failure_retries() {
    let origins = [1, 2, 3].map(|window| Origin {
        window,
        point: CGPoint::new(-800.0, -500.0),
    });

    // Caller already invalid before submission: never submits or touches windows.
    let before = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| false,
        |_| true,
        |_, _| unreachable!(),
        |_| unreachable!(),
        |_, _| unreachable!(),
        |_| unreachable!(),
    );
    assert!(before.cancelled);
    assert!(before.moved.is_empty());

    // An internal guard cancellation (e.g. layout drift) while still_valid is
    // true counts as a per-window failure rather than aborting placement.
    let mut writes = Vec::new();
    let drift = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |_| true,
        |_, _| false,
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            writes.push(origins[i].window);
            if i == 0 {
                Err(MoveError::Cancelled)
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(
        drift,
        MoveAllOutcome {
            moved: vec![2, 3],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
    assert_eq!(writes, vec![1, 2, 3]);

    // Caller invalidating mid-pass cancels and skips remaining windows.
    let valid = Cell::new(true);
    let mut seen = Vec::new();
    let mid = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| valid.get(),
        |_| true,
        |_, _| false,
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            seen.push(origins[i].window);
            if i == 1 {
                valid.set(false);
                return Err(MoveError::Cancelled);
            }
            Ok(())
        },
    );
    assert_eq!(
        mid,
        MoveAllOutcome {
            moved: vec![1],
            failed: 0,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: true,
        }
    );
    assert_eq!(seen, vec![1, 2]);
}

#[test]
fn cancellation_between_ownership_checks_and_commit_discards_transaction() {
    let origins = [1, 2].map(|window| Origin {
        window,
        point: CGPoint::new(-800.0, -500.0),
    });
    let valid = Cell::new(true);
    let mut ownership_checked = false;
    let mut committed = false;
    let mut discarded = false;
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| valid.get(),
        |_| true,
        |_moves, can_commit| {
            ownership_checked = true;
            // Takeover or display termination fires after ownership checks and
            // before SLSTransactionCommit.
            valid.set(false);
            if !can_commit() {
                discarded = true;
                return false;
            }
            committed = true;
            true
        },
        |_| unreachable!(),
        |_, _| unreachable!(),
        |_| unreachable!(),
    );
    assert!(ownership_checked);
    assert!(discarded);
    assert!(!committed);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![],
            failed: 0,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: true,
        }
    );
}

#[test]
fn c_commit_check_trampoline_handles_null_bool_and_panic() {
    fn call_check<F: Fn() -> bool>(f: &F) -> bool {
        check_commit::<F>(std::ptr::from_ref(f).cast_mut().cast())
    }
    let allow = || true;
    let deny = || false;
    let boom = || -> bool { panic!("simulated callback panic") };
    assert!(!check_commit::<fn() -> bool>(std::ptr::null_mut()));
    assert!(call_check(&allow));
    assert!(!call_check(&deny));
    assert!(!call_check(&boom));
}

#[test]
fn claim_not_applied_stops_when_confirm_deadline_elapsed() {
    let origins = [1, 2, 3].map(|window| Origin {
        window,
        point: CGPoint::new(-800.0, -500.0),
    });
    let _budget = claims::confirm_before(Instant::now());
    let mut seen = Vec::new();
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |_| true,
        |_, _| false,
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            seen.push(origins[i].window);
            Err(MoveError::ClaimNotApplied("timed out".into()))
        },
    );
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
    assert_eq!(seen, vec![1]);
}
