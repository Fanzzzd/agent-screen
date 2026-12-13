use super::*;

use super::super::desk::{Desk, Watch, send_keys};

use super::super::Typed;
use crate::keychord::KeyChord;
use crate::mac::real_input::ObserverToken;
use agent_screen_model::ime::BorrowStop;
use std::time::Duration;

#[test]
fn a_users_key_stops_an_ask_borrow_before_the_next_key() {
    let mut script = watched();
    script.user_keys = vec![ms(202)];
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
    assert_eq!(script.posts.len(), 12);
    assert_eq!(script.posts.last(), Some(&(ms(210), false)));
    assert_eq!(script.clock, ms(240));
}

#[test]
fn a_users_pointer_move_stops_it_whenever_it_comes() {
    for at in [201, 210, 225, 239] {
        let mut script = watched();
        script.user_keys = vec![ms(at)];
        assert_eq!(
            run(&mut script, 250, Mode::Ask),
            Typed::Stopped(6),
            "at {at} ms"
        );
    }
}

#[test]
fn a_touch_during_the_focus_read_stops_that_key() {
    let mut script = watched();
    script.focus_read = ms(3);
    // The seventh key's read runs from 240 to 243 ms.
    script.user_keys = vec![ms(241)];
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
    assert_eq!(script.posts.len(), 12);
}

#[test]
fn a_touch_while_the_app_comes_forward_sends_no_key() {
    let mut script = watched();
    let watch = script.watch(Mode::Ask);
    script.user_keys = vec![ms(120)];
    script.advance(ms(300));
    assert_eq!(send_keys(&mut script, &keys(10), watch), Typed::Stopped(0));
    assert!(script.posts.is_empty());
}

#[test]
fn untapped_trackpad_gesture_2_ms_after_post_stops_a_live_borrow() {
    // Even 2 ms after key 6's down (202 ms, inside the old 5 ms HID slack)
    // with background posts every 10 ms and `seq` unchanged, the dedicated
    // untapped HID counter catches the trackpad gesture immediately.
    let mut script = watched();
    script.untapped_hid = vec![ms(202)];
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
    assert_eq!(script.posts.len(), 12);

    // And while the app is coming forward before key 0.
    let mut script = watched();
    let watch = script.watch(Mode::Ask);
    script.untapped_hid = vec![ms(120)];
    script.advance(ms(300));
    assert_eq!(send_keys(&mut script, &keys(10), watch), Typed::Stopped(0));
    assert!(script.posts.is_empty());
}

#[test]
fn armed_hold_loss_or_timeout_stops_auto_and_yolo_borrow() {
    // YOLO hold tap fails or hard-timeout releases it (clearing grace_over)
    // at 500 ms: borrow stops immediately at key 13 with HoldLost rather
    // than continuing unprotected.
    for mode in [Mode::Auto, Mode::Yolo] {
        let mut script = watched();
        script.hold = true;
        script.hold_dies_at = Some(ms(500));
        assert_eq!(run(&mut script, 250, mode), Typed::HoldLost(13));
        assert_eq!(script.posts.len(), 26);
    }
}

#[test]
fn mid_borrow_mode_change_stops_yolo_and_auto_borrow() {
    for mode in [Mode::Auto, Mode::Yolo] {
        let mut script = watched();
        script.hold = true;
        script.mode_changed_at = Some(ms(215));
        assert_eq!(run(&mut script, 250, mode), Typed::ModeChanged(6));
        assert_eq!(script.posts.len(), 12);
    }
}

#[test]
fn its_own_keys_and_other_agents_posts_never_stop_a_borrow() {
    for others_post_every in [None, Some(ms(10)), Some(ms(7))] {
        let mut script = Script {
            watching: true,
            others_post_every,
            focus_read: ms(3),
            ..Script::default()
        };
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::All,
            "others every {others_post_every:?}"
        );
        assert_eq!(script.posts.len(), 2 * MAX_BORROW_KEYS);
        assert!((script.idle() - (QUIET_BEFORE + 10.0)).abs() < 1e-6);
    }
}

#[test]
fn a_full_borrow_with_slow_focus_reads_takes_10_s() {
    let mut script = watched();
    script.focus_read = ms(3);
    assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
    assert_eq!(script.clock, BORROW_LONGEST);
    assert!(script.clock < BORROW_DEADLINE);
}

