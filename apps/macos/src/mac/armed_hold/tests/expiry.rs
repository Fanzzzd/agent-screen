use super::*;

use super::super::delivery::{finish_matching, finish_matching_with_hooks};
use super::super::tap::{handle_seen_with, handle_tap_disabled_with};
use super::super::{
    Held, HoldBudget, Queued, STATE, State, expire_draining_at_limit, hold_active_with,
    hold_budget, hold_status_with, post_while_armed_with, state,
};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, Kind};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventType};
use std::time::{Duration, Instant};

#[test]
fn replayed_mouse_down_in_borrow_drain_invalidates_focus_safe() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 9. Replayed MouseDown during Keyboard Borrow drain invalidates
    // `focus_safe`, so a subsequent expired fresh `KeyDown` is dropped
    // instead of bypassing the focus guard.
    let inv_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    if let State::Armed { borrow, .. } = &mut *state() {
        *borrow = true;
    }
    let mut inv_posted = Vec::new();
    let mut injected_key = false;
    finish_matching(Some(inv_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        inv_posted.push(kind);
        if kind == CGEventType::LeftMouseDown && !injected_key {
            injected_key = true;
            expire_draining_at_limit(inv_id);
            let live_key = synthetic_event(CGEventType::KeyDown);
            assert!(
                handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}),
                "fresh post-expiry KeyDown after MouseDown invalidated borrow focus must be dropped"
            );
        }
    });
    assert_eq!(
        inv_posted,
        vec![CGEventType::LeftMouseDown, CGEventType::LeftMouseUp]
    );
}

#[test]
fn full_stale_queue_with_pending_release_prunes_stale_presses() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 10. A full stale pre-expiry queue with a pending release prunes stale
    // presses on expiry so a fresh post-expiry click is NOT crowded out.
    let mut stale_full: Vec<(Kind, Held)> = (0..agent_screen_model::key_hold::MAX_EVENTS)
        .map(|_| (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))))
        .collect();
    stale_full.push((
        Kind::MouseUp,
        Held(synthetic_event(CGEventType::LeftMouseUp)),
    ));
    let crowd_id = arm(Mode::Auto, Armed::new(), stale_full);
    if let State::Armed { deadline, .. } = &mut *state() {
        *deadline = Instant::now().checked_sub(Duration::from_millis(1));
    }
    let fresh_click = synthetic_event(CGEventType::LeftMouseDown);
    CGEvent::set_location(Some(&fresh_click), CGPoint::new(500.0, 260.0));
    assert!(handle_seen_with(
        CGEventType::LeftMouseDown,
        &fresh_click,
        |_| {}
    ));
    let mut crowd_events = Vec::new();
    finish_matching(Some(crowd_id), None, false, None, |ev| {
        crowd_events.push((CGEvent::r#type(Some(ev)), CGEvent::location(Some(ev))));
    });
    assert_eq!(crowd_events.len(), 2);
    assert_eq!(crowd_events[0].0, CGEventType::LeftMouseUp);
    assert_eq!(crowd_events[1].0, CGEventType::LeftMouseDown);
    assert_eq!(crowd_events[1].1, CGPoint::new(500.0, 260.0));
}

#[test]
fn failed_tap_reenable_in_pre_expiry_draining_marks_drain_expired() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 11. Failed tap re-enable during pre-expiry Draining marks the drain
    // expired so an older buffered MouseDown cannot replay after live input.
    let fail_reenable_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
        ],
    );
    let mut after_fail_posted = Vec::new();
    finish_matching(Some(fail_reenable_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        after_fail_posted.push(kind);
        if kind == CGEventType::LeftMouseUp {
            let _ = handle_tap_disabled_with(|| false);
        }
    });
    assert_eq!(
        after_fail_posted,
        vec![CGEventType::LeftMouseUp],
        "buffered MouseDown must not replay after tap re-enable failed during drain"
    );
}

