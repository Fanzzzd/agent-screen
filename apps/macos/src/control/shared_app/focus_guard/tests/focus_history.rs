use super::super::{
    AgentDisplayPreWrite, Beside, FocusGuard, LiveFocusKind, WindowTarget,
    advance_last_read_started, resolve_agent_display_live, resolve_capture_live,
};
use super::{
    AgentDisplay, History, RestoreCase, USER_DIALOG, USER_STD, USER_UNKNOWN, Unlisted, sample,
    sample_since, stolen, unknown,
};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[test]
fn refresh_keeps_the_guards_history() {
    // 7. Refreshing an existing guard (`FocusGuard::refresh`) preserves the
    // existing `activity_since` baseline, `user_windows_before` snapshot,
    // `current_user_window`, and theft/ambiguity history across a trailing
    // caret write instead of recapturing.
    let original_at = Instant::now()
        .checked_sub(Duration::from_secs(5))
        .expect("monotonic clock exceeds 5s");
    let existing = FocusGuard {
        beside: Beside::users_window(
            WindowTarget {
                pid: 1,
                window_id: 99,
            },
            10,
        ),
        current_user_window: Arc::new(AtomicU32::new(20)),
        agent_host: None,
        user_windows_before: vec![10, 20],
        activity_since: original_at,
        last_read_started: Arc::new(Mutex::new(original_at)),
        capture_ambiguous: false,
        known_stolen_new: Arc::new(Mutex::new(vec![88])),
        known_ambiguous_new: Arc::new(Mutex::new(vec![77])),
    };
    let mut slot = Some(existing);
    FocusGuard::refresh(
        &mut slot,
        Beside::users_window(
            WindowTarget {
                pid: 1,
                window_id: 99,
            },
            10,
        ),
    );
    let kept = slot.as_ref().unwrap();
    assert_eq!(kept.activity_since, original_at);
    assert_eq!(kept.user_windows_before, [10, 20]);
    assert_eq!(kept.current_user_window.load(Ordering::Relaxed), 20);
    assert_eq!(*kept.known_stolen_new.lock(), [88]);
    assert_eq!(*kept.known_ambiguous_new.lock(), [77]);
    assert_eq!(resolve_capture_live((None, false), None, 10), (10, true));
}

#[test]
fn unlisted_new_window_after_input_is_ambiguous() {
    // 8. New `Unlisted` (or `standard: None`) window X (77) opened after
    // earlier user input (`ActedBefore`, `acted_during_read = false`) and
    // classified `Unknown`, followed by agent window (99) on confirmation
    // read: must record X in `known_ambiguous_new`, set ambiguity, and
    // refuse restoration (`Unknown`) instead of raising stale A (10).
    let samples = [sample(Some(77), true, false), sample(Some(99), true, false)];
    for placement in [Unlisted, USER_UNKNOWN] {
        let mut history = History::default();
        let res = RestoreCase::new(10, 99, &[10, 20])
            .placement(AgentDisplay)
            .placement_for(77, placement)
            .run_in(&mut history, &samples);
        assert_eq!(res.out, unknown(10));
        assert!(res.raised.is_empty());
        assert!(history.ambiguous.contains(&77));
    }
}

