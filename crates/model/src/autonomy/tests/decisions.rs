use super::super::*;
use crate::user_activity::{HOLD_GAP_MS, REST_MS, Sample, Tracker};

#[test]
fn held_keys_go_out_only_to_the_saved_front_even_with_no_loan() {
    // A loan ran: the front comes back, then is checked.
    assert_eq!(grant_close(Some(7), true), GrantClose::Restore);
    // The grant ended before its first loan: nothing to put back, but
    // the keys held meanwhile go only to the saved front.
    assert_eq!(grant_close(Some(7), false), GrantClose::Verify);
    assert!(replay_confirmed(7, Some(3), Some(7), Some(3)));
    assert!(!replay_confirmed(7, Some(3), Some(9), Some(3)));
    assert!(!replay_confirmed(7, Some(3), Some(7), Some(4)));
    // No front saved: nothing to check the keys against.
    assert_eq!(grant_close(None, false), GrantClose::Drop);
    assert_eq!(grant_close(None, true), GrantClose::Drop);
}

const ALL: [Crossing; 5] = [
    Crossing::UserWindow,
    Crossing::ReviewWindow,
    Crossing::RealInput,
    Crossing::FrontHold,
    Crossing::KeyboardBorrow,
];

fn sample(idle_ms: u64) -> Sample {
    Sample {
        now_ms: 100_000,
        idle_ms,
        ..Sample::default()
    }
}

fn hands_of(sample: &Sample) -> Hands {
    let mut t = Tracker::default();
    t.observe(sample);
    t.hands(sample.now_ms)
}

fn rested() -> Hands {
    hands_of(&sample(60_000))
}

fn free() -> Subject {
    Subject::default()
}

fn used() -> Subject {
    Subject {
        in_use: true,
        ..Subject::default()
    }
}

#[test]
fn ask_takes_todays_path_at_every_crossing() {
    for crossing in ALL {
        for subject in [free(), used()] {
            for h in [rested(), hands_of(&sample(0))] {
                assert_eq!(decide(Mode::Ask, crossing, subject, &h), Decision::AskPath);
            }
        }
    }
}

#[test]
fn auto_takes_a_window_not_in_use_and_waits_for_one_in_use() {
    let busy = hands_of(&sample(0));
    assert_eq!(
        decide(Mode::Auto, Crossing::UserWindow, free(), &busy),
        Decision::Go
    );
    assert_eq!(
        decide(Mode::Auto, Crossing::UserWindow, used(), &rested()),
        Decision::WaitWindow
    );
}

#[test]
fn no_mode_takes_a_window_while_the_screen_is_locked() {
    let locked = hands_of(&Sample {
        locked: true,
        ..sample(60_000)
    });
    for mode in [Mode::Auto, Mode::Yolo] {
        for crossing in [Crossing::UserWindow, Crossing::ReviewWindow] {
            let d = decide(mode, crossing, free(), &locked);
            assert!(
                d == Decision::WaitHands(Busy::Locked) || d == Decision::AskPath,
                "{mode:?} {crossing:?}: {d:?}"
            );
        }
        assert_eq!(
            decide(mode, Crossing::UserWindow, free(), &locked),
            Decision::WaitHands(Busy::Locked)
        );
    }
}

#[test]
fn yolo_takes_a_window_in_use() {
    assert_eq!(
        decide(
            Mode::Yolo,
            Crossing::UserWindow,
            used(),
            &hands_of(&sample(0))
        ),
        Decision::Go
    );
}

#[test]
fn a_held_button_makes_yolo_wait_for_a_window() {
    let pressed = Subject {
        in_use: true,
        pressed: true,
        ..Subject::default()
    };
    for mode in [Mode::Auto, Mode::Yolo] {
        assert_eq!(
            decide(mode, Crossing::UserWindow, pressed, &rested()),
            Decision::WaitWindow
        );
    }
}

#[test]
fn no_mode_takes_a_kept_window() {
    let kept = Subject {
        kept: true,
        ..Subject::default()
    };
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        for crossing in [Crossing::UserWindow, Crossing::ReviewWindow] {
            assert_eq!(decide(mode, crossing, kept, &rested()), Decision::AskPath);
        }
    }
}

#[test]
fn no_mode_takes_a_protected_apps_window_or_sends_real_input_into_it() {
    let protected = Subject {
        protected: true,
        ..Subject::default()
    };
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        for crossing in ALL {
            assert_eq!(
                decide(mode, crossing, protected, &rested()),
                Decision::AskPath
            );
        }
    }
}

