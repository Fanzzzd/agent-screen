use super::super::{BeforeChange, MAX_PUT_BACKS, ReparkState, Seen};
use crate::model::{DisplayId, Rect, WindowTarget};

const OURS: DisplayId = 10;
const USERS: DisplayId = 1;
const PARKED: Rect = Rect::new(1512., -3140., 2560., 1440.);
const MOVED: Rect = Rect::new(5512., -2240., 2560., 1440.);
const MAIN: Rect = Rect::new(0., 0., 1512., 982.);
const MONITOR: Rect = Rect::new(1512., 0., 2560., 1440.);
const PLACED: Rect = Rect::new(1712., -3040., 1200., 900.);
const CLAMPED: Rect = Rect::new(40., 60., 800., 600.);
const BACK: Rect = Rect::new(5712., -2140., 1200., 900.);

fn window(window_id: u32) -> WindowTarget {
    WindowTarget { pid: 7, window_id }
}

fn before(windows: &[(WindowTarget, Rect)]) -> BeforeChange {
    BeforeChange::new(
        &[(USERS, MAIN, false), (OURS, PARKED, true)],
        windows.iter().copied(),
    )
}

fn seen(owner: Option<DisplayId>) -> Seen {
    Seen {
        target: window(1),
        frame: CLAMPED,
        owner,
        stays_away: false,
    }
}

fn dests(before: &mut BeforeChange, seen: Seen, user_moved: bool) -> Vec<Rect> {
    before
        .bounced(&[(OURS, MOVED)], &[MAIN, MONITOR], [seen], user_moved)
        .iter()
        .map(|b| b.dest)
        .collect()
}

#[test]
fn a_window_its_app_moved_away_goes_back_to_its_place_and_size() {
    for owner in [None, Some(OURS)] {
        let mut before = before(&[(window(1), PLACED)]);
        assert_eq!(dests(&mut before, seen(owner), false), [BACK]);
    }
}

#[test]
fn a_window_that_hung_over_the_edge_goes_back_as_it_was() {
    let over = Rect::new(PARKED.x + PARKED.width - 500., PARKED.y + 40., 600., 900.);
    let back = over.offset(MOVED.x - PARKED.x, MOVED.y - PARKED.y);
    assert_eq!(
        dests(&mut before(&[(window(1), over)]), seen(None), false),
        [back]
    );
}

/// A display that moves less than its size leaves the window over its old
/// area, as when a lid opens (#796).
#[test]
fn only_a_window_macos_left_behind_still_has_to_follow_its_display() {
    let nudged = PARKED.offset(-416., -100.);
    let before = before(&[(window(1), PLACED)]);
    let at = |target, frame| Seen {
        target,
        frame,
        ..seen(Some(OURS))
    };
    let went_along = |frame, area| before.went_along(&at(window(1), frame), &[(OURS, area)]);
    assert!(went_along(PLACED.offset(-416., -100.), nudged));
    assert!(!went_along(PLACED, nudged));
    // The display went there and back within one change.
    let mut state = ReparkState::default();
    state.note_adopted(OURS, nudged);
    assert!(state.has_moved(OURS, &PARKED) && went_along(PLACED, PARKED));
    // Opened too late to be noted.
    for owner in [None, Some(OURS)] {
        let late = |frame| Seen {
            owner,
            ..at(window(2), frame)
        };
        assert!(before.went_along(&late(PLACED), &[(OURS, PARKED)]));
        assert!(!before.went_along(&late(CLAMPED), &[(OURS, PARKED)]));
    }
    // On a neighbor that stayed, it may still have to follow its own display.
    assert!(!state.has_moved(OURS, &nudged));
}

#[test]
fn a_window_on_the_users_screen_before_the_change_stays() {
    let mut before = before(&[(window(1), Rect::new(200., 200., 600., 400.))]);
    assert!(dests(&mut before, seen(None), false).is_empty());
}

#[test]
fn a_later_look_adds_windows_but_moves_no_known_one() {
    let mut at_rest = before(&[(window(1), PLACED)]);
    at_rest.add_missing(before(&[
        (window(1), PLACED.offset(500., 0.)),
        (window(2), PLACED),
    ]));
    assert_eq!(dests(&mut at_rest, seen(None), false), [BACK]);
    let second = Seen {
        target: window(2),
        ..seen(None)
    };
    assert_eq!(dests(&mut at_rest, second, false), [BACK]);
}