#[test]
fn queued_post_expiry_mouse_down_in_borrow_drain_invalidates_focus_safe() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 12. Queued `post_expiry_live` MouseDown in a Keyboard Borrow drain
    // invalidates `focus_safe` so a following queued `post_expiry_live`
    // KeyDown is dropped instead of posting while the click's focus change
    // is pending.
    let live_click_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![(
            Kind::MouseUp,
            Held(synthetic_event(CGEventType::LeftMouseUp)),
        )],
    );
    if let State::Armed { borrow, .. } = &mut *state() {
        *borrow = true;
    }
    let mut live_click_posted = Vec::new();
    let mut injected_pair = false;
    finish_matching(Some(live_click_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        live_click_posted.push(kind);
        if kind == CGEventType::LeftMouseUp && !injected_pair {
            injected_pair = true;
            // Keep a second tail release queued so the drain stays expired
            // with `pending_tail > 0` while both post-expiry live events
            // enter the queue in order.
            if let State::Draining {
                expired,
                pending_tail,
                held,
                ..
            } = &mut *state()
            {
                *expired = true;
                held.push(Queued::post_expiry(
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ));
                held.push(Queued::post_expiry(
                    Kind::KeyDown,
                    Held(synthetic_event(CGEventType::KeyDown)),
                ));
                *pending_tail += 2;
            }
        }
    });
    assert_eq!(
        live_click_posted,
        vec![CGEventType::LeftMouseUp, CGEventType::LeftMouseDown],
        "post_expiry_live MouseDown must invalidate focus_safe before a following queued KeyDown"
    );
}

#[test]
fn failed_tap_reenable_while_armed_marks_drain_expired_before_deadline() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 13. Failed tap re-enable during `State::Armed` marks the `Armed ->
    // Draining` transition expired even before the clock reaches
    // `MAX_HOLD_MS`, so stale pre-expiry presses never replay after live
    // input could pass through the disabled tap.
    let armed_fail_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    assert_eq!(handle_tap_disabled_with(|| false), Some(armed_fail_id));
    let mut armed_fail_posted = Vec::new();
    finish_matching(Some(armed_fail_id), None, true, None, |ev| {
        armed_fail_posted.push(CGEvent::r#type(Some(ev)));
    });
    assert_eq!(
        armed_fail_posted,
        vec![CGEventType::LeftMouseUp],
        "Armed tap failure must prevent stale MouseDown from replaying while still releasing MouseUp"
    );
}

#[test]
fn post_locked_rechecks_tap_enabled_under_state_lock() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 14. During `State::Draining`, `post_locked` executes under `STATE`
    // and re-checks `tap_enabled` atomically right before posting, so a
    // tap that died just before posting aborts the pre-expiry press.
    let disabled_mid_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    let mut disabled_mid_posted = Vec::new();
    finish_matching_with_hooks(
        Some(disabled_mid_id),
        None,
        true,
        None,
        |_| Instant::now(),
        || false,
        |ev| {
            assert!(STATE.try_lock().is_err());
            disabled_mid_posted.push(CGEvent::r#type(Some(ev)));
        },
        |_| {},
    );
    assert_eq!(
        disabled_mid_posted,
        vec![CGEventType::LeftMouseUp],
        "dead tap detected under STATE right before post must abort pre-expiry MouseDown"
    );
}

#[test]
fn expired_keyboard_borrow_drops_post_expiry_key_down() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 15. Expired Keyboard Borrow drops `post_expiry_live` `KeyDown`
    // unconditionally (even with NO preceding `MouseDown` and initial
    // `confirmed == true`), so stale cached focus can never route keys to
    // an agent window after a shortcut or system panel moved focus.
    let borrow_exp_id = arm_borrow(
        Mode::Auto,
        Armed::new(),
        vec![(
            Kind::MouseUp,
            Held(synthetic_event(CGEventType::LeftMouseUp)),
        )],
    );
    let mut borrow_exp_posted = Vec::new();
    let mut injected_key_only = false;
    finish_matching(Some(borrow_exp_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        borrow_exp_posted.push(kind);
        if kind == CGEventType::LeftMouseUp && !injected_key_only {
            injected_key_only = true;
            if let State::Draining {
                expired,
                pending_tail,
                held,
                ..
            } = &mut *state()
            {
                *expired = true;
                held.push(Queued::post_expiry(
                    Kind::KeyDown,
                    Held(synthetic_event(CGEventType::KeyDown)),
                ));
                *pending_tail += 1;
            }
        }
    });
    assert_eq!(
        borrow_exp_posted,
        vec![CGEventType::LeftMouseUp],
        "expired Keyboard Borrow must drop post_expiry_live KeyDown unconditionally"
    );
}

