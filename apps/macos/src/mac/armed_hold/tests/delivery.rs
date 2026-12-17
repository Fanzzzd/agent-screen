use super::*;

use super::super::delivery::{finish_matching, finish_matching_with_clock};
use super::super::tap::handle_tap_disabled_with;
use super::super::{
    expire_at_limit_with, expire_draining_at_limit, grace_over, hold_active_with, last,
    start_id_with,
};
use agent_screen_model::key_hold::MAX_EVENTS;
use std::cell::Cell;

fn drain_at_ms(
    id: u64,
    allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    mut now_ms: impl FnMut() -> u64,
    mut on_post: impl FnMut(CGEventType),
) -> (bool, Vec<CGEventType>) {
    let mut posted = Vec::new();
    let confirmed = finish_matching_with_clock(
        Some(id),
        None,
        true,
        allow_key_down,
        |started| started + Duration::from_millis(now_ms()),
        |ev| {
            let kind = CGEvent::r#type(Some(ev));
            posted.push(kind);
            on_post(kind);
        },
    )
    .confirmed;
    (confirmed, posted)
}

#[test]
fn reconnecting_mouse_replays_the_press_at_the_saved_user_point() {
    let _serial = serial();
    let mut turn = agent_screen_model::pointer_turn::PointerTurn::default();
    let home = (10., 20.);
    let grant = turn.save(home).unwrap();
    turn.arm(grant);
    turn.try_detach(|_| true).unwrap();
    let (kind, event) = held_mouse_down();
    CGEvent::set_location(Some(&event.0), CGPoint::new(800., 600.));
    let id = arm(
        Mode::Yolo,
        Armed::new(),
        vec![(kind, event), held_mouse_up()],
    );
    turn.reconnecting();
    let users = &[crate::model::Rect::new(0., 0., 100., 100.)];
    assert_eq!(turn.restore(grant, true, users), Some(home));
    assert_eq!(
        drain_located(id, turn.saved_position(grant, users)),
        vec![
            (MOUSE_DOWN, CGPoint::new(10., 20.)),
            (MOUSE_UP, CGPoint::new(10., 20.)),
        ]
    );
}

#[test]
fn grant_replay_resolves_each_mouse_event_on_the_remaining_screens() {
    use super::super::{delivery::finish_matching_with_hooks, replay::ReplayPointer};
    use crate::model::Rect;
    let _serial = serial();
    let mut turn = agent_screen_model::pointer_turn::PointerTurn::default();
    let grant = turn.save((125., 50.)).unwrap();
    let displays = [
        Rect::new(0., 0., 100., 100.),
        Rect::new(100., 0., 100., 100.),
    ];
    let count = Cell::new(2);
    let resolve = || turn.saved_position(grant, &displays[..count.get()]);
    let id = arm_auto(vec![
        held_mouse_down(),
        held_mouse_up(),
        held_mouse_down(),
        held_mouse_up(),
    ]);
    let mut posted = Vec::new();
    finish_matching_with_hooks(
        Some(id),
        ReplayPointer::Grant(&resolve),
        true,
        None,
        |_| Instant::now(),
        || true,
        |event| posted.push((CGEvent::r#type(Some(event)), CGEvent::location(Some(event)))),
        |_| count.set(count.get() - 1),
    );
    assert_eq!(
        posted,
        [
            (MOUSE_DOWN, CGPoint::new(125., 50.)),
            (MOUSE_UP, CGPoint::new(99., 50.)),
        ]
    );
}

#[test]
fn start_refuses_while_draining_and_drain_never_clobbers_replacement_hold() {
    let _serial = serial();
    let id1 = arm(Mode::Yolo, Armed::new(), vec![held_key()]);

    // Starting a new hold while `id1` is still draining must be refused.
    let mut start_during_drain = Some(999);
    let mut enable_called = false;
    drain_with(id1, |_| {
        start_during_drain = start_id_with(
            Mode::Auto,
            false,
            |_| {
                enable_called = true;
                true
            },
            || {},
        );
    });
    assert_eq!(start_during_drain, None);
    assert!(!enable_called);

    // Once draining finished and returned to `Idle`, a new hold starts cleanly.
    let id2 = start_id_with(Mode::Auto, false, |_| true, || {}).expect("idle accepts new hold");
    assert!(hold_active_with(id2, || true));

    // Defensive check: even if state is replaced mid-drain, the old drain
    // loop only transitions its own `drain_id` and never clears the replacement.
    let id_old = arm(Mode::Yolo, Armed::new(), vec![held_key()]);
    let mut replacement_id = 0;
    drain_with(id_old, |_| replacement_id = arm_auto(Vec::new()));
    assert!(
        hold_active_with(replacement_id, || true),
        "old drain must never clear a replacement hold"
    );
}

#[test]
fn timeout_finish_marks_hold_inactive_and_finish_id_ignores_newer_holds() {
    let _serial = serial();
    let id1 = arm(Mode::Yolo, Armed::new(), Vec::new());
    assert!(hold_active_with(id1, || true));

    // Simulate `limit_later` releasing hold id1 after MAX_HOLD_MS.
    drain_types(id1, false);
    assert!(!hold_active_with(id1, || true));
    assert!(!grace_over());

    // Starting id2: id1 stays inactive, and `finish_matching(Some(id1))` leaves id2 alone.
    let id2 = arm(Mode::Yolo, Armed::new(), Vec::new());
    assert!(!hold_active_with(id1, || true));
    assert!(hold_active_with(id2, || true));
    drain_types(id1, false);
    assert!(hold_active_with(id2, || true));
}

#[test]
fn replayed_click_drops_subsequent_key_downs_only_for_checked_borrow_not_ordinary_grants() {
    let _serial = serial();
    let id = arm_auto(vec![held_mouse_down(), held_key(), held_key_up()]);

    // Checked borrow hand-back (`Some(&mut check)`): any KeyDown after a replayed
    // MouseDown — initial or queued while draining — is dropped.
    let queued_late = Cell::new(false);
    let mut posted = Vec::new();
    let mut always_ok = |_: Instant| true;
    let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut always_ok), |ev| {
        let kind = CGEvent::r#type(Some(ev));
        posted.push(kind);
        if kind == MOUSE_DOWN && !queued_late.replace(true) {
            assert!(see_event(KEY_DOWN));
        }
    });
    assert!(!stayed_confirmed);
    assert_eq!(posted, vec![MOUSE_DOWN, KEY_UP]);
    let stats = last().expect("stats recorded");
    assert!(!stats.sent);
    assert_eq!(stats.discarded, 2);

    // Ordinary Auto/YOLO Input Grant (`None`): preserves ADR 0025 in-order replay.
    let id2 = arm_auto(vec![held_mouse_down(), held_key(), held_key_up()]);
    assert_eq!(
        drain_types(id2, true),
        (true, vec![MOUSE_DOWN, KEY_DOWN, KEY_UP])
    );
}

