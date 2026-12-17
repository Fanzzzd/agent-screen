use super::*;

#[test]
fn an_overlapping_borrow_returning_leaves_the_keyboard_borrowed() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    display.borrow_keyboard();
    // A second call, refused by the session's input lock, returns
    // while the first still types.
    display.borrow_keyboard();
    display.return_keyboard();
    assert!(display.keyboard_borrowed());
    display.return_keyboard();
    assert!(!display.keyboard_borrowed());
    display.return_keyboard();
    assert!(!display.keyboard_borrowed());
}

#[test]
fn label_and_session_lookup() {
    let d = displays();
    assert_eq!(d.get(7).unwrap().label(), "Codex · 订机票");
    assert_eq!(d.for_session("s").map(|d| d.id), Some(7));
}

#[test]
fn a_repeated_request_keeps_waiting_for_the_answer() {
    let mut d = displays();
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
    let Wait::Later(mut first) = d.wait_for_control(7) else {
        panic!("should wait")
    };
    assert_eq!(
        d.request_control(7, "继续".into()),
        ControlAsk::AlreadyAsked
    );
    let Wait::Later(mut second) = d.wait_for_control(7) else {
        panic!("still waits")
    };
    assert_eq!(first.try_recv(), Ok(None), "no answer yet");
    assert!(
        !d.end_takeover(7).is_empty(),
        "the Viewer's button, or chat"
    );
    assert_eq!(
        first.try_recv().unwrap(),
        Some(crate::request::Woken::of(
            Some(crate::request::Kind::Control),
            crate::request::Resolution::HandedBack
        ))
    );
    assert_eq!(
        second.try_recv().unwrap(),
        Some(crate::request::Woken::of(
            Some(crate::request::Kind::Control),
            crate::request::Resolution::HandedBack
        ))
    );
}

#[test]
fn a_control_request_ends_with_the_takeover_or_its_withdrawal() {
    let mut d = displays();
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
    assert!(d.withdraw_control_request(7));
    assert!(
        d.get(7).unwrap().takeover,
        "withdrawing doesn't end the Takeover"
    );
    assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
    assert!(!d.end_takeover(7).is_empty());
    assert!(
        !d.get(7)
            .unwrap()
            .requests
            .is_open(crate::request::Kind::Control)
    );
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(d.request_control(7, "继续".into()), ControlAsk::Asked);
    d.end(7, EndReason::Finished);
    assert!(
        !d.get(7)
            .unwrap()
            .requests
            .is_open(crate::request::Kind::Control)
    );
}

#[test]
fn a_grant_hands_over_only_the_apps_it_names() {
    let mut d = displays();
    assert_eq!(
        over(&mut d, 7, users(1), &safari()),
        Err(Refusal::NotGranted)
    );
    grant_safari(&mut d);
    assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
    assert_eq!(d.get(7).unwrap().records[&1].origin, Origin::HandedOver);
    let notes = Authority::Grant {
        bundle_id: Some("com.apple.Notes".into()),
    };
    assert_eq!(over(&mut d, 7, users(2), &notes), Err(Refusal::NotGranted));
    assert_eq!(
        over(&mut d, 7, users(2), &Authority::Once),
        Ok(()),
        "the user's word for one window needs no grant"
    );
}

#[test]
fn a_takeover_pauses_window_access_until_handed_back() {
    let mut d = displays();
    grant_safari(&mut d);
    assert!(!d.begin_takeover(7).is_empty());
    assert!(d.get(7).unwrap().access_paused());
    for authority in [safari(), Authority::Once] {
        assert_eq!(
            over(&mut d, 7, users(1), &authority),
            Err(Refusal::Takeover)
        );
    }
    assert!(d.get(7).unwrap().records.is_empty());
    assert!(!d.end_takeover(7).is_empty());
    assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
}

