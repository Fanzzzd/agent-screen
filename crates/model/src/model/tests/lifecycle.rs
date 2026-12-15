use super::*;

#[test]
fn a_same_session_spare_reclaim_takes_a_new_generation() {
    let mut d = displays();
    let old = d.live_generation(7).unwrap();
    assert!(d.is_same_live_display(7, old));
    d.end(7, EndReason::Finished);
    d.remove(7);
    d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(1), ());
    let new = d.live_generation(7).unwrap();
    assert!(new > old);
    assert!(d.in_use_by(7, Some("s")));
    assert!(!d.is_same_live_display(7, old));
    assert!(d.is_same_live_display(7, new));
}

#[test]
fn another_sessions_spare_reclaim_takes_a_new_generation() {
    let mut d = displays();
    let old = d.live_generation(7).unwrap();
    d.end(7, EndReason::Finished);
    d.remove(7);
    let other = Some(Owner {
        session_key: "t".into(),
        ..owner(2).unwrap()
    });
    d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, other, ());
    assert!(!d.is_same_live_display(7, old));
    assert_ne!(d.live_generation(7), Some(old));
}

#[test]
fn an_ended_or_closed_display_has_no_live_generation() {
    for reason in [EndReason::Finished, EndReason::ClosedByUser] {
        let mut d = displays();
        let gen_ = d.live_generation(7).unwrap();
        d.end(7, reason);
        assert_eq!(d.live_generation(7), None);
        assert!(!d.is_same_live_display(7, gen_));
        d.remove(7);
        assert_eq!(d.live_generation(7), None);
    }
}

#[test]
fn withdrawing_help_frees_waiters() {
    let mut d = displays();
    assert!(!d.withdraw_help(7), "nothing to withdraw");
    assert!(d.request_help(7, "登录".into(), Vec::new(), true).is_some());
    let Wait::Later(mut rx) = d.wait_for_control(7) else {
        panic!("should wait")
    };
    assert!(d.withdraw_help(7));
    assert_eq!(
        rx.try_recv().unwrap().map(|w| w.resolution),
        Some(crate::request::Resolution::Withdrawn)
    );
}

#[test]
fn a_display_is_in_use_by_its_session_until_it_ends_and_not_under_a_reused_id() {
    let mut d = displays();
    assert!(d.in_use_by(7, Some("s")));
    assert!(!d.in_use_by(7, Some("t")), "another session's call");
    assert!(!d.in_use_by(7, None));
    assert!(!d.in_use_by(8, Some("s")), "never there");
    assert!(d.end(7, EndReason::Finished));
    assert!(!d.in_use_by(7, Some("s")), "ended, a Review Display");
    assert!(!d.in_use_by(7, None), "ended: no session uses it");
    d.remove(7);
    assert!(!d.in_use_by(7, Some("s")), "closed");
    // It closed empty and stayed connected as a Spare: the next
    // session's display has its id.
    let next = Owner {
        session_key: "t".into(),
        client: "Codex".into(),
        title: "Next".into(),
        connection: 2,
    };
    d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, Some(next), ());
    assert!(!d.in_use_by(7, Some("s")), "the earlier session's call");
    assert!(d.in_use_by(7, Some("t")));
    // A display the user made in Peek has no session.
    d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    assert!(d.in_use_by(9, None));
    assert!(!d.in_use_by(9, Some("s")));
}

#[test]
fn the_user_operates_a_live_or_manual_display() {
    let mut d = displays();
    assert!(d.get(7).unwrap().user_operable());
    d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    assert!(d.get(9).unwrap().user_operable());
}

#[test]
fn the_user_keeps_using_the_windows_of_an_ended_display() {
    for reason in [
        EndReason::Finished,
        EndReason::ClosedByUser,
        EndReason::Disconnected,
    ] {
        let mut d = displays();
        assert!(d.end(7, reason));
        let display = d.get(7).unwrap();
        assert!(
            display.user_operable(),
            "{reason:?}: the windows are the user's"
        );
        assert!(
            d.begin_takeover(7).is_empty(),
            "{reason:?}: no Takeover without a session"
        );
        assert!(!d.get(7).unwrap().takeover);
    }
}

#[test]
fn closed_connection_ends_and_retires() {
    let mut d = displays();
    d.connection_disconnected(1, 0);
    assert_eq!(d.expire_disconnected(0, 0), vec![7]);
    assert!(d.for_session("s").is_none());
    assert!(
        d.begin_takeover(7).is_empty(),
        "an ended display has no session to refuse"
    );
    assert!(matches!(
        d.wait_for_control(7),
        Wait::Now(w) if w.resolution == crate::request::Resolution::Ended
    ));
    d.remove(7);
    let ending = d.endings.get(7).expect("kept after removal");
    assert_eq!(ending.reason, EndReason::Disconnected);
    assert_eq!(ending.session_key.as_deref(), Some("s"));
    assert_eq!(d.ended_reason(7), Some(EndReason::Disconnected));
}

