use super::tests::{PID, observed};
use super::*;
use agent_screen_model::claims::Claims;
use std::cell::RefCell;

fn two_origins() -> [Origin; 2] {
    [1, 2].map(|window| Origin {
        window,
        point: CGPoint::new(-800.0, -500.0),
    })
}

fn claimed_pair(origins: &[Origin; 2]) -> (RefCell<Claims>, Vec<(u32, u64)>) {
    let mut claims = Claims::new();
    claims.add_display(3);
    for o in origins {
        claims.begin_move(o.window);
        claims.claim(o.window, 3);
    }
    let expected = origins
        .iter()
        .map(|o| claims.live_claim(o.window).expect("live claim"))
        .collect();
    (RefCell::new(claims), expected)
}

#[test]
fn released_claim_until_move_ends_blocks_batch_submission_and_resize() {
    let origins = two_origins();

    // 1. Concurrent release before submission transitions window 1 to
    // UntilMoveEnds: display_of still returns Some(3), yet live_claim blocks
    // both batch submission and fallback movement for window 1.
    let (claims, expected) = claimed_pair(&origins);
    assert!(claims.borrow_mut().release(1));
    assert_eq!(claims.borrow().display_of(1), Some(3));
    assert_eq!(claims.borrow().live_claim(1), None);
    let mut ax_called = Vec::new();
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_, _| unreachable!("batch must not submit when a claim is UntilMoveEnds"),
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            ax_called.push(origins[i].window);
            Ok(())
        },
    );
    assert_eq!(ax_called, vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );

    // 2. Concurrent release during native ownership checks fails the pre-commit
    // callback so the transaction is discarded instead of committed.
    let (claims, expected) = claimed_pair(&origins);
    let mut committed = false;
    let mut ax_called = Vec::new();
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_moves, can_commit| {
            assert!(claims.borrow_mut().release(1));
            assert_eq!(claims.borrow().display_of(1), Some(3));
            if !can_commit() {
                return false;
            }
            committed = true;
            true
        },
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            ax_called.push(origins[i].window);
            Ok(())
        },
    );
    assert!(!committed);
    assert_eq!(ax_called, vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );

    // 3. Concurrent release after commit and before post-move resize blocks
    // resize for the released window without failing the still-claimed sibling.
    let (claims, expected) = claimed_pair(&origins);
    let resized = RefCell::new(Vec::new());
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_, can_commit| can_commit(),
        |i| {
            if i == 0 {
                assert!(claims.borrow_mut().release(1));
                assert_eq!(claims.borrow().display_of(1), Some(3));
                assert_eq!(claims.borrow().live_claim(1), None);
            }
            Some(observed(origins[i].window))
        },
        |i, _| {
            resized.borrow_mut().push(origins[i].window);
            Ok(())
        },
        |_| unreachable!(),
    );
    assert_eq!(*resized.borrow(), vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
}