#[test]
fn a_revoke_between_asking_and_claiming_wins() {
    let mut d = displays();
    grant_safari(&mut d);
    assert_eq!(d.may_hand_over(7, users(1), &safari()), Ok(()));
    d.access_mut(7).unwrap().revoke(None).unwrap();
    assert_eq!(
        over(&mut d, 7, users(1), &safari()),
        Err(Refusal::NotGranted)
    );
    assert!(d.get(7).unwrap().records.is_empty());
}

#[test]
fn window_access_ends_with_the_display() {
    for reason in [
        EndReason::Finished,
        EndReason::Disconnected,
        EndReason::ClosedByUser,
    ] {
        let mut d = displays();
        grant_safari(&mut d);
        d.access_mut(7).unwrap().excluded.insert(3);
        assert!(d.end(7, reason));
        assert_eq!(d.access(7), None, "a Review Display has none");
        let access = &d.sessions.get("s").unwrap().access;
        assert_eq!(access.scope, None, "{reason:?}");
        assert!(access.excluded.is_empty() && access.last.is_none());
        assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Ended));
        assert_eq!(
            over(&mut d, 7, users(1), &Authority::Once),
            Err(Refusal::Ended)
        );
    }
    // A display that comes back as a spare starts with none.
    let mut d = displays();
    grant_safari(&mut d);
    d.connection_disconnected(1, 0);
    d.expire_disconnected(0, 0);
    d.remove(7);
    d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(2), ());
    let access = d.access(7).unwrap();
    assert_eq!(access.scope, None);
    assert!(access.excluded.is_empty() && access.last.is_none());
}

#[test]
fn a_window_taken_back_leaves_the_grant_until_the_user_says_so() {
    let mut d = displays();
    d.access_mut(7).unwrap().grant_all();
    assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
    d.give_back(7, users(1)).unwrap();
    assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
    // Granting all apps again, or the app, doesn't undo it.
    d.access_mut(7).unwrap().revoke(None).unwrap();
    d.access_mut(7).unwrap().grant_all();
    grant_safari(&mut d);
    assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
    // Another window of the app is still covered.
    assert_eq!(over(&mut d, 7, users(2), &safari()), Ok(()));
    // The user's word for that window brings it back.
    assert_eq!(over(&mut d, 7, users(1), &Authority::Once), Ok(()));
    assert!(!d.access(7).unwrap().excluded.contains(&1));
    d.give_back(7, users(1)).unwrap();
    // So does their own Hand Over.
    assert_eq!(over(&mut d, 7, users(1), &Authority::User), Ok(()));
    assert_eq!(over(&mut d, 7, users(1), &safari()), Ok(()));
}

#[test]
fn a_recovery_needs_no_grant_but_never_takes_a_window_taken_back() {
    let mut d = displays();
    // No grant at all: a window off the user's screen comes over (#413).
    assert_eq!(over(&mut d, 7, users(1), &Authority::Recover), Ok(()));
    d.give_back(7, users(1)).unwrap();
    // Taken back, it stays with the user, and recovering it doesn't
    // clear the mark.
    assert_eq!(
        over(&mut d, 7, users(1), &Authority::Recover),
        Err(Refusal::Excluded)
    );
    assert!(d.access(7).unwrap().excluded.contains(&1));
    assert_eq!(over(&mut d, 7, users(2), &Authority::Recover), Ok(()));
    assert_eq!(Authority::Recover.name(false), "recover");
}

