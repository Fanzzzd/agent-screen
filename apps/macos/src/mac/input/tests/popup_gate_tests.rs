use super::super::focus::{KeyDelivery, WakeOutcome, deliver_guarded_key_with, stream_keys_with};
use super::super::popup_keys::{key_target, popup_end, popup_gate, prepare_popup_with};
use super::super::{FrontState, PopupTyped};
use crate::model::WindowTarget;
use agent_screen_model::key_window::PostGate;
use std::cell::Cell;

/// The steps of a pop-up's preparation, in order.
const STEPS: [&str; 4] = ["focus", "reach", "main", "write"];

/// Prepare a pop-up gated as `gate`, with the app's front state turning to
/// `becomes` during step `at`: what came of it, and the steps that ran. The
/// `write` step runs its own check first, as the production write does.
fn prepare(
    gate: PostGate,
    from: FrontState,
    at: &str,
    becomes: FrontState,
) -> (Result<(), PopupTyped>, Vec<&'static str>) {
    let front = Cell::new(from);
    let mut ran = Vec::new();
    let enter = |ran: &mut Vec<&'static str>, step| {
        ran.push(step);
        if step == at {
            front.set(becomes);
        }
    };
    let result = prepare_popup_with(
        &mut ran,
        gate,
        &|| false,
        &|| front.get(),
        |ran| {
            enter(ran, "focus");
            WakeOutcome::Done
        },
        |ran| {
            enter(ran, "reach");
            true
        },
        |ran| {
            enter(ran, "main");
            WakeOutcome::Done
        },
        |ran, allowed| {
            // The app comes to the front while the write waits its turn.
            if at == "write" {
                front.set(becomes);
            }
            if !allowed() {
                return Err(PopupTyped::Busy);
            }
            ran.push("write");
            Ok(())
        },
    );
    (result, ran)
}

#[test]
fn an_app_that_comes_to_the_front_while_a_popup_is_prepared_gets_nothing() {
    for becomes in [FrontState::Front, FrontState::Unknown] {
        for (at, step) in STEPS.iter().enumerate() {
            let (result, ran) =
                prepare(PostGate::Background, FrontState::Background, step, becomes);
            assert_eq!(result, Err(PopupTyped::Regate(0)), "{becomes:?} in {step}");
            let before = STEPS.len().min(at + 1).min(3);
            assert_eq!(ran, STEPS[..before], "{becomes:?} in {step}");
        }
    }
}

#[test]
fn a_popup_in_the_front_app_goes_on_until_the_front_is_unknown() {
    let (result, ran) = prepare(
        PostGate::FrontStream,
        FrontState::Front,
        "",
        FrontState::Front,
    );
    assert_eq!((result, ran), (Ok(()), STEPS.to_vec()));
    let (result, ran) = prepare(
        PostGate::FrontStream,
        FrontState::Front,
        "write",
        FrontState::Unknown,
    );
    assert_eq!(result, Err(PopupTyped::Regate(0)));
    assert_eq!(ran, STEPS[..3]);
}

#[test]
fn a_popup_gate_is_what_the_front_was_and_unknown_gives_none() {
    assert_eq!(
        popup_gate(FrontState::Background),
        Some(PostGate::Background)
    );
    assert_eq!(popup_gate(FrontState::Front), Some(PostGate::FrontStream));
    assert_eq!(popup_gate(FrontState::Unknown), None);
}

#[test]
fn a_regate_or_stop_from_a_popup_step_ends_the_preparation() {
    for (outcome, expected) in [
        (WakeOutcome::Regate, PopupTyped::Regate(0)),
        (WakeOutcome::Stopped, PopupTyped::Stopped(0)),
    ] {
        for in_main in [false, true] {
            let answer = |here| if here { outcome } else { WakeOutcome::Done };
            let result = prepare_popup_with(
                &mut (),
                PostGate::Background,
                &|| false,
                // Back in the background by the time anyone looks again.
                &|| FrontState::Background,
                |()| answer(!in_main),
                |()| {
                    assert!(in_main, "a dropped {outcome:?} went on");
                    true
                },
                |()| answer(in_main),
                |(), _| panic!("a dropped {outcome:?} reached the focus write"),
            );
            assert_eq!(result, Err(expected));
        }
    }
}

