use super::{
    Cell, FocusOutcome, FocusedSample, WindowPlacement, check_and_restore_with,
    check_and_restore_with_history,
};

#[test]
fn refresh_keeps_the_guards_history() {
    // 7. Refreshing an existing guard (`FocusGuard::refresh`) preserves the
    // existing `activity_since` baseline, `user_windows_before` snapshot,
    // `current_user_window`, and theft/ambiguity history across a trailing
    // caret write instead of recapturing.
    let original_at = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(5))
        .expect("monotonic clock exceeds 5s");
    let existing = super::super::FocusGuard {
        beside: super::super::Beside {
            target: super::super::WindowTarget {
                pid: 1,
                window_id: 99,
            },
            focused: 10,
        },
        current_user_window: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(20)),
        agent_host: None,
        user_windows_before: vec![10, 20],
        activity_since: original_at,
        last_read_started: std::sync::Arc::new(std::sync::Mutex::new(original_at)),
        capture_ambiguous: false,
        known_stolen_new: std::sync::Arc::new(std::sync::Mutex::new(vec![88])),
        known_ambiguous_new: std::sync::Arc::new(std::sync::Mutex::new(vec![77])),
    };
    let mut slot = Some(existing);
    super::super::FocusGuard::refresh(
        &mut slot,
        super::super::Beside {
            target: super::super::WindowTarget {
                pid: 1,
                window_id: 99,
            },
            focused: 10,
        },
    );
    let kept = slot.as_ref().unwrap();
    assert_eq!(kept.activity_since, original_at);
    assert_eq!(kept.user_windows_before, vec![10, 20]);
    assert_eq!(
        kept.current_user_window
            .load(std::sync::atomic::Ordering::Relaxed),
        20
    );
    assert_eq!(*kept.known_stolen_new.lock().unwrap(), vec![88]);
    assert_eq!(*kept.known_ambiguous_new.lock().unwrap(), vec![77]);
    assert_eq!(
        super::super::resolve_capture_live((None, false), None, 10),
        (10, true)
    );
}