#[test]
fn live_mouse_down_never_discards_queued_key_down_in_ordinary_grant() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 16. In an ordinary (non-borrow) Input Grant, a later arriving live
    // `MouseDown` behind a buffered release must NEVER discard an earlier
    // queued `post_expiry_live` `KeyDown`: all three replay in FIFO order.
    let fifo_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    let mut fifo_posted = Vec::new();
    let mut injected_key_then_click = false;
    finish_matching(Some(fifo_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        fifo_posted.push(kind);
        if kind == CGEventType::KeyUp && !injected_key_then_click {
            injected_key_then_click = true;
            assert!(expire_draining_at_limit(fifo_id));
            let live_key = synthetic_event(CGEventType::KeyDown);
            assert!(handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}));
            let live_click = synthetic_event(CGEventType::LeftMouseDown);
            assert!(handle_seen_with(
                CGEventType::LeftMouseDown,
                &live_click,
                |_| {}
            ));
        }
    });
    assert_eq!(
        fifo_posted,
        vec![
            CGEventType::KeyUp,
            CGEventType::LeftMouseUp,
            CGEventType::KeyDown,
            CGEventType::LeftMouseDown,
        ],
        "later live MouseDown must not discard an earlier queued post_expiry_live KeyDown"
    );
}

#[test]
fn tap_enabled_returning_after_deadline_aborts_pre_expiry_press() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 17. A `tap_enabled()` IPC that returns `true` AFTER advancing past
    // `deadline` must still abort the pre-expiry press on the post-IPC
    // clock recheck, and `hold_budget(id)` returns `Ended` once `Idle`.
    let clock_cross_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    assert_eq!(hold_budget(clock_cross_id), HoldBudget::Unheld);
    let crossed = std::cell::Cell::new(false);
    let mut clock_cross_posted = Vec::new();
    finish_matching_with_hooks(
        Some(clock_cross_id),
        None,
        true,
        None,
        |started| {
            if crossed.get() {
                started + Duration::from_millis(agent_screen_model::key_hold::MAX_HOLD_MS + 10)
            } else {
                started
            }
        },
        || {
            // Simulate tap-health IPC crossing `MAX_HOLD_MS` while returning true.
            crossed.set(true);
            true
        },
        |ev| clock_cross_posted.push(CGEvent::r#type(Some(ev))),
        |_| {},
    );
    assert_eq!(
        clock_cross_posted,
        vec![CGEventType::LeftMouseUp],
        "pre-expiry MouseDown must abort when tap_enabled() crosses drain_deadline"
    );
    assert_eq!(
        hold_budget(clock_cross_id),
        HoldBudget::Ended,
        "hold_budget must report Ended once the hold returns to Idle"
    );
}

#[test]
fn sticky_tap_broken_stops_dequeued_post_expiry_mouse_down_replay() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 18. Even when `handle_tap_disabled_with` succeeds in re-enabling the
    // tap during `State::Draining`, sticky `tap_broken` prevents a
    // `post_expiry_live` MouseDown ALREADY dequeued into the local drain
    // batch from replaying after a live release may have slipped past the
    // disabled tap. Trigger recovery on the SECOND `LeftMouseUp` (`live_up`),
    // when `[live_up, live_down]` is already in the local batch.
    let recover_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    let mut recover_posted = Vec::new();
    let mut injected_live_press = false;
    let mut mouse_ups_seen = 0usize;
    let mut recovered_tap = false;
    finish_matching(Some(recover_id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        recover_posted.push(kind);
        if kind == CGEventType::KeyUp && !injected_live_press {
            injected_live_press = true;
            assert!(expire_draining_at_limit(recover_id));
            let live_up = synthetic_event(CGEventType::LeftMouseUp);
            assert!(handle_seen_with(CGEventType::LeftMouseUp, &live_up, |_| {}));
            let live_down = synthetic_event(CGEventType::LeftMouseDown);
            assert!(handle_seen_with(
                CGEventType::LeftMouseDown,
                &live_down,
                |_| {}
            ));
        } else if kind == CGEventType::LeftMouseUp {
            mouse_ups_seen += 1;
            if mouse_ups_seen == 2 && !recovered_tap {
                // Local batch now holds `[live_up, live_down]`; tap disables
                // and recovers BEFORE `live_down` posts: `live_down` MUST drop!
                recovered_tap = true;
                assert_eq!(handle_tap_disabled_with(|| true), None);
            }
        }
    });
    assert!(recovered_tap);
    assert_eq!(
        recover_posted,
        vec![
            CGEventType::KeyUp,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseUp,
        ],
        "recovered tap during drain must still drop buffered post_expiry_live MouseDown in local batch"
    );
}

