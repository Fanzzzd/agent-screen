use super::{
    Cell, FocusOutcome, FocusedSample, WindowPlacement, check_and_restore_with,
    check_and_restore_with_history,
};

#[test]
fn overlapping_read_then_theft_raises_nothing() {
    // User was on A (10); existing window B (20) is read WHILE user input
    // lands (e.g. switching B -> C), then follow-up sees agent window (99).
    // Neither A nor B may be raised, regardless of `capture_ambiguous`.
    for capture_ambiguous in [false, true] {
        let samples = [
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: true,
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
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            capture_ambiguous,
            || {
                let i = idx.get().min(samples.len() - 1);
                idx.set(i + 1);
                samples[i]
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
        assert_eq!(
            out,
            Err(FocusOutcome::Unknown { user_window: 10 }),
            "capture_ambiguous={capture_ambiguous}"
        );
        assert!(raised.is_empty(), "must never raise stale A or B");
    }
}

#[test]
fn calm_follow_up_confirms_the_switched_window() {
    // If the follow-up read calmly confirms B (no input during read),
    // focus still resolves to UserSwitched(20).
    let calm_samples = [
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: true,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
    ];
    let idx = Cell::new(0usize);
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        true,
        || {
            let i = idx.get().min(calm_samples.len() - 1);
            idx.set(i + 1);
            calm_samples[i]
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |_, _| panic!("must not restore on confirmed user switch"),
        |_| true,
    );
    assert_eq!(out, Ok(Some(20)));
}

#[test]
fn overlapping_confirmation_does_not_confirm_a_switch() {
    // Calm read of existing B followed by an overlapping confirmation read
    // (`acted_during_read = true`) must NOT confirm `UserSwitched(B)`.
    let overlap_confirm = [
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: true,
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
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(overlap_confirm.len() - 1);
            idx.set(i + 1);
            overlap_confirm[i]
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn new_window_read_during_input_is_unknown() {
    // New standard window (`!in_before`) whose first read overlapped user
    // input must return `Unknown` rather than letting a calm retry count
    // that same keystroke as `ActedBefore` and adopt an agent-opened window.
    let new_window_samples = [
        FocusedSample {
            window: Some(77),
            acted_before: false,
            acted_during_read: true,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(77),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(77),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
    ];
    let idx = Cell::new(0usize);
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10],
        false,
        || {
            let i = idx.get().min(new_window_samples.len() - 1);
            idx.set(i + 1);
            new_window_samples[i]
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |_, _| panic!("must not restore on Unknown"),
        |_| true,
    );
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
}

#[test]
fn overlapping_read_of_active_user_then_theft_is_unknown() {
    // 1. Overlapping read of `active_user` (10) followed by agent theft (99)
    // must re-sample instead of returning `Kept`, and refuse restoration
    // (`Unknown`) rather than raising stale 10 over a possible switch to B.
    let kept_overlap = [
        FocusedSample {
            window: Some(10),
            acted_before: false,
            acted_during_read: true,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(99),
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
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10],
        false,
        || {
            let i = idx.get().min(kept_overlap.len() - 1);
            idx.set(i + 1);
            kept_overlap[i]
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn overlapping_confirmation_reporting_the_agent_does_not_record_b() {
    // 2. Calm read of B followed by overlapping confirmation reporting the
    // agent window (99) must NOT record B and later raise B over C.
    let diff_overlap = [
        FocusedSample {
            window: Some(20),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(99),
            acted_before: true,
            acted_during_read: true,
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
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(diff_overlap.len() - 1);
            idx.set(i + 1);
            diff_overlap[i]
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn new_standard_window_read_during_input_then_existing_b() {
    // 3. New standard window X (77) read during input, then existing B (20)
    // calmly, then agent (99) calmly, then inside `make_main_if` X (77) is
    // read calmly with `acted_before = true`: must still return `Unknown`
    // rather than adopting X as `UserSwitched(77)`.
    let new_win_recheck = [
        FocusedSample {
            window: Some(77),
            acted_before: false,
            acted_during_read: true,
            acted_since_prev: false,
        },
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
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(77),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
    ];
    let idx = Cell::new(0usize);
    let mut raised = Vec::new();
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(new_win_recheck.len() - 1);
            idx.set(i + 1);
            new_win_recheck[i]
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 20 }));
    assert!(raised.is_empty());
}

#[test]
fn overlapping_read_of_a_then_calm_theft_is_not_restored() {
    // 4. Overlapping read of active user window A (10) followed by calm
    // agent window (99) must NOT authorize raising stale A (user could have
    // switched to B during the overlapping read before the theft).
    let active_overlap_then_agent = [
        FocusedSample {
            window: Some(10),
            acted_before: false,
            acted_during_read: true,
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
    let out = check_and_restore_with(
        10,
        99,
        None,
        &[10, 20],
        false,
        || {
            let i = idx.get().min(active_overlap_then_agent.len() - 1);
            idx.set(i + 1);
            active_overlap_then_agent[i]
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}

#[test]
fn unlisted_window_during_input_is_not_recorded_as_stolen() {
    // 5. New window X (77) whose CG bounds are not yet listed (`Unlisted`)
    // during input overlap must NOT be recorded in `known_stolen`: when
    // seen again on restore recheck it must return `Unknown` rather than
    // raising stale A (10) over X.
    let unlisted_overlap = [
        FocusedSample {
            window: Some(77),
            acted_before: false,
            acted_during_read: true,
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
    let mut stolen_hist = Vec::new();
    let mut ambiguous_hist = Vec::new();
    let out = check_and_restore_with_history(
        10,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_hist,
        &mut ambiguous_hist,
        || {
            let i = idx.get().min(unlisted_overlap.len() - 1);
            idx.set(i + 1);
            unlisted_overlap[i]
        },
        |w| {
            if w == 77 {
                WindowPlacement::Unlisted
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
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
    assert!(!stolen_hist.contains(&77));
    assert!(ambiguous_hist.contains(&77));
}

#[test]
fn ambiguous_new_window_persists_into_the_post_watch_check() {
    // 6. Ambiguous new window X (77) observed overlapping input during the
    // immediate check (which settles calmly back on A -> Kept) persists its
    // ambiguity into the post-watch check, so the post-watch check cannot
    // adopt X as UserSwitched(77) or raise X after a later theft.
    let mut stolen_across = Vec::new();
    let mut ambiguous_across = Vec::new();
    let immediate_samples = [
        FocusedSample {
            window: Some(77),
            acted_before: false,
            acted_during_read: true,
            acted_since_prev: false,
        },
        FocusedSample {
            window: Some(10),
            acted_before: true,
            acted_during_read: false,
            acted_since_prev: false,
        },
    ];
    let idx = Cell::new(0usize);
    let out1 = check_and_restore_with_history(
        10,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_across,
        &mut ambiguous_across,
        || {
            let i = idx.get().min(immediate_samples.len() - 1);
            idx.set(i + 1);
            immediate_samples[i]
        },
        |_| WindowPlacement::UserDisplay {
            standard: Some(true),
        },
        |_, _| {},
        |_| true,
    );
    assert_eq!(out1, Ok(None));
    assert!(ambiguous_across.contains(&77));

    let post_watch_samples = [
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
    let out2 = check_and_restore_with_history(
        10,
        99,
        None,
        &[10, 20],
        false,
        &mut stolen_across,
        &mut ambiguous_across,
        || {
            let i = idx.get().min(post_watch_samples.len() - 1);
            idx.set(i + 1);
            post_watch_samples[i]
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
    assert_eq!(out2, Err(FocusOutcome::Unknown { user_window: 10 }));
    assert!(raised.is_empty());
}
