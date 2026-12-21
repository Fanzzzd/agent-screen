use super::*;

use super::super::Typed;
use super::super::borrow::{
    FocusWait, HOLD_UNAVAILABLE, OBSERVER_UNAVAILABLE, SetupStop, SourceWait,
    acquire_target_focus_with, capture_baseline_and_admit, may_borrow_with, start_hold_for_borrow,
    wait_for_focus_with, wait_for_source_with,
};
use super::super::desk::check_setup_stop;
use super::super::handback::unconfirmed_handback_suffix;
use super::super::source::{restore_source_with, switch_source_with};
use crate::mac::real_input::ObserverToken;
use agent_screen_model::ime::BorrowStop;
use std::time::Duration;

#[test]
fn burst_of_posts_never_causes_a_false_stop_during_live_borrow() {
    // Other agents post every 1 ms (exceeding any small post ring): live
    // borrows use observer seq + untapped HID counter, never the post ring.
    let mut script = Script {
        watching: true,
        others_post_every: Some(ms(1)),
        focus_read: ms(3),
        ..Script::default()
    };
    assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
    assert_eq!(script.posts.len(), 2 * MAX_BORROW_KEYS);
}

#[test]
fn baseline_captured_before_admit_catches_mid_admission_touch_and_outage() {
    let seq = std::cell::Cell::new(10u64);
    let untapped = std::cell::Cell::new(5u64);
    let token = std::cell::Cell::new(Some(ObserverToken::for_test(1)));

    // Touch + observer outage/recovery occur DURING `admit`: baseline
    // keeps the pre-admit values so setup_stop catches both immediately.
    let base = capture_baseline_and_admit(
        || seq.get(),
        || untapped.get(),
        || token.get(),
        || {
            seq.set(11);
            token.set(Some(ObserverToken::for_test(3)));
            Ok(())
        },
    )
    .expect("admit succeeded");
    assert_eq!(base.seq, 10);
    assert_eq!(base.token, ObserverToken::for_test(1));
    assert_ne!(seq.get(), base.seq);
    assert_ne!(token.get(), Some(base.token));

    // If observer was down before admit and recovered during admit, still refused.
    let err = capture_baseline_and_admit(|| 10, || 5, || None, || Ok(())).unwrap_err();
    assert_eq!(err, OBSERVER_UNAVAILABLE);
}

#[test]
fn may_borrow_refuses_without_observer_in_every_mode() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        let err = may_borrow_with(10, mode, false, false, false, 10.0).unwrap_err();
        assert_eq!(err, OBSERVER_UNAVAILABLE, "mode {mode:?}");
    }
    // With observer live, YOLO bypasses quiet; Ask/Auto enforce QUIET.
    assert!(may_borrow_with(10, Mode::Yolo, false, false, true, 0.0).is_ok());
    assert!(may_borrow_with(10, Mode::Ask, false, false, true, 0.5).is_err());
    assert!(may_borrow_with(10, Mode::Auto, false, false, true, 0.5).is_err());
    assert!(may_borrow_with(10, Mode::Ask, false, false, true, 2.5).is_ok());
}

#[test]
fn auto_and_yolo_refuse_borrow_when_armed_hold_fails() {
    assert_eq!(
        start_hold_for_borrow(Mode::Yolo, |_| None),
        Err(HOLD_UNAVAILABLE.into())
    );
    assert_eq!(
        start_hold_for_borrow(Mode::Auto, |_| None),
        Err(HOLD_UNAVAILABLE.into())
    );
    let id = crate::mac::armed_hold::LockId::for_test(7);
    assert_eq!(
        start_hold_for_borrow(Mode::Yolo, |_| Some(id)),
        Ok(Some(id))
    );
    assert_eq!(start_hold_for_borrow(Mode::Ask, |_| None), Ok(None));
}

