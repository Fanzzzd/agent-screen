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

fn proven(d: &Displays<()>, id: DisplayId) -> Vec<u32> {
    let own = d.get(id).unwrap().proven_records();
    own.into_iter().map(|(w, _)| w.window_id).collect()
}

fn hand_over(d: &mut Displays<()>, id: DisplayId, target: WindowTarget, authority: &Authority) {
    let ticket = d.hand_over(id, target, authority, None).unwrap();
    assert!(d.commit_hand_over(id, &ticket, None));
}

#[test]
fn only_what_was_seen_to_open_or_was_handed_over_is_proven() {
    let window = |window_id| WindowTarget { pid: 5, window_id };
    let mut d = two_of_one_session();
    d.prove_opened(7, &[window(1)]);
    hand_over(&mut d, 7, window(3), &Authority::User);
    let display = d.get_mut(7).unwrap();
    display.started.insert(5);
    // Named by the agent, a further window of an app the display started,
    // a stray put there, one moved from the session's other display, and
    // any window a record alone speaks for, whatever its Origin.
    display.set_disposition(window(9), Disposition::Keep);
    assert!(display.set_pending_recovery(9, true));
    d.reconcile_new_display_windows(7, &[window(10)]);
    d.claim_stray(7, window(11));
    d.move_between(8, 7, window(12), true).unwrap();
    d.claim_on(7, window(13), Origin::Launched, None);
    d.claim_on(7, window(14), Origin::HandedOver, None);
    for other in 9..=14 {
        let display = d.get(7).unwrap();
        assert!(display.settled_serial(window(other)).is_some(), "{other}");
    }
    assert_eq!(proven(&d, 7), [1, 3]);

    // Placing or moving a proven window again leaves it proven.
    d.claim_stray(7, window(1));
    d.claim_on(7, window(3), Origin::Placed, None);
    assert_eq!(proven(&d, 7), [1, 3]);
    d.move_between(7, 8, window(1), true).unwrap();
    assert_eq!(proven(&d, 8), [1]);
    // The window number is another app's now.
    let recycled = WindowTarget {
        pid: 6,
        window_id: 1,
    };
    d.claim_on(8, recycled, Origin::Placed, None);
    assert!(proven(&d, 8).is_empty());
}

#[test]
fn a_window_judged_opened_is_proven_unless_someone_else_has_it() {
    let window = |pid, window_id| WindowTarget { pid, window_id };
    let mut d = displays();
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner(2), ());
    d.claim_on(8, window(5, 14), Origin::Launched, None);
    let display = d.get_mut(7).unwrap();
    display.user_made.insert(12);
    display.returned.insert(13);
    display.given.insert(15);
    display.released.insert(6);
    display.set_disposition(window(5, 11), Disposition::Keep);
    assert!(display.set_pending_recovery(11, true));
    let named = display.settled_serial(window(5, 11)).unwrap();
    let opened = [
        (5, 10),
        (5, 11),
        (5, 12),
        (5, 13),
        (5, 14),
        (5, 15),
        (6, 16),
    ]
    .map(|(pid, id)| window(pid, id));
    d.prove_opened(7, &opened);
    assert_eq!(proven(&d, 7), [10, 11]);
    let display = d.get(7).unwrap();
    let kept = display.records[&11].disposition;
    assert_eq!(kept, Some(Disposition::Keep));
    assert_ne!(display.settled_serial(window(5, 11)), Some(named));
    // Judged again, nothing that rests on a record ends.
    let serials = display.settled_records();
    d.prove_opened(7, &opened);
    assert_eq!(d.get(7).unwrap().settled_records(), serials);
}