#[test]
fn a_display_the_user_closed_stays_closed_by_them() {
    let mut d = displays();
    assert!(d.end(7, EndReason::ClosedByUser));
    assert!(
        !d.end(7, EndReason::Disconnected),
        "the first reason stands"
    );
    assert!(d.remove(7).is_some());
    assert_eq!(d.ended_reason(7), Some(EndReason::ClosedByUser));
}

#[test]
fn a_session_with_two_displays_reuses_the_latest() {
    let d = two_of_one_session();
    assert_eq!(d.of_session("s"), vec![7, 8]);
    assert_eq!(d.for_session("s").map(|d| d.id), Some(8));
    assert_eq!(d.of_session("t"), vec![9]);
    assert!(d.same_session(7, 8) && !d.same_session(8, 9));
    assert_ne!(d.get(7).unwrap().label(), d.get(8).unwrap().label());
}

#[test]
fn the_ledger_keeps_live_displays_with_the_apps_still_theirs() {
    let mut d = two_of_one_session();
    d.get_mut(7).unwrap().started.extend([5, 6]);
    d.get_mut(9).unwrap().started.insert(70);
    // A display made from Peek has no session.
    d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
    assert_eq!(
        d.live_ledger_entries(),
        vec![
            (7, DisplayKind::Virtual, "s".into(), vec![5, 6]),
            (8, DisplayKind::Virtual, "s".into(), vec![]),
            (9, DisplayKind::Virtual, "t".into(), vec![70]),
        ]
    );
    // The user takes app 5's window back, and closes session t's display.
    d.give_back(7, launched(1)).unwrap();
    assert!(d.end(9, EndReason::ClosedByUser));
    assert_eq!(
        d.live_ledger_entries(),
        vec![
            (7, DisplayKind::Virtual, "s".into(), vec![6]),
            (8, DisplayKind::Virtual, "s".into(), vec![]),
        ]
    );
    // end_display hands display 7's apps to the session's other one.
    assert!(d.end(7, EndReason::Finished));
    assert_eq!(
        d.live_ledger_entries(),
        vec![(8, DisplayKind::Virtual, "s".into(), vec![6])]
    );
}

#[test]
fn ending_one_display_keeps_the_grant_for_the_other() {
    let mut d = two_of_one_session();
    d.access_mut(7).unwrap().grant_all();
    assert!(d.end(7, EndReason::Finished));
    assert_eq!(d.of_session("s"), vec![8]);
    assert_eq!(d.for_session("s").map(|d| d.id), Some(8));
    assert!(d.access(8).unwrap().scope.is_some());
    assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
    assert!(d.end(8, EndReason::Finished));
    assert_eq!(d.sessions.get("s").unwrap().access.scope, None);
    assert!(d.for_session("s").is_none());
}

#[test]
fn a_closed_connection_ends_every_session_display_and_the_grant_once() {
    let mut d = two_of_one_session();
    d.access_mut(7).unwrap().grant_all();
    let revokes = d.access(7).unwrap().revokes;
    d.connection_disconnected(1, 0);
    assert_eq!(d.expire_disconnected(0, 0), vec![7, 8]);
    assert!(d.get(7).unwrap().is_ended() && d.get(8).unwrap().is_ended());
    let access = &d.sessions.get("s").unwrap().access;
    assert_eq!(access.scope, None);
    assert_eq!(access.revokes, revokes + 1, "cleared once");
    assert!(d.of_session("s").is_empty());
    assert!(d.get(9).unwrap().is_live(), "another session's display");
}

#[test]
fn ending_the_launch_display_hands_its_apps_to_the_session() {
    let mut d = two_of_one_session();
    let first = d.get_mut(7).unwrap();
    first.started.insert(5);
    first.user_made.insert(3);
    first.claim(launched(4), Origin::Launched, None);
    d.move_between(7, 8, launched(1), true).unwrap();
    assert!(d.end(7, EndReason::Finished));
    assert_eq!(d.starter_of(5), Some(8));
    // The app's next window is display 8's stray, and no display holds
    // it against the session.
    assert!(!d.owned_elsewhere(8, launched(2)));
    assert!(d.is_session_stray(8, launched(2), false, DisplayRole::User, false));
    assert!(!d.is_session_stray(8, launched(3), false, DisplayRole::User, false));
    assert!(d.owned_elsewhere(9, launched(2)), "another session");
    // The window left on display 7 stays there for review.
    assert!(d.get(7).unwrap().records.contains_key(&4));
    // A session with no live display left keeps its apps where they were.
    assert!(d.end(8, EndReason::Finished));
    assert!(d.get(8).unwrap().started.contains(&5));
    assert_eq!(d.starter_of(5), None);
}

