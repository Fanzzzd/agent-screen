use super::super::probe::{Answered, Probe, Seen, look_again_in};
use crate::model::Rect;
use agent_screen_model::viewer_keys::{Focus, Secrecy};
use std::time::Duration;

#[test]
fn the_press_stands_in_until_the_target_reports_its_caret() {
    let mut probe = Probe::default();
    assert!(probe.rect().is_none());
    probe.press((500.0, 300.0));
    let rect = probe.rect().unwrap();
    assert_eq!((rect.x, rect.y + rect.height / 2.0), (500.0, 300.0));
    let reported = Rect::new(120.0, 80.0, 1.0, 22.0);
    let ticket = probe.ask();
    assert!(probe.answer(ticket, Focus::Text, Some(reported)));
    assert_eq!(probe.rect(), Some(reported));
    assert_eq!(probe.focus, Focus::Text);
}

#[test]
fn the_latest_lookup_wins_and_a_press_voids_older_ones() {
    let mut probe = Probe::default();
    let (first, second) = (probe.ask(), probe.ask());
    assert!(probe.answer(second, Focus::Secure, None));
    // The first came back late: it is out of date.
    assert!(!probe.answer(first, Focus::Text, None));
    assert_eq!(probe.focus, Focus::Secure);
    // A press after a lookup was asked for: its answer is out of date.
    let third = probe.ask();
    probe.press((1.0, 1.0));
    assert!(!probe.answer(third, Focus::Text, None));
    assert_eq!(probe.focus, Focus::Other);
    let fourth = probe.ask();
    assert!(probe.answer(fourth, Focus::Text, None));
}

#[test]
fn the_focus_is_unknown_until_the_latest_lookup_answers() {
    let mut probe = Probe::default();
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    let (first, second) = (probe.ask(), probe.ask());
    // An older lookup's answer doesn't say where the focus is now.
    assert!(probe.answer(first, Focus::Text, None));
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    assert!(probe.answer(second, Focus::Secure, None));
    assert_eq!(probe.secrecy(), Secrecy::Secure);
    probe.press((1.0, 1.0));
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    // After a press, one look doesn't settle it; two that agree on the
    // field clicked do.
    let clicked = Seen {
        focus: Focus::Text,
        element: None,
        frame: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
    };
    let third = probe.ask();
    assert_eq!(probe.answer_look(third, clicked, None), Answered::Again);
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    let fourth = probe.ask();
    assert_eq!(probe.answer_look(fourth, clicked, None), Answered::Kept);
    assert_eq!(probe.secrecy(), Secrecy::Open);
}

#[test]
fn the_second_look_runs_100_ms_after_the_key_at_the_soonest() {
    let ms = Duration::from_millis;
    assert_eq!(look_again_in(Some(ms(30))), ms(70));
    assert_eq!(look_again_in(Some(ms(80))), ms(40));
    assert_eq!(look_again_in(Some(ms(300))), ms(40));
    assert_eq!(look_again_in(None), ms(40));
}

#[test]
fn after_a_click_the_old_field_away_from_it_must_wait() {
    let away = Seen {
        focus: Focus::Text,
        element: Some(1),
        frame: Some(Rect::new(0.0, 0.0, 100.0, 20.0)),
    };
    let mut probe = Probe::default();
    let first = probe.ask();
    probe.answer_look(first, away, None);
    // A click below the field: an app that moves its focus late still
    // shows the old field to both looks.
    probe.press((50.0, 200.0));
    for _ in 0..3 {
        let ticket = probe.ask_again();
        assert_eq!(probe.answer_look(ticket, away, None), Answered::Again);
    }
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    // It moves: settled.
    let ticket = probe.ask_again();
    let moved = Seen {
        element: Some(2),
        ..away
    };
    assert_eq!(probe.answer_look(ticket, moved, None), Answered::Kept);
    assert_eq!(probe.secrecy(), Secrecy::Open);
    // A click on a button leaves the focus: settled in the end.
    probe.press((50.0, 200.0));
    probe.moved_at = std::time::Instant::now().checked_sub(Duration::from_millis(
        agent_screen_model::viewer_keys::SETTLE_AWAY_MS,
    ));
    let ticket = probe.ask_again();
    assert_eq!(probe.answer_look(ticket, moved, None), Answered::Again);
    let ticket = probe.ask_again();
    assert_eq!(probe.answer_look(ticket, moved, None), Answered::Kept);
    assert_eq!(probe.secrecy(), Secrecy::Open);
}

#[test]
fn an_unanswered_look_looks_again_until_keys_stop_waiting() {
    let mut probe = Probe::default();
    let ticket = probe.ask();
    assert!(probe.answer(ticket, Focus::Unanswered, None));
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    let ticket = probe.ask();
    assert_eq!(
        probe.answer_look(
            ticket,
            Seen {
                focus: Focus::Unanswered,
                ..Seen::default()
            },
            None
        ),
        Answered::Again
    );
    // Keys gave up waiting: no more looks until the next key or click.
    probe.chain_at = std::time::Instant::now().checked_sub(Duration::from_millis(
        agent_screen_model::viewer_keys::HOLD_MS,
    ));
    let ticket = probe.ask_again();
    assert_eq!(
        probe.answer_look(
            ticket,
            Seen {
                focus: Focus::Unanswered,
                ..Seen::default()
            },
            None
        ),
        Answered::Kept
    );
}

#[test]
fn after_a_key_that_moves_the_focus_the_old_field_must_be_seen_twice() {
    let look = |focus, element| Seen {
        focus,
        element,
        frame: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
    };
    let mut probe = Probe::default();
    let first = probe.ask();
    probe.answer_look(first, look(Focus::Text, Some(1)), None);
    assert_eq!(probe.secrecy(), Secrecy::Open);
    // Tab: the app may not have moved its focus yet.
    probe.moved();
    let second = probe.ask();
    assert_eq!(
        probe.answer_look(second, look(Focus::Text, Some(1)), None),
        Answered::Again
    );
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
    // The look again finds the password field it moved to.
    let third = probe.ask();
    probe.answer_look(third, look(Focus::Secure, Some(2)), None);
    assert_eq!(probe.secrecy(), Secrecy::Secure);
    // A click into another field settles at once.
    probe.press((1.0, 1.0));
    let fourth = probe.ask();
    assert_eq!(
        probe.answer_look(fourth, look(Focus::Text, Some(3)), None),
        Answered::Kept
    );
    assert_eq!(probe.secrecy(), Secrecy::Open);
    // No answer leaves it unknown.
    let fifth = probe.ask();
    probe.answer_look(fifth, look(Focus::Unanswered, None), None);
    assert_eq!(probe.secrecy(), Secrecy::Unknown);
}

#[test]
fn a_lookup_is_pending_until_it_answers_or_a_press_voids_it() {
    let mut probe = Probe::default();
    assert!(!probe.pending());
    let first = probe.ask();
    assert!(probe.pending());
    assert!(probe.answer(first, Focus::Text, None));
    assert!(!probe.pending());
    // A press voids the lookup in flight: its answer won't count, so
    // the next key asks again.
    probe.ask();
    probe.press((1.0, 1.0));
    assert!(!probe.pending());
}