#[test]
fn unlisted_new_window_after_input_is_ambiguous() {
    // 8. New `Unlisted` (or `standard: None`) window X (77) opened after
    // earlier user input (`ActedBefore`, `acted_during_read = false`) and
    // classified `Unknown`, followed by agent window (99) on confirmation
    // read: must record X in `known_ambiguous_new`, set ambiguity, and
    // refuse restoration (`Unknown`) instead of raising stale A (10).
    for placement in [
        WindowPlacement::Unlisted,
        WindowPlacement::UserDisplay { standard: None },
    ] {
        let mut stolen_u = Vec::new();
        let mut ambiguous_u = Vec::new();
        let samples_u = [
            FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out_u = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_u,
            &mut ambiguous_u,
            || {
                let i = idx.get().min(samples_u.len() - 1);
                idx.set(i + 1);
                samples_u[i]
            },
            |w| {
                if w == 77 {
                    placement
                } else {
                    WindowPlacement::AgentDisplay
                }
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_u, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());
        assert!(ambiguous_u.contains(&77));
    }
}

#[test]
fn input_while_checking_placement_keeps_b_uncommitted() {
    // 9. Calm read of existing B (20), then user input lands while checking
    // B's placement and focus leaves B for agent window (99)
    // (`acted_since_prev = true`, `acted_during_read = false`): must NOT
    // commit B as `active_user` or raise abandoned B over a newer window C.
    let placement_input = [
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(99),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: true,
        },
    ];
    let idx = Cell::new(0usize);
    let mut raised = Vec::new();
    let out_p = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(placement_input.len() - 1);
            idx.set(i + 1);
            placement_input[i]
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |_| true,
    );
    assert_eq!(out_p, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn input_while_waiting_on_make_main_if_refuses_restoration() {
    // 10. Calm initial theft (99), then user input lands while waiting on
    // `make_main_if` before `allowed()` reads (99) again
    // (`acted_since_prev = true`): must refuse restoration (`Unknown`).
    let wait_input = [
        FocusedSample {
            window: Some(99),
            acted_before: false,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(99),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: true,
        },
    ];
    let idx = Cell::new(0usize);
    let mut raised = Vec::new();
    let out_w = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(wait_input.len() - 1);
            idx.set(i + 1);
            wait_input[i]
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |_| true,
    );
    assert_eq!(out_w, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn input_while_waiting_on_a_new_dialog_keeps_ambiguity() {
    // 11. Calm initial theft (99), then user input lands while waiting on
    // `make_main_if` before `allowed()` reads a newly discovered agent
    // dialog (88) twice (`sample.acted_since_prev = true`,
    // `after.acted_since_prev = false`): must keep ambiguity and refuse
    // raising stale A (10).
    let wait_new_dialog = [
        FocusedSample {
            window: Some(99),
            acted_before: false,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(88),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: true,
        },
        FocusedSample {
            window: Some(88),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
    ];
    let idx = Cell::new(0usize);
    let mut raised = Vec::new();
    let out_nd = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(wait_new_dialog.len() - 1);
            idx.set(i + 1);
            wait_new_dialog[i]
        },
        |w| {
            if w == 88 {
                WindowPlacement::UserDisplay {
                    standard: Some(false),
                }
            } else {
                WindowPlacement::AgentDisplay
            }
        },
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |_| true,
    );
    assert_eq!(out_nd, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn post_watch_sample_carries_input_from_the_guard() {
    // 12. Post-watch first sample carries `acted_since_prev = true` from
    // the guard's persisted `last_read_started`: if user switched A -> B
    // during the watch and a delayed theft landed on AGENT (99) before the
    // post-watch check, the check refuses raising stale A (10).
    let mut raised = Vec::new();
    let out_pw = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || FocusedSample {
            window: Some(99),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: true,
        },
        |_| WindowPlacement::AgentDisplay,
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |_| true,
    );
    assert_eq!(out_pw, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn post_watch_check_restores_b_over_a_delayed_window() {
    // 13. Post-watch check after Check 1 calmly accepted A -> B (advancing
    // `activity_since` to Check 1's confirmation read): a delayed
    // agent-opened standard window X (77) arriving with ZERO further input
    // (`acted_before = false`, `acted_since_prev = false`) is classified as
    // `Stolen(77)` and restores B (20) rather than adopting X.
    let mut raised = Vec::new();
    let out_delayed = check_and_restore_with(
        20,
        99,
        None,
        &[10, 20],
        false,
        || FocusedSample {
            window: Some(77),
            acted_before: false,
            acted_during_read: false,
            acted_since_prev: false,
        },
        |w| {
            if w == 77 {
                WindowPlacement::UserDisplay {
                    standard: Some(true),
                }
            } else {
                WindowPlacement::AgentDisplay
            }
        },
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |w| w == 20,
    );
    assert_eq!(
        out_delayed,
        Err(FocusOutcome::Stolen {
            took: 77,
            restored: true,
            user_window: 20,
        })
    );
    assert_eq!(raised, vec![20]);
}

#[test]
fn capture_baseline_stays_after_input_for_new_standard_windows() {
    // 14. Immutable capture baseline + Unknown for brand-new standard windows
    // after ANY user input since capture:
    // (a) After a user switch A -> B (with or without a Cmd+N before retry,
    //     during placement lookup, or during watch), `activity_since` remains
    //     `captured_at`, so a brand-new standard window X (77) during watch
    //     sees `acted_before = true` and resolves to `Err(FocusOutcome::Unknown)`:
    //     it NEVER raises B over a user's Cmd+N window AND NEVER silently
    //     accepts a delayed agent-opened standard window as `Ok(UserSwitched)`.
    let mut stolen_14 = Vec::new();
    let mut ambiguous_14 = Vec::new();
    let mut raised = Vec::new();
    let out_14 = check_and_restore_with_history(
        20,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_14,
        &mut ambiguous_14,
        || FocusedSample {
            window: Some(77),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |w| w == 20,
    );
    assert_eq!(out_14, Err(FocusOutcome::Unknown { user_window: 20 }));
    assert!(raised.is_empty());
    assert!(ambiguous_14.contains(&77));
}

#[test]
fn kept_check_with_input_does_not_advance_the_read_start() {
    // 15. Intervening `Kept` check with `acted_since_prev: true` must NOT
    // advance `last_read_started`, AND a subsequent known-agent check with
    // `acted_before: true` (even if `acted_since_prev: false`) must NOT
    // raise stale A over an in-flight user window switch B.
    let t0 = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(2))
        .expect("monotonic clock exceeds 2s");
    let t1 = std::time::Instant::now();
    let mut last = t0;
    super::super::advance_last_read_started(&mut last, t1, true, false);
    assert_eq!(last, t0, "acted_since_prev must keep previous baseline");
    super::super::advance_last_read_started(&mut last, t1, false, true);
    assert_eq!(last, t0, "acted_during_read must keep previous baseline");
    super::super::advance_last_read_started(&mut last, t1, false, false);
    assert_eq!(
        last, t1,
        "calm read with no user input may advance baseline"
    );

    let mut stolen_15 = Vec::new();
    let mut ambiguous_15 = Vec::new();
    // Check 1: user clicked B during AXValue readback, AX still reads A -> Kept.
    let out_15a = check_and_restore_with_history(
        10,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_15,
        &mut ambiguous_15,
        || FocusedSample {
            window: Some(10),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: true,
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |_, _| panic!("Kept must not restore"),
        |_| true,
    );
    assert_eq!(out_15a, Ok(None));
    // Check 2: B settled and trailing caret write stole focus to AGENT (99).
    // Even if `acted_since_prev` were false, preserved `acted_before: true`
    // refuses raising stale A (10).
    let mut raised = Vec::new();
    let out_15b = check_and_restore_with_history(
        10,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_15,
        &mut ambiguous_15,
        || FocusedSample {
            window: Some(99),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        |_| WindowPlacement::AgentDisplay,
        |w, allowed| {
            if allowed() {
                raised.push(w);
            }
        },
        |_| true,
    );
    assert_eq!(out_15b, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}