#[test]
fn only_yolo_moves_a_review_displays_window() {
    assert_eq!(
        decide(Mode::Auto, Crossing::ReviewWindow, free(), &rested()),
        Decision::AskPath
    );
    assert_eq!(
        decide(Mode::Yolo, Crossing::ReviewWindow, free(), &rested()),
        Decision::Go
    );
    assert_eq!(
        ask_reason(Mode::Yolo, Crossing::ReviewWindow, free(), &rested()),
        None
    );
    assert_eq!(
        ask_reason(Mode::Auto, Crossing::ReviewWindow, free(), &rested()),
        Some(AskReason::ReviewWindowInAuto)
    );
    assert_eq!(
        ask_reason(Mode::Ask, Crossing::ReviewWindow, free(), &rested()),
        Some(AskReason::AskMode)
    );
    let kept = Subject {
        kept: true,
        ..free()
    };
    assert_eq!(
        ask_reason(Mode::Yolo, Crossing::ReviewWindow, kept, &rested()),
        Some(AskReason::KeptWindow)
    );
    let unrestricted = Hands {
        unrestricted: true,
        ..rested()
    };
    assert_eq!(
        decide(Mode::Yolo, Crossing::ReviewWindow, kept, &unrestricted),
        Decision::Go
    );
    assert_eq!(
        ask_reason(Mode::Yolo, Crossing::ReviewWindow, kept, &unrestricted),
        None
    );
    let locked = Hands {
        locked: true,
        ..unrestricted
    };
    assert_eq!(
        ask_reason(Mode::Yolo, Crossing::ReviewWindow, free(), &locked),
        Some(AskReason::ScreenLocked)
    );
}

#[test]
fn auto_opens_real_input_only_at_rest() {
    assert_eq!(
        decide(Mode::Auto, Crossing::RealInput, free(), &rested()),
        Decision::Go
    );
    assert_eq!(
        decide(
            Mode::Auto,
            Crossing::RealInput,
            free(),
            &hands_of(&sample(REST_MS - 1))
        ),
        Decision::WaitHands(Busy::Active)
    );
    let held = Sample {
        button_down: true,
        ..sample(60_000)
    };
    assert_eq!(
        decide(Mode::Auto, Crossing::RealInput, free(), &hands_of(&held)),
        Decision::WaitHands(Busy::ButtonHeld)
    );
}

#[test]
fn yolo_opens_real_input_at_once_but_respects_secure_input_prompts_and_lock() {
    assert_eq!(
        decide(
            Mode::Yolo,
            Crossing::RealInput,
            free(),
            &hands_of(&sample(0))
        ),
        Decision::Go
    );
    let composing = Sample {
        composing: true,
        ..sample(0)
    };
    assert_eq!(
        decide(
            Mode::Yolo,
            Crossing::RealInput,
            free(),
            &hands_of(&composing)
        ),
        Decision::Go
    );
    for (s, busy) in [
        (
            Sample {
                secure_input: true,
                ..sample(0)
            },
            Busy::SecureInput,
        ),
        (
            Sample {
                system_prompt: true,
                ..sample(0)
            },
            Busy::SystemPrompt,
        ),
        (
            Sample {
                locked: true,
                ..sample(0)
            },
            Busy::Locked,
        ),
        (
            Sample {
                key_down: true,
                ..sample(0)
            },
            Busy::ButtonHeld,
        ),
    ] {
        assert_eq!(
            decide(Mode::Yolo, Crossing::RealInput, free(), &hands_of(&s)),
            Decision::WaitHands(busy)
        );
    }
    // The gap after a hold holds in YOLO too.
    let mut t = Tracker::default();
    t.observe(&sample(0));
    t.hold_ended(100_000 - HOLD_GAP_MS + 1);
    assert_eq!(
        decide(Mode::Yolo, Crossing::RealInput, free(), &t.hands(100_000)),
        Decision::WaitHands(Busy::HoldGap)
    );
}

#[test]
fn auto_starts_a_front_hold_at_rest_and_never_during_composition() {
    assert_eq!(
        decide(Mode::Auto, Crossing::FrontHold, free(), &rested()),
        Decision::Go
    );
    let composing = Sample {
        composing: true,
        ..sample(60_000)
    };
    assert_eq!(
        decide(
            Mode::Auto,
            Crossing::FrontHold,
            free(),
            &hands_of(&composing)
        ),
        Decision::WaitHands(Busy::Composing)
    );
    assert_eq!(
        decide(
            Mode::Yolo,
            Crossing::FrontHold,
            free(),
            &hands_of(&composing)
        ),
        Decision::Go
    );
}