#[test]
fn a_window_that_is_the_users_or_left_on_its_own_stays() {
    let mut before = before(&[(window(1), PLACED)]);
    for owner in [None, Some(OURS)] {
        let away = Seen {
            stays_away: true,
            ..seen(owner)
        };
        assert!(dests(&mut before, away, false).is_empty());
    }
}

#[test]
fn only_a_window_the_display_still_holds_follows_it_off_the_users_screen() {
    let ours = seen(Some(OURS));
    let left = Seen {
        stays_away: true,
        ..ours
    };
    assert!(ours.follows_display(true, false, false));
    assert!(!ours.follows_display(true, false, true));
    assert!(!left.follows_display(true, false, false));
    assert!(!left.follows_display(true, true, false));
    assert!(!seen(None).follows_display(true, false, false));
    assert!(seen(None).follows_display(true, true, false));
    // Off the users' screens it is still on the display's old spot.
    assert!(left.follows_display(false, false, true));
}

#[test]
fn a_window_on_the_users_screen_before_the_change_is_the_users_move() {
    let known = before(&[(window(1), CLAMPED)]);
    assert!(known.may_be_users_move(window(1), Some(&CLAMPED), false));
    // One seen there only once the change began may be there by its app.
    let mut late = before(&[]);
    late.add_missing(known);
    assert!(!late.may_be_users_move(window(1), Some(&CLAMPED), false));
    assert!(late.may_be_users_move(window(1), Some(&CLAMPED), true));
}

#[test]
fn what_was_the_users_outlasts_where_windows_were() {
    let mut before = before(&[(window(1), PLACED), (window(2), CLAMPED)]);
    before.forget_spots();
    assert!(!before.may_be_users_move(window(1), Some(&CLAMPED), false));
    assert!(before.may_be_users_move(window(1), Some(&CLAMPED), true));
    assert!(before.may_be_users_move(window(2), Some(&CLAMPED), false));
}

#[test]
fn a_window_that_left_on_its_own_stays_though_nobody_touched_anything() {
    let mut before = before(&[(window(1), PLACED)]);
    assert!(!before.may_be_users_move(window(1), Some(&CLAMPED), false));
    before.leave_with_user(window(1));
    assert!(before.may_be_users_move(window(1), Some(&CLAMPED), false));
}

#[test]
fn no_window_goes_back_once_the_user_may_have_moved_it() {
    let mut before = before(&[(window(1), PLACED)]);
    assert!(dests(&mut before, seen(None), true).is_empty());
    assert!(dests(&mut before, seen(Some(OURS)), true).is_empty());
}

#[test]
fn a_monitor_that_comes_under_a_window_sends_it_on_whatever_the_user_touched() {
    // The new monitor covers the display's old spot (#787).
    let over = Rect::new(1512., -3140., 2560., 4580.);
    let mut before = before(&[(window(1), PLACED)]);
    let unmoved = Seen {
        frame: PLACED,
        ..seen(None)
    };
    assert!(!before.may_be_users_move(window(1), Some(&PLACED), true));
    assert!(before.may_be_users_move(window(1), Some(&CLAMPED), true));
    assert!(!before.may_be_users_move(window(1), Some(&CLAMPED), false));
    assert!(before.may_be_users_move(window(1), None, true));
    assert!(!before.may_be_users_move(window(1), None, false));
    let bounced = before.bounced(&[(OURS, MOVED)], &[MAIN, over], [unmoved], true);
    assert_eq!(bounced[0].dest, BACK);
    let left = Seen {
        stays_away: true,
        ..unmoved
    };
    assert!(
        before
            .bounced(&[(OURS, MOVED)], &[MAIN, over], [left], false)
            .is_empty()
    );
}

#[test]
fn a_display_that_ends_where_it_was_gets_its_window_back_and_leaves_the_rest() {
    // macOS moved the display away and Agent Screen parked it back (#787).
    let at_home = window(2);
    let mut before = before(&[(window(1), PLACED), (at_home, PLACED)]);
    let there = Seen {
        target: at_home,
        frame: PLACED,
        ..seen(None)
    };
    let bounced = before.bounced(&[(OURS, PARKED)], &[MAIN], [seen(None), there], false);
    assert_eq!(bounced.len(), 1);
    assert_eq!((bounced[0].target, bounced[0].dest), (window(1), PLACED));
}