#[test]
fn pruning_post_expiry_presses_on_tap_disable_decrements_pending_tail() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 19. Pruning `post_expiry_live` presses on tap disable decrements
    // `pending_tail` so after the last actual release drains, fresh presses
    // pass straight through instead of being swallowed by a stale count.
    let prune_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );
    let mut prune_posts = 0usize;
    finish_matching(Some(prune_id), None, true, None, |_| {
        prune_posts += 1;
        if prune_posts == 1 {
            // `KeyUp` is still pending (`pending_tail == 1`). Expire the
            // drain, buffer a `post_expiry_live` `LeftMouseDown` (`pending_tail == 2`),
            // then fire tap-disable: pruning `live_down` must drop
            // `pending_tail` back to `1` (just the remaining `KeyUp`), not leave `2`.
            assert!(expire_draining_at_limit(prune_id));
            let live_down = synthetic_event(CGEventType::LeftMouseDown);
            assert!(handle_seen_with(
                CGEventType::LeftMouseDown,
                &live_down,
                |_| {}
            ));
            assert_eq!(handle_tap_disabled_with(|| true), None);
            let tail_now = match &*state() {
                State::Draining {
                    pending_tail, held, ..
                } => {
                    assert!(held.is_empty());
                    *pending_tail
                }
                _ => panic!("expected Draining"),
            };
            assert_eq!(tail_now, 1, "pruning live_down must decrement pending_tail");
        } else {
            // After `KeyUp` finishes (`pending_tail == 0`), a fresh press
            // must pass straight through instead of being swallowed by a stale count.
            let live_after = synthetic_event(CGEventType::LeftMouseDown);
            assert!(
                !handle_seen_with(CGEventType::LeftMouseDown, &live_after, |_| {}),
                "once last release drains after prune, fresh press must pass through even before Draining transitions to Idle"
            );
        }
    });
    assert_eq!(prune_posts, 2);
}

#[test]
fn tap_outage_recovered_while_armed_sets_sticky_tap_broken() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 20. A tap outage that recovers while `Armed` sets sticky `tap_broken`
    // so `hold_active_with`, `hold_status_with`, and `post_while_armed_with`
    // immediately reject further key authorization AND the subsequent drain
    // drops held presses and only drains releases.
    let armed_recover_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            ),
        ],
    );
    assert_eq!(handle_tap_disabled_with(|| true), None);
    assert!(
        !hold_active_with(armed_recover_id, || true),
        "recovered tap outage while Armed must mark hold inactive"
    );
    assert!(
        !hold_status_with(armed_recover_id, || true).0,
        "recovered tap outage while Armed must report active == false"
    );
    let mut posted_after_recover = false;
    assert!(
        post_while_armed_with(
            armed_recover_id,
            || true,
            |active, _, _| active,
            || posted_after_recover = true,
        )
        .is_err(),
        "recovered tap outage while Armed must reject key authorization"
    );
    assert!(!posted_after_recover);
    let mut armed_recover_posted = Vec::new();
    finish_matching(Some(armed_recover_id), None, true, None, |ev| {
        armed_recover_posted.push(CGEvent::r#type(Some(ev)));
    });
    assert_eq!(
        armed_recover_posted,
        vec![CGEventType::LeftMouseUp],
        "recovered tap outage while Armed must still prevent held MouseDown replay"
    );
}

#[test]
fn hold_status_never_fabricates_grace_over_and_post_holds_state_lock() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 21. `hold_status_with` returns `(false, false, false)` (never
    // fabricating `grace_over == true`) when a tap fails with zero user
    // events or after the hold ends, AND `post_while_armed_with` holds
    // `STATE` across authorization + post.
    let status_id = arm_borrow(Mode::Yolo, Armed::new(), Vec::new());
    let mut posted_under_lock = false;
    assert_eq!(
        post_while_armed_with(
            status_id,
            || true,
            |active, grace, holding| active && !grace && !holding,
            || {
                posted_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
            }
        ),
        Ok(())
    );
    assert!(
        posted_under_lock,
        "post_while_armed_with must hold STATE across post"
    );
    assert_eq!(handle_tap_disabled_with(|| false), Some(status_id));
    assert_eq!(
        hold_status_with(status_id, || false),
        (false, false, false),
        "failed tap with zero user events must not fabricate grace_over == true"
    );
    let mut posted_after_fail = false;
    assert_eq!(
        post_while_armed_with(
            status_id,
            || false,
            |active, _, _| active,
            || posted_after_fail = true,
        ),
        Err((false, false, false))
    );
    assert!(!posted_after_fail);
    finish_matching(Some(status_id), None, false, None, |_| {});
    assert_eq!(
        hold_status_with(status_id, || true),
        (false, false, false),
        "ended hold with zero user events must not fabricate grace_over == true"
    );
    reset_test_state();
}