#[test]
fn a_takeover_just_before_the_popup_focus_write_stops_it() {
    let stopped = Cell::new(false);
    let result = prepare_popup_with(
        &mut (),
        PostGate::Background,
        &|| stopped.get(),
        &|| FrontState::Background,
        |()| WakeOutcome::Done,
        |()| true,
        |()| WakeOutcome::Done,
        |(), allowed| {
            stopped.set(true);
            assert!(!allowed());
            Err(PopupTyped::Busy)
        },
    );
    assert_eq!(result, Err(PopupTyped::Stopped(0)));
}

/// Type "abcd" as the pop-up and text loops do, with the app's front state
/// read from `front` before each key goes out.
fn type_abcd(front: impl Fn(usize) -> FrontState) -> (usize, KeyDelivery, Vec<String>) {
    let mut posted = Vec::new();
    let (typed, end) = stream_keys_with(
        &mut posted,
        "abcd",
        &|| false,
        |_, c| Some(c),
        |posted, at, c| {
            deliver_guarded_key_with(
                posted,
                PostGate::Background,
                &|| false,
                &|| false,
                &|| front(at),
                |_| unreachable!("a background gate reads no focus"),
                |wait, post| wait() && post(),
                |posted: &mut Vec<String>| posted.push(format!("{c} down, up")),
            )
        },
    );
    (typed, end, posted)
}

#[test]
fn a_popup_key_never_goes_to_an_app_that_came_to_the_front_since_the_gate() {
    let (typed, end, posted) = type_abcd(|_| FrontState::Front);
    assert!(posted.is_empty());
    assert_eq!(popup_end(typed, end, None), PopupTyped::Regate(0));

    let (typed, end, posted) = type_abcd(|at| {
        if at < 2 {
            FrontState::Background
        } else {
            FrontState::Unknown
        }
    });
    assert_eq!(posted, ["a down, up", "b down, up"]);
    assert_eq!(popup_end(typed, end, None), PopupTyped::Regate(2));
}

#[test]
fn a_key_event_macos_cannot_make_ends_the_run_with_the_accepted_prefix() {
    for (fails, sent) in [('a', ""), ('c', "ab"), ('d', "abc")] {
        let mut posted = String::new();
        let (typed, end) = stream_keys_with(
            &mut posted,
            "abcd",
            &|| false,
            |_, c| (c != fails).then_some(c),
            |posted, at, c| {
                assert_eq!(at, posted.len());
                posted.push(c);
                KeyDelivery::Sent
            },
        );
        assert_eq!(posted, sent, "nothing goes out past {fails:?}");
        assert_eq!((typed, end), (sent.len(), KeyDelivery::Unbuilt));
        assert_eq!(popup_end(typed, end, None), PopupTyped::Unbuilt(sent.len()));
    }
}

#[test]
fn a_whole_run_reports_every_character_and_a_refusal_only_those_before_it() {
    let run = |refuse: Option<usize>| {
        stream_keys_with(
            &mut (),
            "añ🎉d",
            &|| false,
            |(), c| Some(c),
            |(), at, _| {
                if Some(at) == refuse {
                    KeyDelivery::Busy
                } else {
                    KeyDelivery::Sent
                }
            },
        )
    };
    assert_eq!(run(None), (4, KeyDelivery::Sent));
    assert_eq!(run(Some(3)), (3, KeyDelivery::Busy));
    assert_eq!(
        popup_end(3, KeyDelivery::Busy, Some(PopupTyped::Slow(3))),
        PopupTyped::Slow(3)
    );
    assert_eq!(popup_end(0, KeyDelivery::Busy, None), PopupTyped::Busy);
}

#[test]
fn a_remote_popup_service_is_never_paired_with_its_hosts_window() {
    let host = WindowTarget {
        pid: 500,
        window_id: 77,
    };
    assert_eq!(key_target(host, None), host);
    assert_eq!(
        key_target(host, Some(900)),
        WindowTarget {
            pid: 900,
            window_id: 0
        }
    );
}
