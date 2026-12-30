use super::*;
use std::collections::BTreeMap;

/// Off-thread window queries read `recorded_owners`; main-thread code
/// reads `recorded_display_of`. A display made from Peek has no session,
/// so it is neither live nor ended, and the snapshot skipped its records
/// (#289).
#[test]
fn the_owner_snapshot_agrees_with_the_owner_lookup() {
    let mut d = two_of_one_session();
    d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
    // 41 only on the Peek display; 42 on a Review Display and a live one;
    // 43 on the Peek display and a live one; 44 only on a Review Display.
    d.get_mut(10)
        .unwrap()
        .claim(launched(41), Origin::Placed, None);
    d.get_mut(9)
        .unwrap()
        .claim(launched(42), Origin::Placed, None);
    d.get_mut(9)
        .unwrap()
        .claim(launched(44), Origin::Placed, None);
    assert!(d.end(9, EndReason::Finished));
    d.get_mut(8)
        .unwrap()
        .claim(launched(42), Origin::Placed, None);
    d.get_mut(10)
        .unwrap()
        .claim(launched(43), Origin::Placed, None);
    d.get_mut(7)
        .unwrap()
        .claim(launched(43), Origin::Placed, None);
    let owners = d.recorded_owners();
    for window in [41, 42, 43, 44] {
        assert_eq!(
            owners.get(&window).copied(),
            d.recorded_display_of(window),
            "window {window}"
        );
    }
    assert_eq!(owners.get(&41), Some(&10));
    assert_eq!(owners.get(&42), Some(&8));
    assert_eq!(owners.get(&43), Some(&7));
}

#[test]
fn space_eligible_resolves_canonical_owner_and_tracks_takeover_and_left() {
    let mut d = two_of_one_session();
    let sink = std::sync::Arc::new(std::sync::RwLock::new(BTreeMap::new()));
    d.bind_space_eligible(sink.clone());
    // Ownerless Peek display (id 10): never eligible for Space regather.
    d.add(10, "Agent Screen 4".into(), DEFAULT_SIZE, None, ());
    d.claim_on(10, launched(41), Origin::Placed, None);
    // Duplicate record on both Peek (10) and live display (7): canonical owner is 7.
    d.claim_on(10, launched(42), Origin::Placed, None);
    d.claim_on(7, launched(42), Origin::Placed, None);
    // Duplicate record on two live displays (7 and 8): canonical owner is first live (7).
    d.claim_on(7, launched(43), Origin::Placed, None);
    d.claim_on(8, launched(43), Origin::Placed, None);
    // Review/ended display (9): excluded.
    d.claim_on(9, launched(44), Origin::Placed, None);
    assert!(d.end(9, EndReason::Finished));

    let snap = || sink.read().unwrap().clone();
    assert_eq!(snap().get(&41), None);
    assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));
    assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
    assert_eq!(snap().get(&44), None);

    // Marking `left` removes window from the eligible sink immediately.
    d.mark_left_on(7, 42, true);
    assert_eq!(snap().get(&42), None);
    assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
    d.mark_left_on(7, 42, false);
    assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));

    // Takeover on display 7 excludes its windows immediately, and hand-back restores them.
    assert!(!d.begin_takeover(7).is_empty());
    assert_eq!(snap().get(&42), None);
    assert_eq!(snap().get(&43), None);
    assert!(!d.end_takeover(7).is_empty());
    assert_eq!(snap().get(&42), Some(&(7, launched(42).pid)));
    assert_eq!(snap().get(&43), Some(&(7, launched(43).pid)));
}

/// A failed Handover puts the window's record back as it was; the
/// snapshot other threads read follows each step (ADR 0018).
#[test]
fn a_restored_record_reaches_the_owner_snapshot() {
    let mut d = two_of_one_session();
    let sink = std::sync::Arc::new(std::sync::RwLock::new(BTreeMap::new()));
    d.bind_recorded_owners(sink.clone());
    d.get_mut(7)
        .unwrap()
        .claim(launched(50), Origin::Placed, None);
    d.publish_recorded_owners();
    let record = d.get(7).unwrap().records.get(&50).cloned();
    assert_eq!(sink.read().unwrap().get(&50), Some(&7));
    d.forget_on(7, 50);
    assert_eq!(sink.read().unwrap().get(&50), None);
    d.restore_record_on_if(7, 50, None, record);
    assert_eq!(sink.read().unwrap().get(&50), Some(&7));
    d.restore_record_on_if(7, 50, None, None);
    assert_eq!(sink.read().unwrap().get(&50), None);
}

