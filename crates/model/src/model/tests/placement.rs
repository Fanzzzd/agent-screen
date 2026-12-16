use super::*;

#[test]
fn adopted_windows_follow_the_origin_of_their_app_on_that_display() {
    let at = |pid, window_id| WindowTarget { pid, window_id };
    let mut d = displays();
    d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    d.add(8, "Agent Screen 3".into(), DEFAULT_SIZE, None, ());
    d.claim_on(9, at(1, 10), Origin::HandedOver, None);
    d.claim_on(9, at(2, 20), Origin::Launched, None);
    d.claim_on(9, at(3, 30), Origin::HandedOver, None);
    d.claim_on(9, at(3, 31), Origin::Launched, None);
    d.claim_on(8, at(5, 50), Origin::HandedOver, None);
    // Transferred `started` PID from an ended sibling display keeps Launched
    // even when only a HandedOver record is on this display.
    d.claim_on(9, at(6, 60), Origin::HandedOver, None);
    d.get_mut(9).unwrap().started.insert(6);
    assert_eq!(d.adopted_origin(9, 1), Origin::HandedOver);
    assert_eq!(d.adopted_origin(9, 2), Origin::Launched);
    assert_eq!(d.adopted_origin(9, 3), Origin::Launched);
    assert_eq!(d.adopted_origin(9, 4), Origin::Launched);
    assert_eq!(d.adopted_origin(9, 5), Origin::Launched);
    assert_eq!(d.adopted_origin(8, 5), Origin::HandedOver);
    assert_eq!(d.adopted_origin(9, 6), Origin::Launched);
    assert_eq!(d.adopted_origin(999, 1), Origin::Launched);
    d.remove(9);
    d.remove(8);
}

#[test]
fn an_app_whose_windows_are_all_on_agent_displays_points_there() {
    assert_eq!(only_on_agent_displays(&[Some(7)]), vec![7]);
    assert_eq!(
        only_on_agent_displays(&[Some(9), Some(7), Some(9)]),
        vec![7, 9],
        "every display, once each"
    );
}

#[test]
fn an_app_with_a_window_on_the_users_screen_needs_no_pointer() {
    assert!(only_on_agent_displays(&[Some(7), None]).is_empty());
    assert!(only_on_agent_displays(&[None]).is_empty());
    assert!(
        only_on_agent_displays(&[]).is_empty(),
        "no window: nothing to point at"
    );
}

#[test]
fn a_simulated_user_display_uses_the_users_placement_rules() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    let window = WindowTarget {
        pid: 5,
        window_id: 1,
    };
    let user = DisplayRole::from_hardware(0x610, 1, false);
    let agent = DisplayRole::from_hardware(0x5353, 1, false);
    let stage = DisplayRole::from_hardware(0x5353, 1, true);
    for source in [user, stage] {
        assert!(source.accepts_window_request());
        assert!(
            !display.is_stray_from(window, false, source, true),
            "not our app"
        );
    }
    display.started.insert(window.pid);
    for source in [user, stage] {
        assert!(display.is_stray_from(window, false, source, true));
        assert!(
            !display.is_stray_from(window, true, source, true),
            "recorded elsewhere"
        );
    }
    assert!(
        display.is_stray_from(window, false, agent, false),
        "AeroSpace still files the window in the user's workspace, so geometry alone is not a placement"
    );
    assert!(!agent.accepts_window_request());
    assert!(!display.is_stray_from(window, false, agent, true));
    display.give_back(window);
    for source in [user, stage] {
        assert!(
            !display.is_stray_from(window, false, source, true),
            "taken back"
        );
    }
    let closet = DisplayRole::from_hardware(0x4145, 1, true);
    assert!(!closet.accepts_window_request());
    assert!(!display.is_stray_from(window, false, closet, true));
}

