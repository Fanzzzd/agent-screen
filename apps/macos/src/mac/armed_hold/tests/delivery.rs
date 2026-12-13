use super::*;

use super::super::delivery::{finish_matching, finish_matching_with_clock};
use super::super::tap::{handle_seen_with, handle_tap_disabled_with};
use super::super::{
    Held, Queued, State, expire_at_limit_with, expire_draining_at_limit, grace_over,
    hold_active_with, last, start_id_with, state,
};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, ArmedEvent, ArmedVerdict, Kind};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventType};
use std::time::{Duration, Instant};

#[test]
fn start_refuses_while_draining_and_drain_never_clobbers_replacement_hold() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let id1 = arm(
        Mode::Yolo,
        Armed::new(),
        vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
    );

    // Starting a new hold while `id1` is still draining must be refused
    // instead of overwriting `State::Draining`.
    let mut start_during_drain = Some(999);
    let mut enable_called = false;
    finish_matching(Some(id1), None, true, None, |_| {
        start_during_drain = start_id_with(
            Mode::Auto,
            false,
            || {
                enable_called = true;
                true
            },
            || {},
        );
    });
    assert_eq!(start_during_drain, None);
    assert!(!enable_called);

    // Once draining finished and returned to `Idle`, a new hold starts cleanly.
    let id2 = start_id_with(Mode::Auto, false, || true, || {}).expect("idle accepts new hold");
    assert!(hold_active_with(id2, || true));

    // Defensive check: even if state is replaced mid-drain, the old drain
    // loop only transitions its own `drain_id` and never clears `id3`.
    let id_old = arm(
        Mode::Yolo,
        Armed::new(),
        vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
    );
    let mut replacement_id = 0;
    finish_matching(Some(id_old), None, true, None, |_| {
        replacement_id = arm(Mode::Auto, Armed::new(), Vec::new());
    });
    assert!(
        hold_active_with(replacement_id, || true),
        "old drain must never clear a replacement hold"
    );
    reset_test_state();
}

#[test]
fn timeout_finish_marks_hold_inactive_and_finish_id_ignores_newer_holds() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let id1 = arm(Mode::Yolo, Armed::new(), Vec::new());
    assert!(hold_active_with(id1, || true));

    // Simulate `limit_later` releasing hold id1 after MAX_HOLD_MS.
    finish_matching(Some(id1), None, false, None, |_| {});
    assert!(!hold_active_with(id1, || true));
    assert!(!grace_over());

    // Starting a new hold id2: id1 stays inactive, and `finish_matching(Some(id1))`
    // must not disturb id2.
    let id2 = arm(Mode::Yolo, Armed::new(), Vec::new());
    assert!(!hold_active_with(id1, || true));
    assert!(hold_active_with(id2, || true));
    finish_matching(Some(id1), None, false, None, |_| {});
    assert!(hold_active_with(id2, || true));
    reset_test_state();
}

#[test]
fn replayed_click_drops_subsequent_key_downs_only_for_checked_borrow_not_ordinary_grants() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let id = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );

    // Checked borrow hand-back (`Some(&mut check)`): even though `check`
    // still returns `true` synchronously, any KeyDown after a replayed
    // MouseDown — in the initial batch or queued while draining — is dropped.
    let queued_late = std::cell::Cell::new(false);
    let mut posted = Vec::new();
    let mut always_ok = |_: Instant| true;
    let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut always_ok), |ev| {
        let kind = CGEvent::r#type(Some(ev));
        posted.push(kind);
        if kind == CGEventType::LeftMouseDown && !queued_late.replace(true) {
            let late = synthetic_event(CGEventType::KeyDown);
            assert!(handle_seen_with(CGEventType::KeyDown, &late, |_| {}));
        }
    });
    assert!(!stayed_confirmed);
    assert_eq!(posted, vec![CGEventType::LeftMouseDown, CGEventType::KeyUp]);
    let stats = last().expect("stats recorded");
    assert!(!stats.sent);
    assert_eq!(stats.discarded, 2);

    // Ordinary Auto/YOLO Input Grant (`None`): preserves ADR 0025 in-order
    // replay of click followed by typing when `confirmed` is true.
    let id2 = arm(
        Mode::Auto,
        Armed::new(),
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );
    let mut grant_posted = Vec::new();
    let grant_ok = finish_matching(Some(id2), None, true, None, |ev| {
        grant_posted.push(CGEvent::r#type(Some(ev)));
    });
    assert!(grant_ok);
    assert_eq!(
        grant_posted,
        vec![
            CGEventType::LeftMouseDown,
            CGEventType::KeyDown,
            CGEventType::KeyUp
        ]
    );
    reset_test_state();
}