#[test]
fn auto_keyboard_borrow_waits_for_two_seconds_of_quiet() {
    use crate::user_activity::BORROW_REST_MS;
    assert_eq!(
        decide(
            Mode::Auto,
            Crossing::KeyboardBorrow,
            free(),
            &hands_of(&sample(BORROW_REST_MS))
        ),
        Decision::Go
    );
    assert_eq!(
        decide(
            Mode::Auto,
            Crossing::KeyboardBorrow,
            free(),
            &hands_of(&sample(BORROW_REST_MS - 1))
        ),
        Decision::WaitHands(Busy::Active)
    );
    let composing = Sample {
        composing: true,
        ..sample(60_000)
    };
    assert_eq!(
        decide(
            Mode::Auto,
            Crossing::KeyboardBorrow,
            free(),
            &hands_of(&composing)
        ),
        Decision::WaitHands(Busy::Composing)
    );
}

#[test]
fn held_keys_go_out_only_with_the_front_and_window_back() {
    // Front and window back.
    assert!(replay_confirmed(7, Some(70), Some(7), Some(70)));
    // The app still reports its window, but the loan's app is front.
    assert!(!replay_confirmed(7, Some(70), Some(9), Some(70)));
    // Front back, another window focused.
    assert!(!replay_confirmed(7, Some(70), Some(7), Some(71)));
    // No saved window: the front decides.
    assert!(replay_confirmed(7, None, Some(7), None));
    assert!(!replay_confirmed(7, None, Some(9), None));
}

/// Issue #342: a detached request reported `userActive` with the hands
/// at rest. Only a look names the hands.
#[test]
fn waiting_on_reports_what_the_last_look_found_and_never_guesses_the_hands() {
    for busy in [
        Busy::Active,
        Busy::ButtonHeld,
        Busy::Composing,
        Busy::SecureInput,
        Busy::SystemPrompt,
        Busy::Locked,
        Busy::HoldGap,
    ] {
        assert_eq!(
            mode_waiting_on(true, Some(ModeWait::Hands(busy))),
            busy.waiting_on()
        );
    }
    // A call that gave up: nothing drives the request, whatever the
    // last look said, in Auto and in YOLO alike (the rule takes no
    // mode).
    for last in [
        None,
        Some(ModeWait::Hands(Busy::Active)),
        Some(ModeWait::Blocked(Blocker::ArmedHold)),
    ] {
        assert_eq!(mode_waiting_on(false, last), "detached");
    }
    // Before the first look.
    assert_eq!(mode_waiting_on(true, None), "pending");
    assert_eq!(
        mode_waiting_on(true, Some(ModeWait::Blocked(Blocker::Observer))),
        "observerUnavailable"
    );
}

/// #342: with the armed hold failing, the once-a-second tick and the
/// mode's own re-look both drive the queue; attempts still come no
/// faster than the hold's retry time.
#[test]
fn a_failing_armed_hold_is_tried_at_most_once_a_second_whatever_drives() {
    let mut retry = Retry::default();
    let mut attempts = Vec::new();
    let mut relook_at = None;
    // Drives every 50 ms of a 5 s wait: the tick each 1000 ms, the
    // re-look when its time comes, and stray drives (a loan ending
    // elsewhere, a status call) at 50 ms steps.
    for now in (0..5000).step_by(50) {
        let tick = now % 1000 == 0;
        let relook = relook_at == Some(now);
        if !(tick || relook || now % 150 == 0) {
            continue;
        }
        let wait = retry.wait_ms(now);
        if wait > 0 {
            relook_at = Some(now + wait);
            continue;
        }
        attempts.push(now);
        relook_at = Some(now + retry.blocked(Blocker::ArmedHold, now));
    }
    assert_eq!(attempts, [0, 1000, 2000, 3000, 4000]);
    assert!(
        attempts
            .windows(2)
            .all(|w| w[1] - w[0] >= ARMED_HOLD_RETRY_MS)
    );
    // Without the deadline the same drives would have tried far more
    // often.
    assert!((0..5000).step_by(50).filter(|n| n % 150 == 0).count() > 30);
    // An observer that's down is looked at again at the fast pace.
    let mut retry = Retry::default();
    assert_eq!(retry.blocked(Blocker::Observer, 100), WAITING_SAMPLE);
    assert_eq!(retry.wait_ms(100 + WAITING_SAMPLE), 0);
    assert_eq!(retry.wait_ms(150), WAITING_SAMPLE - 50);
    retry.clear();
    assert_eq!(retry.wait_ms(150), 0);
    assert_eq!(Blocker::Glow.retry_ms(), ARMED_HOLD_RETRY_MS);
    assert_eq!(Blocker::Glow.waiting_on(), "glowUnavailable");
}