#[test]
fn the_grant_lasts_until_the_session_last_connection_closes() {
    let mut d = two_of_one_session();
    // The session's MCP server restarted: a second connection.
    d.add(
        10,
        "Agent Screen 4".into(),
        DEFAULT_SIZE,
        session_owner("s", 3, "订机票"),
        (),
    );
    d.access_mut(7).unwrap().grant_all();
    d.connection_disconnected(1, 0);
    assert_eq!(d.expire_disconnected(0, 0), Vec::<DisplayId>::new());
    assert!(d.get(7).unwrap().is_live());
    assert!(d.get(8).unwrap().is_live());
    assert!(d.access(10).unwrap().scope.is_some());
    d.connection_disconnected(3, 0);
    assert_eq!(d.expire_disconnected(0, 0), vec![7, 8, 10]);
    assert_eq!(d.sessions.get("s").unwrap().access.scope, None);
}

#[test]
fn displays_of_one_session_get_distinct_titles_as_they_join() {
    let mut d = displays();
    for id in [8, 9] {
        d.add(id, "Agent Screen".into(), DEFAULT_SIZE, owner(1), ());
    }
    let titles: Vec<String> = [7, 8, 9]
        .iter()
        .map(|&id| d.get(id).unwrap().owner.as_ref().unwrap().title.clone())
        .collect();
    assert_eq!(titles, ["订机票", "订机票 2", "订机票 3"]);
    // Another session keeps its own title.
    d.add(
        10,
        "Agent Screen".into(),
        DEFAULT_SIZE,
        session_owner("t", 2, "订机票"),
        (),
    );
    assert_eq!(d.get(10).unwrap().owner.as_ref().unwrap().title, "订机票");
}

#[test]
fn only_end_display_hands_the_apps_on() {
    for reason in [EndReason::ClosedByUser, EndReason::Disconnected] {
        let mut d = two_of_one_session();
        d.get_mut(7).unwrap().started.insert(5);
        assert!(d.end(7, reason));
        assert!(d.get(7).unwrap().started.contains(&5), "{reason:?}");
        assert!(!d.get(8).unwrap().started.contains(&5), "{reason:?}");
        assert_eq!(d.starter_of(5), None);
    }
}

#[test]
fn restart_adoption_records_live_orphan_windows_and_flags_unowned_recalled_windows() {
    let mut d: Displays<()> = Displays::default();
    d.add(
        11,
        "Agent Screen 1".into(),
        DEFAULT_SIZE,
        session_owner("s", 1, "Work"),
        (),
    );
    // Session reconnected after an app restart with pid 500 as an adopted orphan.
    d.get_mut(11).unwrap().started.insert(500);
    let agent_win = WindowTarget {
        pid: 500,
        window_id: 41,
    };
    let recalled_user_win = WindowTarget {
        pid: 600,
        window_id: 42,
    };
    let unowned = d.reconcile_new_display_windows(11, &[agent_win, recalled_user_win]);
    assert_eq!(unowned, vec![recalled_user_win]);
    assert_eq!(d.recorded_display_of(41), Some(11));
    assert_eq!(
        d.get(11).unwrap().records.get(&41).map(|r| r.origin),
        Some(Origin::Launched)
    );
    assert_eq!(d.recorded_display_of(42), None);
}

#[test]
fn user_displays_stay_out_of_virtual_cap_reuse_and_live_apps() {
    let mut d: Displays<()> = Displays::default();
    d.add_user(
        1,
        "Built-in Retina Display".into(),
        (1512.0, 982.0),
        session_owner("s", 1, "Main screen").unwrap(),
        (),
    );
    assert!(d.get(1).unwrap().is_user_display());
    assert!(!d.get(1).unwrap().is_virtual());
    assert!(d.in_use_by(1, Some("s")));
    assert!(d.for_session("s").is_none());
    assert!(d.of_session("s").is_empty());
    assert_eq!(
        d.live_ledger_entries(),
        vec![(1, DisplayKind::User, "s".into(), vec![])]
    );
    assert_eq!(d.user_displays().count(), 1);
    for id in 10..14 {
        assert!(d.sessions.may_add("s").is_ok());
        d.add(
            id,
            format!("Agent Screen {id}"),
            DEFAULT_SIZE,
            session_owner("s", 1, "Work"),
            (),
        );
    }
    assert!(d.sessions.may_add("s").is_err());
    assert_eq!(d.for_session("s").map(|x| x.id), Some(13));
    assert!(d.end(1, EndReason::Finished));
    assert_eq!(d.user_displays().count(), 0);
    assert_eq!(d.of_session("s").len(), 4);
}