#[test]
fn a_key_goes_down_every_40_ms_and_stays_down_10() {
    let mut script = watched();
    script.focus_read = ms(3);
    assert_eq!(run(&mut script, 4, Mode::Ask), Typed::All);
    assert_eq!(
        script.posts,
        vec![
            (ms(3), true),
            (ms(13), false),
            (ms(43), true),
            (ms(53), false),
            (ms(83), true),
            (ms(93), false),
            (ms(123), true),
            (ms(133), false),
        ]
    );
    assert_eq!(script.clock, BORROW_PER_KEY * 4);
}

#[test]
fn a_key_that_ran_late_still_leaves_the_input_method_its_settle() {
    let mut script = watched();
    script.focus_read = ms(35);
    assert_eq!(run(&mut script, 3, Mode::Ask), Typed::All);
    assert_eq!(script.downs(), vec![ms(35), ms(90), ms(145)]);
    assert_eq!(script.clock, (ms(45) + KEY_UP_SETTLE) * 3);
}

#[test]
fn a_borrow_that_runs_past_the_deadline_reports_the_time_limit() {
    let mut script = watched();
    script.focus_read = ms(60);
    assert_eq!(
        run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
        Typed::TimeLimit(150)
    );
    assert_eq!(script.posts.len(), 300);
    assert!(script.clock > BORROW_DEADLINE);
}

#[test]
fn another_app_taking_focus_reports_focus_lost() {
    let mut script = watched();
    script.focus_lost_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::FocusLost(26));
    assert_eq!(script.posts.len(), 52);
}

#[test]
fn a_password_field_reports_secure_input() {
    let mut script = watched();
    script.secure_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::SecureInput(26));
    assert_eq!(script.posts.len(), 52);
}

#[test]
fn stop_and_yolo_revocation_report_distinct_reasons() {
    let mut script = watched();
    script.stop_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
    let mut script = watched();
    script.stop_at = Some(Duration::ZERO);
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(0));
    assert!(script.posts.is_empty());

    let mut script = watched();
    script.hold = true;
    script.revoked_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Yolo), Typed::Revoked(26));
    assert_eq!(script.posts.len(), 52);
}

#[test]
fn a_lock_read_live_stops_the_borrow_in_any_mode() {
    for (mode, hold) in [(Mode::Ask, false), (Mode::Auto, true), (Mode::Yolo, true)] {
        let mut script = watched();
        script.hold = hold;
        script.paused_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, mode), Typed::Revoked(26), "{mode:?}");
        assert_eq!(script.posts.len(), 52, "{mode:?}");
    }
}

#[test]
fn the_users_own_act_is_the_reason_when_several_hold() {
    let mut script = watched();
    script.user_keys = vec![ms(1_005)];
    script.focus_lost_at = Some(ms(1_010));
    script.secure_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(26));
    let mut script = watched();
    script.user_keys = vec![ms(1_005)];
    script.stop_at = Some(ms(1_010));
    assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
}

#[test]
fn in_auto_a_key_the_hold_swallowed_stops_it() {
    let mut script = Script {
        watching: true,
        hold: true,
        others_post_every: Some(ms(10)),
        ..Script::default()
    };
    script.user_keys = vec![ms(202)];
    assert_eq!(run(&mut script, 250, Mode::Auto), Typed::Stopped(6));
}

#[test]
fn in_yolo_it_runs_on_until_the_grace_is_over() {
    let mut script = watched();
    script.hold = true;
    script.user_keys = vec![ms(202), ms(260), ms(300)];
    assert_eq!(run(&mut script, 250, Mode::Yolo), Typed::Stopped(43));
    let mut script = watched();
    script.hold = true;
    script.user_keys = vec![ms(202)];
    assert_eq!(run(&mut script, 30, Mode::Yolo), Typed::All);
}