#[test]
fn input_while_checking_placement_keeps_b_uncommitted() {
    // 9. Calm read of existing B (20), then user input lands while checking
    // B's placement and focus leaves B for agent window (99)
    // (`acted_since_prev = true`, `acted_during_read = false`): must NOT
    // commit B as `active_user` or raise abandoned B over a newer window C.
    let res = RestoreCase::new(10, 99, &[10, 20]).run(&[
        sample(Some(20), true, false),
        sample_since(Some(99), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn input_while_waiting_on_make_main_if_refuses_restoration() {
    // 10. Calm initial theft (99), then user input lands while waiting on
    // `make_main_if` before `allowed()` reads (99) again
    // (`acted_since_prev = true`): must refuse restoration (`Unknown`).
    let res = RestoreCase::new(10, 99, &[10, 20]).run(&[
        sample(Some(99), false, false),
        sample_since(Some(99), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn input_while_waiting_on_a_new_dialog_keeps_ambiguity() {
    // 11. Calm initial theft (99), then user input lands while waiting on
    // `make_main_if` before `allowed()` reads a newly discovered agent
    // dialog (88) twice (`sample.acted_since_prev = true`,
    // `after.acted_since_prev = false`): must keep ambiguity and refuse
    // raising stale A (10).
    let res = RestoreCase::new(10, 99, &[10, 20])
        .placement(AgentDisplay)
        .placement_for(88, USER_DIALOG)
        .run(&[
            sample(Some(99), false, false),
            sample_since(Some(88), true, false),
            sample(Some(88), true, false),
        ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn post_watch_sample_carries_input_from_the_guard() {
    // 12. Post-watch first sample carries `acted_since_prev = true` from
    // the guard's persisted `last_read_started`: if user switched A -> B
    // during the watch and a delayed theft landed on AGENT (99) before the
    // post-watch check, the check refuses raising stale A (10).
    let res = RestoreCase::new(10, 99, &[10, 20])
        .placement(AgentDisplay)
        .run(&[sample_since(Some(99), true, false)]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn post_watch_check_restores_b_over_a_delayed_window() {
    // 13. Post-watch check after Check 1 calmly accepted A -> B (advancing
    // `activity_since` to Check 1's confirmation read): a delayed
    // agent-opened standard window X (77) arriving with ZERO further input
    // (`acted_before = false`, `acted_since_prev = false`) is classified as
    // `Stolen(77)` and restores B (20) rather than adopting X.
    let res = RestoreCase::new(20, 99, &[10, 20])
        .placement(AgentDisplay)
        .placement_for(77, USER_STD)
        .confirm_window(20)
        .run(&[sample(Some(77), false, false)]);
    assert_eq!(res.out, stolen(77, true, 20));
    assert_eq!(res.raised, [20]);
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
    let mut history = History::default();
    let res = RestoreCase::new(20, 99, &[10, 20])
        .confirm_window(20)
        .run_in(&mut history, &[sample(Some(77), true, false)]);
    assert_eq!(res.out, unknown(20));
    assert!(res.raised.is_empty());
    assert!(history.ambiguous.contains(&77));
}

#[test]
fn kept_check_with_input_does_not_advance_the_read_start() {
    // 15. Intervening `Kept` check with `acted_since_prev: true` must NOT
    // advance `last_read_started`, AND a subsequent known-agent check with
    // `acted_before: true` (even if `acted_since_prev: false`) must NOT
    // raise stale A over an in-flight user window switch B.
    let t0 = Instant::now()
        .checked_sub(Duration::from_secs(2))
        .expect("monotonic clock exceeds 2s");
    let t1 = Instant::now();
    let mut last = t0;
    advance_last_read_started(&mut last, t1, true, false);
    assert_eq!(last, t0, "acted_since_prev must keep previous baseline");
    advance_last_read_started(&mut last, t1, false, true);
    assert_eq!(last, t0, "acted_during_read must keep previous baseline");
    advance_last_read_started(&mut last, t1, false, false);
    assert_eq!(
        last, t1,
        "calm read with no user input may advance baseline"
    );

    let mut history = History::default();
    // Check 1: user clicked B during AXValue readback, AX still reads A -> Kept.
    let res1 = RestoreCase::new(10, 99, &[10, 20])
        .run_in(&mut history, &[sample_since(Some(10), true, false)]);
    assert_eq!(res1.out, Ok(None));
    assert!(res1.attempts.is_empty(), "Kept must not restore");

    // Check 2: B settled and trailing caret write stole focus to AGENT (99).
    // Even if `acted_since_prev` were false, preserved `acted_before: true`
    // refuses raising stale A (10).
    let res2 = RestoreCase::new(10, 99, &[10, 20])
        .placement(AgentDisplay)
        .run_in(&mut history, &[sample(Some(99), true, false)]);
    assert_eq!(res2.out, unknown(10));
    assert!(res2.raised.is_empty());
}

#[test]
fn agent_display_prewrite_revalidates_calm_switched_and_ambiguous_focus() {
    // Calm Agent Display focus stays unguarded (no false ambiguity blaming the
    // Agent Display sheet as the user's window).
    assert_eq!(
        resolve_agent_display_live((LiveFocusKind::AgentDisplay(49301), false), None),
        AgentDisplayPreWrite::StillOnAgentDisplay
    );
    // Input overlapping first read, then calm retry on Agent Display -> still safe.
    assert_eq!(
        resolve_agent_display_live(
            (LiveFocusKind::AgentDisplay(49301), true),
            Some((LiveFocusKind::AgentDisplay(49301), false)),
        ),
        AgentDisplayPreWrite::StillOnAgentDisplay
    );

    // User switched to their window (10) during async resolve or between writes:
    // immediately engage FocusGuard targeting window 10.
    assert_eq!(
        resolve_agent_display_live((LiveFocusKind::UserWindow(10), false), None),
        AgentDisplayPreWrite::GuardUserWindow {
            user_window: 10,
            capture_ambiguous: false,
        }
    );
    assert_eq!(
        resolve_agent_display_live(
            (LiveFocusKind::AgentDisplay(49301), true),
            Some((LiveFocusKind::UserWindow(10), false)),
        ),
        AgentDisplayPreWrite::GuardUserWindow {
            user_window: 10,
            capture_ambiguous: false,
        }
    );
    assert_eq!(
        resolve_agent_display_live(
            (LiveFocusKind::UserWindow(10), true),
            Some((LiveFocusKind::UserWindow(10), true)),
        ),
        AgentDisplayPreWrite::GuardUserWindow {
            user_window: 10,
            capture_ambiguous: true,
        }
    );

    // Unreadable/unlisted focus or overlapping input on retry fails closed with
    // an ambiguous guard instead of skipping verification.
    assert_eq!(
        resolve_agent_display_live((LiveFocusKind::Unverified, false), None),
        AgentDisplayPreWrite::GuardAmbiguous
    );
    assert_eq!(
        resolve_agent_display_live(
            (LiveFocusKind::AgentDisplay(49301), true),
            Some((LiveFocusKind::AgentDisplay(49301), true)),
        ),
        AgentDisplayPreWrite::GuardAmbiguous
    );
    assert_eq!(
        resolve_agent_display_live(
            (LiveFocusKind::UserWindow(10), true),
            Some((LiveFocusKind::Unverified, false)),
        ),
        AgentDisplayPreWrite::GuardAmbiguous
    );
}

#[test]
fn agent_display_guard_construction_and_preservation_across_writes() {
    let target = WindowTarget {
        pid: 1,
        window_id: 99,
    };
    let host = WindowTarget {
        pid: 2,
        window_id: 49295,
    };
    let t0 = Instant::now();

    assert!(
        FocusGuard::guard_for_agent_display_prewrite(
            target,
            host,
            None,
            vec![10],
            t0,
            AgentDisplayPreWrite::StillOnAgentDisplay,
        )
        .is_none()
    );

    // Switching to user window 10 creates a normal FocusGuard for window 10
    // preserving both remote `target` and `host`, and preserves it on subsequent
    // refreshes within the same action.
    let mut slot = FocusGuard::guard_for_agent_display_prewrite(
        target,
        host,
        None,
        vec![10, 20],
        t0,
        AgentDisplayPreWrite::GuardUserWindow {
            user_window: 10,
            capture_ambiguous: false,
        },
    );
    let g = slot.as_ref().expect("user switch engages FocusGuard");
    assert!(!g.beside.on_agent_display);
    assert_eq!(g.beside.target, target);
    assert_eq!(g.beside.host, host);
    assert_eq!(g.beside.focused, 10);
    assert!(!g.capture_ambiguous);
    FocusGuard::refresh(
        &mut slot,
        Beside::agent_display(target, 49301).with_host(host),
    );
    assert_eq!(slot.as_ref().unwrap().beside.focused, 10);

    // Ambiguous pre-write with a known user window attaches capture_ambiguous
    // to that real user window rather than the Agent Display sheet.
    let amb = FocusGuard::guard_for_agent_display_prewrite(
        target,
        host,
        None,
        vec![10],
        t0,
        AgentDisplayPreWrite::GuardAmbiguous,
    )
    .expect("ambiguous focus engages FocusGuard");
    assert!(!amb.beside.on_agent_display);
    assert_eq!(amb.beside.target, target);
    assert_eq!(amb.beside.host, host);
    assert_eq!(amb.beside.focused, 10);
    assert!(amb.capture_ambiguous);

    // Ambiguous pre-write with no listed user window uses sentinel 0 so an
    // Agent Display window (49301) is never treated as `Kept` post-write.
    let amb_empty = FocusGuard::guard_for_agent_display_prewrite(
        target,
        host,
        None,
        Vec::new(),
        t0,
        AgentDisplayPreWrite::GuardAmbiguous,
    )
    .expect("ambiguous focus engages FocusGuard even with empty user list");
    assert!(amb_empty.beside.on_agent_display);
    assert_eq!(amb_empty.beside.host, host);
    assert_eq!(amb_empty.beside.focused, 0);
    assert!(amb_empty.capture_ambiguous);
    let post = RestoreCase::new(0, 49295, &[])
        .ambiguous(true)
        .placement(AgentDisplay)
        .run(&[sample(Some(49301), false, false)]);
    assert_eq!(post.out, unknown(0));
    assert!(post.raised.is_empty());
}
