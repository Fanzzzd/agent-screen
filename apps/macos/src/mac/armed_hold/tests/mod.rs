use super::tap::handle_seen;
use super::{
    HoldBudget, LOCKED, State, held, held_stop_mods, hold_active_with, hold_budget, locked,
    post_while_armed_with, start_lock_with, state, unlock, unlock_id, unlock_matching,
    within_hold_budget,
};
use crate::mac::real_input::{self, TAG as REAL_INPUT_TAG};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::{MAX_LOCK_MS, Modifiers};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType, CGMouseButton};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn reset() {
    let _ = unlock_matching(None, false);
    *state() = State::Idle;
    LOCKED.store(false, std::sync::atomic::Ordering::SeqCst);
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
        |_| true,
        || true,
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
        |_| true,
        || true,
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
        |_| true,
        || true,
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
        |_| true,
        || true,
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
            |_| false,
            || true,
            || {},
        )
        .is_none()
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
            |_| true,
            || false,
            || synced = true,
        )
        .is_none()
    );
    assert!(synced);
    assert!(!locked());

    let id = start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        |_| true,
        || true,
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
