use super::*;

/// Display 7 of session "s" started app 5 with windows 1 and `more`, the
/// user made window 30 in it, and window 31 went to another session.
fn launched_on_7(more: &[WindowId]) -> Displays<()> {
    let mut d = two_of_one_session();
    let first = d.get_mut(7).unwrap();
    first.started.insert(5);
    first.user_made.insert(30);
    first.given.insert(31);
    for &window in [1].iter().chain(more) {
        first.claim(launched(window), Origin::Launched, None);
    }
    d
}

/// `place_window` moves `window` from display 7 to 8, and `windows_left`
/// of the app's windows on 7 still exist.
fn place_on_8(d: &mut Displays<()>, window: WindowId, windows_left: bool) -> bool {
    let moved = d.move_between(7, 8, launched(window), true).unwrap();
    d.placed(&moved);
    let Some(on) = d.app_to_hand_on(8, launched(window)) else {
        return false;
    };
    assert_eq!((on.from, on.to), (7, 8));
    !windows_left && d.hand_on_app(&on)
}

#[test]
fn an_app_follows_its_last_window_to_another_live_display() {
    let mut d = launched_on_7(&[]);
    assert!(place_on_8(&mut d, 1, false));
    assert_eq!(d.starter_of(5), Some(8));
    assert!(!d.get(7).unwrap().started.contains(&5));
    // Its next window is display 8's, and what the user and the other
    // session have of it stays theirs.
    let there = d.get(8).unwrap();
    assert!(there.is_stray(launched(2), false));
    assert!(!there.is_stray(launched(30), false), "the user's");
    assert!(!there.is_stray(launched(31), false), "another session's");
    assert!(!there.holds(launched(31)));
    assert_eq!(d.app_to_hand_on(8, launched(1)), None, "done");
}

#[test]
fn an_app_with_a_window_left_stays_until_that_one_goes_too() {
    let mut d = launched_on_7(&[2]);
    assert!(!place_on_8(&mut d, 1, true));
    assert_eq!(d.starter_of(5), Some(7));
    assert!(place_on_8(&mut d, 2, false));
    assert_eq!(d.starter_of(5), Some(8));
}

#[test]
fn a_closed_window_on_record_keeps_no_app() {
    let mut d = launched_on_7(&[2]);
    assert!(place_on_8(&mut d, 1, false), "window 2 closed");
    assert_eq!(d.starter_of(5), Some(8));
}

#[test]
fn a_window_that_joined_the_first_display_meanwhile_keeps_the_app() {
    let mut d = launched_on_7(&[2]);
    let moved = d.move_between(7, 8, launched(1), true).unwrap();
    d.placed(&moved);
    let on = d.app_to_hand_on(8, launched(1)).unwrap();
    assert_eq!(on.recorded, vec![launched(2)]);
    d.claim_on(7, launched(3), Origin::Launched, None);
    assert!(!d.hand_on_app(&on));
    assert_eq!(d.starter_of(5), Some(7));
}

#[test]
fn a_failed_move_leaves_the_app_with_the_first_display() {
    let mut d = launched_on_7(&[]);
    let moved = d.move_between(7, 8, launched(1), true).unwrap();
    let on = d.app_to_hand_on(8, launched(1)).unwrap();
    d.undo_move(moved);
    assert_eq!(d.app_to_hand_on(8, launched(1)), None);
    assert!(!d.hand_on_app(&on));
    let first = d.get(7).unwrap();
    assert!(first.started.contains(&5) && first.records.contains_key(&1));
    assert!(!d.get(8).unwrap().started.contains(&5));
}

#[test]
fn an_app_goes_to_no_other_session_and_to_no_ended_display() {
    let mut d = launched_on_7(&[]);
    d.claim_on(9, launched(4), Origin::HandedOver, None);
    assert_eq!(d.app_to_hand_on(9, launched(4)), None, "another session");
    let moved = d.move_between(7, 8, launched(1), true).unwrap();
    d.placed(&moved);
    let on = d.app_to_hand_on(8, launched(1)).unwrap();
    // The user closed display 8 while the caller looked at the windows.
    d.end(8, EndReason::ClosedByUser);
    assert!(!d.hand_on_app(&on));
    assert!(d.get(7).unwrap().started.contains(&5));
}

#[test]
fn a_display_made_again_meanwhile_gets_nothing() {
    let mut d = launched_on_7(&[]);
    let moved = d.move_between(7, 8, launched(1), true).unwrap();
    d.placed(&moved);
    let on = d.app_to_hand_on(8, launched(1)).unwrap();
    d.end(8, EndReason::ClosedByUser);
    d.remove(8);
    let owner = session_owner("s", 1, "again");
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner, ());
    d.claim_on(8, launched(1), Origin::Placed, None);
    assert!(!d.hand_on_app(&on), "a newer display with the same id");
}

#[test]
fn an_app_taken_back_meanwhile_goes_to_nobody() {
    let mut d = launched_on_7(&[]);
    let moved = d.move_between(7, 8, launched(1), true).unwrap();
    d.placed(&moved);
    let on = d.app_to_hand_on(8, launched(1)).unwrap();
    d.give_back(8, launched(1));
    assert!(!d.hand_on_app(&on));
    assert_eq!(d.starter_of(5), None);
}

#[test]
fn session_displays_are_the_live_agent_displays_of_sessions() {
    let mut d = two_of_one_session();
    let snapshot = std::sync::Arc::new(std::sync::RwLock::new(SessionDisplaysMap::new()));
    d.bind_session_displays(snapshot.clone());
    let read = || snapshot.read().unwrap().clone();
    let expect = |all: &[(DisplayId, &str)]| {
        assert_eq!(
            read(),
            all.iter().map(|(id, s)| (*id, (*s).into())).collect()
        );
    };
    expect(&[(7, "s"), (8, "s"), (9, "t")]);
    d.add(20, "Peek".into(), DEFAULT_SIZE, None, ());
    d.end(8, EndReason::Finished);
    expect(&[(7, "s"), (9, "t")]);
    d.remove(9);
    expect(&[(7, "s")]);
}
