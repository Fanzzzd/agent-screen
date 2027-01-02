//! What an action takes over from the one before it (`LateScan::following`).

use super::super::LateScan;
use core::time::Duration;

#[test]
fn a_window_that_shows_between_two_actions_is_still_the_agents() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    let mut first = LateScan::new(acted, [5]);
    first.observe(at(100), [5, 7]);
    first.decide([7]);
    // 9 showed at 180 ms, after the first action's look and before the
    // second action read what was there.
    let mut second = LateScan::new(at(200), [5, 7, 9]).following(&first);
    second.observe(at(300), [5, 7, 9]);
    assert_eq!(second.undecided([5, 7, 9]), [9]);
    assert!(second.may_adopt(9) && !second.may_adopt(7) && !second.may_adopt(5));
    // The user's press 2.9 s before the first action still counts.
    assert_eq!(second.since(9), acted);
    // Past the first action's time, the window may be the user's.
    let mut late = LateScan::new(at(3100), [5, 7, 9]).following(&first);
    late.observe(at(3200), [5, 7, 9]);
    assert!(!late.may_adopt(9));
}

#[test]
fn a_window_no_look_decides_leaves_later_windows_their_own_start() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    // 9 is another app's window, which no look ever decides.
    let first = LateScan::new(acted, [5]);
    let second = LateScan::new(at(2000), [5, 9]).following(&first);
    let mut third = LateScan::new(at(2900), [5, 9, 11]).following(&second);
    third.observe(at(3000), [5, 9, 11, 13]);
    assert_eq!(
        [9, 11, 13].map(|id| third.since(id)),
        [acted, at(2000), at(2900)]
    );
    // Past its own action's time 9 is no longer carried, and 11 still is.
    let mut fourth = LateScan::new(at(4000), [5, 9, 11, 13]).following(&third);
    fourth.observe(at(4100), [5, 9, 11, 13]);
    assert!(!fourth.may_adopt(9) && fourth.may_adopt(11));
    assert_eq!(fourth.since(11), at(2000));
}

#[test]
fn a_carried_window_keeps_its_own_actions_deadline() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    let mut first = LateScan::new(acted, [5]);
    first.observe(at(2950), [5, 7]);
    // The next action starts before the first one's last look: 7 showed in
    // time, and 9, made but still hidden, didn't.
    let mut second = LateScan::new(at(3050), [5, 7, 9]).following(&first);
    second.observe(at(3100), [5, 7, 9, 11]);
    assert_eq!(
        [7, 9, 11].map(|id| second.may_adopt(id)),
        [true, false, true]
    );
    // 9 is there as an action starts in time, and shows too late.
    let mut second = LateScan::new(at(2900), [5, 7, 9]).following(&first);
    second.observe(at(4000), [5, 7, 9, 11]);
    assert_eq!(
        [7, 9, 11].map(|id| second.may_adopt(id)),
        [true, false, true]
    );
    // Past the first action's last look, nothing of it is left.
    let late = LateScan::new(at(3300), [5, 7]).following(&first);
    assert!(!late.may_adopt(7));
}

#[test]
fn a_window_whose_move_a_newer_action_stops_is_carried() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    let mut first = LateScan::new(acted, [5]);
    first.observe(at(100), [5, 7, 9]);
    first.start_moving([7, 9]);
    assert!(!first.may_adopt(9), "another look of the same action");
    first.stop_moving(7);
    // The first action's look came late, and its moves later still.
    let second = LateScan::new(at(4000), [5, 7, 9]).following(&first);
    assert!(second.may_adopt(9) && !second.may_adopt(7));
    assert_eq!(second.since(9), acted);
}