#[test]
fn a_display_parked_where_another_was_keeps_each_window_with_its_own() {
    // 10 moves to 20's old spot as 20 moves on (#787).
    let next = PARKED.offset(2560., 0.);
    let last = PARKED.offset(5120., 0.);
    let mut before = BeforeChange::new(
        &[(USERS, MAIN, false), (OURS, PARKED, true), (20, next, true)],
        [(window(1), PLACED), (window(2), PLACED.offset(2560., 0.))],
    );
    let second = Seen {
        target: window(2),
        ..seen(None)
    };
    let bounced = before.bounced(
        &[(OURS, next), (20, last)],
        &[MAIN],
        [seen(None), second],
        false,
    );
    let dests: Vec<_> = bounced.iter().map(|b| (b.display, b.dest)).collect();
    assert_eq!(
        dests,
        [
            (OURS, PLACED.offset(2560., 0.)),
            (20, PLACED.offset(5120., 0.))
        ]
    );
}

#[test]
fn a_window_still_on_an_agent_display_or_recorded_on_another_stays() {
    let mut before = before(&[(window(1), PLACED)]);
    let there = Seen {
        frame: BACK.offset(300., 0.),
        ..seen(None)
    };
    assert!(dests(&mut before, there, false).is_empty());
    assert!(dests(&mut before, seen(Some(11)), false).is_empty());
}

#[test]
fn another_app_with_a_reused_window_id_stays() {
    let mut before = before(&[(window(1), PLACED)]);
    let other = Seen {
        target: WindowTarget {
            pid: 8,
            window_id: 1,
        },
        ..seen(None)
    };
    assert!(dests(&mut before, other, false).is_empty());
}

#[test]
fn an_app_that_keeps_moving_its_window_away_has_it() {
    let mut before = before(&[(window(1), PLACED)]);
    for _ in 0..MAX_PUT_BACKS {
        assert_eq!(dests(&mut before, seen(None), false), [BACK]);
    }
    assert!(dests(&mut before, seen(None), false).is_empty());
}

#[test]
fn a_window_its_app_shrank_as_it_was_put_back_gets_its_size_back() {
    let mut before = before(&[(window(1), PLACED)]);
    let shrunk = Seen {
        frame: Rect::new(BACK.x, BACK.y, 800., 600.),
        ..seen(Some(OURS))
    };
    // Resized where it was, with no put back: its app's or the agent's say.
    assert!(dests(&mut before, shrunk, false).is_empty());
    assert_eq!(dests(&mut before, seen(Some(OURS)), false), [BACK]);
    assert_eq!(dests(&mut before, shrunk, false), [BACK]);
    let whole = Seen {
        frame: BACK,
        ..shrunk
    };
    assert!(dests(&mut before, whole, false).is_empty());
}

#[test]
fn a_put_back_a_slow_app_missed_is_retried_from_the_same_spot() {
    let mut before = before(&[(window(1), PLACED)]);
    let bounced = before.bounced(&[(OURS, MOVED)], &[MAIN], [seen(None)], false);
    let mut repark = ReparkState::default();
    repark.note_adopted(OURS, MOVED);
    let (pass, _) = repark.begin(&[OURS]).unwrap();
    assert_eq!(repark.plan_put_backs(pass, &bounced), [(window(1), BACK)]);
    repark.finish_with_failures(pass, &[window(1)]);
    assert!(repark.is_pending(1));

    let settled = [(OURS, MOVED)];
    let (pass, _) = repark.begin(&[OURS]).unwrap();
    let there = [(window(1), CLAMPED, None)];
    let (retried, _) = repark.plan_shifts(pass, &[OURS], &settled, &[MAIN], &there);
    assert_eq!(retried, [(window(1), BACK)]);
    repark.finish_with_failures(pass, &[window(1)]);

    // Moved since, by the user or its app: it stays.
    let (pass, _) = repark.begin(&[OURS]).unwrap();
    let elsewhere = [(window(1), CLAMPED.offset(90., 0.), None)];
    let (retried, _) = repark.plan_shifts(pass, &[OURS], &settled, &[MAIN], &elsewhere);
    assert!(retried.is_empty());
}
