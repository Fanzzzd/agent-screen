mod gates;

use super::gate::{ACTIVE_LOCK_ID, LOCKED, TAP_CTRL};
use super::tap::{handle_seen, handle_seen_with};
use super::{
    AcquireError, HoldBudget, LoanGate, State, TEST_LOCK, WATCHDOG_EPOCH, bind_loan, emergency_seq,
    ensure_watchdog_with, held, held_stop_mods, hold_active_with, hold_budget, is_lock_active,
    locked, post_while_armed_with, start_lock_with, state, unlock, unlock_id, unlock_matching,
    unlock_matching_with, with_mouse_gate, within_hold_budget,
};
use crate::mac::real_input::{self, TAG as REAL_INPUT_TAG};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::{MAX_LOCK_MS, Modifiers};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType, CGMouseButton};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn no_held() -> (u32, Modifiers, Vec<u16>) {
    (0, Modifiers::empty(), Vec::new())
}

fn reset() {
    let _ = unlock_matching(None, false);
    *state() = State::Idle;
    ACTIVE_LOCK_ID.store(0, Ordering::SeqCst);
    LOCKED.store(false, Ordering::SeqCst);
    crate::mac::ime::clear_stop();
    real_input::clear_held_user_buttons();
}

#[test]
fn swallows_in_lock_events_without_dirtying_user_buttons_or_seq() {
    let _g = TEST_LOCK.lock();
    reset();

    let id = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        Some((120.0, 240.0)),
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    assert!(locked());
    assert!(hold_active_with(id, || true));
    assert!(matches!(hold_budget(id), HoldBudget::Until(_)));
    assert!(within_hold_budget(
        id,
        Instant::now() + Duration::from_secs(10)
    ));

    let seq_before = real_input::user_input_seq();
    let activity_before = real_input::activity_here();
    let click = CGEvent::new_mouse_event(
        None,
        CGEventType::LeftMouseDown,
        CGPoint::new(50.0, 60.0),
        CGMouseButton::Left,
    )
    .unwrap();
    assert!(handle_seen(CGEventType::LeftMouseDown, &click));
    assert!(!real_input::user_button_down());

    let key = CGEvent::new_keyboard_event(None, 0, true).unwrap();
    assert!(handle_seen(CGEventType::KeyDown, &key));
    assert_eq!(held(), 2);
    assert_eq!(real_input::user_input_seq(), seq_before);
    assert_eq!(real_input::activity_here(), activity_before + 2);

    let ours = CGEvent::new_mouse_event(
        None,
        CGEventType::LeftMouseDown,
        CGPoint::new(300.0, 400.0),
        CGMouseButton::Left,
    )
    .unwrap();
    CGEvent::set_integer_value_field(
        Some(&ours),
        CGEventField::EventSourceUserData,
        REAL_INPUT_TAG,
    );
    assert!(!handle_seen(CGEventType::LeftMouseDown, &ours));
    assert_eq!(real_input::activity_here(), activity_before + 2);

    unlock_id(id);
    assert!(!locked());
    assert_eq!(held(), 0);
    assert_eq!(hold_budget(id), HoldBudget::Ended);
}

#[test]
fn passes_prelock_releases_and_preserves_non_modifier_flags() {
    let _g = TEST_LOCK.lock();
    reset();

    let saved = (333.0, 444.0);
    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        Some(saved),
        1_u32 << 0,
        Modifiers::SHIFT,
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");

    let up = CGEvent::new_mouse_event(
        None,
        CGEventType::LeftMouseUp,
        CGPoint::new(999.0, 888.0),
        CGMouseButton::Left,
    )
    .unwrap();
    assert!(!handle_seen(CGEventType::LeftMouseUp, &up));
    let loc = CGEvent::location(Some(&up));
    assert!((loc.x - saved.0).abs() < 0.01 && (loc.y - saved.1).abs() < 0.01);

    let up2 = CGEvent::new_mouse_event(
        None,
        CGEventType::LeftMouseUp,
        CGPoint::new(999.0, 888.0),
        CGMouseButton::Left,
    )
    .unwrap();
    assert!(handle_seen(CGEventType::LeftMouseUp, &up2));

    let cmd_down = CGEvent::new_keyboard_event(None, 55, true).unwrap();
    CGEvent::set_flags(
        Some(&cmd_down),
        CGEventFlags::MaskShift | CGEventFlags::MaskCommand | CGEventFlags::MaskAlphaShift,
    );
    assert!(handle_seen(CGEventType::FlagsChanged, &cmd_down));
    assert_eq!(held_stop_mods(), Modifiers::COMMAND);

    let shift_up = CGEvent::new_keyboard_event(None, 56, false).unwrap();
    CGEvent::set_flags(
        Some(&shift_up),
        CGEventFlags::MaskCommand | CGEventFlags::MaskAlphaShift,
    );
    assert!(!handle_seen(CGEventType::FlagsChanged, &shift_up));
    let out = CGEvent::flags(Some(&shift_up));
    assert!(!out.intersects(CGEventFlags::MaskShift | CGEventFlags::MaskCommand));
    assert!(out.contains(CGEventFlags::MaskAlphaShift));

    let pre_key_up = CGEvent::new_keyboard_event(None, 12, false).unwrap();
    assert!(!handle_seen(CGEventType::KeyUp, &pre_key_up));

    let in_key_down = CGEvent::new_keyboard_event(None, 13, true).unwrap();
    let in_key_up = CGEvent::new_keyboard_event(None, 13, false).unwrap();
    assert!(handle_seen(CGEventType::KeyDown, &in_key_down));
    assert!(handle_seen(CGEventType::KeyUp, &in_key_up));

    unlock_id(id);
    assert_eq!(held_stop_mods(), Modifiers::empty());
}

