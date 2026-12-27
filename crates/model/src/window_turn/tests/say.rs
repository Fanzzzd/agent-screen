//! Who may say a window's turn (#542).

use super::*;

/// Display 10 is a second display of display 8's session ("asker").
fn with_second_display() -> Displays<()> {
    let mut d = sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("asker", "Codex", "Send report", 2)),
        (),
    );
    d
}

/// The asker waits from display 8, then asks again from display 10,
/// which takes the place; the holder marks it free and it goes to 10.
fn visiting_the_second_display() -> Displays<()> {
    let mut d = with_second_display();
    let first = d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turn_join(123, 7, 30, "WeCom", 10, 1_000);
    assert_eq!(d.turns.replaced_by(123, first), Some(10));
    d.turns.call_done(123, first);
    assert!(d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free));
    assert_eq!(d.turn_next(123, 2_000), Next::To(10, Why::Free));
    let moved = transfer(&mut d, 7, 10, wecom(), "WeCom", 2_000).unwrap();
    assert!(d.turn_moved_if(123, 10, Why::Free, None, 3_000, moved.move_token, None));
    d.finish_transfer(&moved);
    leave_waiter(&mut d.turns, 123, 10, 3_000);
    d
}

#[test]
fn done_on_the_sessions_other_display_names_the_display_that_has_it() {
    let mut d = visiting_the_second_display();
    assert_eq!(
        d.turn_say(8, 123),
        Err(NoSay::Elsewhere {
            holder: 10,
            whose: Whose::Ours
        })
    );
    let message = d.turn_say(8, 123).unwrap_err().message(123, 8);
    assert!(message.contains("your display 10"), "{message}");
    assert!(message.contains("display_id 10"), "{message}");
    // The turn a display without a say gives changes nothing.
    assert!(!d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done));
    assert_eq!(d.turns.slot(123).unwrap().turn, Turn::Use);
}

#[test]
fn the_display_that_has_it_and_the_one_it_is_away_from_have_a_say() {
    let d = visiting_the_second_display();
    assert_eq!(d.turn_say(10, 123), Ok(()));
    // Rule 12: `done` from the session it is away from gives up its return.
    assert_eq!(d.turn_say(7, 123), Ok(()));
}

#[test]
fn another_sessions_display_is_named_as_theirs() {
    let d = visiting_the_second_display();
    let no = d.turn_say(9, 123).unwrap_err();
    assert_eq!(
        no,
        NoSay::Elsewhere {
            holder: 10,
            whose: Whose::Theirs
        }
    );
    assert!(
        no.message(123, 9).contains("another agent session's"),
        "{}",
        no.message(123, 9)
    );
}

#[test]
fn with_no_turn_yet_the_record_says_who_has_it() {
    let d = with_second_display();
    assert_eq!(d.turn_say(7, 123), Ok(()));
    assert_eq!(
        d.turn_say(8, 123),
        Err(NoSay::Elsewhere {
            holder: 7,
            whose: Whose::Theirs
        })
    );
    assert_eq!(d.turn_say(8, 999), Err(NoSay::Nowhere));
}

#[test]
fn the_holders_wait_hears_arriving_only_while_a_move_to_it_runs() {
    let mut d = visiting_the_second_display();
    assert!(d.turn_say(8, 123).is_err());
    // Display 7 asks for its window back while display 10 still uses it.
    d.turn_join(123, 10, 30, "WeCom", 7, 4_000);
    assert_eq!(d.turn_next(123, 4_000), Next::Stay);
    assert!(!d.turns.moving_to(123, 7));
    // Display 10's 30 s of use pass: the window goes back, and only the
    // move that runs then makes the wait say it is arriving.
    let idle = 3_000 + IDLE;
    assert_eq!(d.turn_next(123, idle), Next::To(7, Why::Idle));
    assert!(!d.turns.moving_to(123, 7));
    let back = transfer(&mut d, 10, 7, wecom(), "WeCom", idle).unwrap();
    assert!(d.turns.moving_to(123, 7));
    assert!(d.turn_moved_if(123, 7, Why::Idle, None, idle + 1_000, back.move_token, None));
    d.finish_transfer(&back);
    assert!(!d.turns.moving_to(123, 7));
    assert!(d.turn_landed(123, 7));
}

#[test]
fn a_review_display_is_named_as_nobodys() {
    let mut d = with_second_display();
    d.end(7, EndReason::Finished);
    let no = d.turn_say(8, 123).unwrap_err();
    assert_eq!(
        no,
        NoSay::Elsewhere {
            holder: 7,
            whose: Whose::Nobodys
        }
    );
    let message = no.message(123, 8);
    assert!(!message.contains("agent session"), "{message}");
    assert!(message.contains("display 7"), "{message}");
}

#[test]
fn the_say_follows_the_window_when_it_moves_between_the_sessions_displays() {
    let mut d = visiting_the_second_display();
    assert!(d.turn_say(8, 123).is_err());
    // The session moves it to display 8 before the turn is applied: the
    // same step that applies the turn now finds display 8 has it.
    d.turns.moved_within(123, 10, 8);
    assert_eq!(d.turn_say(8, 123), Ok(()));
    assert!(d.turns.set_turn(8, 123, 30, "WeCom", Turn::Done));
    assert_eq!(
        d.turn_say(10, 123),
        Err(NoSay::Elsewhere {
            holder: 8,
            whose: Whose::Ours
        })
    );
}

#[test]
fn while_it_moves_nobody_but_the_session_it_is_away_from_has_a_say() {
    let mut d = visiting_the_second_display();
    d.turn_join(123, 10, 30, "WeCom", 9, 4_000);
    let moved = transfer(&mut d, 10, 9, wecom(), "WeCom", 4_000).unwrap();
    // Display 10 still holds the turn and display 9 has the record, but
    // the turn the window lands with replaces any said now.
    assert_eq!(d.turn_say(10, 123), Err(NoSay::Moving { to: Some(9) }));
    assert_eq!(d.turn_say(8, 123), Err(NoSay::Moving { to: Some(9) }));
    let message = d.turn_say(9, 123).unwrap_err().message(123, 9);
    assert!(message.contains("once it has landed"), "{message}");
    // Rule 12: display 7 may still give up its return.
    assert_eq!(d.turn_say(7, 123), Ok(()));
    assert!(d.turn_moved_if(123, 9, Why::Idle, None, 5_000, moved.move_token, None));
    d.finish_transfer(&moved);
    assert_eq!(d.turn_say(9, 123), Ok(()));
}

#[test]
fn a_window_that_left_for_the_users_screen_names_no_display() {
    let mut d = with_second_display();
    d.mark_left_on(7, 123, true);
    assert_eq!(d.turn_say(8, 123), Err(NoSay::Nowhere));
    assert_eq!(d.turn_say(7, 123), Err(NoSay::Nowhere));
    // With a turn too: the display it left has nothing to say it on.
    let mut d = visiting_the_second_display();
    d.mark_left_on(10, 123, true);
    assert_eq!(d.turn_say(8, 123), Err(NoSay::Nowhere));
    let message = NoSay::Nowhere.message(123, 8);
    assert!(!message.contains("display 10"), "{message}");
}
