use super::*;

#[test]
fn saved_turns_come_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
    assert_eq!(
        d.turn_saved(),
        vec![
            Saved {
                holder: 8,
                window: 123,
                pid: 30,
                app: "WeCom".into(),
                turn: Turn::Use,
                from: Some("holder".into()),
                purpose: None,
            },
            Saved {
                holder: 8,
                window: 456,
                pid: 31,
                app: "Notes".into(),
                turn: Turn::Done,
                from: None,
                purpose: None,
            },
        ]
    );
}

// Rule 21: a saved turn comes back on the display that adopted its
// app; one whose app went home with another session is dropped.
#[test]
fn rule_21_a_turn_comes_back_where_its_app_was_adopted() {
    let mut d = restarted();
    let turns = [
        saved(123, 30, Turn::Free, None),
        // A visit to an app the "holder" session started: it went back
        // with that app.
        saved(456, 31, Turn::Use, Some("holder")),
    ];
    assert_eq!(d.turn_restore("asker", &turns, 1_000), 1);
    let slot = d.turns.slot(123).unwrap();
    assert_eq!((slot.holder, slot.turn), (17, Turn::Free));
    assert!(d.turns.slot(456).is_none());
    // Another session's saved turns never land on its display.
    let mut d = restarted();
    assert_eq!(d.turn_restore("holder", &turns, 1_000), 0);
}

// Rule 21: nothing moves right after a restart: the holder counts as
// having just used the window, in use and free alike.
#[test]
fn rule_21_nothing_moves_right_after_a_restart() {
    for turn in [Turn::Use, Turn::Free] {
        let mut d = restarted();
        d.turn_restore("asker", &[saved(123, 30, turn, None)], 1_000);
        assert_eq!(d.turn_avail(123, 1_000 + IDLE - 1), Some(Avail::Busy));
        assert_eq!(d.turn_avail(123, 1_000 + IDLE), Some(Avail::Visit));
    }
}

// Rule 21: the session a window goes back to is kept by key until it
// has a live display again, whichever session comes back first.
#[test]
fn rule_21_the_return_waits_for_its_session() {
    let mut d = restarted();
    d.turn_restore("asker", &[saved(123, 30, Turn::Use, Some("holder"))], 0);
    let slot = d.turns.slot(123).unwrap();
    assert!(slot.away.is_none());
    assert_eq!(slot.from_key.as_deref(), Some("holder"));
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
    // It survives another restart.
    assert_eq!(
        d.turn_saved()[0].from.as_deref(),
        Some("holder"),
        "a pending return is saved again"
    );
    d.add(
        18,
        "d18".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "Watch WeCom", 5)),
        (),
    );
    assert!(d.turn_resolve(IDLE));
    let slot = d.turns.slot(123).unwrap();
    assert_eq!(slot.away.as_ref().map(|a| a.from), Some(18));
    assert_eq!(slot.from_key, None);
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Back(18, Why::Idle));
}

// Rule 21: a session that is never back: the window counts as done
// with its holder, and a waiter's visit forfeits the return.
#[test]
fn rule_21_a_session_never_back_leaves_it_with_its_holder() {
    let mut d = restarted();
    d.add(
        19,
        "d19".into(),
        (800.0, 600.0),
        Some(owner("third", "Cursor", "Third", 6)),
        (),
    );
    d.turn_restore("asker", &[saved(123, 30, Turn::Use, Some("holder"))], 0);
    d.turn_join(123, 17, 30, "WeCom", 19, IDLE);
    assert_eq!(d.turn_next(123, IDLE), Next::To(19, Why::Idle));
    assert!(d.turn_moved_if(123, 19, Why::Idle, None, IDLE, None, None));
    let slot = d.turns.slot(123).unwrap();
    assert_eq!(slot.from_key, None);
    assert_eq!(slot.away.as_ref().map(|a| a.from), Some(17));
}

// Rule 22: Take Back ends the turn and the return: nothing pulls the
// user's window back onto an agent display, and the display that had
// it has nothing left to give.
#[test]
fn rule_22_take_back_ends_the_turn() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let moved = d.transfer(7, 8, wecom()).unwrap();
    d.finish_transfer(&moved);
    mv(&mut d, 8, Why::Free, 0);
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Back(7, Why::Idle));
    d.give_back(8, wecom()).unwrap();
    assert!(d.turns.slot(123).is_none());
    assert!(d.turn_entries(7, None, IDLE).is_empty(), "no stale went");
    assert_eq!(d.turn_next(123, IDLE * 2), Next::Stay);
    assert!(d.transfer(8, 7, wecom()).is_err(), "taken back");
    assert!(d.transfer(7, 9, wecom()).is_err(), "given away before");
}

// Rule 22: a window that closed, or left its holder on its own, has
// no turn left.
#[test]
fn rule_22_a_window_its_holder_lets_go_has_no_turn() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.forget_on(8, 123);
    assert!(d.turns.slot(123).is_some(), "only its holder's word counts");
    d.forget_on(7, 123);
    assert!(d.turns.slot(123).is_none());
}

