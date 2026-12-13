use super::*;

use super::super::delivery::{finish_matching, finish_with};
use super::super::tap::{handle_seen_with, handle_tap_disabled_with};
use super::super::{Held, NEXT, Queued, STATE, State, held, hold_active_with, holding, state};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, ArmedEvent, ArmedVerdict, Kind};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
use std::sync::atomic::Ordering;
use std::time::Instant;

#[test]
fn armed_held_button_accounting_runs_under_state_lock() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();

    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    *state() = State::Armed {
        id,
        mode: Mode::Auto,
        borrow: false,
        armed: Armed::new(),
        started: Instant::now(),
        deadline: None,
        held: Vec::new(),
        tap_failed: false,
        tap_broken: false,
    };

    let ev = synthetic_event(CGEventType::LeftMouseDown);
    let mut called_under_lock = false;
    let seq = crate::mac::real_input::user_input_seq();
    let noted = crate::mac::real_input::noted_here();
    let mut noted_under_lock = 0;
    let swallowed = handle_seen_with(CGEventType::LeftMouseDown, &ev, |cg_ev| {
        // `STATE` is non-reentrant: `WouldBlock` proves `account_held`
        // ran strictly inside the `STATE` critical section.
        called_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
        noted_under_lock = crate::mac::real_input::noted_here();
        crate::mac::real_input::held_user_buttons(cg_ev);
    });
    assert!(swallowed);
    assert!(
        called_under_lock,
        "held_user_buttons must run while STATE is still locked in State::Armed"
    );
    assert_eq!(
        noted_under_lock,
        noted + 1,
        "a held event must be noted as the user's before STATE unlocks"
    );
    assert_eq!(crate::mac::real_input::noted_here(), noted + 1);
    assert!(crate::mac::real_input::user_input_seq() > seq);
    assert!(crate::mac::real_input::user_button_down());

    let mut replayed = Vec::new();
    finish_with(None, true, |ev| replayed.push(CGEvent::r#type(Some(ev))));
    crate::mac::real_input::user_buttons(CGEventType::LeftMouseUp);
    assert_eq!(replayed, vec![CGEventType::LeftMouseDown]);
    assert!(
        !crate::mac::real_input::user_button_down(),
        "held mouse-down from State::Armed must not survive finish() + physical mouse-up"
    );
}

#[test]
fn draining_held_button_accounting_runs_under_state_lock() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();

    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut armed = Armed::new();
    assert_eq!(
        armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 0),
        ArmedVerdict::Hold
    );
    *state() = State::Armed {
        id,
        mode: Mode::Auto,
        borrow: false,
        armed,
        started: Instant::now(),
        deadline: None,
        held: vec![Queued::pre_expiry(
            Kind::KeyDown,
            Held(synthetic_event(CGEventType::KeyDown)),
        )],
        tap_failed: false,
        tap_broken: false,
    };

    let mut replayed = Vec::new();
    let mut triggered = false;
    let mut swallowed = false;
    let mut called_under_lock = false;
    let seq = crate::mac::real_input::user_input_seq();
    let noted = crate::mac::real_input::noted_here();
    let mut noted_under_lock = 0;
    finish_with(None, true, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        replayed.push(kind);
        if !triggered && kind == CGEventType::KeyDown {
            triggered = true;
            // STATE is now State::Draining; queue a user LeftMouseDown into it.
            let mouse_ev = synthetic_event(CGEventType::LeftMouseDown);
            swallowed = handle_seen_with(CGEventType::LeftMouseDown, &mouse_ev, |cg_ev| {
                called_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
                noted_under_lock = crate::mac::real_input::noted_here();
                crate::mac::real_input::held_user_buttons(cg_ev);
            });
        }
    });
    crate::mac::real_input::user_buttons(CGEventType::LeftMouseUp);

    assert!(swallowed);
    assert_eq!(
        noted_under_lock,
        noted + 1,
        "an event queued while draining must be noted as the user's before STATE unlocks"
    );
    assert_eq!(crate::mac::real_input::noted_here(), noted + 1);
    assert!(crate::mac::real_input::user_input_seq() > seq);
    assert!(
        called_under_lock,
        "held_user_buttons must run while STATE is still locked in State::Draining"
    );
    assert_eq!(
        replayed,
        vec![CGEventType::KeyDown, CGEventType::LeftMouseDown]
    );
    assert!(
        !crate::mac::real_input::user_button_down(),
        "held mouse-down from State::Draining must not survive finish() + physical mouse-up"
    );
}

