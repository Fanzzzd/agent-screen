use super::*;
use crate::transit::{Front, InTransit};
use crate::window_turn::Intent;

fn home() -> Home {
    Home {
        display: None,
        frame: Rect::new(30.0, 40.0, 700.0, 430.0),
        workspace: Some("3".into()),
        minimized: false,
        space: Some(51),
    }
}

fn returning() -> Displays<()> {
    let mut d = two_of_one_session();
    let ticket = d
        .hand_over(7, users(70), &Authority::Once, Some(home()))
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(d.end(7, EndReason::Finished));
    d.transit.enabled = true;
    d
}

#[test]
fn same_handle_fresh_lifetime_and_original_home_without_a_spare_or_budget() {
    let mut d = Displays::default();
    let handle = Box::new(101);
    let identity = std::ptr::from_ref(handle.as_ref());
    d.add(
        7,
        "Agent Screen 1".into(),
        (1440.0, 900.0),
        owner(1),
        handle,
    );
    let lifetime = d.get(7).unwrap().lifetime;
    let label = d.get(7).unwrap().label();
    let targets = [users(70), users(71)];
    for t in targets {
        let given = d.hand_over(7, t, &Authority::User, Some(home())).unwrap();
        assert!(d.commit_hand_over(7, &given, None));
    }
    d.transit.enabled = true;
    assert!(d.transit_candidate(7, &targets).is_none());
    assert!(d.end(7, EndReason::Disconnected));
    let candidate = d.transit_candidate(7, &targets).unwrap();
    assert_eq!(d.transit.display, None);
    assert!(d.park_in_transit(&candidate, &[users(71), users(70)], 42));
    let display = d.get(7).unwrap();
    assert!(std::ptr::eq(identity, display.handle.as_ref()));
    assert_eq!((display.width, display.height), (1440.0, 900.0));
    assert_eq!(d.list.len(), 1);
    assert!(display.is_unheld() && display.user_operable());
    assert!(display.proven_records().is_empty(), "no session's any more");
    assert!(!d.in_use_by(7, Some("s")));
    assert!(!d.is_same_live_display(7, lifetime));
    assert_eq!(
        d.ended_reason_for_lifetime(7, lifetime),
        Some(EndReason::Disconnected)
    );
    assert!(d.unheld_ids().is_empty());
    assert!(d.space_eligible().is_empty());
    assert_eq!(d.transit.display, Some(7));
    check_recall(&mut d, &label);
}

fn check_recall<H>(d: &mut Displays<H>, label: &str) {
    assert_eq!(
        d.transit.on_activated(60, Front::UserGesture { ms_ago: 1 }),
        [70, 71]
    );
    d.transit.viewer_input(43);
    assert!(d.transit.in_use(70, 44));
    for w in d.transit.windows() {
        assert_eq!(w.from_label, label);
        assert_eq!(w.since_ms, 42);
        assert_eq!(w.home, Some(home()));
        assert_eq!(d.recorded_display_of(w.target.window_id), Some(7));
    }
    assert_eq!(d.give_back(7, users(70)).unwrap().home(), Some(home()));
    assert!(!d.transit.closes());
    let remaining = d.transit.set_enabled(false);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].home, Some(home()));
    assert!(d.transit.closes());
}

#[test]
fn a_turn_during_the_probe_keeps_the_return_obligation_through_rollback() {
    let mut d = returning();
    let target = users(70);
    let candidate = d.transit_candidate(7, &[target]).unwrap();
    let moved = d
        .turn_transfer_on_review(7, 9, target, "Field", 1, false)
        .unwrap();
    let token = moved.move_token.unwrap();
    assert!(d.handovers_at_end(7).is_empty());
    assert_eq!(d.turn_leaving(7), [70]);
    assert!(!d.park_in_transit(&candidate, &[target], 2));
    d.undo_transfer(moved);
    d.turns.stop_moving(70, token);
    assert!(d.turn_leaving(7).is_empty());
    assert_eq!(d.handovers_at_end(7), [target]);
    assert!(!d.park_in_transit(&candidate, &[target], 3));
    assert_eq!(d.give_back(7, target).unwrap().home(), Some(home()));
}

#[test]
fn simultaneous_returns_cannot_replace_the_winning_display() {
    let mut d = returning();
    d.claim_on(9, users(71), Origin::HandedOver, Some(home()));
    d.end(9, EndReason::Finished);
    let first = d.transit_candidate(7, &[users(70)]).unwrap();
    let second = d.transit_candidate(9, &[users(71)]).unwrap();
    assert!(d.park_in_transit(&second, &[users(71)], 1));
    assert!(!d.park_in_transit(&first, &[users(70)], 2));
    assert_eq!(d.transit.display, Some(9));
    assert_eq!(d.transit.count(), 1);
    assert!(d.transit.holds(71));
    assert_eq!(d.handovers_at_end(7), [users(70)]);
    assert_eq!(d.give_back(7, users(70)).unwrap().home(), Some(home()));
}

