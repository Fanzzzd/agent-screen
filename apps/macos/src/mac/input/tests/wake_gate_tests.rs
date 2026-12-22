use super::super::focus::{
    KeyPrep, LiveReach, WakeOutcome, deliver_wake_click_with, prepare_wake_and_focus_with,
    run_background_wake_with,
};
use agent_screen_model::key_window::PostGate;
use std::cell::Cell;

#[derive(Default)]
struct WakeLog(Vec<&'static str>);

struct FakeClick;

#[test]
fn host_becoming_frontmost_during_remote_panel_ax_lookup_suppresses_focus_and_click() {
    let host_front = Cell::new(false);
    let mut log = WakeLog::default();

    let prep = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::Background),
        &|| false,
        &|| host_front.get(),
        |_, _| panic!("front remote check should not run on background gate"),
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| host_front.get(),
                || {
                    // Host activates while AX title_bar_point is running.
                    host_front.set(true);
                    Some((2100.0, 120.0))
                },
                |_| panic!("on_before_send must not run after host becomes frontmost"),
                |log| {
                    log.0.push("focus");
                    WakeOutcome::Done
                },
                |_| {},
                |log, _| {
                    log.0.push("prepare_click");
                    Some(FakeClick)
                },
                |log, _| {
                    log.0.push("deliver_click");
                    WakeOutcome::Done
                },
            )
        },
        |log| {
            log.0.push("focus_waking");
            WakeOutcome::Done
        },
        |log| {
            log.0.push("keys_reach");
            true
        },
    );

    assert_eq!(prep, KeyPrep::Regate);
    assert!(log.0.is_empty());
}

#[test]
fn host_becoming_frontmost_during_sibling_focus_wake_without_title_bar_suppresses_focus() {
    let host_front = Cell::new(false);
    let mut log = WakeLog::default();

    let prep = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::Background),
        &|| false,
        &|| host_front.get(),
        |_, _| LiveReach::Safe,
        |_| WakeOutcome::Done,
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| host_front.get(),
                || {
                    // Host activates during title_bar_point/beside fallback lookup.
                    host_front.set(true);
                    None
                },
                |_| {},
                |log| {
                    log.0.push("focus");
                    WakeOutcome::Done
                },
                |_| {},
                |_, _| Some(FakeClick),
                |log, _| {
                    log.0.push("deliver_click");
                    WakeOutcome::Done
                },
            )
        },
        |log| {
            log.0.push("keys_reach");
            true
        },
    );

    assert_eq!(prep, KeyPrep::Regate);
    assert!(log.0.is_empty());
}

#[test]
fn host_becoming_frontmost_during_click_routing_suppresses_wake_click() {
    let host_front = Cell::new(false);
    let mut log = WakeLog::default();

    let outcome = run_background_wake_with(
        &mut log,
        true,
        &|| false,
        &|| host_front.get(),
        || Some((2100.0, 120.0)),
        |_| {},
        |log| {
            log.0.push("focus");
            WakeOutcome::Done
        },
        |_| {},
        |_, _| {
            host_front.set(true);
            Some(FakeClick)
        },
        |log, _| {
            log.0.push("deliver_click");
            WakeOutcome::Done
        },
    );

    assert_eq!(outcome, WakeOutcome::Regate);
    assert_eq!(log.0, ["focus"]);
}