#[test]
fn observer_outage_stops_borrow_and_never_discards_recorded_touch_or_hides_recovery() {
    // Outage with no user touch -> stops immediately at next check with ObserverLost.
    let mut script = watched();
    script.observer_dies_at = Some(ms(500));
    assert_eq!(
        run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
        Typed::ObserverLost(13)
    );
    assert_eq!(script.posts.len(), 26);

    // User touched BEFORE the outage: sequence changed, and must NOT be
    // discarded just because the observer is now down.
    let mut script = watched();
    script.user_keys = vec![ms(495)];
    script.observer_dies_at = Some(ms(500));
    assert_eq!(
        run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
        Typed::Stopped(13)
    );

    // Outage AND recovery both happen between two key checks (500..510 ms,
    // between keys at 480 ms and 520 ms), with a user key at 502 ms (inside
    // the 500 ms post's 5 ms HID slack, so HID alone cannot see it): the
    // epoch change still stops the borrow on ObserverLost rather than
    // continuing past the unobserved gap.
    let mut script = watched();
    script.observer_dies_at = Some(ms(500));
    script.observer_recovers_at = Some(ms(510));
    script.user_keys = vec![ms(502)];
    assert_eq!(
        run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
        Typed::ObserverLost(13)
    );
}

#[test]
fn user_touch_arriving_during_observer_token_check_stops_next_key() {
    struct RaceDesk {
        token: ObserverToken,
        seq: u64,
        posts: usize,
    }
    impl Desk for RaceDesk {
        fn now(&mut self) -> Duration {
            Duration::ZERO
        }
        fn stop_pressed(&mut self) -> bool {
            false
        }
        fn revoked(&mut self) -> bool {
            false
        }
        fn mode_changed(&mut self) -> bool {
            false
        }
        fn grace_over(&mut self) -> bool {
            false
        }
        fn holding(&mut self) -> bool {
            false
        }
        fn hold_active(&mut self) -> bool {
            true
        }
        fn observer_token(&mut self) -> Option<ObserverToken> {
            // Simulate a physical user keystroke recorded by the observer
            // while the live tap-health IPC inside `observer_token()` runs.
            self.seq += 1;
            Some(self.token)
        }
        fn user_input_seq(&mut self) -> u64 {
            self.seq
        }
        fn untapped_hid_counter(&mut self) -> u64 {
            0
        }
        fn focused(&mut self) -> bool {
            true
        }
        fn secure_input(&mut self) -> bool {
            false
        }
        fn post(&mut self, _: KeyChord, _: bool) {
            self.posts += 1;
        }
        fn sleep(&mut self, _: Duration) {}
    }
    let token = ObserverToken::for_test(1);
    let watch = Watch {
        yolo: false,
        hold_id: None,
        started_token: token,
        started_seq: 0,
        started_untapped: 0,
    };
    let mut desk = RaceDesk {
        token,
        seq: 0,
        posts: 0,
    };
    let keys = keys(1);
    assert_eq!(send_keys(&mut desk, &keys, watch), Typed::Stopped(0));
    assert_eq!(desk.posts, 0);
}

#[test]
fn each_stop_keeps_its_count_of_keys_sent() {
    assert_eq!(Typed::All.sent(9), 9);
    for (why, typed) in [
        (BorrowStop::Halted, Typed::Halted(4)),
        (BorrowStop::Revoked, Typed::Revoked(4)),
        (BorrowStop::ModeChanged, Typed::ModeChanged(4)),
        (BorrowStop::UserTouched, Typed::Stopped(4)),
        (BorrowStop::ObserverLost, Typed::ObserverLost(4)),
        (BorrowStop::HoldLost, Typed::HoldLost(4)),
        (BorrowStop::TimeLimit, Typed::TimeLimit(4)),
        (BorrowStop::FocusLost, Typed::FocusLost(4)),
        (BorrowStop::SecureInput, Typed::SecureInput(4)),
    ] {
        assert_eq!(Typed::stopped(why, 4), typed);
        assert_eq!(typed.sent(9), 4);
    }
}

