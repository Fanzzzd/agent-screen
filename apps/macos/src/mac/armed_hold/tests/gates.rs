use super::super::tap::handle_seen;
use super::super::{
    AcquireError, LoanGate, TEST_LOCK, bind_loan, emergency_seq, locked, start_lock_with,
    unlock_id, unlock_matching, unlock_matching_with,
};
use super::{no_held, reset};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::{MAX_LOCK_MS, Modifiers};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

const NX_DEVICELSHIFT: u64 = 0x0000_0002;
const NX_DEVICERSHIFT: u64 = 0x0000_0004;

#[test]
fn post_gate_wraps_invalidation_so_no_post_runs_after_emergency_unlock() {
    let _g = TEST_LOCK.lock();
    reset();

    // 1. Worker already inside POST_GATE must STILL observe valid auth and the
    //    pre-stop emergency_seq throughout `send()`, proving emergency unlock
    //    acquires POST_GATE BEFORE invalidating loan_ok / ACTIVE_LOCK_ID.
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
    let seq_before = emergency_seq();

    let (in_post_tx, in_post_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let ok_w = Arc::clone(&loan_ok);
    let worker = std::thread::spawn(move || {
        let gate = LoanGate {
            ok: &ok_w,
            lock_id: id,
            cover: crate::mac::glow_place::test_pass(),
        };
        assert!(gate.post(|| {
            in_post_tx.send(()).ok();
            std::thread::sleep(Duration::from_millis(30));
            assert!(
                gate.valid(),
                "emergency unlock must not invalidate before acquiring POST_GATE"
            );
            assert_eq!(emergency_seq(), seq_before);
        }));
    });
    in_post_rx.recv().unwrap();
    assert!(unlock_matching_with(Some(id), true, || {}, |_| {}));
    worker.join().unwrap();
    assert!(emergency_seq() > seq_before);
    assert!(!loan_ok.load(Ordering::SeqCst));

    // 2. Worker that passed an earlier `valid()` check right before emergency
    //    unlock invalidates under POST_GATE must be rejected inside `post()`.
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
    let gate2 = LoanGate {
        ok: &loan_ok2,
        lock_id: id2,
        cover: crate::mac::glow_place::test_pass(),
    };
    assert!(gate2.valid());
    assert!(unlock_matching_with(Some(id2), true, || {}, |_| {}));
    assert!(!gate2.post(|| panic!("post closure must never run after invalidation")));
}

#[test]
fn concurrent_posts_never_run_after_emergency_invalidation() {
    let _g = TEST_LOCK.lock();
    reset();

    // Multiple workers hammer `LoanGate::post` while emergency unlock fires;
    // no `send()` closure may ever observe post-invalidation state.
    for _ in 0..8 {
        let id3 = start_lock_with(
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
        .expect("storm lock starts");
        let loan_ok3 = Arc::new(AtomicBool::new(true));
        assert!(bind_loan(id3, &loan_ok3));
        let seq3 = emergency_seq();
        let barrier = Arc::new(Barrier::new(5));
        let ran = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let ok_t = Arc::clone(&loan_ok3);
            let bar_t = Arc::clone(&barrier);
            let ran_t = Arc::clone(&ran);
            threads.push(std::thread::spawn(move || {
                let gate = LoanGate {
                    ok: &ok_t,
                    lock_id: id3,
                    cover: crate::mac::glow_place::test_pass(),
                };
                bar_t.wait();
                for _ in 0..64 {
                    if !gate.post(|| {
                        assert!(
                            gate.valid(),
                            "post executed with invalid gate after emergency unlock"
                        );
                        assert_eq!(
                            emergency_seq(),
                            seq3,
                            "post executed after EMERGENCY_SEQ advanced"
                        );
                        ran_t.fetch_add(1, Ordering::Relaxed);
                    }) {
                        break;
                    }
                }
            }));
        }
        barrier.wait();
        assert!(unlock_matching_with(Some(id3), true, || {}, |_| {}));
        for t in threads {
            t.join().unwrap();
        }
        assert!(emergency_seq() > seq3);
        let gate_after = LoanGate {
            ok: &loan_ok3,
            lock_id: id3,
            cover: crate::mac::glow_place::test_pass(),
        };
        assert!(!gate_after.post(|| panic!("post ran after storm unlock")));
    }
}

#[test]
fn seq_checked_acquire_blocks_emergency_advance_at_every_stage() {
    let _g = TEST_LOCK.lock();
    reset();

    let grant_seq = emergency_seq();

    // Stage 1: emergency unlock already fired before start_lock_with.
    let active = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        Some(grant_seq),
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("initial lock starts");
    assert!(unlock_matching(Some(active), true));
    assert_eq!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            Some(grant_seq),
            || panic!("must fail fast on seq mismatch before watchdog"),
            |_| panic!("must not register turn on seq mismatch"),
            || panic!("must not enable tap on seq mismatch"),
            no_held,
            || {},
        ),
        Err(AcquireError::EmergencyStopped)
    );
    assert!(!locked());

    // Stage 2: emergency unlock fires AFTER register_turn, right before STATE.
    let seq2 = emergency_seq();
    let other = start_lock_with(
        Mode::Yolo,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        Some(seq2),
        || true,
        |_| true,
        || true,
        no_held,
        || {},
    )
    .expect("other lock starts");
    assert_eq!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            Some(seq2),
            || true,
            |_| {
                assert!(unlock_matching(Some(other), true));
                true
            },
            || panic!("must not enable tap when seq changed before STATE"),
            no_held,
            || {},
        ),
        Err(AcquireError::EmergencyStopped)
    );
    assert!(!locked());

    // Stage 3: emergency unlock fires DURING enable_tap() IPC.
    let seq3 = emergency_seq();
    let mut synced3 = false;
    assert_eq!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            Some(seq3),
            || true,
            |_| true,
            || {
                assert!(unlock_matching(None, true));
                true
            },
            no_held,
            || synced3 = true,
        ),
        Err(AcquireError::EmergencyStopped)
    );
    assert!(synced3);
    assert!(!locked());

    // Stage 4: emergency unlock fires DURING post_enable_snapshot().
    let seq4 = emergency_seq();
    let mut synced4 = false;
    assert_eq!(
        start_lock_with(
            Mode::Auto,
            MAX_LOCK_MS,
            None,
            0,
            Modifiers::empty(),
            Some(seq4),
            || true,
            |_| true,
            || true,
            || {
                assert!(unlock_matching(None, true));
                no_held()
            },
            || synced4 = true,
        ),
        Err(AcquireError::EmergencyStopped)
    );
    assert!(synced4);
    assert!(!locked());
}