#[test]
fn stop_chord_unlocks_immediately_and_swallows_the_chord_event() {
    let _g = TEST_LOCK.lock();
    reset();

    let id = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    assert!(locked());

    let chord = CGEvent::new_keyboard_event(None, 47, true).unwrap();
    CGEvent::set_flags(
        Some(&chord),
        CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskCommand,
    );
    assert!(handle_seen(CGEventType::KeyDown, &chord));
    assert!(!locked());
    assert!(!hold_active_with(id, || true));
}

#[test]
fn dead_man_expiry_unlocks_and_swallows_boundary_event() {
    let _g = TEST_LOCK.lock();
    reset();

    let _id = start_lock_with(
        Mode::Auto,
        0,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    assert!(locked());

    let key = CGEvent::new_keyboard_event(None, 0, true).unwrap();
    assert!(handle_seen(CGEventType::KeyDown, &key));
    assert!(!locked());
}

#[test]
fn rollback_and_turn_refusal_never_leave_lock_active() {
    let _g = TEST_LOCK.lock();
    reset();

    assert!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            None,
            || true,
            |_| false,
            || true,
            no_held,
            || {},
        )
        .is_err()
    );
    assert!(!locked());

    let mut synced = false;
    assert!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            None,
            || true,
            |_| true,
            || false,
            no_held,
            || synced = true,
        )
        .is_err()
    );
    assert!(synced);
    assert!(!locked());

    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    let mut posted = false;
    assert_eq!(
        post_while_armed_with(id, || true, |active| active, || posted = true),
        Ok(())
    );
    assert!(posted);
    assert_eq!(
        post_while_armed_with(id, || false, |active| active, || {}),
        Err(false)
    );

    unlock();
    assert!(!locked());
}

#[test]
fn emergency_unlock_synchronously_cancels_loan_and_blocks_detach_or_post() {
    let _g = TEST_LOCK.lock();
    reset();

    let id = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    let loan_ok = Arc::new(AtomicBool::new(true));
    assert!(bind_loan(id, &loan_ok));
    let emg_before = emergency_seq();
    let valid = || loan_ok.load(Ordering::SeqCst) && is_lock_active(id);
    assert!(valid());

    // Stop chord fires on the tap thread before the main thread runs StopChord.
    let chord = CGEvent::new_keyboard_event(None, 47, true).unwrap();
    CGEvent::set_flags(
        Some(&chord),
        CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskCommand,
    );
    assert!(handle_seen(CGEventType::KeyDown, &chord));

    assert!(
        !loan_ok.load(Ordering::SeqCst),
        "emergency unlock must synchronously clear loan_ok"
    );
    assert!(!is_lock_active(id));
    assert!(emergency_seq() > emg_before);
    assert!(!valid());

    // Even if a main-thread queue tick briefly flips loan_ok back to true and
    // another lock generation starts later, the old LockId remains invalid.
    loan_ok.store(true, Ordering::SeqCst);
    assert!(!valid());

    let id2 = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("new lock starts");
    assert!(!valid(), "stale LockId must not pass under a new lock");
    assert!(!bind_loan(id, &loan_ok));
    assert!(!loan_ok.load(Ordering::SeqCst));
    unlock_id(id2);
}

