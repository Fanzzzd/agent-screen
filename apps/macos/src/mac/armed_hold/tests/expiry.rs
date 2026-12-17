use super::*;

use super::super::delivery::finish_matching_with_hooks;
use super::super::tap::handle_tap_disabled_with;
use super::super::{
    HoldBudget, STATE, expire_draining_at_limit, hold_active_with, hold_budget, hold_status_with,
    post_while_armed_with,
};
use agent_screen_model::key_hold::{MAX_EVENTS, MAX_HOLD_MS};
use std::cell::Cell;

fn drain_with_hooks(
    id: u64,
    clock: impl FnMut(Instant) -> Instant,
    tap_enabled: impl FnMut() -> bool,
    mut on_post: impl FnMut(CGEventType),
) -> Vec<CGEventType> {
    let mut posted = Vec::new();
    finish_matching_with_hooks(
        Some(id),
        super::super::replay::ReplayPointer::Fixed(None),
        true,
        None,
        clock,
        tap_enabled,
        |ev| {
            let kind = CGEvent::r#type(Some(ev));
            on_post(kind);
            posted.push(kind);
        },
        |_| {},
    );
    posted
}

#[test]
fn replayed_mouse_down_in_borrow_drain_invalidates_focus_safe() {
    let _serial = serial();
    // 9. Replayed MouseDown during Keyboard Borrow drain invalidates
    // `focus_safe`, so a subsequent expired fresh `KeyDown` is dropped.
    let id = arm_auto_borrow(vec![held_mouse_down(), held_mouse_up()]);
    let posted = drain_once_on(id, MOUSE_DOWN, || {
        expire_draining_at_limit(id);
        assert!(
            see_event(KEY_DOWN),
            "fresh post-expiry KeyDown after MouseDown invalidated borrow focus must be dropped"
        );
    });
    assert_eq!(posted, vec![MOUSE_DOWN, MOUSE_UP]);
}

#[test]
fn full_stale_queue_with_pending_release_prunes_stale_presses() {
    let _serial = serial();
    // 10. A full stale pre-expiry queue with a pending release prunes stale
    // presses on expiry so a fresh post-expiry click is NOT crowded out.
    let mut stale_full: Vec<_> = (0..MAX_EVENTS).map(|_| held_key()).collect();
    stale_full.push(held_mouse_up());
    let id = arm_auto(stale_full);
    expire_armed_deadline();
    assert!(see_click_at(500.0, 260.0));
    let events = drain_located(id, None);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].0, MOUSE_UP);
    assert_eq!(events[1], (MOUSE_DOWN, CGPoint::new(500.0, 260.0)));
}

#[test]
fn failed_tap_reenable_in_pre_expiry_draining_marks_drain_expired() {
    let _serial = serial();
    // 11. Failed tap re-enable during pre-expiry Draining marks the drain
    // expired so an older buffered MouseDown cannot replay after live input.
    let id = arm_auto(vec![held_mouse_up(), held_mouse_down()]);
    let posted = drain_once_on(id, MOUSE_UP, || {
        let _ = handle_tap_disabled_with(|| false);
    });
    assert_eq!(
        posted,
        vec![MOUSE_UP],
        "buffered MouseDown must not replay after tap re-enable failed during drain"
    );
}

#[test]
fn queued_post_expiry_mouse_down_in_borrow_drain_invalidates_focus_safe() {
    let _serial = serial();
    // 12. Queued `post_expiry_live` MouseDown in a Keyboard Borrow drain
    // invalidates `focus_safe` so a following queued `post_expiry_live`
    // KeyDown is dropped instead of posting while focus change is pending.
    let id = arm_auto_borrow(vec![held_mouse_up()]);
    let posted = drain_once_on(id, MOUSE_UP, || {
        push_expired_post_expiry(vec![held_mouse_down(), held_key()]);
    });
    assert_eq!(
        posted,
        vec![MOUSE_UP, MOUSE_DOWN],
        "post_expiry_live MouseDown must invalidate focus_safe before a following queued KeyDown"
    );
}