// Rule 22: a turn move only takes a window its `from` display holds,
// and a refused move leaves no slot behind.
#[test]
fn rule_22_a_move_only_takes_a_window_from_its_holder() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert_eq!(d.turn_next(123, IDLE), Next::To(8, Why::Free));
    // Display 7 let the window go while a move waited.
    d.forget_on(7, 123);
    assert!(d.transfer(7, 8, wecom()).is_err());
    assert!(transfer(&mut d, 7, 8, wecom(), "WeCom", IDLE).is_err());
    assert!(d.turns.slot(123).is_none(), "no slot recreated");
    assert!(!d.get(8).unwrap().records.contains_key(&123));
    // Display 9 never had it.
    assert!(transfer(&mut d, 9, 8, wecom(), "WeCom", IDLE).is_err());
    assert!(d.turns.slot(123).is_none());
    // One it holds moves, with its turn.
    d.get_mut(7).unwrap().claim(wecom(), Origin::Launched, None);
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", IDLE).unwrap();
    assert!(d.turns.slot(123).is_some_and(|s| s.holder == 7 && s.moving));
    d.finish_transfer(&moved);
    assert!(d.get(8).unwrap().records.contains_key(&123));
}

// Rule 22: dismissing a taker's display keeps it while a visited
// window goes back; once removed, no slot of it is left, and a new
// display that reuses its id moves nothing and has nothing to give.
#[test]
fn rule_22_no_turn_outlives_its_display() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    let moved = transfer(&mut d, 7, 8, wecom(), "WeCom", 0).unwrap();
    d.finish_transfer(&moved);
    mv(&mut d, 8, Why::Free, 0);
    d.turns.set_turn(8, 456, 31, "Notes", Turn::Done);
    d.end(8, EndReason::ClosedByUser);
    d.turns.display_ended(8);
    assert!(d.turn_waits_on(8), "the visit goes back first");
    assert!(!d.turn_waits_on(7));
    // Dismissal sends Notes home: its turn goes.
    d.turns.forget_held(8, 456);
    assert!(d.turns.slot(456).is_none());
    d.remove(8);
    assert!(d.turns.slot(123).is_none());
    assert!(!d.turns.active());
    d.add(
        8,
        "d8".into(),
        (800.0, 600.0),
        Some(owner("reuser", "Gemini CLI", "New", 4)),
        (),
    );
    assert!(d.turn_due(IDLE * 3).is_empty(), "nothing moves");
    assert!(d.turn_entries(8, None, IDLE).is_empty());
    assert!(d.turn_entries(7, None, IDLE).is_empty());
    assert!(transfer(&mut d, 8, 7, wecom(), "WeCom", IDLE).is_err());
    assert!(d.turns.slot(123).is_none());
}

/// The next run of the app, with the displays kept through an update, all
/// but `gone`.
fn updated(d: &Displays<()>, gone: Option<DisplayId>) -> Displays<()> {
    let text = serde_json::to_string(&d.kept()).unwrap();
    let mut next = Displays::default();
    next.restore(
        serde_json::from_str(&text).unwrap(),
        |id| (Some(id) != gone).then_some(()),
        1_000,
    );
    next
}

// A display that stayed through an update keeps its turns, whoever started
// the window's app.
#[test]
fn a_kept_display_keeps_the_turn_of_an_app_the_user_started() {
    let mut d = sessions();
    d.turns.set_turn(9, 456, 31, "Notes", Turn::Free);
    let next = updated(&d, None);
    let slot = next.turns.slot(456).unwrap();
    assert_eq!((slot.holder, slot.turn), (9, Turn::Free));
}

#[test]
fn after_an_update_a_visit_goes_back_to_the_display_it_came_from_as_it_was() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    let record = d.get(7).unwrap().records[&123].clone();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    let away = d.turns.slots.get_mut(&123).unwrap().away.as_mut().unwrap();
    away.purpose = Some("Watch".into());
    away.short_visit = true;
    away.record = Some(record.clone());
    // The lender's session opened a later display meanwhile.
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "Second", 1)),
        (),
    );

    let mut next = updated(&d, None);
    assert_eq!(
        next.turns.slot(123).unwrap().away,
        Some(Away {
            from: 7,
            since_ms: 1_000,
            turn: Turn::Free,
            purpose: Some("Watch".into()),
            short_visit: true,
            record: Some(record),
        })
    );
    // A long task waits, and the short visit still goes back first.
    next.turn_join(123, 8, 30, "WeCom", 9, 1_000);
    let after = 1_000 + IDLE;
    assert_eq!(next.turn_next(123, after), Next::Back(7, Why::Idle));
    mv(&mut next, 7, Why::Idle, after);
    let slot = next.turns.slot(123).unwrap();
    assert_eq!((slot.holder, slot.turn), (7, Turn::Free));
    assert_eq!(slot.purpose.as_deref(), Some("Watch"));
}

#[test]
fn a_visit_stays_when_the_display_it_came_from_is_gone() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Idle, IDLE);
    let slot = updated(&d, Some(7)).turns.slot(123).cloned().unwrap();
    assert_eq!((slot.holder, slot.away), (8, None));
    assert!(updated(&d, Some(8)).turns.slot(123).is_none());
}