#[test]
fn watchdog_is_mandatory_retryable_and_woken_before_tap_ipc() {
    let _g = TEST_LOCK.lock();
    reset();

    // Failed watchdog spawn does not permanently poison initialization; later
    // attempts retry and succeed once spawn succeeds.
    let running = AtomicBool::new(false);
    let init = Mutex::new(());
    assert!(!ensure_watchdog_with(&running, &init, || false));
    assert!(!running.load(Ordering::Acquire));
    assert!(ensure_watchdog_with(&running, &init, || true));
    assert!(running.load(Ordering::Acquire));
    assert!(ensure_watchdog_with(&running, &init, || {
        panic!("already running watchdog must not respawn")
    }));

    // Lock acquisition refuses to proceed if watchdog is unavailable.
    assert!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            None,
            || false,
            |_| panic!("must not register turn without watchdog"),
            || panic!("must not enable tap without watchdog"),
            no_held,
            || {},
        )
        .is_err()
    );
    assert!(!locked());

    // Watchdog epoch advances BEFORE enable_tap() IPC runs.
    let epoch_before = WATCHDOG_EPOCH.load(Ordering::Acquire);
    let mut woken_before_ipc = false;
    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || {
            woken_before_ipc = WATCHDOG_EPOCH.load(Ordering::Acquire) > epoch_before;
            true
        },
        no_held,
        || {},
    )
    .expect("lock starts");
    assert!(woken_before_ipc, "watchdog must wake before tap enable IPC");
    unlock_id(id);

    // If watchdog expires while enable_tap() is blocked in IPC, start_lock_with
    // syncs the tap off and returns None instead of returning a dead LockId.
    let mut rolled_back_tap = false;
    let expired_mid_ipc = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || {
            assert!(unlock_matching(None, true));
            true
        },
        no_held,
        || rolled_back_tap = true,
    );
    assert_eq!(expired_mid_ipc, Err(AcquireError::Unavailable));
    assert!(rolled_back_tap);
    assert!(!locked());
}