#[test]
fn stop_during_prepare_post_halts_before_posting_key_down() {
    struct StopInPrepare {
        stopped: bool,
        posted: usize,
    }
    impl Desk for StopInPrepare {
        fn now(&mut self) -> Duration {
            Duration::ZERO
        }
        fn stop_pressed(&mut self) -> bool {
            self.stopped
        }
        fn revoked(&mut self) -> bool {
            false
        }
        fn mode_changed(&mut self) -> bool {
            false
        }
        fn grace_over(&mut self) -> bool {
            false
        }
        fn holding(&mut self) -> bool {
            false
        }
        fn hold_active(&mut self) -> bool {
            true
        }
        fn observer_token(&mut self) -> Option<ObserverToken> {
            Some(ObserverToken::for_test(1))
        }
        fn user_input_seq(&mut self) -> u64 {
            0
        }
        fn untapped_hid_counter(&mut self) -> u64 {
            0
        }
        fn focused(&mut self) -> bool {
            true
        }
        fn secure_input(&mut self) -> bool {
            false
        }
        fn prepare_post(&mut self) -> f64 {
            self.stopped = true;
            0.0
        }
        fn post(&mut self, _chord: KeyChord, _down: bool) {
            self.posted += 1;
        }
        fn sleep(&mut self, _time: Duration) {}
    }
    let mut desk = StopInPrepare {
        stopped: false,
        posted: 0,
    };
    let keys = vec![KeyChord {
        code: 0,
        modifiers: crate::keychord::Modifiers::default(),
    }];
    let watch = Watch {
        yolo: false,
        hold_id: None,
        started_token: ObserverToken::for_test(1),
        started_seq: 0,
        started_untapped: 0,
    };
    assert_eq!(send_keys(&mut desk, &keys, watch), Typed::Halted(0));
    assert_eq!(
        desk.posted, 0,
        "Stop during prepare_post must post zero keys"
    );
}

#[test]
fn takeover_and_atomic_hold_loss_stop_before_posting_key_down() {
    struct AtomicHoldDesk {
        cancelled: bool,
        hold_status: (bool, bool, bool),
        posted: usize,
    }
    impl Desk for AtomicHoldDesk {
        fn now(&mut self) -> Duration {
            Duration::ZERO
        }
        fn cancelled(&mut self) -> bool {
            self.cancelled
        }
        fn stop_pressed(&mut self) -> bool {
            false
        }
        fn revoked(&mut self) -> bool {
            false
        }
        fn mode_changed(&mut self) -> bool {
            false
        }
        fn grace_over(&mut self) -> bool {
            self.hold_status.1
        }
        fn holding(&mut self) -> bool {
            self.hold_status.2
        }
        fn hold_active(&mut self) -> bool {
            self.hold_status.0
        }
        fn hold_status(&mut self) -> (bool, bool, bool) {
            self.hold_status
        }
        fn observer_token(&mut self) -> Option<ObserverToken> {
            Some(ObserverToken::for_test(1))
        }
        fn user_input_seq(&mut self) -> u64 {
            0
        }
        fn untapped_hid_counter(&mut self) -> u64 {
            0
        }
        fn focused(&mut self) -> bool {
            true
        }
        fn secure_input(&mut self) -> bool {
            false
        }
        fn post(&mut self, _chord: KeyChord, _down: bool) {
            self.posted += 1;
        }
        fn sleep(&mut self, _time: Duration) {}
    }
    let keys = vec![KeyChord {
        code: 0,
        modifiers: crate::keychord::Modifiers::default(),
    }];
    let yolo_watch = Watch {
        yolo: true,
        hold_id: Some(7),
        started_token: ObserverToken::for_test(1),
        started_seq: 0,
        started_untapped: 0,
    };
    // Failed tap with zero user events returns `(false, false, false)` ->
    // YOLO reports HoldLost, NOT UserTouched, and posts zero keys.
    let mut desk = AtomicHoldDesk {
        cancelled: false,
        hold_status: (false, false, false),
        posted: 0,
    };
    assert_eq!(send_keys(&mut desk, &keys, yolo_watch), Typed::HoldLost(0));
    assert_eq!(desk.posted, 0);

    // Takeover cancellation stops immediately with Typed::Cancelled(0).
    let mut desk = AtomicHoldDesk {
        cancelled: true,
        hold_status: (true, false, false),
        posted: 0,
    };
    assert_eq!(send_keys(&mut desk, &keys, yolo_watch), Typed::Cancelled(0));
    assert_eq!(desk.posted, 0);
    assert_eq!(Typed::Cancelled(3).sent(9), 3);
}