#[test]
fn window_access_never_reaches_another_displays_windows() {
    let mut d = displays();
    d.add(
        8,
        "Agent Screen 2".into(),
        DEFAULT_SIZE,
        Some(Owner {
            session_key: "other".into(),
            client: "Claude Code".into(),
            title: "别的".into(),
            connection: 2,
        }),
        (),
    );
    d.access_mut(7).unwrap().grant_all();
    let other = d.get_mut(8).unwrap();
    other.claim(users(1), Origin::HandedOver, None);
    other.started.insert(70);
    let launched = WindowTarget {
        pid: 70,
        window_id: 5,
    };
    for target in [users(1), launched] {
        for authority in [safari(), Authority::Once] {
            assert_eq!(over(&mut d, 7, target, &authority), Err(Refusal::Elsewhere));
        }
    }
    // Still held once that display waits for review.
    d.end(8, EndReason::Finished);
    assert_eq!(
        over(&mut d, 7, users(1), &safari()),
        Err(Refusal::Elsewhere)
    );
    // A window the user made in that app is theirs to give.
    d.get_mut(8).unwrap().user_made.insert(6);
    let made = WindowTarget {
        pid: 70,
        window_id: 6,
    };
    assert_eq!(over(&mut d, 7, made, &safari()), Ok(()));
}

#[test]
fn a_modes_take_is_refused_in_a_takeover_and_elsewhere_and_is_a_handover() {
    use crate::autonomy::Mode;
    for mode in [Mode::Auto, Mode::Yolo] {
        let authority = Authority::Mode(mode);
        let mut d = displays();
        // No Window Access needed.
        assert_eq!(d.may_hand_over(7, users(1), &authority), Ok(()));
        assert!(!d.begin_takeover(7).is_empty());
        assert_eq!(
            over(&mut d, 7, users(1), &authority),
            Err(Refusal::Takeover)
        );
        assert!(!d.end_takeover(7).is_empty());
        d.add(
            8,
            "Agent Screen 2".into(),
            DEFAULT_SIZE,
            Some(Owner {
                session_key: "other".into(),
                client: "Claude Code".into(),
                title: "别的".into(),
                connection: 2,
            }),
            (),
        );
        d.get_mut(8)
            .unwrap()
            .claim(users(2), Origin::HandedOver, None);
        assert_eq!(
            over(&mut d, 7, users(2), &authority),
            Err(Refusal::Elsewhere)
        );
        let home = Home {
            display: None,
            frame: Rect::new(10.0, 20.0, 300.0, 200.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        let ticket = d
            .hand_over(7, users(1), &authority, Some(home.clone()))
            .unwrap();
        assert_eq!(d.confirm_hand_over(7, users(1), &ticket), Ok(()));
        assert!(d.commit_hand_over(7, &ticket, None));
        assert_eq!(d.get(7).unwrap().handovers(), vec![users(1)]);
        assert_eq!(d.return_handover(7, 1).unwrap().home(), Some(home));
        assert_eq!(authority.name(false), "mode");
    }
}

#[test]
fn the_session_authorization_covers_both_displays() {
    let mut d = two_of_one_session();
    grant_safari(&mut d);
    assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
    assert_eq!(
        over(&mut d, 9, users(2), &safari()),
        Err(Refusal::NotGranted),
        "another session's grant is its own"
    );
    // A revoke from either display revokes it for the session.
    d.access_mut(8).unwrap().revoke(None).unwrap();
    assert_eq!(
        over(&mut d, 7, users(3), &safari()),
        Err(Refusal::NotGranted)
    );
    // A window taken back on one display stays out of the grant on the
    // other.
    d.access_mut(7).unwrap().grant_all();
    d.give_back(8, users(1)).unwrap();
    assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Excluded));
}

#[test]
fn a_takeover_pauses_the_grant_on_its_own_display_only() {
    let mut d = two_of_one_session();
    grant_safari(&mut d);
    d.begin_takeover(7);
    assert_eq!(over(&mut d, 7, users(1), &safari()), Err(Refusal::Takeover));
    assert_eq!(over(&mut d, 8, users(1), &safari()), Ok(()));
}

#[test]
fn a_takeover_holds_only_a_window_on_its_display() {
    let mut d = two_of_one_session();
    d.get_mut(7).unwrap().started.insert(5);
    d.begin_takeover(7);
    assert!(d.move_between(7, 8, launched(1), true).is_err());
    // A stray display 7 recorded sits on the user's screen.
    assert!(d.move_between(7, 8, launched(1), false).is_ok());
}