#[test]
fn left_shift_pre_tap_and_right_shift_post_tap_release_cleanly_through_tap() {
    let _g = TEST_LOCK.lock();
    reset();

    for release_left_first in [true, false] {
        // Initial snapshot missed Left Shift (56). Right Shift (60) is pressed
        // right after tap enablement (before post_enable_snapshot runs).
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
                // Right Shift (60) pressed in-lock while Left Shift (56) was
                // already down pre-tap: both device bits are set in CGEventFlags.
                let r_down = CGEvent::new_keyboard_event(None, 60, true).unwrap();
                CGEvent::set_flags(
                    Some(&r_down),
                    CGEventFlags::from_bits_retain(
                        CGEventFlags::MaskShift.0 | NX_DEVICELSHIFT | NX_DEVICERSHIFT,
                    ),
                );
                assert!(handle_seen(CGEventType::FlagsChanged, &r_down));
                true
            },
            // Post-enable hardware snapshot sees BOTH 56 and 60 physically down.
            || (0, Modifiers::SHIFT, vec![56, 60]),
            || {},
        )
        .expect("lock starts");

        let (first_kc, first_flags, second_kc) = if release_left_first {
            (56_u16, CGEventFlags::MaskShift.0 | NX_DEVICERSHIFT, 60_u16)
        } else {
            (60_u16, CGEventFlags::MaskShift.0 | NX_DEVICELSHIFT, 56_u16)
        };

        // First release still leaves SHIFT active (sibling still down) -> swallowed.
        let first_up = CGEvent::new_keyboard_event(None, first_kc, false).unwrap();
        CGEvent::set_flags(Some(&first_up), CGEventFlags::from_bits_retain(first_flags));
        assert!(handle_seen(CGEventType::FlagsChanged, &first_up));

        // Final clearing release (SHIFT 1 -> 0) MUST pass through to the app!
        let second_up = CGEvent::new_keyboard_event(None, second_kc, false).unwrap();
        CGEvent::set_flags(Some(&second_up), CGEventFlags::empty());
        assert!(
            !handle_seen(CGEventType::FlagsChanged, &second_up),
            "final Shift clearing transition must pass (release_left_first={release_left_first})"
        );
        assert!(!CGEvent::flags(Some(&second_up)).intersects(CGEventFlags::MaskShift));

        unlock_id(id);
    }
}

#[test]
fn tap_without_device_side_flags_still_passes_final_shift_release() {
    let _g = TEST_LOCK.lock();
    reset();

    // Synthetic/virtual FlagsChanged with only device-independent MaskShift
    // (no NX_DEVICE* bits -> tap.rs decodes `pressed: None`): Left Shift (56)
    // pre-tap -> Right Shift (60) post-tap -> Left Shift (56) releases BEFORE
    // post_enable_snapshot -> snapshot sees only Right Shift (60) -> final
    // Right Shift (60) release MUST pass through.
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
            let r_down = CGEvent::new_keyboard_event(None, 60, true).unwrap();
            CGEvent::set_flags(Some(&r_down), CGEventFlags::MaskShift);
            assert!(handle_seen(CGEventType::FlagsChanged, &r_down));

            let l_up = CGEvent::new_keyboard_event(None, 56, false).unwrap();
            CGEvent::set_flags(Some(&l_up), CGEventFlags::MaskShift);
            assert!(handle_seen(CGEventType::FlagsChanged, &l_up));
            true
        },
        || (0, Modifiers::SHIFT, vec![60]),
        || {},
    )
    .expect("lock starts");

    let r_up = CGEvent::new_keyboard_event(None, 60, false).unwrap();
    CGEvent::set_flags(Some(&r_up), CGEventFlags::empty());
    assert!(
        !handle_seen(CGEventType::FlagsChanged, &r_up),
        "final Shift release must pass even when earlier sibling event omitted device-side flags"
    );
    unlock_id(id);
}