#[test]
fn host_becoming_frontmost_during_wake_click_delivery_gate_rejects_down_and_skips_up_and_woken() {
    let cached_front = Cell::new(false);
    let live_front = Cell::new(false);
    let live_checks = Cell::new(0usize);
    let mut log = WakeLog::default();

    let prep = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::Background),
        &|| false,
        &|| cached_front.get() || live_front.get(),
        |_, _| panic!("front remote check should not run on background gate"),
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| cached_front.get() || live_front.get(),
                || Some((2100.0, 120.0)),
                |_| {},
                |log| {
                    log.0.push("focus");
                    WakeOutcome::Done
                },
                |_| {},
                |log, _| {
                    log.0.push("prepare_click");
                    Some(FakeClick)
                },
                |log, _| {
                    deliver_wake_click_with(
                        log,
                        &|| false,
                        &|| cached_front.get(),
                        &|| {
                            live_checks.set(live_checks.get() + 1);
                            live_front.get()
                        },
                        |log, wait_allowed, post_allowed| {
                            let before_wait = live_checks.get();
                            assert!(wait_allowed());
                            assert_eq!(
                                live_checks.get(),
                                before_wait,
                                "wait_allowed must not perform live WindowServer IPC"
                            );
                            if post_allowed() {
                                log.0.push("moved");
                            }
                        },
                        |log, wait_allowed, post_allowed| {
                            // Under the App Turn mutex, only the fast local
                            // wait predicate runs (zero live WindowServer IPC).
                            let before_wait = live_checks.get();
                            assert!(wait_allowed());
                            assert_eq!(
                                live_checks.get(),
                                before_wait,
                                "wait_allowed must stay local under the App Turn mutex"
                            );
                            // After the App Turn mutex is released and during
                            // post preparation, the host activates on
                            // WindowServer before the activation cache updates.
                            live_front.set(true);
                            if !post_allowed() {
                                return false;
                            }
                            log.0.push("down");
                            true
                        },
                        |log| log.0.push("woken"),
                        |log| log.0.push("up"),
                        || panic!("settle must not run after rejected mouse-down"),
                    )
                },
            )
        },
        |log| {
            log.0.push("focus_waking");
            WakeOutcome::Done
        },
        |log| {
            log.0.push("keys_reach");
            true
        },
    );

    assert_eq!(prep, KeyPrep::Regate);
    assert_eq!(log.0, ["focus", "prepare_click", "moved"]);
}

#[test]
fn takeover_during_live_pre_post_check_rejects_mouse_down_without_up_or_woken() {
    let stopped = Cell::new(false);
    let in_down = Cell::new(false);
    let mut log = WakeLog::default();

    let outcome = deliver_wake_click_with(
        &mut log,
        &|| stopped.get(),
        &|| false,
        &|| {
            // Takeover fires during the live WindowServer PSN check for down.
            if in_down.get() {
                stopped.set(true);
            }
            false
        },
        |log, wait_allowed, post_allowed| {
            assert!(wait_allowed());
            assert!(post_allowed());
            log.0.push("moved");
        },
        |log, wait_allowed, post_allowed| {
            assert!(wait_allowed());
            in_down.set(true);
            if !post_allowed() {
                return false;
            }
            log.0.push("down");
            true
        },
        |log| log.0.push("woken"),
        |log| log.0.push("up"),
        || panic!("settle must not run after Takeover"),
    );

    assert_eq!(outcome, WakeOutcome::Stopped);
    assert_eq!(log.0, ["moved"]);
}

#[test]
fn background_host_completes_wake_and_front_stream_regates_on_off_display_window() {
    let mut log = WakeLog::default();

    let ready = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::Background),
        &|| false,
        &|| false,
        |_, _| panic!("front check should not run in background"),
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| false,
                || Some((2100.0, 120.0)),
                |_| {},
                |log| {
                    log.0.push("focus");
                    WakeOutcome::Done
                },
                |_| {},
                |log, _| {
                    log.0.push("prepare_click");
                    Some(FakeClick)
                },
                |log, _| {
                    deliver_wake_click_with(
                        log,
                        &|| false,
                        &|| false,
                        &|| false,
                        |log, wait_allowed, post_allowed| {
                            assert!(wait_allowed());
                            assert!(post_allowed());
                            log.0.push("moved");
                        },
                        |log, wait_allowed, post_allowed| {
                            assert!(wait_allowed());
                            assert!(post_allowed());
                            log.0.push("down");
                            true
                        },
                        |log| log.0.push("woken"),
                        |log| log.0.push("up"),
                        || {},
                    )
                },
            )
        },
        |_| WakeOutcome::Done,
        |_| true,
    );
    assert_eq!(ready, KeyPrep::Ready);
    assert_eq!(
        log.0,
        ["focus", "prepare_click", "moved", "down", "woken", "up"]
    );

    let regate = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::FrontStream),
        &|| false,
        &|| true,
        |_, gate| {
            assert_eq!(gate, PostGate::FrontStream);
            LiveReach::Regate
        },
        |_| panic!("wake_panel must not run when host is already frontmost"),
        |_| panic!("focus_waking must not run after front check regates"),
        |_| true,
    );
    assert_eq!(regate, KeyPrep::Regate);
}