#[test]
fn checked_drain_never_posts_a_key_whose_ax_check_crosses_max_hold_ms() {
    let _serial = serial();
    let id = arm_auto_seen(Kind::KeyDown, vec![held_key(), held_key(), held_key_up()]);

    // Deadline is `100 + 3000 = 3100 ms`. Key 1 starts at 2950 ms and its check
    // crosses to 3150 ms: rejects key 1 AND skips key 2 without calling `check` again.
    let now_ms = Cell::new(2950u64);
    let ax_calls = Cell::new(0usize);
    let seen_deadline = Cell::new(None::<Instant>);
    let mut slow_check = |deadline: Instant| {
        ax_calls.set(ax_calls.get() + 1);
        seen_deadline.set(Some(deadline));
        now_ms.set(3150);
        true
    };
    let (ok, posted) = drain_at_ms(id, Some(&mut slow_check), || now_ms.get(), |_| {});
    assert!(!ok);
    assert_eq!(ax_calls.get(), 1);
    assert!(seen_deadline.get().is_some());
    assert_eq!(posted, vec![KEY_UP]);
    assert_eq!(last().expect("stats recorded").discarded, 2);

    // Starting at/past the deadline skips `check` completely and drops key 1.
    let id2 = arm_auto_seen(Kind::KeyDown, vec![held_key(), held_key_up()]);
    let ax_calls2 = Cell::new(0usize);
    let mut check2 = |_: Instant| {
        ax_calls2.set(ax_calls2.get() + 1);
        true
    };
    assert_eq!(
        drain_at_ms(id2, Some(&mut check2), || 3100, |_| {}),
        (false, vec![KEY_UP])
    );
    assert_eq!(ax_calls2.get(), 0);

    // Ordinary Auto/YOLO Input Grant (`None`) ALSO drops buffered KeyDowns past deadline.
    let id3 = arm_auto_seen(Kind::KeyDown, vec![held_key(), held_key(), held_key_up()]);
    let grant_ms = Cell::new(2950u64);
    assert_eq!(
        drain_at_ms(id3, None, || grant_ms.get(), |_| grant_ms.set(3150)),
        (false, vec![KEY_DOWN, KEY_UP])
    );
}