const WAITING_SAMPLE: u64 = crate::user_activity::WAITING_SAMPLE_MS;

#[test]
fn a_blocked_mode_reports_why_and_looks_again() {
    let free = Blockers {
        watching: true,
        ..Blockers::default()
    };
    for mode in [Mode::Auto, Mode::Yolo] {
        assert_eq!(open_step(mode, true, free), OpenStep::Look);
        let cases = [
            (
                Blockers {
                    watching: false,
                    ..free
                },
                Blocker::Observer,
            ),
            (
                Blockers {
                    loan_running: true,
                    ..free
                },
                Blocker::Busy,
            ),
            (
                Blockers {
                    restoring: true,
                    ..free
                },
                Blocker::Busy,
            ),
            (
                Blockers {
                    borrowing: true,
                    ..free
                },
                Blocker::Busy,
            ),
            // No observer outranks the rest: never a grant without it.
            (
                Blockers {
                    watching: false,
                    loan_running: true,
                    ..free
                },
                Blocker::Observer,
            ),
        ];
        for (blockers, blocker) in cases {
            assert_eq!(
                open_step(mode, true, blockers),
                OpenStep::Blocked(blocker),
                "{blockers:?}"
            );
            assert!(blocker.retry_ms() > 0);
        }
        // A look under way schedules its own next look.
        let looking = Blockers {
            looking: true,
            watching: false,
            ..free
        };
        assert_eq!(open_step(mode, true, looking), OpenStep::Looking);
        // Nothing waits: no reason, no next look.
        assert_eq!(open_step(mode, false, Blockers::default()), OpenStep::Idle);
    }
    // Ask never opens a grant, blocked or not.
    assert_eq!(open_step(Mode::Ask, true, free), OpenStep::Idle);
    assert_eq!(
        open_step(Mode::Ask, true, Blockers::default()),
        OpenStep::Idle
    );
    // A failed armed hold backs off; the rest follow the fast sample.
    assert_eq!(Blocker::ArmedHold.retry_ms(), ARMED_HOLD_RETRY_MS);
    assert_eq!(
        Blocker::Observer.retry_ms(),
        crate::user_activity::WAITING_SAMPLE_MS
    );
}

#[test]
fn grant_close_for_grant_skips_restore_when_only_direct_untouched_and_no_held_keys() {
    assert_eq!(
        grant_close_for_grant(Some(7), true, true, false, false),
        GrantClose::Verify
    );
    assert_eq!(
        grant_close_for_grant(Some(7), true, true, true, false),
        GrantClose::Restore
    );
    // YOLO held keys must trigger Restore even if `touched` is false.
    assert_eq!(
        grant_close_for_grant(Some(7), true, true, false, true),
        GrantClose::Restore
    );
    assert_eq!(
        grant_close_for_grant(Some(7), true, false, false, false),
        GrantClose::Restore
    );
    assert_eq!(
        grant_close_for_grant(None, true, true, false, false),
        GrantClose::Drop
    );
}

#[test]
fn unrestricted_bypasses_protected_kept_secure_input_and_system_prompt_but_not_ask_or_lock() {
    let mut h = hands_of(&Sample {
        secure_input: true,
        system_prompt: true,
        ..sample(60_000)
    });
    h.unrestricted = true;
    let guarded = Subject {
        protected: true,
        kept: true,
        ..Subject::default()
    };
    assert_eq!(
        decide(Mode::Auto, Crossing::RealInput, guarded, &h),
        Decision::Go
    );
    assert_eq!(
        decide(Mode::Yolo, Crossing::RealInput, guarded, &h),
        Decision::Go
    );
    assert_eq!(
        decide(Mode::Auto, Crossing::UserWindow, guarded, &h),
        Decision::Go
    );
    // Ask mode still asks.
    assert_eq!(
        decide(Mode::Ask, Crossing::RealInput, guarded, &h),
        Decision::AskPath
    );
    // Locked screen still waits.
    let mut locked = hands_of(&Sample {
        locked: true,
        ..sample(60_000)
    });
    locked.unrestricted = true;
    assert_eq!(
        decide(Mode::Yolo, Crossing::RealInput, free(), &locked),
        Decision::WaitHands(Busy::Locked)
    );
}