#[test]
fn same_display_release_and_reclaim_rejects_stale_serial_fallback() {
    let origins = two_origins();

    // 1. Same-display release + reclaim between batch failure and serial
    // fallback AX write changes the claim generation even though the display
    // stays 3, rejecting the stale AX write while a nested move on window 2
    // keeps its original claim generation valid.
    let (claims, expected) = claimed_pair(&origins);
    let mut ax_writes = Vec::new();
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_, _| {
            let mut guard = claims.borrow_mut();
            assert!(guard.release(1));
            guard.claim(1, 3);
            let reclaimed = guard.live_claim(1).expect("reclaimed on same display");
            assert_eq!(reclaimed.0, 3);
            assert_ne!(reclaimed.1, expected[0].1);
            false
        },
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            let id = origins[i].window;
            claims.borrow_mut().begin_move(id);
            let allowed = claims.borrow().live_claim(id) == Some(expected[i]);
            if allowed {
                ax_writes.push(id);
            }
            claims.borrow_mut().end_move(id);
            if allowed {
                Ok(())
            } else {
                Err(MoveError::Cancelled)
            }
        },
    );
    assert_eq!(ax_writes, vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );

    // 2. Same-display release + reclaim mid-serial-fallback (after entering
    // fallback, before AXPosition) aborts the stale write via exact generation
    // check inside the write guard.
    let (claims, expected) = claimed_pair(&origins);
    let mut ax_writes = Vec::new();
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_, _| false,
        |_| unreachable!(),
        |_, _| unreachable!(),
        |i| {
            let id = origins[i].window;
            claims.borrow_mut().begin_move(id);
            if i == 0 {
                let mut guard = claims.borrow_mut();
                assert!(guard.release(1));
                guard.claim(1, 3);
            }
            let allowed = claims.borrow().live_claim(id) == Some(expected[i]);
            if allowed {
                ax_writes.push(id);
            }
            claims.borrow_mut().end_move(id);
            if allowed {
                Ok(())
            } else {
                Err(MoveError::Cancelled)
            }
        },
    );
    assert_eq!(ax_writes, vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
}

#[test]
fn same_display_release_and_reclaim_rejects_stale_resize() {
    let origins = two_origins();
    let (claims, expected) = claimed_pair(&origins);
    let resized = RefCell::new(Vec::new());
    let outcome = place(
        Batch {
            pid: PID,
            origins: &origins,
        },
        &|| true,
        |i| claims.borrow().live_claim(origins[i].window) == Some(expected[i]),
        |_, can_commit| can_commit(),
        |i| {
            if i == 0 {
                let mut guard = claims.borrow_mut();
                assert!(guard.release(1));
                guard.claim(1, 3);
                assert_eq!(guard.live_claim(1).map(|(d, _)| d), Some(3));
                assert_ne!(guard.live_claim(1), Some(expected[0]));
            }
            Some(observed(origins[i].window))
        },
        |i, _| {
            resized.borrow_mut().push(origins[i].window);
            Ok(())
        },
        |_| unreachable!(),
    );
    assert_eq!(*resized.borrow(), vec![2]);
    assert_eq!(
        outcome,
        MoveAllOutcome {
            moved: vec![2],
            failed: 1,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        }
    );
}

#[test]
fn partial_claim_failure_returns_terminal_done_instead_of_fallback() {
    let origins = two_origins();
    let claim_on = |claims: &RefCell<Claims>, window: u32, display: u32| -> ClaimedMove {
        let mut guard = claims.borrow_mut();
        guard.claim(window, display);
        let (d, generation) = guard.live_claim(window).expect("live claim");
        ClaimedMove::Claim {
            display: d,
            generation,
        }
    };

    // 1. Partial provider failure (window 1 claimed, window 2 refused) returns
    // Done with failed count, never NotApplicable (so placement.rs will not
    // run unguarded serial reclaim).
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.begin_move(1);
    claims.begin_move(2);
    let claims = RefCell::new(claims);
    let result = claim_batch_with(
        &origins,
        &|| true,
        |w| {
            if w == 1 {
                Ok(claim_on(&claims, 1, 3))
            } else {
                Err("OmniWM refused window 2".into())
            }
        },
        |w| claims.borrow().live_claim(w),
    );
    assert_eq!(
        result,
        ClaimedBatch::Done(MoveAllOutcome {
            moved: vec![],
            failed: 2,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        })
    );

    // 2. Partial ClaimedMove::Leave after window 1 was claimed also terminates
    // with Done rather than falling back.
    let result = claim_batch_with(
        &origins,
        &|| true,
        |w| {
            if w == 1 {
                Ok(ClaimedMove::Claim {
                    display: 3,
                    generation: 1,
                })
            } else {
                Ok(ClaimedMove::Leave)
            }
        },
        |w| claims.borrow().live_claim(w),
    );
    assert_eq!(
        result,
        ClaimedBatch::Done(MoveAllOutcome {
            moved: vec![],
            failed: 2,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        })
    );

    // 3. Concurrent release of window 1 (UntilMoveEnds) during window 2's
    // claim confirmation fails post-confirmation validation and returns Done.
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.begin_move(1);
    claims.begin_move(2);
    let claims = RefCell::new(claims);
    let result = claim_batch_with(
        &origins,
        &|| true,
        |w| {
            let claimed = claim_on(&claims, w, 3);
            if w == 2 {
                let mut guard = claims.borrow_mut();
                assert!(guard.release(1));
                assert_eq!(guard.display_of(1), Some(3));
            }
            Ok(claimed)
        },
        |w| claims.borrow().live_claim(w),
    );
    assert_eq!(
        result,
        ClaimedBatch::Done(MoveAllOutcome {
            moved: vec![],
            failed: 2,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        })
    );

    // 4. First-window confirmation failure returns terminal Done; first-window
    // ClaimedMove::Leave (unclaimed target display, zero claims taken) is the
    // only NotApplicable case.
    assert_eq!(
        claim_batch_with(
            &origins,
            &|| true,
            |_| Err("timed out".into()),
            |_| unreachable!()
        ),
        ClaimedBatch::Done(MoveAllOutcome {
            moved: vec![],
            failed: 2,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        })
    );
    assert_eq!(
        claim_batch_with(
            &origins,
            &|| true,
            |_| Ok(ClaimedMove::Leave),
            |_| unreachable!()
        ),
        ClaimedBatch::NotApplicable
    );
}