#[test]
fn armed_hold_past_deadline_stops_swallowing_and_expires_cleanly() {
    let _serial = serial();
    // 1. Armed hold past its deadline stops swallowing immediately.
    let armed_id = arm_auto(Vec::new());
    expire_armed_deadline();
    assert!(!see_event(KEY_DOWN));
    assert!(!expire_draining_at_limit(armed_id));
    assert!(expire_at_limit_with(armed_id, |_| {}));
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expiry_mid_drain_drops_stale_mouse_down_and_replays_fresh_one_after_release() {
    let _serial = serial();
    // 2. Expiry mid-drain drops stale buffered MouseDown, drains queued
    // MouseUp first, and replays fresh post-expiry MouseDown in order.
    let id = arm_auto_seen(Kind::KeyDown, vec![held_key(), held_mouse_down()]);
    let mut posted = Vec::new();
    let mut check_ran = false;
    let mut check = |_: Instant| {
        check_ran = true;
        assert!(see_event(MOUSE_UP));
        assert!(expire_at_limit_with(id, |_| {}));
        assert!(
            see_event(MOUSE_DOWN),
            "live second MouseDown must not overtake queued MouseUp"
        );
        false
    };
    let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut check), |ev| {
        posted.push(CGEvent::r#type(Some(ev)));
    });
    assert!(check_ran && !stayed_confirmed);
    assert_eq!(
        posted,
        vec![MOUSE_UP, MOUSE_DOWN],
        "expired drain must drop stale buffered MouseDown, emit buffered release first, and replay fresh post-expiry MouseDown in order"
    );
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expiry_without_pending_release_passes_live_input_through() {
    let _serial = serial();
    // 3. When expiry happens with NO pending MouseUp and NO post in flight,
    // live input passes straight through immediately.
    let id_free = arm_auto_seen(Kind::KeyDown, vec![held_key()]);
    let mut check_free = |_: Instant| {
        assert!(expire_at_limit_with(id_free, |_| {}));
        assert!(!see_event(KEY_DOWN));
        assert!(!see_event(MOUSE_UP));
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
    let _serial = serial();
    // 4. When expiry happens while a buffered tail release remains,
    // concurrent live MouseUp and MouseDown queue behind it in FIFO order.
    let id = arm_auto_seen(Kind::MouseDown, vec![held_mouse_down(), held_key_up()]);
    let posted = drain_once_on(id, MOUSE_DOWN, || {
        assert!(expire_at_limit_with(id, |_| {}));
        assert!(
            see_event(MOUSE_UP),
            "MouseUp while a tail release remains must queue behind it"
        );
        assert!(
            see_event(MOUSE_DOWN),
            "second MouseDown must not overtake queued MouseUp"
        );
    });
    assert_eq!(posted, vec![MOUSE_DOWN, KEY_UP, MOUSE_UP, MOUSE_DOWN]);
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn expired_keyboard_borrow_armed_hold_drops_fresh_key_down() {
    let _serial = serial();
    // 5. Keyboard Borrow `State::Armed` past deadline drops fresh `KeyDown`
    // even with no pending releases while AX hand-back is still in flight.
    let borrow_id = arm_auto_borrow(vec![held_key()]);
    expire_armed_deadline();
    assert!(
        see_event(KEY_DOWN),
        "expired Keyboard Borrow must drop fresh KeyDown instead of passing it to the agent window"
    );
    assert!(expire_at_limit_with(borrow_id, |_| {}));
    assert!(matches!(*state(), State::Idle));
}

#[test]
fn tap_disable_while_draining_reenables_only_while_releases_remain() {
    let _serial = serial();
    // 6. Tap disable during `State::Draining` re-enables only while
    // `pending_tail > 0`, and leaves the tap off once the last release posted.
    let drain_id = arm_auto(vec![held_mouse_up(), held_key_up()]);
    let mut drain_posts = 0usize;
    let mut reenabled_while_releases_remain = false;
    let mut reenabled_after_last_release = false;
    drain_with(drain_id, |_| {
        drain_posts += 1;
        let flag = if drain_posts == 1 {
            &mut reenabled_while_releases_remain
        } else {
            &mut reenabled_after_last_release
        };
        assert_eq!(
            handle_tap_disabled_with(|| {
                *flag = true;
                true
            }),
            None
        );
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
    let _serial = serial();
    // 7. Full pre-expiry drain queue with `pending_tail > 0` must NOT let a
    // fresh MouseDown pass ahead of buffered releases.
    let full_id = arm_auto(vec![held_mouse_up(), held_key_up()]);
    let mut full_checked = false;
    let mut full_swallowed = false;
    drain_once_on(full_id, MOUSE_UP, || {
        full_checked = true;
        if let State::Draining { held, .. } = &mut *state() {
            while held.len() < MAX_EVENTS {
                let (kind, ev) = held_key();
                held.push(Queued::pre_expiry(kind, ev));
            }
        }
        full_swallowed = see_event(MOUSE_DOWN);
        if let State::Draining { held, .. } = &mut *state() {
            held.clear();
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
    let _serial = serial();
    // 8. Post-expiry fresh MouseDown arriving in Armed behind a buffered
    // MouseUp replays after MouseUp at its own live coordinates.
    let armed_tail_id = arm_auto(vec![held_mouse_up()]);
    expire_armed_deadline();
    assert!(see_click_at(420.0, 310.0));
    assert_eq!(
        drain_located(armed_tail_id, Some((10.0, 20.0))),
        vec![
            (MOUSE_UP, CGPoint::new(10.0, 20.0)),
            (MOUSE_DOWN, CGPoint::new(420.0, 310.0)),
        ]
    );
}