#[test]
fn focus_wait_reports_stop_or_revocation_and_retries_window_before_timeout() {
    for reason in [
        BorrowStop::Halted,
        BorrowStop::Revoked,
        BorrowStop::ModeChanged,
    ] {
        let ticks = std::cell::Cell::new(0u64);
        let got = wait_for_focus_with(
            || false,
            || {},
            || (ticks.get() >= 2).then_some(SetupStop::Reason(reason)),
            |_| ticks.set(ticks.get() + 1),
            || Duration::from_millis(ticks.get() * 20),
        );
        assert_eq!(got, FocusWait::Stopped(reason));
    }

    // Retries window focus and succeeds once target window focuses.
    let retries = std::cell::Cell::new(0u64);
    let got = wait_for_focus_with(
        || retries.get() >= 2,
        || retries.set(retries.get() + 1),
        || None,
        |_| {},
        || Duration::from_millis(retries.get() * 20),
    );
    assert_eq!(got, FocusWait::Focused);
    assert_eq!(retries.get(), 2);

    // Without stop, times out after 1 s.
    let ticks = std::cell::Cell::new(0u64);
    let got = wait_for_focus_with(
        || false,
        || {},
        || None,
        |_| ticks.set(ticks.get() + 1),
        || Duration::from_millis(ticks.get() * 250),
    );
    assert_eq!(got, FocusWait::TimedOut);
    assert_eq!(unconfirmed_handback_suffix(true), "");
    assert!(unconfirmed_handback_suffix(false).contains("couldn't be confirmed"));
}

#[test]
fn acquire_target_focus_runs_wake_before_exact_window_wait() {
    // Window is not key until `wake()` clicks its titlebar strip, even
    // though the app already took global focus.
    let woken = std::cell::Cell::new(false);
    let now = std::cell::Cell::new(Duration::ZERO);
    let got = acquire_target_focus_with(
        || true,
        || woken.set(true),
        || woken.get(),
        || {},
        || None,
        |d| now.set(now.get() + d),
        || now.get(),
    );
    assert_eq!(got, FocusWait::Focused);
    assert!(woken.get(), "wake must run once app owns focus");

    // If another window of the same app still holds focus after wake,
    // Phase 2 retries `make_main` and times out instead of sending keys.
    let woken = std::cell::Cell::new(false);
    let retries = std::cell::Cell::new(0u32);
    let now = std::cell::Cell::new(Duration::ZERO);
    let got = acquire_target_focus_with(
        || true,
        || woken.set(true),
        || false,
        || retries.set(retries.get() + 1),
        || None,
        |_| now.set(now.get() + Duration::from_millis(250)),
        || now.get(),
    );
    assert_eq!(got, FocusWait::TimedOut);
    assert!(woken.get());
    assert!(retries.get() > 0);

    // If the app never takes global focus, Phase 1 times out without calling wake.
    let woken = std::cell::Cell::new(false);
    let now = std::cell::Cell::new(Duration::ZERO);
    let got = acquire_target_focus_with(
        || false,
        || woken.set(true),
        || true,
        || {},
        || None,
        |_| now.set(now.get() + Duration::from_millis(250)),
        || now.get(),
    );
    assert_eq!(got, FocusWait::TimedOut);
    assert!(!woken.get());

    // Stop during wake ends immediately before Phase 2.
    let stopped = std::cell::Cell::new(false);
    let mut phase2_checked = false;
    let got = acquire_target_focus_with(
        || true,
        || stopped.set(true),
        || {
            phase2_checked = true;
            true
        },
        || {},
        || {
            stopped
                .get()
                .then_some(SetupStop::Reason(BorrowStop::UserTouched))
        },
        |_| {},
        || Duration::ZERO,
    );
    assert_eq!(got, FocusWait::Stopped(BorrowStop::UserTouched));
    assert!(!phase2_checked);
}

#[test]
fn source_wait_reports_timeout_or_stop_instead_of_falling_through() {
    let ticks = std::cell::Cell::new(0u64);
    let got = wait_for_source_with(
        || false,
        || None,
        |_| ticks.set(ticks.get() + 1),
        || Duration::from_millis(ticks.get() * 250),
    );
    assert_eq!(got, SourceWait::TimedOut);

    let ticks = std::cell::Cell::new(0u64);
    let got = wait_for_source_with(
        || false,
        || (ticks.get() >= 1).then_some(SetupStop::Reason(BorrowStop::Halted)),
        |_| ticks.set(ticks.get() + 1),
        || Duration::from_millis(ticks.get() * 20),
    );
    assert_eq!(got, SourceWait::Stopped(BorrowStop::Halted));

    assert_eq!(
        wait_for_source_with(|| true, || None, |_| {}, || Duration::ZERO),
        SourceWait::Ready
    );
}