#[test]
fn a_window_taken_back_is_never_a_stray() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    let ours = WindowTarget {
        pid: 5,
        window_id: 1,
    };
    let users = WindowTarget {
        pid: 6,
        window_id: 2,
    };
    display.started.insert(5);
    assert!(display.is_stray(ours, false));
    assert!(
        !display.is_stray(ours, true),
        "on another display's records"
    );
    assert!(
        !display.is_stray(users, false),
        "an app the agent didn't start"
    );
    display.claim(ours, Origin::Launched, None);
    display.give_back(ours);
    assert!(!display.is_stray(ours, false));
    assert!(display.released.contains(&5));
    // The app is the user's now: its next window isn't a stray either.
    let next = WindowTarget {
        pid: 5,
        window_id: 3,
    };
    assert!(!display.is_stray(next, false));
    // Handed over again, it's the agent's.
    display.claim(ours, Origin::HandedOver, None);
    assert!(!display.returned.contains(&1));
}

#[test]
fn a_recorded_window_that_left_the_display_is_a_stray() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    // Handed over: an app the agent didn't start.
    let given = WindowTarget {
        pid: 6,
        window_id: 2,
    };
    display.claim(given, Origin::HandedOver, None);
    assert!(display.is_stray(given, false));
    assert!(!display.is_stray(given, true));
    display.give_back(given);
    assert!(!display.is_stray(given, false), "taken back");
}

#[test]
fn a_window_the_user_made_is_never_a_stray() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    let made = WindowTarget {
        pid: 5,
        window_id: 4,
    };
    display.user_made.insert(4);
    assert!(!display.is_stray(made, false));
}

#[test]
fn fates() {
    assert_eq!(
        default_fate(Some(Origin::Launched), None, false),
        Fate::Close
    );
    assert_eq!(
        default_fate(Some(Origin::Placed), None, false),
        Fate::GiveBack
    );
    assert_eq!(default_fate(None, None, true), Fate::Close);
    assert_eq!(default_fate(None, None, false), Fate::GiveBack);
    assert_eq!(
        default_fate(Some(Origin::Found), Some(Disposition::Keep), false),
        Fate::GiveBack
    );
}

