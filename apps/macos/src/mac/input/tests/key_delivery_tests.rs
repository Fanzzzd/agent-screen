use super::super::focus::{KeyDelivery, LiveReach, deliver_guarded_key_with};
use super::super::{FrontState, combine_front_state};
use agent_screen_model::key_window::PostGate;
use std::cell::Cell;

#[derive(Default)]
struct KeyLog(Vec<String>);

#[test]
fn combine_front_state_fails_closed_on_unknown_and_never_downgrades_cached_front() {
    assert_eq!(
        combine_front_state(false, FrontState::Background),
        FrontState::Background
    );
    assert_eq!(
        combine_front_state(true, FrontState::Background),
        FrontState::Front
    );
    assert_eq!(
        combine_front_state(false, FrontState::Front),
        FrontState::Front
    );
    assert_eq!(
        combine_front_state(true, FrontState::Front),
        FrontState::Front
    );
    assert_eq!(
        combine_front_state(false, FrontState::Unknown),
        FrontState::Unknown
    );
    assert_eq!(
        combine_front_state(true, FrontState::Unknown),
        FrontState::Unknown
    );
}

#[test]
fn unknown_front_state_rejects_agent_key_down_across_all_gates() {
    for gate in [
        PostGate::Background,
        PostGate::FrontStream,
        PostGate::FrontDiscrete,
    ] {
        let live_checks = Cell::new(0usize);
        let reach_checks = Cell::new(0usize);
        let mut log = KeyLog::default();

        let outcome = deliver_guarded_key_with(
            &mut log,
            gate,
            &|| false,
            &|| false,
            &|| {
                live_checks.set(live_checks.get() + 1);
                FrontState::Unknown
            },
            |_| {
                reach_checks.set(reach_checks.get() + 1);
                LiveReach::Safe
            },
            |wait_allowed, post_allowed| {
                assert!(wait_allowed());
                assert_eq!(
                    live_checks.get(),
                    0,
                    "wait_allowed must not perform live WindowServer IPC"
                );
                assert!(!post_allowed());
                false
            },
            |log| log.0.push("up".into()),
        );

        assert_eq!(outcome, KeyDelivery::Regate);
        assert_eq!(live_checks.get(), 1);
        assert_eq!(reach_checks.get(), 0);
        assert!(log.0.is_empty());
    }
}

#[test]
fn host_activation_during_prepare_post_rejects_key_down_without_up_or_count_increment() {
    let live_front = Cell::new(FrontState::Background);
    let live_checks = Cell::new(0usize);
    let mut log = KeyLog::default();
    let mut delivered_count = 0usize;

    let outcome = deliver_guarded_key_with(
        &mut log,
        PostGate::Background,
        &|| false,
        &|| false,
        &|| {
            live_checks.set(live_checks.get() + 1);
            live_front.get()
        },
        |_| panic!("background gate must reject frontmost without calling live AX reach"),
        |wait_allowed, post_allowed| {
            // Under App Turn mutex: only fast local checks run.
            assert!(wait_allowed());
            assert_eq!(live_checks.get(), 0);
            // Host activates on WindowServer during prepare_post before cache updates.
            live_front.set(FrontState::Front);
            post_allowed()
        },
        |log| {
            delivered_count += 1;
            log.0.push("up".into());
        },
    );

    assert_eq!(outcome, KeyDelivery::Regate);
    assert_eq!(delivered_count, 0);
    assert_eq!(live_checks.get(), 1);
    assert!(log.0.is_empty());
}

#[test]
fn takeover_during_prepare_post_or_live_check_rejects_key_down_without_up() {
    // Takeover fires during prepare_post before post_allowed runs.
    {
        let stopped = Cell::new(false);
        let mut log = KeyLog::default();
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::Background,
            &|| stopped.get(),
            &|| false,
            &|| FrontState::Background,
            |_| LiveReach::Safe,
            |wait_allowed, post_allowed| {
                assert!(wait_allowed());
                stopped.set(true);
                post_allowed()
            },
            |log| log.0.push("up".into()),
        );
        assert_eq!(outcome, KeyDelivery::Stopped);
        assert!(log.0.is_empty());
    }

    // Takeover fires inside front_live before check_live_reach runs.
    {
        let stopped = Cell::new(false);
        let mut log = KeyLog::default();
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::FrontStream,
            &|| stopped.get(),
            &|| true,
            &|| {
                stopped.set(true);
                FrontState::Front
            },
            |_| panic!("check_live_reach must not run after Takeover in front_live"),
            |wait_allowed, post_allowed| {
                assert!(wait_allowed());
                post_allowed()
            },
            |log| log.0.push("up".into()),
        );
        assert_eq!(outcome, KeyDelivery::Stopped);
        assert!(log.0.is_empty());
    }

    // Takeover fires inside check_live_reach: must report Stopped, not Refused.
    {
        let stopped = Cell::new(false);
        let mut log = KeyLog::default();
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::FrontDiscrete,
            &|| stopped.get(),
            &|| true,
            &|| FrontState::Front,
            |_| {
                stopped.set(true);
                LiveReach::Refused
            },
            |wait_allowed, post_allowed| {
                assert!(wait_allowed());
                post_allowed()
            },
            |log| log.0.push("up".into()),
        );
        assert_eq!(outcome, KeyDelivery::Stopped);
        assert!(log.0.is_empty());
    }
}