#[test]
fn prelock_autorepeat_and_expiry_boundary_never_drop_key_release() {
    let _g = TEST_LOCK.lock();
    reset();

    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");

    // Pre-lock key 12 produces an autorepeat KeyDown during lock; its KeyUp
    // must still pass through cleanly.
    let repeat_down = CGEvent::new_keyboard_event(None, 12, true).unwrap();
    CGEvent::set_integer_value_field(Some(&repeat_down), CGEventField::KeyboardEventAutorepeat, 1);
    assert!(handle_seen(CGEventType::KeyDown, &repeat_down));
    let pre_up = CGEvent::new_keyboard_event(None, 12, false).unwrap();
    assert!(!handle_seen(CGEventType::KeyUp, &pre_up));
    unlock_id(id);

    // Pre-lock key 12 released right at/after expiry must unlock AND pass through.
    let _exp_id = start_lock_with(
        Mode::Auto,
        0,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("expired lock starts");
    assert!(!handle_seen(CGEventType::KeyUp, &pre_up));
    assert!(!locked());
}

#[test]
fn input_that_ends_the_lock_is_activity_even_when_another_unlock_wins() {
    let _g = TEST_LOCK.lock();
    for (max_ms, code, flags) in [
        (
            MAX_LOCK_MS,
            47,
            CGEventFlags::MaskCommand.0
                | CGEventFlags::MaskControl.0
                | CGEventFlags::MaskAlternate.0,
        ),
        (0, 0, 0),
    ] {
        reset();
        start_lock_with(
            Mode::Auto,
            max_ms,
            None,
            0,
            Modifiers::empty(),
            None,
            || true,
            |_| true,
            || true,
            no_held,
            || {},
        )
        .expect("lock starts");
        let key = CGEvent::new_keyboard_event(None, code, true).unwrap();
        CGEvent::set_flags(Some(&key), CGEventFlags::from_bits_retain(flags));
        let before = real_input::activity_here();
        let emergencies = emergency_seq();
        let swallowed = handle_seen_with(CGEventType::KeyDown, &key, |_| {
            assert_eq!(real_input::activity_here(), before + 1, "noted first");
            unlock_matching(None, false);
            false
        });
        assert!(swallowed);
        assert!(!locked());
        assert_eq!(emergency_seq(), emergencies, "the ordinary unlock won");
    }
}

#[test]
fn emergency_unlock_reassociates_without_waiting_on_stalled_tap_ctrl() {
    let _g = TEST_LOCK.lock();
    reset();

    let id = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    let loan_ok = Arc::new(AtomicBool::new(true));
    assert!(bind_loan(id, &loan_ok));

    // Hold TAP_CTRL on this thread to simulate a stalled enable_tap IPC.
    let _stalled_ipc = TAP_CTRL.lock();
    let reassociated = Arc::new(AtomicBool::new(false));
    let reassociated_flag = Arc::clone(&reassociated);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<bool>(1);
    std::thread::spawn(move || {
        let unlocked = unlock_matching_with(
            Some(id),
            true,
            || {
                reassociated_flag.store(true, Ordering::SeqCst);
            },
            |emerg| {
                assert!(emerg);
                assert!(TAP_CTRL.try_lock().is_none());
            },
        );
        done_tx.send(unlocked).ok();
    });
    assert!(
        done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("emergency unlock must not block on stalled TAP_CTRL")
    );
    assert!(reassociated.load(Ordering::SeqCst));
    assert!(!loan_ok.load(Ordering::SeqCst));
    assert!(!is_lock_active(id));
}

#[test]
fn mouse_gate_and_post_gate_serialize_worker_against_emergency_unlock() {
    let _g = TEST_LOCK.lock();
    reset();

    // 1. Worker enters MOUSE_GATE first -> Stop reassociates strictly AFTER detach.
    let id = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock starts");
    let loan_ok = Arc::new(AtomicBool::new(true));
    assert!(bind_loan(id, &loan_ok));

    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (in_detach_tx, in_detach_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let order_w = Arc::clone(&order);
    let ok_w = Arc::clone(&loan_ok);
    let worker = std::thread::spawn(move || {
        with_mouse_gate(|| {
            let gate = LoanGate {
                ok: &ok_w,
                lock_id: id,
                cover: crate::mac::glow_place::test_pass(),
            };
            assert!(gate.valid());
            in_detach_tx.send(()).ok();
            std::thread::sleep(Duration::from_millis(25));
            order_w.lock().push("detach");
        });
    });
    in_detach_rx.recv().unwrap();
    let order_s = Arc::clone(&order);
    assert!(unlock_matching_with(
        Some(id),
        true,
        || order_s.lock().push("reassociate"),
        |_| {},
    ));
    worker.join().unwrap();
    assert_eq!(*order.lock(), vec!["detach", "reassociate"]);

    // 2. Worker inside POST_GATE finishes before Stop returns; later post is blocked.
    let id2 = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("lock 2 starts");
    let loan_ok2 = Arc::new(AtomicBool::new(true));
    assert!(bind_loan(id2, &loan_ok2));

    let post_order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (in_post_tx, in_post_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let post_order_w = Arc::clone(&post_order);
    let ok_w2 = Arc::clone(&loan_ok2);
    let poster = std::thread::spawn(move || {
        let gate = LoanGate {
            ok: &ok_w2,
            lock_id: id2,
            cover: crate::mac::glow_place::test_pass(),
        };
        assert!(gate.post(|| {
            in_post_tx.send(()).ok();
            std::thread::sleep(Duration::from_millis(25));
            post_order_w.lock().push("in_flight_post");
        }));
    });
    in_post_rx.recv().unwrap();
    assert!(unlock_matching_with(Some(id2), true, || {}, |_| {}));
    post_order.lock().push("stop_returned");
    poster.join().unwrap();
    assert_eq!(*post_order.lock(), vec!["in_flight_post", "stop_returned"]);

    // Any post attempt after Stop returns is synchronously rejected.
    let gate = LoanGate {
        ok: &loan_ok2,
        lock_id: id2,
        cover: crate::mac::glow_place::test_pass(),
    };
    let mut posted_after = false;
    assert!(!gate.post(|| posted_after = true));
    assert!(!posted_after);
}

#[test]
fn pre_tap_press_union_passes_release_without_sticking() {
    let _g = TEST_LOCK.lock();
    reset();

    let saved = (222.0, 333.0);
    // Initial snapshot saw nothing held; button 0 and Shift were pressed
    // between snapshot and enable_tap() activation.
    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        Some(saved),
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        || (1_u32 << 0, Modifiers::SHIFT, vec![56]),
        || {},
    )
    .expect("lock starts");

    let up = CGEvent::new_mouse_event(
        None,
        CGEventType::LeftMouseUp,
        CGPoint::new(900.0, 900.0),
        CGMouseButton::Left,
    )
    .unwrap();
    assert!(!handle_seen(CGEventType::LeftMouseUp, &up));
    let loc = CGEvent::location(Some(&up));
    assert!((loc.x - saved.0).abs() < 0.01 && (loc.y - saved.1).abs() < 0.01);

    let shift_up = CGEvent::new_keyboard_event(None, 56, false).unwrap();
    CGEvent::set_flags(Some(&shift_up), CGEventFlags::empty());
    assert!(!handle_seen(CGEventType::FlagsChanged, &shift_up));
    unlock_id(id);
}