/// The verdict comes after the record, on whichever display the window is.
#[test]
fn a_window_that_turns_out_the_users_loses_its_proof_across_the_session() {
    let window = |window_id| WindowTarget { pid: 5, window_id };
    let mut d = two_of_one_session();
    d.prove_opened(7, &[window(1), window(2)]);
    hand_over(&mut d, 7, window(3), &Authority::User);
    d.prove_opened(8, &[window(4)]);
    d.prove_opened(9, &[window(5)]);
    let serial = |d: &Displays<()>, id, w| d.get(id).unwrap().record_serial(w);
    let before = [(7, 1), (8, 4), (7, 2), (7, 3), (9, 5)].map(|(id, w)| serial(&d, id, w));
    d.mark_user_made(7, [1, 3, 4, 5]);
    assert_eq!(proven(&d, 7), [2, 3], "the user handed one over themselves");
    assert!(proven(&d, 8).is_empty());
    assert_eq!(proven(&d, 9), [5]);
    let after = [(7, 1), (8, 4), (7, 2), (7, 3), (9, 5)].map(|(id, w)| serial(&d, id, w));
    let kept: Vec<bool> = before.iter().zip(&after).map(|(a, b)| a == b).collect();
    assert_eq!(kept, [false, false, true, true, true]);
    d.prove_opened(7, &[window(1)]);
    d.claim_on(7, window(1), Origin::Placed, None);
    assert_eq!(proven(&d, 7), [2, 3], "gone for good");
}

/// A recovery takes a minimized or hidden window and asks nobody.
#[test]
fn only_a_hand_over_the_user_agreed_to_proves_a_window() {
    use crate::autonomy::Mode;
    let mail = WindowTarget {
        pid: 5,
        window_id: 1,
    };
    let bundle_id = Some("com.example.mail".to_string());
    let cases = [
        (Authority::User, true),
        (Authority::Once, true),
        (Authority::Grant { bundle_id }, true),
        (Authority::Mode(Mode::Yolo), true),
        (Authority::Recover, false),
    ];
    for (authority, agreed) in cases {
        let mut d = displays();
        d.access_mut(7).unwrap().grant_all();
        hand_over(&mut d, 7, mail, &authority);
        assert_eq!(!proven(&d, 7).is_empty(), agreed, "{authority:?}");
        assert_eq!(d.get(7).unwrap().records[&1].origin, Origin::HandedOver);
    }
    // One the user gave stays theirs to use after a later recovery, and one
    // a recovery took becomes so once they agree.
    let mut d = displays();
    hand_over(&mut d, 7, mail, &Authority::User);
    hand_over(&mut d, 7, mail, &Authority::Recover);
    assert_eq!(proven(&d, 7), [1]);
    let mut d = displays();
    hand_over(&mut d, 7, mail, &Authority::Recover);
    let refused = d.hand_over(7, mail, &Authority::User, None).unwrap();
    d.abandon_hand_over(7, &refused);
    assert!(proven(&d, 7).is_empty(), "the window never moved");
    hand_over(&mut d, 7, mail, &Authority::User);
    assert_eq!(proven(&d, 7), [1]);
}

/// `launch_app` shows a running app's closed window again, as `WeChat`'s.
#[test]
fn a_reopened_window_is_proven_only_where_it_was_already() {
    let window = WindowTarget {
        pid: 5,
        window_id: 1,
    };
    // Nothing recorded it: the user's, as far as anyone knows.
    let mut d = two_of_one_session();
    let (serial, records) = d.claim_reopened(7, window, Origin::Launched);
    assert!(serial.is_some() && records.is_empty());
    assert!(proven(&d, 7).is_empty());

    // Its record on the display that shows it again stands, and goes back
    // as it was when the window can't be placed.
    let mut d = two_of_one_session();
    d.prove_opened(7, &[window]);
    let (_, records) = d.claim_reopened(7, window, Origin::Launched);
    assert_eq!(proven(&d, 7), [1]);
    assert!(records[0].1.proven);

    // The session's other display, live or over, saw it open once. Nobody
    // watched it since, and the user may have made it theirs.
    for (change, ended) in [(false, false), (false, true), (true, false)] {
        let mut d = two_of_one_session();
        hand_over(&mut d, 8, window, &Authority::User);
        if change {
            d.get_mut(8).unwrap().records.get_mut(&1).unwrap().origin = Origin::Launched;
            d.mark_user_made(8, [1]);
        }
        if ended {
            assert!(d.end(8, EndReason::Finished));
        }
        let (_, records) = d.claim_reopened(7, window, Origin::Launched);
        assert_eq!(records[0].0, 8);
        assert!(proven(&d, 7).is_empty(), "{change} {ended}");
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        assert_eq!(d.get(7).unwrap().records[&1].origin, records[0].1.origin);
    }
}
