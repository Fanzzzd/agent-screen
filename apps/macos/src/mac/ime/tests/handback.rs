use super::super::borrow::target_focused_with;
use super::super::bounded::BoundedCheck;
use super::super::handback::{
    SavedFront, complete_handback_with, emergency_handback_with, read_handback_focus_with,
    return_windows_with, wait_for_handback_with,
};
use crate::model::WindowTarget;
use agent_screen_model::ime::handback_confirmed;
use std::cell::{Cell, RefCell};
use std::thread;
use std::time::{Duration, Instant};

const TARGET: WindowTarget = WindowTarget {
    pid: 500,
    window_id: 20,
};

const fn saved_front(pid: i32, window: Option<u32>) -> SavedFront {
    SavedFront {
        pid: Some(pid),
        window,
        main: window,
    }
}

fn handback_with_finish(
    saved: SavedFront,
    focus: (Option<i32>, Option<i32>, Option<u32>),
    finish: impl FnMut(bool) -> bool,
) -> bool {
    complete_handback_with(
        saved,
        TARGET,
        true,
        |_, _, _| {},
        |_| {},
        |_, _| {},
        || {},
        || {},
        |_| focus,
        finish,
    )
}

fn handback_reading(
    saved: SavedFront,
    focus: (Option<i32>, Option<i32>, Option<u32>),
) -> (bool, Option<bool>) {
    let mut told = None;
    let ok = handback_with_finish(saved, focus, |confirmed| {
        told = Some(confirmed);
        confirmed
    });
    (ok, told)
}

fn run_emergency_activate(cancelled: bool) -> Vec<i32> {
    let mut activated = Vec::new();
    emergency_handback_with(
        999,
        saved_front(999, None),
        TARGET,
        &|| cancelled,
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
    activated
}

#[test]
fn handback_confirms_window_and_global_focus_and_drops_keys_otherwise() {
    let saved = saved_front(500, Some(10));

    // Case 1: same PID, distinct user window restored and globally focused -> confirmed = true.
    let mut restored_windows = false;
    let mut finish_arg = None;
    let ok = complete_handback_with(
        saved,
        TARGET,
        true,
        |front, _, _| {
            assert_eq!(front, 500);
            restored_windows = true;
        },
        |_| {},
        |front, want| assert_eq!((front, want), (500, Some(10))),
        || {},
        || {},
        |_| (Some(500), Some(500), Some(10)),
        |confirmed| {
            finish_arg = Some(confirmed);
            confirmed
        },
    );
    assert!(restored_windows && ok);
    assert_eq!(finish_arg, Some(true));

    // Cases 2-5: agent window stayed focused; non-activating panel owns global
    // focus; saved window unknown; or front app failed to return -> confirmed = false.
    for (front, focus) in [
        (saved, (Some(500), Some(500), Some(20))),
        (saved_front(100, Some(1)), (Some(100), Some(999), Some(1))),
        (saved_front(500, None), (Some(500), Some(500), Some(20))),
        (saved_front(100, Some(1)), (Some(500), Some(500), Some(20))),
    ] {
        assert_eq!(handback_reading(front, focus), (false, Some(false)));
    }

    // Case 6: initial confirmation succeeded, then mid-drain focus loss
    // caused `finish_hold` to drop keys and return false -> overall false.
    let ok = handback_with_finish(saved, (Some(500), Some(500), Some(10)), |confirmed| {
        assert!(confirmed);
        false
    });
    assert!(!ok);
}

#[test]
fn focus_switch_during_window_ipc_fails_target_and_handback_checks() {
    // Target check: global app matches before per-app window IPC, then
    // another app/panel steals global focus during the window query.
    let global_owner = Cell::new(Some(500));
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
    assert!(!ok && !window_queried);

    let confirmed =
        |(front, app, win)| handback_confirmed(Some(100), Some(10), 500, 20, front, app, win);
    // Hand-back confirmation: saved app owns focus before window IPC, then
    // a non-activating panel takes global focus during the window query
    // while saved app stays frontmost. Held keys must be dropped (confirmed=false).
    let focused_app = Cell::new(Some(100));
    assert!(!confirmed(read_handback_focus_with(
        Some(100),
        9999,
        |_| {
            focused_app.set(Some(777)); // Spotlight takes keyboard focus mid-query
            Some(10)
        },
        || Some(100), // saved app still reads frontmost
        || focused_app.get(),
    )));

    // Stable saved app + window confirms hand-back.
    assert!(confirmed(read_handback_focus_with(
        Some(100),
        9999,
        |_| Some(10),
        || Some(100),
        || Some(100),
    )));
}

#[test]
fn handback_wait_keeps_waiting_until_frontmost_pid_catches_up_to_ax_focus() {
    let polls = Cell::new(0u64);
    let ready = wait_for_handback_with(
        saved_front(100, Some(10)),
        TARGET,
        || {
            let n = polls.get();
            polls.set(n + 1);
            // For n < 3, AX focus (100, window 10) already returned, but
            // frontmost_pid still reports target (500): wait must NOT exit early!
            let front = if n < 3 { 500 } else { 100 };
            (Some(front), Some(100), Some(10))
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
    // Same-PID user switches from agent window (20) to user window (30)
    // while `give_front_if` acquires its lock -> guard rejects `give_front`.
    let focused = Cell::new(Some(20u32));
    let mut gave_front = false;
    emergency_handback_with(
        500,
        saved_front(500, Some(10)),
        TARGET,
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
    assert_eq!(run_emergency_activate(false), vec![999]);
    assert!(run_emergency_activate(true).is_empty());
}

#[test]
fn windows_stay_as_they_are_once_the_user_takes_over() {
    for (takes_over_in, written) in [
        (0, vec![]),
        (1, vec!["AXMain 1"]),
        (2, vec!["AXMain 1", "AXFocused 2"]),
        (9, vec!["AXMain 1", "AXFocused 2", "AXMain 2"]),
    ] {
        let (waits, wrote) = (Cell::new(0), RefCell::new(Vec::new()));
        let ok = || waits.get() <= takes_over_in;
        // Finding the window and the app's turn take a while. The panel
        // refuses focus, so it is made main instead.
        let write = |window: u32, name: &str, ok: &dyn Fn() -> bool| {
            waits.set(waits.get() + 1);
            let may = ok();
            if may {
                wrote.borrow_mut().push(format!("{name} {window}"));
            }
            may && name == "AXMain"
        };
        return_windows_with(Some(1), Some(2), |w, ok| write(w, "AXMain", ok), write, &ok);
        assert_eq!(*wrote.borrow(), written);
    }
}