#[test]
fn a_sibling_loses_access_and_a_new_handover_keeps_the_original_home() {
    let mut d = returning();
    d.get_mut(8).unwrap().started.insert(60);
    d.turns.ensure_slot(70, 7, 60, "Field");
    let targets = [users(70)];
    let candidate = d.transit_candidate(7, &targets).unwrap();
    assert!(d.park_in_transit(&candidate, &targets, 0));
    assert!(d.access(8).unwrap().excluded.contains(&70));
    assert!(d.get(8).unwrap().released.contains(&60));
    assert!(d.turns.slot(70).is_none());
    let ticket = d.hand_over(9, users(70), &Authority::Once, None).unwrap();
    assert!(d.commit_hand_over(9, &ticket, None));
    assert_eq!(d.give_back(9, users(70)).unwrap().home(), Some(home()));
    assert!(d.transit.closes());
}

#[test]
fn mismatched_physical_windows_keep_the_review_and_ordinary_return() {
    let mut d = returning();
    let candidate = d.transit_candidate(7, &[users(70)]).unwrap();
    for physical in [
        vec![],
        vec![launched(70)],
        vec![users(71)],
        vec![users(70), users(71)],
    ] {
        assert!(!d.park_in_transit(&candidate, &physical, 0));
        assert_eq!(d.handovers_at_end(7), [users(70)]);
        assert!(d.transit.display.is_none());
        assert!(!d.access(8).unwrap().excluded.contains(&70));
    }
    assert_eq!(d.give_back(7, users(70)).unwrap().home(), Some(home()));
}

#[test]
fn rechecks_ownership_turns_and_slot_after_the_probe() {
    let changes: &[fn(&mut Displays<()>)] = &[
        |d| d.transit.enabled = false,
        |d| d.transit.display = Some(10),
        |d| d.transit.begin_arrival(),
        |d| d.get_mut(7).unwrap().borrow_keyboard(),
        |d| d.get_mut(7).unwrap().ended = Some(EndReason::ClosedByUser),
        |d| {
            d.get_mut(7)
                .unwrap()
                .records
                .get_mut(&70)
                .unwrap()
                .home
                .as_mut()
                .unwrap()
                .minimized = true;
        },
        |d| d.mark_left_on(7, 70, true),
        |d| {
            d.claim_on(7, launched(3), Origin::Launched, None);
        },
        |d| {
            d.claim_on(7, users(71), Origin::HandedOver, None);
        },
        |d| {
            d.claim_on(8, users(70), Origin::Placed, None);
        },
        |d| {
            d.claim_on(7, users(70), Origin::HandedOver, None);
        },
        |d| {
            d.give_back(7, users(70));
        },
        |d| {
            d.turns.ensure_slot(70, 7, 60, "Field");
            d.turns.start_moving_to_with_origin(70, 8, None).unwrap();
        },
        |d| {
            d.turns.ensure_slot(71, 8, 60, "Field");
            d.turns.start_moving_to_with_origin(71, 7, None).unwrap();
        },
        |d| {
            d.turns
                .join_with_intent(70, 7, 60, "Field", 9, Intent::default(), 1);
        },
        |d| {
            d.remove(7);
            d.add(7, "replacement".into(), DEFAULT_SIZE, owner(1), ());
            d.claim_on(7, users(70), Origin::HandedOver, Some(home()));
            d.end(7, EndReason::Finished);
        },
    ];
    for (index, change) in changes.iter().enumerate() {
        let mut d = returning();
        let targets = [users(70)];
        let candidate = d.transit_candidate(7, &targets).unwrap();
        change(&mut d);
        let before = d.recorded_serials();
        assert!(
            !d.park_in_transit(&candidate, &targets, 0),
            "change {index}"
        );
        assert_eq!(d.recorded_serials(), before);
        assert_eq!(d.transit.count(), 0);
    }
}

#[test]
fn an_update_keeps_the_windows_in_transit_and_their_homes() {
    let mut d = returning();
    d.transit.arrive(
        9,
        InTransit {
            target: users(70),
            home: Some(home()),
            from_label: "Claude Code · Build".into(),
            since_ms: 42,
        },
    );
    d.add(9, "Transit".into(), DEFAULT_SIZE, None, ());
    let text = serde_json::to_string(&d.kept()).unwrap();
    let next = |gone| {
        let mut next = Displays::<()>::default();
        next.transit.enabled = true;
        next.restore(
            serde_json::from_str(&text).unwrap(),
            |id| (Some(id) != gone).then_some(()),
            1_000,
        );
        next
    };

    let kept = next(None);
    assert_eq!(kept.transit.display, Some(9));
    let waiting: Vec<_> = kept.transit.windows().cloned().collect();
    assert_eq!(
        waiting,
        [InTransit {
            target: users(70),
            home: Some(home()),
            from_label: "Claude Code · Build".into(),
            since_ms: 1_000,
        }]
    );

    let lost = next(Some(9));
    assert!(lost.transit.vacant());
}