#[test]
fn failed_tap_reenable_while_armed_marks_drain_expired_before_deadline() {
    let _serial = serial();
    // 13. Failed tap re-enable during `State::Armed` marks the `Armed ->
    // Draining` transition expired before `MAX_HOLD_MS`.
    let id = arm_auto(vec![held_mouse_down(), held_mouse_up()]);
    assert_eq!(handle_tap_disabled_with(|| false), Some(id));
    assert_eq!(
        drain_types(id, true).1,
        vec![MOUSE_UP],
        "Armed tap failure must prevent stale MouseDown from replaying while still releasing MouseUp"
    );
}

#[test]
fn post_locked_rechecks_tap_enabled_under_state_lock() {
    let _serial = serial();
    // 14. During `State::Draining`, `post_locked` executes under `STATE`
    // and re-checks `tap_enabled` atomically right before posting.
    let id = arm_auto(vec![held_mouse_down(), held_mouse_up()]);
    let posted = drain_with_hooks(
        id,
        |_| Instant::now(),
        || false,
        |_| {
            assert!(STATE.try_lock().is_none());
        },
    );
    assert_eq!(
        posted,
        vec![MOUSE_UP],
        "dead tap detected under STATE right before post must abort pre-expiry MouseDown"
    );
}

#[test]
fn expired_keyboard_borrow_drops_post_expiry_key_down() {
    let _serial = serial();
    // 15. Expired Keyboard Borrow drops `post_expiry_live` `KeyDown`
    // unconditionally (even with NO preceding `MouseDown` and `confirmed`).
    let id = arm_auto_borrow(vec![held_mouse_up()]);
    let posted = drain_once_on(id, MOUSE_UP, || {
        push_expired_post_expiry(vec![held_key()]);
    });
    assert_eq!(
        posted,
        vec![MOUSE_UP],
        "expired Keyboard Borrow must drop post_expiry_live KeyDown unconditionally"
    );
}

#[test]
fn live_mouse_down_never_discards_queued_key_down_in_ordinary_grant() {
    let _serial = serial();
    // 16. In an ordinary (non-borrow) Input Grant, a later arriving live
    // `MouseDown` behind a buffered release preserves FIFO order.
    let id = arm_auto(vec![held_key_up(), held_mouse_up()]);
    let posted = drain_once_on(id, KEY_UP, || {
        assert!(expire_draining_at_limit(id));
        assert!(see_event(KEY_DOWN));
        assert!(see_event(MOUSE_DOWN));
    });
    assert_eq!(
        posted,
        vec![KEY_UP, MOUSE_UP, KEY_DOWN, MOUSE_DOWN],
        "later live MouseDown must not discard an earlier queued post_expiry_live KeyDown"
    );
}

#[test]
fn tap_enabled_returning_after_deadline_aborts_pre_expiry_press() {
    let _serial = serial();
    // 17. A `tap_enabled()` IPC returning `true` after advancing past
    // `deadline` aborts the pre-expiry press, and `hold_budget` reports `Ended`.
    let id = arm_auto(vec![held_mouse_down(), held_mouse_up()]);
    assert_eq!(hold_budget(id), HoldBudget::Unheld);
    let crossed = Cell::new(false);
    let posted = drain_with_hooks(
        id,
        |started| {
            if crossed.get() {
                started + Duration::from_millis(MAX_HOLD_MS + 10)
            } else {
                started
            }
        },
        || {
            crossed.set(true);
            true
        },
        |_| {},
    );
    assert_eq!(
        posted,
        vec![MOUSE_UP],
        "pre-expiry MouseDown must abort when tap_enabled() crosses drain_deadline"
    );
    assert_eq!(
        hold_budget(id),
        HoldBudget::Ended,
        "hold_budget must report Ended once the hold returns to Idle"
    );
}