#[test]
fn same_display_reclaim_during_confirmation_returns_terminal_done_without_writes() {
    let origins = two_origins();
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.begin_move(1);
    claims.begin_move(2);
    let claims = RefCell::new(claims);
    let mut original_gen_1 = None;

    // Window 1's claim_generation is captured atomically when window 1 is
    // claimed. During window 2's confirmation wait, window 1 is released and
    // reclaimed on the SAME display 3 (new generation). Post-confirmation
    // validation detects the mismatch and terminates as BatchResult::Done with
    // zero native or AX writes.
    let claimed = claim_batch_with(
        &origins,
        &|| true,
        |w| {
            let claimed = {
                let mut guard = claims.borrow_mut();
                guard.claim(w, 3);
                let (display, generation) = guard.live_claim(w).expect("live claim");
                ClaimedMove::Claim {
                    display,
                    generation,
                }
            };
            if w == 1 {
                original_gen_1 = Some(claimed);
            } else {
                let mut guard = claims.borrow_mut();
                assert!(guard.release(1));
                guard.claim(1, 3);
                let replaced = guard.live_claim(1).expect("reclaimed on same display");
                assert_eq!(replaced.0, 3);
                assert_ne!(
                    Some(ClaimedMove::Claim {
                        display: replaced.0,
                        generation: replaced.1,
                    }),
                    original_gen_1
                );
            }
            Ok(claimed)
        },
        |w| claims.borrow().live_claim(w),
    );
    let result = match claimed {
        ClaimedBatch::Ready { display, expected } => BatchResult::Done(place(
            Batch {
                pid: PID,
                origins: &origins,
            },
            &|| true,
            |i| claims.borrow().live_claim(origins[i].window) == Some((display, expected[i])),
            |_, _| unreachable!("native transaction must not run after reclaim during confirm"),
            |_| unreachable!(),
            |_, _| unreachable!("AX resize must not run after reclaim during confirm"),
            |_| unreachable!("AX fallback must not run after reclaim during confirm"),
        )),
        ClaimedBatch::NotApplicable => BatchResult::NotApplicable,
        ClaimedBatch::Done(outcome) => BatchResult::Done(outcome),
    };
    assert_eq!(
        result,
        BatchResult::Done(MoveAllOutcome {
            moved: vec![],
            failed: 2,
            unmade: 0,
            undescribed: 0,
            unapproved: 0,
            cancelled: false,
        })
    );
}
