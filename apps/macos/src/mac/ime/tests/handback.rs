use super::super::borrow::target_focused_with;
use super::super::bounded::BoundedCheck;
use super::super::handback::{
    SavedFront, complete_handback_with, emergency_handback_with, read_handback_focus_with,
    wait_for_handback_with,
};
use crate::model::WindowTarget;
use agent_screen_model::ime::handback_confirmed;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn handback_confirms_window_and_global_focus_and_drops_keys_otherwise() {
    let target = WindowTarget {
        pid: 500,
        window_id: 20,
    };
    let saved = SavedFront {
        pid: Some(500),
        window: Some(10),
        main: Some(10),
    };

    // Case 1: same PID, distinct user window restored and globally focused -> confirmed = true.
    let mut restored_windows = false;
    let mut finish_arg = None;
    let ok = complete_handback_with(
        saved,
        target,
        true,
        |front, _, _| {
            assert_eq!(front, 500);
            restored_windows = true;
        },
        |_| {},
        |front, want| {
            assert_eq!((front, want), (500, Some(10)));
        },
        || {},
        || {},
        |_| (Some(500), Some(500), Some(10)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(restored_windows);
    assert!(ok);
    assert_eq!(finish_arg, Some(true));

    // Case 2: same PID, agent window 20 stayed focused -> confirmed = false
    // so `armed_hold::finish_id` drops held key downs instead of replaying
    // into the agent's window.
    let mut finish_arg = None;
    let ok = complete_handback_with(
        saved,
        target,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| (Some(500), Some(500), Some(20)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(!ok);
    assert_eq!(finish_arg, Some(false));

    // Case 3: Spotlight / non-activating panel (pid 999) owns global
    // keyboard focus while saved app (pid 100) still reads frontmost and
    // focused window 1 -> must NOT confirm replay.
    let mut finish_arg = None;
    let ok = complete_handback_with(
        SavedFront {
            pid: Some(100),
            window: Some(1),
            main: Some(1),
        },
        target,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| (Some(100), Some(999), Some(1)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(!ok);
    assert_eq!(finish_arg, Some(false));

    // Case 4: same PID, saved window unknown -> confirmed = false.
    let mut finish_arg = None;
    let ok = complete_handback_with(
        SavedFront {
            pid: Some(500),
            window: None,
            main: None,
        },
        target,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| (Some(500), Some(500), Some(20)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(!ok);
    assert_eq!(finish_arg, Some(false));

    // Case 5: different PID, front app failed to return -> confirmed = false.
    let mut finish_arg = None;
    let ok = complete_handback_with(
        SavedFront {
            pid: Some(100),
            window: Some(1),
            main: Some(1),
        },
        target,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| (Some(500), Some(500), Some(20)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(!ok);
    assert_eq!(finish_arg, Some(false));

    // Case 6: initial confirmation succeeded, then mid-drain focus loss
    // caused `finish_hold` to drop keys and return false -> overall false.
    let ok = complete_handback_with(
        saved,
        target,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| (Some(500), Some(500), Some(10)),
        |confirmed| {
            assert!(confirmed);
            false
        },
    );
    assert!(!ok);
}

#[test]
fn focus_switch_during_window_ipc_fails_target_and_handback_checks() {
    // Target check: global app matches before per-app window IPC, then
    // another app/panel steals global focus during the window query.
    let global_owner = std::cell::Cell::new(Some(500));
    let ok = target_focused_with(
        || global_owner.get(),
        || {
            global_owner.set(Some(999)); // Spotlight/other app steals focus during IPC
            Some(20) // stale per-app AXFocusedWindow still reports target window
        },
        500,
        20,
    );
    assert!(
        !ok,
        "target_focused_with must re-check global focus after per-app window IPC"
    );

    // Fast-fail when global focus is already elsewhere: window IPC is not called.
    let mut window_queried = false;
    let ok = target_focused_with(
        || Some(999),
        || {
            window_queried = true;
            Some(20)
        },
        500,
        20,
    );
    assert!(!ok);
    assert!(!window_queried);

    // Hand-back confirmation: saved app owns focus before window IPC, then
    // a non-activating panel takes global focus during the window query
    // while saved app stays frontmost. Held keys must be dropped (confirmed=false).
    let focused_app = std::cell::Cell::new(Some(100));
    let (front_now, focused_app_now, focused_window_now) = read_handback_focus_with(
        Some(100),
        9999,
        |_| {
            focused_app.set(Some(777)); // Spotlight takes keyboard focus mid-query
            Some(10)
        },
        || Some(100), // saved app still reads frontmost
        || focused_app.get(),
    );
    assert!(!handback_confirmed(
        Some(100),
        Some(10),
        500,
        20,
        front_now,
        focused_app_now,
        focused_window_now,
    ));

    // Stable saved app + window confirms hand-back.
    let (front_now, focused_app_now, focused_window_now) =
        read_handback_focus_with(Some(100), 9999, |_| Some(10), || Some(100), || Some(100));
    assert!(handback_confirmed(
        Some(100),
        Some(10),
        500,
        20,
        front_now,
        focused_app_now,
        focused_window_now,
    ));
}

#[test]
fn handback_wait_keeps_waiting_until_frontmost_pid_catches_up_to_ax_focus() {
    let saved = SavedFront {
        pid: Some(100),
        window: Some(10),
        main: Some(10),
    };
    let target = WindowTarget {
        pid: 500,
        window_id: 20,
    };
    let polls = std::cell::Cell::new(0u64);
    let ready = wait_for_handback_with(
        saved,
        target,
        || {
            let n = polls.get();
            polls.set(n + 1);
            if n < 3 {
                // AX focus (100, window 10) already returned, but frontmost_pid
                // still reports target (500): wait must NOT exit early!
                (Some(500), Some(100), Some(10))
            } else {
                (Some(100), Some(100), Some(10))
            }
        },
        || {},
        |_| {},
        || Duration::from_millis(polls.get() * 20),
    );
    assert!(ready);
    assert_eq!(polls.get(), 4);
}

#[test]
fn bounded_handback_check_cuts_off_hung_ax_query_at_remaining_budget() {
    // Fast check returns its result cleanly; past deadline fails immediately.
    let mut fast = BoundedCheck::new(|| true);
    assert!(fast.run_until(Instant::now() + Duration::from_millis(200)));
    assert!(!fast.run_until(Instant::now()));

    // Hung 500 ms AX check returns false within the 40 ms absolute deadline
    // (including worker thread setup) instead of holding the tap past MAX_HOLD_MS.
    let mut hung = BoundedCheck::new(|| {
        thread::sleep(Duration::from_millis(500));
        true
    });
    let started = Instant::now();
    assert!(!hung.run_until(started + Duration::from_millis(40)));
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "bounded check waited {:?}",
        started.elapsed()
    );
    // Once timed out, subsequent calls fail closed immediately without blocking.
    let t2 = Instant::now();
    assert!(!hung.run_until(t2 + Duration::from_millis(200)));
    assert!(t2.elapsed() < Duration::from_millis(20));
}

#[test]
fn emergency_handback_rechecks_same_pid_window_inside_guard_and_respects_takeover() {
    let saved = SavedFront {
        pid: Some(500),
        window: Some(10),
        main: Some(10),
    };
    let target = WindowTarget {
        pid: 500,
        window_id: 20,
    };
    // Same-PID user switches from agent window (20) to user window (30)
    // while `give_front_if` acquires its lock -> guard rejects `give_front`.
    let focused = std::cell::Cell::new(Some(20u32));
    let mut gave_front = false;
    emergency_handback_with(
        500,
        saved,
        target,
        &|| false,
        || Some(500),
        |_| focused.get(),
        |_pid, _win, allowed| {
            // User switches window during lock wait BEFORE `allowed()` runs!
            focused.set(Some(30));
            if allowed() {
                gave_front = true;
                true
            } else {
                false
            }
        },
        |_, _| panic!("same-PID handback should not call activate_if"),
    );
    assert!(
        !gave_front,
        "same-PID window switch before give_front_if guard must abort emergency handback"
    );

    // Different-PID saved app (including Agent Screen) activates when
    // target is still frontmost, unless Takeover cancelled the borrow.
    let mut activated = Vec::new();
    let saved_other = SavedFront {
        pid: Some(999),
        window: None,
        main: None,
    };
    emergency_handback_with(
        999,
        saved_other,
        target,
        &|| false,
        || Some(500),
        |_| Some(20),
        |_, _, _| false,
        |pid, allowed| {
            if allowed() {
                activated.push(pid);
                true
            } else {
                false
            }
        },
    );
    assert_eq!(activated, vec![999]);

    let mut activated_on_takeover = false;
    emergency_handback_with(
        999,
        saved_other,
        target,
        &|| true,
        || Some(500),
        |_| Some(20),
        |_, _, _| false,
        |_, allowed| {
            if allowed() {
                activated_on_takeover = true;
            }
            false
        },
    );
    assert!(!activated_on_takeover);
}