#[test]
fn a_pending_recovery_marks_a_record_until_it_is_claimed_or_cleared() {
    let mut d = two_of_one_session();
    d.claim_on(7, launched(60), Origin::Launched, None);
    let before = d.get(7).unwrap().record_serial(60).unwrap();
    let display = d.get_mut(7).unwrap();
    assert!(display.set_pending_recovery(60, true));
    assert!(display.records[&60].pending_recovery);
    assert!(display.record_serial(60).unwrap() > before);
    assert!(!display.set_pending_recovery(61, true));
    d.claim_on(7, launched(60), Origin::Launched, None);
    assert!(!d.get(7).unwrap().records[&60].pending_recovery);
    assert!(d.get_mut(7).unwrap().set_pending_recovery(60, true));
    assert!(d.get_mut(7).unwrap().set_pending_recovery(60, false));
    assert!(!d.get(7).unwrap().records[&60].pending_recovery);
}

#[test]
fn a_settled_record_belongs_to_its_exact_window() {
    let mut d = displays();
    let (window, other) = (launched(41), launched(42));
    for target in [window, other] {
        d.claim_on(7, target, Origin::Launched, None);
    }
    let display = d.get(7).unwrap();
    let serial = display.record_serial(41).unwrap();
    assert_eq!(display.settled_serial(window), Some(serial));
    let recycled = WindowTarget { pid: 6, ..window };
    assert_eq!(display.settled_serial(recycled), None);
    assert_eq!(display.settled_serial(launched(43)), None);
    let other_serial = display.record_serial(42).unwrap();
    assert_ne!(serial, other_serial);
    assert_eq!(
        display.settled_records(),
        [(window, serial), (other, other_serial)]
    );
}

#[test]
fn a_window_returned_given_away_or_being_handed_over_is_not_settled() {
    type Change = fn(&mut Display<()>);
    let window = launched(41);
    let changes: [(&str, Change); 3] = [
        ("returned", |d| {
            d.returned.insert(41);
        }),
        ("given", |d| {
            d.given.insert(41);
        }),
        ("handing over", |d| {
            d.handing_over.insert(41, 1);
        }),
    ];
    for (why, change) in changes {
        let mut d = displays();
        d.claim_on(7, window, Origin::Launched, None);
        d.claim_on(7, launched(42), Origin::Launched, None);
        let display = d.get_mut(7).unwrap();
        assert!(display.settled_serial(window).is_some());
        change(display);
        assert_eq!(display.settled_serial(window), None, "{why}");
        let left = display.record_serial(42).unwrap();
        assert_eq!(
            display.settled_records(),
            [(launched(42), left)],
            "{why}: the other window stays settled"
        );
    }
}

#[test]
fn only_a_window_of_a_started_app_becomes_the_sessions_by_being_there() {
    let window = |pid, window_id| WindowTarget { pid, window_id };
    let own = |d: &Displays<()>| -> Vec<u32> {
        let own = d.get(7).unwrap().own_records();
        own.into_iter().map(|(w, _)| w.window_id).collect()
    };
    let mut d = displays();
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner(2), ());
    for (window_id, origin) in [
        (1, Origin::Launched),
        (2, Origin::Placed),
        (3, Origin::HandedOver),
    ] {
        d.claim_on(7, window(91, window_id), origin, None);
    }
    d.claim_on(8, window(5, 14), Origin::Launched, None);
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    display.user_made.insert(12);
    display.returned.insert(13);
    // The user's, one of a placed app, then five of the started app: named,
    // made by the user, taken back, another display's, and a plain one.
    let there = [
        (90, 9),
        (91, 10),
        (5, 11),
        (5, 12),
        (5, 13),
        (5, 14),
        (5, 15),
    ]
    .map(|(pid, window_id)| window(pid, window_id));
    for named in &there[..4] {
        display.set_disposition(*named, Disposition::Keep);
        _ = display.set_pending_recovery(named.window_id, true);
    }
    assert_eq!(own(&d), [1, 2, 3], "naming a window doesn't make it one");
    d.record_started(7, &there);
    assert_eq!(own(&d), [1, 2, 3, 11, 15]);
    let kept = d.get(7).unwrap().records[&11].disposition;
    assert_eq!(kept, Some(Disposition::Keep));
}
