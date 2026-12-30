use super::*;

fn user_screen() -> crate::stranding::Screen {
    crate::stranding::Screen {
        id: 1,
        serial: 123,
        role: DisplayRole::User,
        bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
    }
}

fn user_display(frame: Rect) -> crate::stranding::HomeDisplay {
    crate::stranding::home_display(frame, &[user_screen()], |_| None).unwrap()
}

/// ADR 0031: a window on the Transit Display is the user's for
/// another session, which gets it with the home it had before, and it
/// leaves the Transit Display once it lands.
#[test]
fn a_session_takes_a_transit_window_with_its_original_home() {
    use crate::transit::InTransit;
    let mut d = displays();
    d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    let target = WindowTarget {
        pid: 40,
        window_id: 70,
    };
    let frame = Rect::new(10.0, 20.0, 600.0, 400.0);
    let home = Home {
        display: Some(user_display(frame)),
        frame,
        workspace: Some("3".into()),
        minimized: false,
        space: None,
    };
    d.claim_on(9, target, Origin::HandedOver, Some(home.clone()));
    d.transit.arrive(
        9,
        InTransit {
            target,
            home: Some(home.clone()),
            from_label: "Codex · 订机票".into(),
            since_ms: 0,
        },
    );
    assert!(!d.owned_elsewhere(7, target));
    let here = Home {
        display: None,
        frame: Rect::new(5000.0, 0.0, 600.0, 400.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    let ticket = d
        .hand_over(
            7,
            target,
            &Authority::Mode(crate::autonomy::Mode::Auto),
            Some(here),
        )
        .unwrap();
    assert_eq!(d.get(7).unwrap().records[&70].home, Some(home));
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(!d.transit.holds(70));
    assert!(!d.get(9).unwrap().records.contains_key(&70));
    assert!(d.transit.closes());
}

/// ADR 0031: Take Back from the Transit Display leaves it, and a
/// window that couldn't leave waits there again.
#[test]
fn a_failed_take_back_keeps_the_window_in_transit() {
    use crate::transit::InTransit;
    let mut d = displays();
    d.add(9, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    let target = WindowTarget {
        pid: 40,
        window_id: 70,
    };
    d.claim_on(9, target, Origin::HandedOver, None);
    d.transit.arrive(
        9,
        InTransit {
            target,
            home: None,
            from_label: String::new(),
            since_ms: 0,
        },
    );
    let given = d.give_back(9, target).unwrap();
    assert!(!d.transit.holds(70));
    assert!(d.give_back_failed_on(9, given));
    assert!(d.transit.holds(70));
    d.remove(9);
    assert_eq!(d.transit.display, None);
    assert_eq!(d.transit.count(), 0);
}

#[test]
fn what_happens_between_the_claim_and_the_move_wins() {
    let mut d = displays();
    grant_safari(&mut d);
    // A revoke, even with the app granted again after it.
    let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
    d.access_mut(7).unwrap().revoke(None).unwrap();
    grant_safari(&mut d);
    assert_eq!(
        d.confirm_hand_over(7, users(1), &ticket),
        Err(Refusal::NotGranted)
    );
    d.abandon_hand_over(7, &ticket);
    assert!(d.get(7).unwrap().records.is_empty(), "no record left");
    // A Takeover.
    let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(
        d.confirm_hand_over(7, users(1), &ticket),
        Err(Refusal::Takeover)
    );
    d.abandon_hand_over(7, &ticket);
    assert!(!d.end_takeover(7).is_empty());
    // The user taking it back.
    let ticket = d.hand_over(7, users(2), &Authority::Once, None).unwrap();
    d.give_back(7, users(2)).unwrap();
    assert_eq!(
        d.confirm_hand_over(7, users(2), &ticket),
        Err(Refusal::Excluded)
    );
    assert!(
        d.access(7).unwrap().excluded.contains(&2),
        "their word doesn't outlast their own Take Back"
    );
    // The display ending.
    let ticket = d.hand_over(7, users(3), &Authority::Once, None).unwrap();
    d.end(7, EndReason::Disconnected);
    assert_eq!(
        d.confirm_hand_over(7, users(3), &ticket),
        Err(Refusal::Ended)
    );
}

#[test]
fn a_hand_over_that_never_moved_keeps_the_exclusion() {
    let mut d = displays();
    d.give_back(7, users(1)).unwrap();
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(d.access(7).unwrap().excluded.contains(&1));
    assert!(!d.begin_takeover(7).is_empty());
    assert!(d.confirm_hand_over(7, users(1), &ticket).is_err());
    d.abandon_hand_over(7, &ticket);
    assert!(d.access(7).unwrap().excluded.contains(&1));
}

#[test]
fn a_home_from_another_space_goes_back_to_that_space() {
    let home = |workspace: Option<&str>, minimized: bool, space: Option<u64>| Home {
        display: None,
        frame: Rect::new(10.0, 20.0, 600.0, 400.0),
        workspace: workspace.map(String::from),
        minimized,
        space,
    };
    assert_eq!(
        home(None, false, Some(4)).space_to_restore(&[3, 4]),
        Some(4)
    );
    // A desktop the user since removed, or a fullscreen Space.
    assert_eq!(home(None, false, Some(9)).space_to_restore(&[3, 4]), None);
    // AeroSpace files it; the Dock takes it; or it never left its Space.
    assert_eq!(home(Some("2"), false, Some(4)).space_to_restore(&[4]), None);
    assert_eq!(home(None, true, Some(4)).space_to_restore(&[4]), None);
    assert_eq!(home(None, false, None).space_to_restore(&[4]), None);
    assert_eq!(Home::from_dock(Rect::new(0.0, 0.0, 1.0, 1.0)).space, None);
}

#[test]
fn a_handover_from_another_space_keeps_that_space_in_its_home() {
    let mut d = displays();
    let home = Home {
        display: None,
        frame: Rect::new(10.0, 20.0, 600.0, 400.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    let ticket = d
        .hand_over(7, users(1), &Authority::Recover, Some(home))
        .unwrap();
    d.confirm_hand_over(7, users(1), &ticket).unwrap();
    d.note_space(7, &ticket, 42);
    assert!(d.commit_hand_over(7, &ticket, None));
    let record = &d.get(7).unwrap().records[&1];
    assert_eq!(record.origin, Origin::HandedOver);
    assert_eq!(record.home.as_ref().and_then(|h| h.space), Some(42));
}

#[test]
fn only_a_handover_goes_back_on_the_users_word() {
    let mut d = displays();
    let home = Home {
        display: None,
        frame: Rect::new(10.0, 20.0, 300.0, 200.0),
        workspace: Some("2".into()),
        minimized: false,
        space: None,
    };
    assert_eq!(
        d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
            .map(|_| ()),
        Ok(())
    );
    let display = d.get_mut(7).unwrap();
    display.claim(
        WindowTarget {
            pid: 5,
            window_id: 2,
        },
        Origin::Launched,
        None,
    );
    display.claim(
        WindowTarget {
            pid: 6,
            window_id: 3,
        },
        Origin::Placed,
        None,
    );
    assert_eq!(display.handovers(), vec![users(1)]);
    assert!(d.return_handover(7, 2).is_err(), "the agent's own window");
    assert!(d.return_handover(7, 3).is_err(), "a placed window");
    assert!(d.get(7).unwrap().records.contains_key(&2));
    let given = d.return_handover(7, 1).unwrap();
    assert_eq!(given.home(), Some(home));
    let display = d.get(7).unwrap();
    assert!(display.handovers().is_empty());
    assert!(
        d.access(7).unwrap().excluded.contains(&1),
        "as after Take Back"
    );
    assert!(d.return_handover(7, 1).is_err(), "already back");
}

#[test]
fn handovers_go_back_when_the_agent_ends_its_display() {
    for reason in [EndReason::Finished, EndReason::Disconnected] {
        let mut d = displays();
        assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
        let launched = WindowTarget {
            pid: 5,
            window_id: 2,
        };
        d.get_mut(7)
            .unwrap()
            .claim(launched, Origin::Launched, None);
        assert!(d.handovers_at_end(7).is_empty(), "still live");
        assert!(d.end(7, reason));
        assert_eq!(d.handovers_at_end(7), vec![users(1)], "{reason:?}");
        d.give_back(7, users(1)).unwrap();
        let display = d.get(7).unwrap();
        assert!(display.handovers().is_empty());
        assert!(
            display.records.contains_key(&2),
            "the agent's window stays for review"
        );
        assert!(d.handovers_at_end(7).is_empty(), "given back once");
    }
}

#[test]
fn the_dismissal_returns_handovers_when_the_user_closes_the_display() {
    let mut d = displays();
    assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
    assert!(d.end(7, EndReason::ClosedByUser));
    assert!(d.handovers_at_end(7).is_empty());
    assert_eq!(d.get(7).unwrap().handovers(), vec![users(1)]);
}

#[test]
fn a_window_that_couldnt_leave_shows_again_for_another_try() {
    let mut d = displays();
    let home = Home {
        display: None,
        frame: Rect::new(10.0, 20.0, 300.0, 200.0),
        workspace: Some("2".into()),
        minimized: false,
        space: None,
    };
    assert!(
        d.hand_over(7, users(1), &Authority::Once, Some(home.clone()))
            .is_ok()
    );
    let given = d.return_handover(7, 1).unwrap();
    let display = d.get_mut(7).unwrap();
    assert!(display.give_back_failed(given));
    assert_eq!(display.handovers(), vec![users(1)]);
    assert!(display.proven_records().is_empty(), "still the user's");
    assert_eq!(display.records[&1].home, Some(home.clone()));
    assert!(!display.returned.contains(&1));
    // The user's word stands: no grant covers the window again.
    assert!(d.access(7).unwrap().excluded.contains(&1));
    // The second try goes home the same way.
    assert_eq!(d.return_handover(7, 1).unwrap().home(), Some(home));

    // An app the agent started stays the user's.
    let launched = WindowTarget {
        pid: 5,
        window_id: 2,
    };
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    display.claim(launched, Origin::Launched, None);
    let given = display.give_back(launched);
    assert!(display.give_back_failed(given));
    assert_eq!(display.records[&2].origin, Origin::Launched);
    assert!(display.released.contains(&5) && !display.started.contains(&5));
}

#[test]
fn a_failed_give_back_leaves_later_choices_alone() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    display.claim(users(1), Origin::Placed, None);
    let given = display.give_back(users(1));
    // Placed again before the failure came in.
    display.claim(users(1), Origin::HandedOver, None);
    assert!(!display.give_back_failed(given));
    assert_eq!(display.records[&1].origin, Origin::HandedOver);

    // A window the user had taken back already stays theirs.
    let display = d.get_mut(7).unwrap();
    display.give_back(users(3));
    let given = display.give_back(users(3));
    assert!(!display.give_back_failed(given));
    assert!(display.returned.contains(&3) && !display.records.contains_key(&3));
}

#[test]
fn only_the_latest_give_back_can_put_a_record_back() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    display.claim(users(1), Origin::Placed, None);
    let first = display.give_back(users(1));
    // Handed over again and taken back again before the first move
    // home came to an end.
    display.claim(users(1), Origin::HandedOver, None);
    let second = display.give_back(users(1));
    assert!(!display.give_back_failed(first), "an outdated record");
    assert!(display.returned.contains(&1) && !display.records.contains_key(&1));
    // The second move home is the one that counts.
    assert!(display.give_back_failed(second));
    assert_eq!(display.records[&1].origin, Origin::HandedOver);
}

#[test]
fn a_failed_move_leaves_what_the_user_took_back_as_it_was() {
    let mut d = displays();
    let launched = WindowTarget {
        pid: 5,
        window_id: 1,
    };
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    display.claim(launched, Origin::Launched, None);
    d.give_back(7, launched);
    let display = d.get(7).unwrap();
    let before = (
        display.returned.clone(),
        d.access(7).unwrap().excluded.clone(),
        display.released.clone(),
    );
    let ticket = d.hand_over(7, launched, &Authority::Once, None).unwrap();
    assert!(d.confirm_hand_over(7, launched, &ticket).is_ok());
    // The OS move fails.
    d.abandon_hand_over(7, &ticket);
    let display = d.get(7).unwrap();
    assert_eq!(
        (
            display.returned.clone(),
            d.access(7).unwrap().excluded.clone(),
            display.released.clone()
        ),
        before
    );
    assert!(!display.records.contains_key(&1));
    assert!(!display.is_stray(launched, false), "still the user's");
}

#[test]
fn a_window_has_only_one_pending_handover() {
    let mut d = displays();
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(matches!(
        d.hand_over(7, users(1), &Authority::User, None),
        Err(Refusal::Busy)
    ));
    d.abandon_hand_over(7, &ticket);
    assert!(d.hand_over(7, users(1), &Authority::Once, None).is_ok());
}

#[test]
fn a_pending_handover_blocks_every_display() {
    let mut d = displays();
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner(2), ());
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    for authority in [Authority::User, Authority::Once, safari()] {
        assert!(matches!(
            d.hand_over(8, users(1), &authority, None),
            Err(Refusal::Busy)
        ));
    }
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    d.abandon_hand_over(7, &ticket);
    assert!(d.hand_over(8, users(1), &Authority::User, None).is_ok());
}

#[test]
fn a_disposition_change_does_not_cancel_the_handover() {
    let mut d = displays();
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    d.get_mut(7)
        .unwrap()
        .set_disposition(users(1), Disposition::Keep);
    assert!(d.commit_hand_over(7, &ticket, None));
    assert_eq!(
        d.get(7).unwrap().records[&1].disposition,
        Some(Disposition::Keep)
    );
}

#[test]
fn an_old_failure_does_not_remove_a_new_identical_handover() {
    let mut d = displays();
    let old = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(d.commit_hand_over(7, &old, None));
    let new = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(d.commit_hand_over(7, &new, None));
    d.abandon_hand_over(7, &old);
    assert!(d.get(7).unwrap().records.contains_key(&1));
}

#[test]
fn a_failed_move_keeps_an_earlier_record_and_its_home() {
    let mut d = displays();
    let home = Home {
        display: None,
        frame: Rect::new(1.0, 2.0, 3.0, 4.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    let placed = WindowTarget {
        pid: 6,
        window_id: 4,
    };
    d.get_mut(7)
        .unwrap()
        .claim(placed, Origin::Placed, Some(home.clone()));
    d.access_mut(7).unwrap().grant_all();
    let ticket = d.hand_over(7, placed, &safari(), None).unwrap();
    assert!(d.confirm_hand_over(7, placed, &ticket).is_ok());
    d.abandon_hand_over(7, &ticket);
    let record = &d.get(7).unwrap().records[&4];
    assert_eq!(
        (record.origin, record.home.clone()),
        (Origin::Placed, Some(home))
    );
}

#[test]
fn a_take_back_during_the_move_outlasts_the_failure() {
    let mut d = displays();
    d.access_mut(7).unwrap().grant_all();
    let ticket = d.hand_over(7, users(1), &safari(), None).unwrap();
    assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
    d.give_back(7, users(1)).unwrap();
    d.abandon_hand_over(7, &ticket);
    let display = d.get(7).unwrap();
    assert!(display.returned.contains(&1) && d.access(7).unwrap().excluded.contains(&1));
    assert!(!display.records.contains_key(&1));
}

#[test]
fn a_continuing_grant_skips_protected_and_kept_windows_unless_unrestricted() {
    use crate::autonomy::{Kept, Subject, protected};

    let mut d = displays();
    d.access_mut(7).unwrap().grant_all();
    let mut kept = Kept::default();
    kept.keep(2);
    let candidates = [
        (users(1), Some("com.apple.systempreferences".into())),
        (users(2), Some("com.apple.Safari".into())),
        (users(3), Some("com.apple.Safari".into())),
    ];
    let subject = |window, bundle: Option<&str>| Subject {
        protected: protected(
            bundle,
            &std::collections::BTreeSet::new(),
            &std::collections::BTreeSet::new(),
        ),
        kept: kept.contains(window),
        ..Subject::default()
    };
    for window in &candidates[..2] {
        let one = std::slice::from_ref(window);
        assert_eq!(d.grantable(7, one, subject, false), None);
        assert_eq!(d.grantable(7, one, subject, true), Some(0));
    }
    assert_eq!(d.grantable(7, &candidates, subject, false), Some(2));
}

#[test]
fn a_grant_rechecks_consent_after_preparation_without_blocking_the_users_word() {
    use crate::autonomy::Subject;

    let mut d = displays();
    grant_safari(&mut d);
    let grant = safari();
    assert_eq!(d.may_hand_over(7, users(1), &grant), Ok(()));
    assert_eq!(
        grant.check_grant(1, |_, _| Subject::default(), false),
        Ok(())
    );
    for changed in [
        Subject {
            kept: true,
            ..Subject::default()
        },
        Subject {
            protected: true,
            ..Subject::default()
        },
    ] {
        assert_eq!(
            grant.check_grant(1, |_, _| changed, false),
            Err(Refusal::NotGranted)
        );
        assert_eq!(
            Authority::Once.check_grant(1, |_, _| changed, false),
            Ok(())
        );
        assert_eq!(
            Authority::User.check_grant(1, |_, _| changed, false),
            Ok(())
        );
    }
}

#[test]
fn a_grant_by_app_skips_the_window_the_user_just_took_back() {
    let mut d = displays();
    grant_safari(&mut d);
    let candidates = |ids: &[WindowId]| -> Vec<(WindowTarget, Option<String>)> {
        ids.iter()
            .map(|&w| (users(w), Some("com.apple.Safari".to_string())))
            .collect()
    };
    let subject = |_, _: Option<&str>| crate::autonomy::Subject::default();
    assert_eq!(
        d.grantable(7, &candidates(&[1, 2]), subject, false),
        Some(0)
    );
    d.give_back(7, users(1)).unwrap();
    assert_eq!(
        d.grantable(7, &candidates(&[1, 2]), subject, false),
        Some(1),
        "the front window was taken back; the next is covered"
    );
    assert_eq!(
        d.grantable(7, &candidates(&[1]), subject, false),
        None,
        "ask instead"
    );
    assert_eq!(d.grantable(7, &[], subject, false), None);
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(
        d.grantable(7, &candidates(&[1, 2]), subject, false),
        None,
        "paused"
    );
}

#[test]
fn only_a_hand_over_that_landed_commits() {
    let mut d = displays();
    d.give_back(7, users(1)).unwrap();
    // A Takeover after the claim: no commit, so the caller keeps the
    // app's returning catch and the exclusion stays.
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(!d.begin_takeover(7).is_empty());
    assert!(d.confirm_hand_over(7, users(1), &ticket).is_err());
    d.abandon_hand_over(7, &ticket);
    assert!(!d.commit_hand_over(7, &ticket, None));
    assert!(d.access(7).unwrap().excluded.contains(&1));
    assert!(!d.end_takeover(7).is_empty());
    // Taken back after the move: the Take Back stands.
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
    d.give_back(7, users(1)).unwrap();
    assert!(!d.commit_hand_over(7, &ticket, None));
    assert!(d.access(7).unwrap().excluded.contains(&1));
    // Landed: their word for it lifts the exclusion.
    let ticket = d.hand_over(7, users(1), &Authority::Once, None).unwrap();
    assert!(d.confirm_hand_over(7, users(1), &ticket).is_ok());
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(!d.access(7).unwrap().excluded.contains(&1));
}

#[test]
fn a_dock_return_applies_a_display_shift_during_recovery_only_once() {
    use crate::stranding::{HomePosition, Return, Screen, return_to};
    let mut d = displays();
    let original = user_screen();
    let frame = Rect::new(100.0, 50.0, 600.0, 400.0);
    let claimed = HomePosition::capture(frame, &[original], |_| None).home(None, true);
    let ticket = d
        .hand_over(7, users(1), &Authority::Once, Some(claimed))
        .unwrap();
    let shifted = Screen {
        bounds: original.bounds.offset(100.0, 0.0),
        ..original
    };
    let recovered = frame.offset(100.0, 0.0);
    d.note_docked(
        7,
        &ticket,
        HomePosition::capture(recovered, &[shifted], |_| None),
    );
    assert!(d.commit_hand_over(7, &ticket, None));
    let home = d.get(7).unwrap().records[&1].home.as_ref().unwrap();
    assert_eq!(
        return_to(home.placement(), 1, &[shifted]),
        Return::Home {
            frame: recovered,
            screen: shifted
        }
    );
}

#[test]
fn a_window_brought_out_of_the_dock_goes_back_to_it_whatever_was_read() {
    let frame = Rect::new(40.0, 50.0, 600.0, 400.0);
    let dock = Home {
        display: Some(user_display(frame)),
        ..Home::from_dock(frame)
    };
    assert!(dock.minimized);
    assert_eq!(dock.frame, frame);
    assert_eq!(dock.workspace, None);
    let mut d = displays();
    // Accessibility timed out: the claim recorded it as not minimized.
    let read = Home {
        display: dock.display,
        frame: Rect::new(1.0, 2.0, 3.0, 4.0),
        workspace: Some("1".into()),
        minimized: false,
        space: None,
    };
    let ticket = d
        .hand_over(7, users(1), &Authority::Once, Some(read))
        .unwrap();
    d.note_docked(
        7,
        &ticket,
        crate::stranding::HomePosition::capture(frame, &[user_screen()], |_| None),
    );
    assert!(d.commit_hand_over(7, &ticket, None));
    let home = d.get(7).unwrap().records[&1].home.clone();
    assert_eq!(home, Some(dock));
}

#[test]
fn handover_survives_a_later_claim() {
    let mut d = displays();
    let target = WindowTarget {
        pid: 1,
        window_id: 9,
    };
    let display = d.get_mut(7).unwrap();
    display.claim(target, Origin::HandedOver, None);
    display.claim(target, Origin::Placed, None);
    assert_eq!(display.records[&9].origin, Origin::HandedOver);
    display.set_disposition(target, Disposition::Close);
    assert_eq!(
        default_fate(Some(Origin::HandedOver), Some(Disposition::Close), false),
        Fate::GiveBack
    );
}

#[test]
fn a_take_back_on_a_review_display_reaches_the_session() {
    let mut d = two_of_one_session();
    d.access_mut(7).unwrap().grant_all();
    assert_eq!(over(&mut d, 7, users(1), &Authority::Once), Ok(()));
    d.get_mut(7)
        .unwrap()
        .claim(launched(2), Origin::Launched, None);
    d.get_mut(8).unwrap().started.insert(5);
    assert!(d.end(7, EndReason::Finished));
    // The user takes both back from the Review Display.
    d.give_back(7, users(1)).unwrap();
    d.give_back(7, launched(2)).unwrap();
    assert_eq!(over(&mut d, 8, users(1), &safari()), Err(Refusal::Excluded));
    let live = d.get(8).unwrap();
    assert!(!live.started.contains(&5) && live.released.contains(&5));
    // Once the session has no live display, nothing carries over.
    assert!(d.end(8, EndReason::Finished));
    d.give_back(8, users(3)).unwrap();
    assert!(d.sessions.get("s").unwrap().access.excluded.is_empty());
}