#[test]
fn front_gates_revalidate_live_reach_in_post_allowed_and_pair_only_accepted_presses() {
    for gate in [PostGate::FrontStream, PostGate::FrontDiscrete] {
        for (reach, expected) in [
            (LiveReach::Refused, KeyDelivery::Refused),
            (LiveReach::Regate, KeyDelivery::Regate),
            (LiveReach::Safe, KeyDelivery::Sent),
        ] {
            let live_checks = Cell::new(0usize);
            let mut log = KeyLog::default();
            let down_posted = Cell::new(false);

            let outcome = deliver_guarded_key_with(
                &mut log,
                gate,
                &|| false,
                &|| true,
                &|| {
                    live_checks.set(live_checks.get() + 1);
                    FrontState::Front
                },
                |_| reach,
                |wait_allowed, post_allowed| {
                    // Front gates must not reject cached-front under App Turn
                    // and must keep wait_allowed local (zero live IPC).
                    assert!(wait_allowed());
                    assert_eq!(live_checks.get(), 0);
                    if !post_allowed() {
                        return false;
                    }
                    down_posted.set(true);
                    true
                },
                |log| log.0.push("up".into()),
            );

            assert_eq!(outcome, expected);
            assert_eq!(live_checks.get(), 1);
            if expected == KeyDelivery::Sent {
                assert!(down_posted.get());
                assert_eq!(log.0, ["up"]);
            } else {
                assert!(!down_posted.get());
                assert!(log.0.is_empty());
            }
        }
    }
}

#[test]
fn stream_stops_without_incrementing_count_or_sending_unpaired_up_mid_sequence() {
    let live_front = Cell::new(FrontState::Background);
    let mut log = KeyLog::default();
    let mut sent_count = 0usize;
    let mut final_outcome = KeyDelivery::Sent;

    for (index, ch) in ['a', 'b', 'c'].into_iter().enumerate() {
        let down_sent = Cell::new(false);
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::Background,
            &|| false,
            &|| false,
            &|| live_front.get(),
            |_| LiveReach::Safe,
            |wait_allowed, post_allowed| {
                assert!(wait_allowed());
                // Host activates during prepare_post for the second key.
                if index == 1 {
                    live_front.set(FrontState::Front);
                }
                if !post_allowed() {
                    return false;
                }
                down_sent.set(true);
                true
            },
            |log| {
                log.0.push(format!("down:{ch}"));
                log.0.push(format!("up:{ch}"));
            },
        );
        if outcome != KeyDelivery::Sent {
            assert!(!down_sent.get());
            final_outcome = outcome;
            break;
        }
        sent_count += 1;
    }

    assert_eq!(final_outcome, KeyDelivery::Regate);
    assert_eq!(sent_count, 1);
    assert_eq!(log.0, ["down:a", "up:a"]);
}

#[test]
fn cached_front_in_wait_allowed_and_app_turn_busy_propagate_cleanly() {
    // Host activates in the local cache while waiting for the App Turn mutex.
    {
        let cached = Cell::new(false);
        let mut log = KeyLog::default();
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::Background,
            &|| false,
            &|| cached.get(),
            &|| panic!("front_live must not run when wait_allowed rejects"),
            |_| panic!("check_live_reach must not run when wait_allowed rejects"),
            |wait_allowed, _| {
                cached.set(true);
                assert!(!wait_allowed());
                false
            },
            |log| log.0.push("up".into()),
        );
        assert_eq!(outcome, KeyDelivery::Regate);
        assert!(log.0.is_empty());
    }

    // App Turn times out while wait_allowed stayed true and post_allowed never ran.
    {
        let mut log = KeyLog::default();
        let outcome = deliver_guarded_key_with(
            &mut log,
            PostGate::Background,
            &|| false,
            &|| false,
            &|| panic!("front_live must not run when App Turn was not acquired"),
            |_| LiveReach::Safe,
            |wait_allowed, _| {
                assert!(wait_allowed());
                false
            },
            |log| log.0.push("up".into()),
        );
        assert_eq!(outcome, KeyDelivery::Busy);
        assert!(log.0.is_empty());
    }
}

#[test]
fn pre_pressed_modifiers_release_cleanly_when_main_key_down_is_rejected() {
    // When a sequence accepts modifier presses and then rejects the main key-down
    // inside `post_allowed`, only already-accepted modifiers are released and no
    // unpaired key-up is sent for the rejected main key.
    let live_front = Cell::new(FrontState::Background);
    let mut events = KeyLog::default();
    let mut held_modifiers: Vec<&'static str> = Vec::new();

    for modifier in ["cmd", "shift"] {
        let outcome = deliver_guarded_key_with(
            &mut events,
            PostGate::Background,
            &|| false,
            &|| false,
            &|| live_front.get(),
            |_| LiveReach::Safe,
            |wait_allowed, post_allowed| wait_allowed() && post_allowed(),
            |log| {
                log.0.push(format!("down:{modifier}"));
                held_modifiers.push(modifier);
            },
        );
        assert_eq!(outcome, KeyDelivery::Sent);
    }

    let main_outcome = deliver_guarded_key_with(
        &mut events,
        PostGate::Background,
        &|| false,
        &|| false,
        &|| live_front.get(),
        |_| LiveReach::Safe,
        |wait_allowed, post_allowed| {
            assert!(wait_allowed());
            live_front.set(FrontState::Unknown);
            post_allowed()
        },
        |log| {
            log.0.push("down:k".into());
            log.0.push("up:k".into());
        },
    );
    if main_outcome != KeyDelivery::Sent {
        for modifier in held_modifiers.drain(..).rev() {
            events.0.push(format!("up:{modifier}"));
        }
    }

    assert_eq!(main_outcome, KeyDelivery::Regate);
    assert!(held_modifiers.is_empty());
    assert_eq!(events.0, ["down:cmd", "down:shift", "up:shift", "up:cmd"]);
}