/// A display the user made with Peek's +: no owner. A window on it is
/// the user's, as on their screen (ADR 0017, amended 2026-12-11). In
/// the incident `WeChat` sat on one, and every `place_window` answered
/// "isn't yours. Ask the user", in YOLO too.
#[test]
fn a_display_no_session_holds_gives_its_windows_like_the_users_screen() {
    use crate::placement::Holder;
    let mut d = displays();
    d.add(20, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    d.add(21, "Agent Screen 3".into(), DEFAULT_SIZE, None, ());
    d.transit.display = Some(21);
    assert_eq!(d.get(20).unwrap().holder(Some("s")), Holder::Unheld);
    assert!(d.get(20).unwrap().is_unheld());
    assert_eq!(
        d.unheld_ids(),
        vec![20],
        "the Transit Display has its own rules"
    );
    // A record it has keeps the window from no agent.
    let wechat = users(3);
    d.get_mut(20)
        .unwrap()
        .claim(wechat, Origin::HandedOver, None);
    assert!(!d.owned_elsewhere(7, wechat));
    assert_eq!(d.held_by(7, wechat, Some(20)), None);
    // YOLO takes it as the mode's Handover, and the display it left
    // forgets it, so dismissing that display doesn't pull it back.
    assert_eq!(
        over(
            &mut d,
            7,
            wechat,
            &Authority::Mode(crate::autonomy::Mode::Yolo)
        ),
        Ok(())
    );
    assert!(!d.get(20).unwrap().records.contains_key(&3));
    assert_eq!(d.get(7).unwrap().records[&3].origin, Origin::HandedOver);
    // An agent's display is never unheld, live or ended.
    assert!(!d.get(7).unwrap().is_unheld());
    d.end(7, EndReason::Finished);
    assert_eq!(d.get(7).unwrap().holder(Some("s")), Holder::Review);
    assert!(!d.unheld_ids().contains(&7));
}

#[test]
fn an_unheld_display_reusing_a_spare_gets_a_new_lifetime() {
    let mut d = displays();
    let snapshot = std::sync::Arc::new(std::sync::RwLock::new(UnheldMap::new()));
    d.bind_unheld(snapshot.clone());
    let lifetime = || snapshot.read().unwrap().get(&20).copied();
    d.add(20, "Peek".into(), DEFAULT_SIZE, None, ());
    let first = lifetime().unwrap();
    d.remove(20);
    assert_eq!(lifetime(), None);
    d.add(20, "Peek".into(), DEFAULT_SIZE, None, ());
    assert_ne!(lifetime().unwrap(), first);
}

#[test]
fn the_session_own_other_display_is_mine() {
    use crate::placement::Holder;
    let mut d = two_of_one_session();
    assert_eq!(d.get(8).unwrap().holder(Some("s")), Holder::Mine);
    assert_eq!(d.get(9).unwrap().holder(Some("s")), Holder::OtherSession);
    assert_eq!(d.get(8).unwrap().holder(Some("t")), Holder::OtherSession);
    assert_eq!(d.get(8).unwrap().holder(None), Holder::OtherSession);
    d.end(8, EndReason::Finished);
    assert_eq!(d.get(8).unwrap().holder(Some("s")), Holder::Review);
}

#[test]
fn a_window_on_the_session_other_display_is_not_held_elsewhere() {
    let mut d = two_of_one_session();
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    display.claim(launched(1), Origin::Launched, None);
    assert!(!d.owned_elsewhere(8, launched(1)), "the same session");
    assert!(d.owned_elsewhere(9, launched(1)), "another session");
    // A window of an app display 7 started, off every display, is a
    // stray of display 8 too, and never of the other session's 9.
    let window = launched(2);
    assert!(d.is_session_stray(8, window, false, DisplayRole::User, false));
    assert!(!d.is_session_stray(9, window, false, DisplayRole::User, false));
}

#[test]
fn a_window_taken_back_on_one_display_is_no_stray_of_the_session() {
    let mut d = two_of_one_session();
    // Display 7 still records a window display 8 placed, as after a
    // move that failed and put the record back (#413).
    d.get_mut(7)
        .unwrap()
        .claim(launched(1), Origin::Launched, None);
    d.get_mut(8)
        .unwrap()
        .claim(launched(1), Origin::Launched, None);
    let record = d.get(8).unwrap().records.get(&1).cloned();
    assert!(d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
    d.give_back(8, launched(1)).unwrap();
    assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
    assert!(
        !d.is_session_stray(7, launched(1), false, DisplayRole::User, false),
        "nor of the session's other display"
    );
    // A failed move putting its record back doesn't make it the
    // agent's again on either display.
    d.restore_record_on_if(8, 1, None, record.clone());
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    d.restore_record_on_if(7, 1, None, record);
    assert!(!d.get(7).unwrap().records.contains_key(&1));

    // Explicit user Hand Over clears the session's stale take-back mark.
    let ticket = d.hand_over(7, launched(1), &Authority::User, None).unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(!d.get(8).unwrap().returned.contains(&1));
    assert!(d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
}

#[test]
fn undo_move_does_not_restore_either_display_after_take_back() {
    let mut d = two_of_one_session();
    d.get_mut(7)
        .unwrap()
        .claim(launched(1), Origin::Launched, None);
    let moved = d.move_between(7, 8, launched(1), false).unwrap();
    // User takes the window back on the destination display before rollback.
    d.give_back(8, launched(1)).unwrap();
    d.undo_move(moved);
    assert!(!d.get(7).unwrap().records.contains_key(&1));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    assert!(!d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
    assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
}

#[test]
fn review_display_take_back_and_third_sibling_return_cover_whole_session() {
    let mut d = two_of_one_session();
    d.add(
        10,
        "Agent Screen 4".into(),
        DEFAULT_SIZE,
        session_owner("s", 1, "Review"),
        (),
    );
    // Take Back recorded on a Review Display blocks live siblings from
    // treating the window as a stray, restoring records, or moving it.
    d.get_mut(10)
        .unwrap()
        .claim(launched(1), Origin::Launched, None);
    d.end(10, EndReason::Finished);
    d.get_mut(7)
        .unwrap()
        .claim(launched(1), Origin::Launched, None);
    let rec = d.get(7).unwrap().records.get(&1).cloned();
    let moved = d.move_between(7, 8, launched(1), false).unwrap();
    d.give_back(10, launched(1)).unwrap();

    assert!(!d.is_session_stray(7, launched(1), false, DisplayRole::User, false));
    assert!(!d.is_session_stray(8, launched(1), false, DisplayRole::User, false));
    d.undo_move(moved);
    assert!(!d.get(7).unwrap().records.contains_key(&1));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    d.restore_record_on_if(7, 1, None, rec);
    assert!(!d.get(7).unwrap().records.contains_key(&1));

    // A third live display's Take Back blocks move_between on the other two.
    d.add(
        11,
        "Agent Screen 5".into(),
        DEFAULT_SIZE,
        session_owner("s", 1, "Third"),
        (),
    );
    d.get_mut(7)
        .unwrap()
        .claim(launched(2), Origin::Launched, None);
    d.give_back(11, launched(2)).unwrap();
    assert!(d.move_between(7, 8, launched(2), true).is_err());
    assert_eq!(d.first_movable(8, &[(7, launched(2))]), None);

    // Stale rollback does not clobber a newer Hand Over.
    let serial = d.claim_on(7, launched(3), Origin::Placed, None);
    let ticket = d.hand_over(7, launched(3), &Authority::User, None).unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    d.restore_record_on_if(7, 3, serial, None);
    assert_eq!(
        d.get(7).unwrap().records.get(&3).map(|r| r.origin),
        Some(Origin::HandedOver)
    );

    // Stale `undo_move` does not clobber a newer replacement record on `to`
    // even when a sibling display has a `returned` mark for that window.
    d.get_mut(7)
        .unwrap()
        .claim(launched(4), Origin::Launched, None);
    let stale_move = d.move_between(7, 8, launched(4), false).unwrap();
    d.claim_on(8, launched(4), Origin::HandedOver, None);
    d.get_mut(10).unwrap().returned.insert(4);
    d.undo_move(stale_move);
    assert_eq!(
        d.get(8).unwrap().records.get(&4).map(|r| r.origin),
        Some(Origin::HandedOver)
    );
    assert!(!d.get(7).unwrap().records.contains_key(&4));
}

#[test]
fn a_window_moves_between_the_session_displays_with_its_record() {
    let mut d = two_of_one_session();
    let home = Home {
        display: None,
        frame: Rect::new(1.0, 2.0, 300.0, 200.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    assert!(
        d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
            .is_ok()
    );
    let ticket = d.hand_over(7, users(4), &Authority::User, None).unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    let display = d.get_mut(7).unwrap();
    display.handing_over.clear();
    display.started.insert(5);
    // A Handover stays a Handover, with its home.
    let moved = d.move_between(7, 8, users(1), true).unwrap();
    assert!(!d.get(7).unwrap().records.contains_key(&1));
    let record = &d.get(8).unwrap().records[&1];
    assert_eq!(
        (record.origin, record.home.clone()),
        (Origin::HandedOver, Some(home.clone()))
    );
    assert_eq!(d.handovers_at_end(8), Vec::new(), "not ended yet");
    // The move failed: both records are as they were.
    d.undo_move(moved);
    assert_eq!(d.get(7).unwrap().records[&1].home, Some(home));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    // A window display 7 never recorded, of an app it started.
    d.move_between(7, 8, launched(2), true).unwrap();
    assert_eq!(d.get(8).unwrap().records[&2].origin, Origin::Launched);
    // Never onto another session's display, and never from a display
    // the user is operating.
    assert!(d.move_between(8, 9, launched(2), true).is_err());
    d.begin_takeover(8);
    let refused = d.move_between(8, 7, launched(2), true).unwrap_err();
    assert!(refused.contains("operating display 8"), "{refused}");
}

/// The mark a regather leaves on a window that left on its own lasts
/// while the window is away: a placement that fails puts the record
/// back with it, and one that claims the window again drops it.
#[test]
fn a_window_that_left_on_its_own_stays_marked_until_placed_again() {
    let mut d = two_of_one_session();
    d.get_mut(7).unwrap().started.insert(5);
    d.claim_on(7, launched(1), Origin::Launched, None);
    d.claim_on(7, users(2), Origin::HandedOver, None);
    let left = |d: &Displays<()>, id, window| d.get(id).unwrap().records[&window].left;
    assert!(!left(&d, 7, 1) && !left(&d, 7, 2));
    d.mark_left_on(7, 1, true);
    d.mark_left_on(7, 2, true);
    d.mark_left_on(7, 3, true);
    assert!(left(&d, 7, 1) && left(&d, 7, 2));
    assert!(!d.get(7).unwrap().records.contains_key(&3), "no record");
    // Still a stray the agent can place.
    assert!(d.get(7).unwrap().is_stray(launched(1), false));

    // place_window claims it, the app refuses, the record comes back.
    let before = d.get(7).unwrap().records.get(&1).cloned();
    d.claim_on(7, launched(1), Origin::Placed, None);
    assert!(!left(&d, 7, 1), "placed again");
    d.restore_record_on_if(7, 1, None, before);
    assert!(left(&d, 7, 1), "it didn't stay: away as before");

    // A Handover placed again keeps its record and loses the mark.
    d.claim_on(7, users(2), Origin::Placed, None);
    let record = &d.get(7).unwrap().records[&2];
    assert!(record.origin == Origin::HandedOver && !record.left);

    // Moved to the session's other display: placed there.
    d.move_between(7, 8, launched(1), true).unwrap();
    assert!(!left(&d, 8, 1));
    // Home again, as a regather saw.
    d.mark_left_on(8, 1, true);
    d.mark_left_on(8, 1, false);
    assert!(!left(&d, 8, 1));
}

/// `place_window` reads the record, claims the window and holds it for
/// over a second. A regather that marks the record meanwhile saw the
/// window leave on its own: a placement that then fails puts the old
/// record back and keeps that mark.
#[test]
fn a_mark_made_while_a_placement_ran_outlasts_its_failure() {
    let mut d = two_of_one_session();
    d.get_mut(7).unwrap().started.insert(5);
    d.claim_on(7, launched(1), Origin::Launched, None);
    let before = d.get(7).unwrap().records.get(&1).cloned();
    assert!(before.as_ref().is_some_and(|r| !r.left));
    d.claim_on(7, launched(1), Origin::Placed, None);
    d.mark_left_on(7, 1, true);
    d.restore_record_on_if(7, 1, None, before);
    let record = &d.get(7).unwrap().records[&1];
    assert!(record.left, "the regather's mark stays");
    assert!(record.origin == Origin::Launched, "the record from before");

    // A window with no record before has none after, mark or not.
    d.claim_on(7, launched(3), Origin::Placed, None);
    d.mark_left_on(7, 3, true);
    d.restore_record_on_if(7, 3, None, None);
    assert!(!d.get(7).unwrap().records.contains_key(&3));
}

#[test]
fn taking_a_window_back_releases_its_app_on_every_session_display() {
    let mut d = two_of_one_session();
    d.get_mut(7).unwrap().started.insert(5);
    d.move_between(7, 8, launched(1), true).unwrap();
    d.give_back(8, launched(1)).unwrap();
    let first = d.get(7).unwrap();
    assert!(!first.started.contains(&5) && first.released.contains(&5));
    assert!(!d.is_session_stray(7, launched(2), false, DisplayRole::User, false));
}

#[test]
fn a_window_the_user_took_back_or_made_does_not_move_between_displays() {
    let mut d = two_of_one_session();
    let first = d.get_mut(7).unwrap();
    first.started.insert(5);
    first.claim(launched(1), Origin::Launched, None);
    first.user_made.insert(2);
    // Take Back gives the window back before it moves home.
    d.give_back(7, launched(1)).unwrap();
    for window in [1, 2] {
        let refused = d.move_between(7, 8, launched(window), true).unwrap_err();
        assert!(refused.contains("the user's"), "{refused}");
    }
    assert!(!d.get(8).unwrap().records.contains_key(&1));
}

#[test]
fn place_window_by_app_skips_the_user_windows_on_other_displays() {
    let mut d = two_of_one_session();
    d.add(
        10,
        "Agent Screen 4".into(),
        DEFAULT_SIZE,
        session_owner("s", 1, "第三"),
        (),
    );
    let first = d.get_mut(7).unwrap();
    first.started.insert(5);
    first.user_made.insert(1);
    first.returned.insert(2);
    let found = [(7, launched(1)), (7, launched(2)), (10, launched(3))];
    assert_eq!(d.first_movable(8, &found), Some((10, launched(3))));
    d.begin_takeover(10);
    assert_eq!(d.first_movable(8, &found), None, "every one refused");
    // Another session's display is never a source.
    assert_eq!(d.first_movable(8, &[(9, launched(4))]), None);
}

#[test]
fn undo_move_does_not_resurrect_source_after_onward_transfer() {
    let mut d: Displays<()> = Displays::default();
    d.add(
        1,
        "Agent Screen 1".into(),
        DEFAULT_SIZE,
        session_owner("s1", 1, "A"),
        (),
    );
    d.add(
        2,
        "Agent Screen 2".into(),
        DEFAULT_SIZE,
        session_owner("s1", 1, "B"),
        (),
    );
    d.add(
        3,
        "Agent Screen 3".into(),
        DEFAULT_SIZE,
        session_owner("s2", 2, "C"),
        (),
    );
    let w = WindowTarget {
        pid: 99,
        window_id: 700,
    };
    d.claim_on(1, w, Origin::Launched, None);
    let moved = d.move_between(1, 2, w, true).expect("A -> B move");
    // Onward transfer from B (session s1) to C (session s2) removes B's
    // record and bumps its serial; a late rollback of A -> B must leave C
    // owning the window and never resurrect A's record (#413).
    let _transferred = d.transfer(2, 3, w).expect("B -> C transfer");
    d.undo_move(moved);
    assert_eq!(d.recorded_display_of(700), Some(3));
    assert!(!d.get(1).unwrap().records.contains_key(&700));
    assert!(!d.get(2).unwrap().records.contains_key(&700));
    assert!(d.get(3).unwrap().records.contains_key(&700));
}

#[test]
fn restore_record_keeps_disposition_and_left() {
    let mut d: Displays<()> = Displays::default();
    for id in [1, 2] {
        d.add(
            id,
            format!("Agent Screen {id}"),
            DEFAULT_SIZE,
            session_owner("s1", 1, "A"),
            (),
        );
    }
    let w = WindowTarget {
        pid: 99,
        window_id: 701,
    };
    d.claim_on(1, w, Origin::HandedOver, None);
    d.get_mut(1).unwrap().set_disposition(w, Disposition::Keep);
    d.mark_left_on(1, 701, true);
    let stale = d.get(1).unwrap().records.get(&701).cloned().unwrap();
    // A reopen takes the stale record over, then fails to place it.
    d.forget_on(1, 701);
    let serial = d.claim_on(2, w, Origin::Launched, None);
    d.forget_on_if(2, 701, serial);
    assert!(d.restore_record(1, stale.clone()));
    let back = d.get(1).unwrap().records.get(&701).cloned().unwrap();
    assert_eq!(back, stale);
    assert_eq!(back.disposition, Some(Disposition::Keep));
    assert!(back.left);
    // A display that records the window again keeps its record.
    assert!(!d.restore_record(1, stale));
}
