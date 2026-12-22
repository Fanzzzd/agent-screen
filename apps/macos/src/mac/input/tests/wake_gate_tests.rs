use super::super::focus::{
    KeyPrep, LiveReach, Stops, WakeKind, WakeOutcome, deliver_wake_click_with,
    prepare_wake_and_focus_with, run_background_wake_with,
};
use super::super::{FrontState, app_or_host_front_live, combine_front_state, server_front};
use crate::model::WindowTarget;
use agent_screen_model::key_window::PostGate;
use std::cell::Cell;

#[derive(Default)]
struct WakeLog(Vec<&'static str>);

struct FakeClick;

#[test]
fn host_becoming_frontmost_during_remote_panel_ax_lookup_suppresses_focus_and_click() {
    let host_front = Cell::new(FrontState::Background);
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
                    host_front.set(FrontState::Front);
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
    let host_front = Cell::new(FrontState::Background);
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
                    host_front.set(FrontState::Front);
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
    let host_front = Cell::new(FrontState::Background);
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
            host_front.set(FrontState::Front);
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
    let live_front = Cell::new(FrontState::Background);
    let live_checks = Cell::new(0usize);
    let mut log = WakeLog::default();

    let prep = prepare_wake_and_focus_with(
        &mut log,
        true,
        true,
        Some(PostGate::Background),
        &|| false,
        &|| combine_front_state(cached_front.get(), live_front.get()),
        |_, _| panic!("front remote check should not run on background gate"),
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| combine_front_state(cached_front.get(), live_front.get()),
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
                        Stops::flag(&|| false),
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
                            live_front.set(FrontState::Front);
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
fn unknown_front_state_rejects_wake_click_and_prep_fail_closed() {
    for gate in [
        Some(PostGate::Background),
        Some(PostGate::FrontStream),
        Some(PostGate::FrontDiscrete),
        None,
    ] {
        let mut log = WakeLog::default();
        let prep = prepare_wake_and_focus_with(
            &mut log,
            true,
            true,
            gate,
            &|| false,
            &|| FrontState::Unknown,
            |_, _| panic!("front check must not run when front state is Unknown"),
            |_| panic!("wake_panel must not run when front state is Unknown"),
            |_| panic!("focus_waking must not run when front state is Unknown"),
            |_| panic!("keys_reach must not run when front state is Unknown"),
        );
        assert_eq!(prep, KeyPrep::Regate);
        assert!(log.0.is_empty());
    }

    let live_front = Cell::new(FrontState::Background);
    let live_checks = Cell::new(0usize);
    let mut log = WakeLog::default();
    let outcome = deliver_wake_click_with(
        &mut log,
        Stops::flag(&|| false),
        &|| false,
        &|| {
            live_checks.set(live_checks.get() + 1);
            live_front.get()
        },
        |log, wait_allowed, post_allowed| {
            let before = live_checks.get();
            assert!(wait_allowed());
            assert_eq!(live_checks.get(), before);
            if post_allowed() {
                log.0.push("moved");
            }
        },
        |log, wait_allowed, post_allowed| {
            let before = live_checks.get();
            assert!(wait_allowed());
            assert_eq!(live_checks.get(), before);
            // PSN or front-process query starts failing during prepare_post.
            live_front.set(FrontState::Unknown);
            if !post_allowed() {
                return false;
            }
            log.0.push("down");
            true
        },
        |log| log.0.push("woken"),
        |log| log.0.push("up"),
        || panic!("settle must not run when front state is Unknown"),
    );

    assert_eq!(outcome, WakeOutcome::Regate);
    assert_eq!(log.0, ["moved"]);
}

#[test]
fn takeover_during_live_pre_post_check_rejects_mouse_down_without_up_or_woken() {
    let stopped = Cell::new(false);
    let in_down = Cell::new(false);
    let mut log = WakeLog::default();

    let outcome = deliver_wake_click_with(
        &mut log,
        Stops::flag(&|| stopped.get()),
        &|| false,
        &|| {
            // Takeover fires during the live WindowServer PSN check for down.
            if in_down.get() {
                stopped.set(true);
            }
            FrontState::Background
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
        &|| FrontState::Background,
        |_, _| panic!("front check should not run in background"),
        |log| {
            run_background_wake_with(
                log,
                true,
                &|| false,
                &|| FrontState::Background,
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
                        Stops::flag(&|| false),
                        &|| false,
                        &|| FrontState::Background,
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
        &|| FrontState::Front,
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

#[test]
fn native_is_front_for_host_fails_closed_on_invalid_or_unresolvable_pids() {
    let target = |pid| WindowTarget { pid, window_id: 0 };

    assert_eq!(
        app_or_host_front_live(target(0), target(0)),
        FrontState::Unknown
    );
    assert_eq!(
        app_or_host_front_live(target(-1), target(1)),
        FrontState::Unknown
    );
    assert_eq!(
        app_or_host_front_live(target(1), target(-1)),
        FrontState::Unknown
    );
    assert_eq!(
        app_or_host_front_live(target(i32::MAX), target(i32::MAX)),
        FrontState::Unknown
    );

    let front = server_front();
    if front > 0 {
        // Distinct unresolvable host must fail closed even when target is front.
        assert_eq!(
            app_or_host_front_live(target(front), target(i32::MAX)),
            FrontState::Unknown
        );
        // Unresolvable target must fail closed even when host is front.
        assert_eq!(
            app_or_host_front_live(target(i32::MAX), target(front)),
            FrontState::Unknown
        );
        // Invalid non-positive host must fail closed even when target is front.
        assert_eq!(
            app_or_host_front_live(target(front), target(0)),
            FrontState::Unknown
        );
        // Live front GUI process must resolve cleanly via SameProcess.
        let state = app_or_host_front_live(target(front), target(front));
        assert_ne!(state, FrontState::Unknown);
        if server_front() == front {
            assert_eq!(state, FrontState::Front);
        }
    }
}

#[test]
fn only_a_borrowed_wake_clicks_in_the_front_app_and_none_while_it_is_unknown() {
    let click = |kind: WakeKind, front| {
        let front = || kind.bearing(front);
        let mut log = WakeLog::default();
        let outcome = run_background_wake_with(
            &mut log,
            kind == WakeKind::Record,
            &|| false,
            &front,
            || Some((2100.0, 120.0)),
            |_| {},
            |log| {
                log.0.push("record");
                WakeOutcome::Done
            },
            |_| {},
            |_, _| Some(FakeClick),
            |log, _| {
                log.0.push("click");
                WakeOutcome::Done
            },
        );
        (outcome, log.0)
    };
    for kind in [WakeKind::Record, WakeKind::Click] {
        assert_eq!(
            click(kind, FrontState::Front),
            (WakeOutcome::Regate, vec![])
        );
    }
    assert_eq!(
        click(WakeKind::Borrowed, FrontState::Front),
        (WakeOutcome::Done, vec!["click"])
    );
    for kind in [WakeKind::Record, WakeKind::Click, WakeKind::Borrowed] {
        assert_eq!(
            click(kind, FrontState::Unknown),
            (WakeOutcome::Regate, vec![])
        );
    }
}

/// The wake click of a Keyboard Borrow, whose full stop check asks
/// WindowServer: with the App Turns locked (`in_wait`) only the flag is read.
/// `ends_at` is the event whose full check just before posting finds the
/// borrow over.
fn borrowed_click(ends_at: Option<&'static str>) -> (WakeOutcome, Vec<&'static str>) {
    let in_wait = Cell::new(false);
    let ended = Cell::new(false);
    let (flag_reads, full_reads) = (Cell::new(0), Cell::new(0));
    let flagged = || {
        flag_reads.set(flag_reads.get() + 1);
        false
    };
    let full = || {
        assert!(!in_wait.get(), "the full stop check ran in a turn wait");
        full_reads.set(full_reads.get() + 1);
        ended.get()
    };
    let deliver = |log: &mut WakeLog,
                   name: &'static str,
                   wait_allowed: &dyn Fn() -> bool,
                   post_allowed: &dyn Fn() -> bool| {
        let flags = flag_reads.get();
        in_wait.set(true);
        let went = wait_allowed();
        in_wait.set(false);
        assert!(went);
        assert_eq!(flag_reads.get(), flags + 1);
        if ends_at == Some(name) {
            ended.set(true);
        }
        let fulls = full_reads.get();
        let posts = post_allowed();
        assert!(full_reads.get() > fulls, "nothing checked before {name}");
        if posts {
            log.0.push(name);
        }
        posts
    };
    let mut log = WakeLog::default();
    let outcome = deliver_wake_click_with(
        &mut log,
        Stops {
            flagged: &flagged,
            full: &full,
        },
        &|| false,
        &|| FrontState::Background,
        |log, wait, post| {
            deliver(log, "moved", wait, post);
        },
        |log, wait, post| deliver(log, "down", wait, post),
        |log| log.0.push("woken"),
        |log| log.0.push("up"),
        || {},
    );
    (outcome, log.0)
}

#[test]
fn a_borrowed_wake_click_reads_only_the_flag_in_its_turn_wait() {
    assert_eq!(
        borrowed_click(None),
        (WakeOutcome::Done, vec!["moved", "down", "woken", "up"])
    );
}

#[test]
fn a_borrow_that_ends_before_the_post_sends_no_click() {
    assert_eq!(
        borrowed_click(Some("moved")),
        (WakeOutcome::Stopped, vec![])
    );
    assert_eq!(
        borrowed_click(Some("down")),
        (WakeOutcome::Stopped, vec!["moved"])
    );
}