#[test]
fn a_held_key_counts_as_the_users_input() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    // The observer never sees a key the hold swallows: a Keyboard
    // Borrow reads the count to know the user came back.
    for mode in [Mode::Auto, Mode::Yolo] {
        arm(mode, Armed::new(), Vec::new());
        let seq = crate::mac::real_input::user_input_seq();
        let noted = crate::mac::real_input::noted_here();
        let ev = synthetic_event(CGEventType::KeyDown);
        assert!(handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
        assert_eq!(crate::mac::real_input::noted_here(), noted + 1);
        assert!(crate::mac::real_input::user_input_seq() > seq);
        assert!(holding());
        reset_test_state();
    }
}

#[test]
fn a_key_dropped_from_a_full_hold_counts_as_the_users_input() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let mut armed = Armed::new();
    let mut at = 0;
    while armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Yolo, at) != ArmedVerdict::Drop {
        at += 1;
        assert!(at < 10_000, "the hold never filled");
    }
    arm(Mode::Yolo, armed, Vec::new());
    let noted = crate::mac::real_input::noted_here();
    let ev = synthetic_event(CGEventType::KeyDown);
    assert!(handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
    assert_eq!(crate::mac::real_input::noted_here(), noted + 1);
    assert_eq!(held(), 0);
    reset_test_state();
}

#[test]
fn agent_screens_own_event_is_not_the_users_input() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    arm(Mode::Auto, Armed::new(), Vec::new());
    let noted = crate::mac::real_input::noted_here();
    // A Keyboard Borrow's own key, tagged as `ime::type_keys` tags it.
    let ev = synthetic_event(CGEventType::KeyDown);
    CGEvent::set_integer_value_field(
        Some(&ev),
        CGEventField::EventSourceUserData,
        crate::mac::real_input::TAG,
    );
    assert!(!handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
    assert_eq!(crate::mac::real_input::noted_here(), noted);
    assert!(!holding());
    // With no hold armed nothing is swallowed, and the observer notes it.
    reset_test_state();
    let ev = synthetic_event(CGEventType::KeyDown);
    assert!(!handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
    assert_eq!(crate::mac::real_input::noted_here(), noted);
}

#[test]
fn tap_reenable_failure_immediately_marks_hold_inactive() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let id = arm(Mode::Yolo, Armed::new(), Vec::new());
    let mut active_checked_under_lock = false;
    assert!(hold_active_with(id, || {
        active_checked_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
        true
    }));
    assert!(
        active_checked_under_lock,
        "hold_active_with must hold STATE across tap_enabled() so draining cannot interleave"
    );

    // Successful re-enable runs under STATE lock, keeps the tap armed for
    // teardown without returning a failed id, and marks sticky `tap_broken`
    // so `hold_active_with` immediately stops authorizing further typing
    // after the observation gap.
    let mut reenable_under_lock = false;
    assert_eq!(
        handle_tap_disabled_with(|| {
            reenable_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
            true
        }),
        None
    );
    assert!(
        reenable_under_lock,
        "handle_tap_disabled_with must hold STATE across re-enable so a replacement hold cannot be marked failed"
    );
    assert!(
        !hold_active_with(id, || true),
        "even a recovered tap outage leaves an observation gap and must stop authorizing typing"
    );

    // Failed re-enable marks `tap_failed` immediately and returns the hold id;
    // a duplicate disable callback for the same already-failed hold is ignored.
    assert_eq!(handle_tap_disabled_with(|| false), Some(id));
    assert!(!hold_active_with(id, || true));
    let mut duplicate_called = false;
    assert_eq!(
        handle_tap_disabled_with(|| {
            duplicate_called = true;
            false
        }),
        None
    );
    assert!(!duplicate_called);
    reset_test_state();
}

#[test]
fn hold_active_and_tap_disabled_reject_draining_hold() {
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_test_state();
    let id = arm(
        Mode::Yolo,
        Armed::new(),
        vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
    );

    let mut active_while_draining = true;
    let mut tap_polled_while_draining = false;
    let mut disable_while_draining = Some(999);
    let mut callback_ran = false;
    finish_matching(Some(id), None, true, None, |_| {
        callback_ran = true;
        // Inside `finish_matching`'s post callback, `STATE` is `State::Draining`
        // and the tap would still report enabled.
        active_while_draining = hold_active_with(id, || {
            tap_polled_while_draining = true;
            true
        });
        disable_while_draining = handle_tap_disabled_with(|| false);
    });
    assert!(callback_ran);
    assert!(!active_while_draining);
    assert!(!tap_polled_while_draining);
    assert_eq!(disable_while_draining, None);
    reset_test_state();
}