#[test]
fn may_borrow_refuses_more_than_250_keys() {
    let refused =
        may_borrow_with(MAX_BORROW_KEYS + 1, Mode::Ask, false, false, true, 2.5).unwrap_err();
    assert_eq!(
        refused,
        "at most 250 keys go through the input method in one call; split the text"
    );
}

#[test]
fn source_switch_checks_permission_after_snapshot_and_reports_tis_failures() {
    let order = std::cell::RefCell::new(Vec::new());
    let cancelled = switch_source_with(
        Some("com.apple.inputmethod.SCIM.ITABC".into()),
        || {
            order.borrow_mut().push("read");
            Some(("prev", "com.apple.keylayout.ABC".to_string()))
        },
        || {
            order.borrow_mut().push("allowed");
            false
        },
        || {
            order.borrow_mut().push("select");
            0
        },
    );
    assert_eq!(*order.borrow(), vec!["read", "allowed"]);
    assert_eq!(cancelled, Err(Ok(())));

    let failed = switch_source_with(
        Some("com.apple.inputmethod.SCIM.ITABC".into()),
        || Some(("prev", "com.apple.keylayout.ABC".to_string())),
        || true,
        || -50,
    );
    assert!(
        matches!(failed, Err(Err(_))),
        "non-zero TISSelectInputSource must fail instead of returning Unchanged"
    );

    let missing = switch_source_with::<&str>(
        Some("com.apple.inputmethod.SCIM.ITABC".into()),
        || None,
        || true,
        || 0,
    );
    assert!(matches!(missing, Err(Err(_))));

    // Unreadable / empty TIS source IDs (e.g. null kTISPropertyInputSourceID)
    // must fail explicitly rather than switching with an incomplete snapshot
    // or silently skipping restoration.
    let empty_current = switch_source_with(
        Some("com.apple.inputmethod.SCIM.ITABC".into()),
        || Some(("prev", String::new())),
        || true,
        || panic!("must not select when current source id is unreadable"),
    );
    assert!(matches!(empty_current, Err(Err(_))));
    let missing_wanted = switch_source_with(
        None,
        || Some(("prev", "com.apple.keylayout.ABC".to_string())),
        || true,
        || panic!("must not select when wanted source id is unreadable"),
    );
    assert!(matches!(missing_wanted, Err(Err(_))));
    assert!(
        restore_source_with(
            "com.apple.inputmethod.SCIM.ITABC",
            || Some(String::new()),
            || 0,
        )
        .is_err(),
        "restore_source_with must report unreadable/empty current source id"
    );
    assert!(
        restore_source_with("com.apple.inputmethod.SCIM.ITABC", || None, || 0).is_err(),
        "restore_source_with must report null current source"
    );

    assert!(
        restore_source_with(
            "com.apple.inputmethod.SCIM.ITABC",
            || Some("com.apple.inputmethod.SCIM.ITABC".into()),
            || -50,
        )
        .is_err(),
        "restore_source_with must surface non-zero TISSelectInputSource errors"
    );
    assert!(
        restore_source_with(
            "com.apple.inputmethod.SCIM.ITABC",
            || Some("com.apple.keylayout.US".into()),
            || panic!("must not overwrite user-selected input source"),
        )
        .is_ok()
    );
}

#[test]
fn setup_and_wake_stop_check_enforces_borrow_time_limit() {
    let mut desk = Script {
        watching: true,
        ..Script::default()
    };
    let watch = desk.watch(Mode::Ask);
    assert_eq!(check_setup_stop(&mut desk, watch), None);
    desk.clock = BORROW_DEADLINE;
    assert_eq!(check_setup_stop(&mut desk, watch), None);
    desk.clock = BORROW_DEADLINE + Duration::from_millis(1);
    assert_eq!(
        check_setup_stop(&mut desk, watch),
        Some(BorrowStop::TimeLimit),
        "delayed setup/wake past borrow deadline must stop"
    );
}