#[test]
fn sticky_tap_broken_stops_dequeued_post_expiry_mouse_down_replay() {
    let _serial = serial();
    // 18. Even when `handle_tap_disabled_with` succeeds in re-enabling the
    // tap during `State::Draining`, sticky `tap_broken` stops a dequeued
    // `post_expiry_live` MouseDown from replaying.
    let id = arm_auto(vec![held_key_up(), held_mouse_up()]);
    let mut injected = false;
    let mut mouse_ups_seen = 0usize;
    let mut recovered_tap = false;
    let posted = drain_with(id, |kind| {
        if kind == KEY_UP && !injected {
            injected = true;
            assert!(expire_draining_at_limit(id));
            assert!(see_event(MOUSE_UP));
            assert!(see_event(MOUSE_DOWN));
        } else if kind == MOUSE_UP {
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
        posted,
        vec![KEY_UP, MOUSE_UP, MOUSE_UP],
        "recovered tap during drain must still drop buffered post_expiry_live MouseDown in local batch"
    );
}

#[test]
fn pruning_post_expiry_presses_on_tap_disable_decrements_pending_tail() {
    let _serial = serial();
    // 19. Pruning `post_expiry_live` presses on tap disable decrements
    // `pending_tail` so fresh presses pass straight through once releases finish.
    let id = arm_auto(vec![held_mouse_up(), held_key_up()]);
    let mut prune_posts = 0usize;
    drain_with(id, |_| {
        prune_posts += 1;
        if prune_posts == 1 {
            assert!(expire_draining_at_limit(id));
            assert!(see_event(MOUSE_DOWN));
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
            assert!(
                !see_event(MOUSE_DOWN),
                "once last release drains after prune, fresh press must pass through even before Draining transitions to Idle"
            );
        }
    });
    assert_eq!(prune_posts, 2);
}

#[test]
fn tap_outage_recovered_while_armed_sets_sticky_tap_broken() {
    let _serial = serial();
    // 20. A recovered tap outage while `Armed` sets sticky `tap_broken`:
    // rejects further authorization and drops held presses on drain.
    let id = arm_auto(vec![held_mouse_down(), held_mouse_up()]);
    assert_eq!(handle_tap_disabled_with(|| true), None);
    assert!(
        !hold_active_with(id, || true),
        "recovered tap outage while Armed must mark hold inactive"
    );
    assert!(
        !hold_status_with(id, || true).0,
        "recovered tap outage while Armed must report active == false"
    );
    let mut posted_after = false;
    assert!(
        post_while_armed_with(id, || true, |active, _, _| active, || posted_after = true).is_err(),
        "recovered tap outage while Armed must reject key authorization"
    );
    assert!(!posted_after);
    assert_eq!(
        drain_types(id, true).1,
        vec![MOUSE_UP],
        "recovered tap outage while Armed must still prevent held MouseDown replay"
    );
}

#[test]
fn hold_status_never_fabricates_grace_over_and_post_holds_state_lock() {
    let _serial = serial();
    // 21. `hold_status_with` returns `(false, false, false)` on failed tap or
    // ended hold with zero user events, and `post_while_armed_with` holds `STATE`.
    let id = arm_borrow(Mode::Yolo, Armed::new(), Vec::new());
    let mut posted_under_lock = false;
    assert_eq!(
        post_while_armed_with(
            id,
            || true,
            |active, grace, holding| active && !grace && !holding,
            || posted_under_lock = STATE.try_lock().is_none(),
        ),
        Ok(())
    );
    assert!(
        posted_under_lock,
        "post_while_armed_with must hold STATE across post"
    );
    assert_eq!(handle_tap_disabled_with(|| false), Some(id));
    assert_eq!(
        hold_status_with(id, || false),
        (false, false, false),
        "failed tap with zero user events must not fabricate grace_over == true"
    );
    let mut posted_after_fail = false;
    assert_eq!(
        post_while_armed_with(
            id,
            || false,
            |active, _, _| active,
            || posted_after_fail = true
        ),
        Err((false, false, false))
    );
    assert!(!posted_after_fail);
    drain_types(id, false);
    assert_eq!(
        hold_status_with(id, || true),
        (false, false, false),
        "ended hold with zero user events must not fabricate grace_over == true"
    );
}