#[test]
fn checked_drain_never_posts_a_key_whose_ax_check_crosses_max_hold_ms() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let mut armed = Armed::new();
    assert_eq!(
        armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id = arm(
        Mode::Auto,
        armed,
        vec![
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );

    // Deadline is `100 + 3000 = 3100 ms`. Key 1 starts at 2950 ms (passes
    // remaining budget 150 ms to `check`), and its check crosses to 3150 ms:
    // post-check rejects key 1 AND skips key 2 without calling `check` again.
    let now_ms = std::cell::Cell::new(2950u64);
    let ax_calls = std::cell::Cell::new(0usize);
    let seen_deadline = std::cell::Cell::new(None::<Instant>);
    let mut posted = Vec::new();
    let mut slow_check = |deadline: Instant| {
        ax_calls.set(ax_calls.get() + 1);
        seen_deadline.set(Some(deadline));
        now_ms.set(3150);
        true
    };
    let stayed_confirmed = finish_matching_with_clock(
        Some(id),
        None,
        true,
        Some(&mut slow_check),
        |started| started + Duration::from_millis(now_ms.get()),
        |ev| posted.push(CGEvent::r#type(Some(ev))),
    )
    .confirmed;
    assert!(!stayed_confirmed);
    assert_eq!(ax_calls.get(), 1);
    assert!(seen_deadline.get().is_some());
    assert_eq!(posted, vec![CGEventType::KeyUp]);
    let stats = last().expect("stats recorded");
    assert_eq!(stats.discarded, 2);

    // Starting at/past the deadline skips `check` completely and drops key 1.
    let mut armed2 = Armed::new();
    assert_eq!(
        armed2.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id2 = arm(
        Mode::Auto,
        armed2,
        vec![
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );
    let ax_calls2 = std::cell::Cell::new(0usize);
    let mut posted2 = Vec::new();
    let mut check2 = |_: Instant| {
        ax_calls2.set(ax_calls2.get() + 1);
        true
    };
    let ok2 = finish_matching_with_clock(
        Some(id2),
        None,
        true,
        Some(&mut check2),
        |started| started + Duration::from_millis(3100), // 0 ms left
        |ev| posted2.push(CGEvent::r#type(Some(ev))),
    )
    .confirmed;
    assert!(!ok2);
    assert_eq!(ax_calls2.get(), 0);
    assert_eq!(posted2, vec![CGEventType::KeyUp]);

    // Ordinary Auto/YOLO Input Grant (`None`) ALSO drops buffered KeyDowns
    // once the drain deadline expires while live input resumes.
    let mut armed3 = Armed::new();
    assert_eq!(
        armed3.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id3 = arm(
        Mode::Auto,
        armed3,
        vec![
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );
    let grant_ms = std::cell::Cell::new(2950u64);
    let mut grant_posted = Vec::new();
    let grant_ok = finish_matching_with_clock(
        Some(id3),
        None,
        true,
        None,
        |started| started + Duration::from_millis(grant_ms.get()),
        |ev| {
            grant_posted.push(CGEvent::r#type(Some(ev)));
            // Expire after the first KeyDown posts.
            grant_ms.set(3150);
        },
    )
    .confirmed;
    assert!(!grant_ok);
    assert_eq!(grant_posted, vec![CGEventType::KeyDown, CGEventType::KeyUp]);
    reset_test_state();
}

#[test]
fn armed_hold_past_deadline_stops_swallowing_and_expires_cleanly() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 1. Armed hold past its deadline stops swallowing immediately.
    let armed_id = arm(Mode::Auto, Armed::new(), Vec::new());
    if let State::Armed { deadline, .. } = &mut *state() {
        *deadline = Instant::now().checked_sub(Duration::from_millis(1));
    }
    let late_armed = synthetic_event(CGEventType::KeyDown);
    assert!(!handle_seen_with(CGEventType::KeyDown, &late_armed, |_| {}));
    assert!(!expire_draining_at_limit(armed_id));
    // `expire_at_limit_with` ends Armed holds cleanly.
    assert!(expire_at_limit_with(armed_id, |_| {}));
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expiry_mid_drain_drops_stale_mouse_down_and_replays_fresh_one_after_release() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 2. While draining: local batch has KeyDown + MouseDown; during the
    // KeyDown check, the watchdog expires draining (`expire_at_limit_with`
    // handles Draining directly without missing Armed->Draining). Once
    // expired, live MouseUp passes through and the stale buffered MouseDown
    // is DROPPED instead of replaying after a live MouseUp (preventing a
    // stuck delivered button bit), while any queued MouseUp still drains.
    let mut armed = Armed::new();
    assert_eq!(
        armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id = arm(
        Mode::Auto,
        armed,
        vec![
            (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
        ],
    );
    let mut posted = Vec::new();
    let mut check_ran = false;
    let mut check = |_: Instant| {
        check_ran = true;
        // Queue MouseUp before expiry, then fire watchdog via `expire_at_limit_with`.
        // Because a buffered MouseUp is still pending, a live second MouseDown
        // cannot overtake it until the MouseUp finishes posting.
        let up = synthetic_event(CGEventType::LeftMouseUp);
        assert!(handle_seen_with(CGEventType::LeftMouseUp, &up, |_| {}));
        assert!(expire_at_limit_with(id, |_| {}));
        let second_down = synthetic_event(CGEventType::LeftMouseDown);
        assert!(
            handle_seen_with(CGEventType::LeftMouseDown, &second_down, |_| {}),
            "live second MouseDown must not overtake queued MouseUp"
        );
        false
    };
    let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut check), |ev| {
        posted.push(CGEvent::r#type(Some(ev)));
    });
    assert!(check_ran);
    assert!(!stayed_confirmed);
    assert_eq!(
        posted,
        vec![CGEventType::LeftMouseUp, CGEventType::LeftMouseDown],
        "expired drain must drop stale buffered MouseDown, emit buffered release first, and replay fresh post-expiry MouseDown in order"
    );
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expiry_without_pending_release_passes_live_input_through() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 3. When expiry happens with NO pending MouseUp and NO post in flight,
    // live input passes straight through immediately.
    let mut armed_free = Armed::new();
    assert_eq!(
        armed_free.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id_free = arm(
        Mode::Auto,
        armed_free,
        vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
    );
    let mut check_free = |_: Instant| {
        assert!(expire_at_limit_with(id_free, |_| {}));
        let live_key = synthetic_event(CGEventType::KeyDown);
        assert!(!handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}));
        let live_up = synthetic_event(CGEventType::LeftMouseUp);
        assert!(!handle_seen_with(
            CGEventType::LeftMouseUp,
            &live_up,
            |_| {}
        ));
        false
    };
    let mut free_posted = Vec::new();
    finish_matching(Some(id_free), None, true, Some(&mut check_free), |ev| {
        free_posted.push(CGEvent::r#type(Some(ev)));
    });
    assert!(free_posted.is_empty());
}

#[test]
fn expiry_with_tail_release_queues_live_input_in_fifo_order() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 4. When expiry happens while a buffered tail release remains,
    // concurrent live MouseUp and MouseDown queue behind that tail item in
    // exact FIFO order.
    let mut armed_mid = Armed::new();
    assert_eq!(
        armed_mid.see(ArmedEvent::Input(Kind::MouseDown), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    let id_mid = arm(
        Mode::Auto,
        armed_mid,
        vec![
            (
                Kind::MouseDown,
                Held(synthetic_event(CGEventType::LeftMouseDown)),
            ),
            (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
        ],
    );
    let mut mid_posted = Vec::new();
    let mut fired_mid = false;
    finish_matching(Some(id_mid), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        mid_posted.push(kind);
        if kind == CGEventType::LeftMouseDown && !fired_mid {
            fired_mid = true;
            assert!(expire_at_limit_with(id_mid, |_| {}));
            let up = synthetic_event(CGEventType::LeftMouseUp);
            assert!(
                handle_seen_with(CGEventType::LeftMouseUp, &up, |_| {}),
                "MouseUp while a tail release remains must queue behind it"
            );
            let second_down = synthetic_event(CGEventType::LeftMouseDown);
            assert!(
                handle_seen_with(CGEventType::LeftMouseDown, &second_down, |_| {}),
                "second MouseDown must not overtake queued MouseUp"
            );
        }
    });
    assert_eq!(
        mid_posted,
        vec![
            CGEventType::LeftMouseDown,
            CGEventType::KeyUp,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDown
        ]
    );
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expired_keyboard_borrow_armed_hold_drops_fresh_key_down() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 5. Keyboard Borrow `State::Armed` past deadline drops fresh `KeyDown`
    // even with no pending releases so keystrokes never reach an unconfirmed
    // agent window while AX hand-back is still in flight.
    let borrow_id = arm_borrow(
        Mode::Auto,
        Armed::new(),
        vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
    );
    if let State::Armed { deadline, .. } = &mut *state() {
        *deadline = Instant::now().checked_sub(Duration::from_millis(1));
    }
    let fresh_key = synthetic_event(CGEventType::KeyDown);
    assert!(
        handle_seen_with(CGEventType::KeyDown, &fresh_key, |_| {}),
        "expired Keyboard Borrow must drop fresh KeyDown instead of passing it to the agent window"
    );
    assert!(expire_at_limit_with(borrow_id, |_| {}));
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn tap_disable_while_draining_reenables_only_while_releases_remain() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 6. Tap disable during `State::Draining` re-enables the tap while
    // buffered releases remain (`pending_tail > 0`) so live presses cannot
    // overtake them, and leaves the tap off once the last release has
    // already been posted (`pending_tail == 0`).
    let drain_id = arm(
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
    let mut drain_posts = 0usize;
    let mut reenabled_while_releases_remain = false;
    let mut reenabled_after_last_release = false;
    finish_matching(Some(drain_id), None, true, None, |_| {
        drain_posts += 1;
        if drain_posts == 1 {
            assert_eq!(
                handle_tap_disabled_with(|| {
                    reenabled_while_releases_remain = true;
                    true
                }),
                None
            );
        } else {
            assert_eq!(
                handle_tap_disabled_with(|| {
                    reenabled_after_last_release = true;
                    true
                }),
                None
            );
        }
    });
    assert_eq!(drain_posts, 2);
    assert!(
        reenabled_while_releases_remain,
        "tap disable while buffered releases remain in Draining must immediately re-enable the tap"
    );
    assert!(
        !reenabled_after_last_release,
        "tap disable after the last buffered release posted must not re-enable the tap"
    );
}

#[test]
fn full_pre_expiry_queue_swallows_fresh_mouse_down() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 7. Full pre-expiry drain queue with `pending_tail > 0` must NOT let a
    // fresh MouseDown pass ahead of buffered releases.
    let full_id = arm(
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
    let mut full_checked = false;
    let mut full_swallowed = false;
    finish_matching(Some(full_id), None, true, None, |_| {
        if !full_checked {
            full_checked = true;
            if let State::Draining { held, .. } = &mut *state() {
                while held.len() < agent_screen_model::key_hold::MAX_EVENTS {
                    held.push(Queued::pre_expiry(
                        Kind::KeyDown,
                        Held(synthetic_event(CGEventType::KeyDown)),
                    ));
                }
            }
            let live_down = synthetic_event(CGEventType::LeftMouseDown);
            full_swallowed = handle_seen_with(CGEventType::LeftMouseDown, &live_down, |_| {});
            if let State::Draining { held, .. } = &mut *state() {
                held.clear();
            }
        }
    });
    assert!(full_checked);
    assert!(
        full_swallowed,
        "full pre-expiry drain queue must swallow fresh MouseDown rather than letting it overtake buffered releases"
    );
}

#[test]
fn post_expiry_mouse_down_in_armed_replays_at_its_own_location() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // 8. Post-expiry fresh MouseDown arriving in Armed behind a buffered
    // MouseUp queues as `post_expiry_live` and replays after MouseUp at its
    // own live coordinates (never relocated to the old saved `pointer`).
    let armed_tail_id = arm(
        Mode::Auto,
        Armed::new(),
        vec![(
            Kind::MouseUp,
            Held(synthetic_event(CGEventType::LeftMouseUp)),
        )],
    );
    if let State::Armed { deadline, .. } = &mut *state() {
        *deadline = Instant::now().checked_sub(Duration::from_millis(1));
    }
    let live_click = synthetic_event(CGEventType::LeftMouseDown);
    CGEvent::set_location(Some(&live_click), CGPoint::new(420.0, 310.0));
    assert!(handle_seen_with(
        CGEventType::LeftMouseDown,
        &live_click,
        |_| {}
    ));
    let mut tail_events = Vec::new();
    finish_matching(Some(armed_tail_id), Some((10.0, 20.0)), false, None, |ev| {
        tail_events.push((CGEvent::r#type(Some(ev)), CGEvent::location(Some(ev))));
    });
    assert_eq!(tail_events.len(), 2);
    assert_eq!(tail_events[0].0, CGEventType::LeftMouseUp);
    assert_eq!(tail_events[0].1, CGPoint::new(10.0, 20.0));
    assert_eq!(tail_events[1].0, CGEventType::LeftMouseDown);
    assert_eq!(tail_events[1].1, CGPoint::new(420.0, 310.0));
}
