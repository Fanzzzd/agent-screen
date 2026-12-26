use super::*;

const D: DisplayId = 1;
const OWN: Rect = Rect::new(8128.0, -2240.0, 1280.0, 800.0);

#[expect(
    clippy::unnecessary_wraps,
    reason = "call sites pass the Option the API takes"
)]
fn at(x: f64, y: f64) -> Option<Rect> {
    Some(Rect::new(x, y, 600.0, 400.0))
}

const MAIN: Rect = Rect::new(0.0, 0.0, 2560.0, 1440.0);

/// A display left of the main one and one above it.
const LEFT: Rect = Rect::new(-1280.0, 200.0, 1280.0, 800.0);
const ABOVE: Rect = Rect::new(-500.0, -1117.0, 1728.0, 1117.0);

#[test]
fn a_window_with_30_points_showing_is_stranded() {
    // The report: 1200 by 720 at y=-690, its bottom 30 points over
    // the main display's top edge.
    let frame = Rect::new(681.0, -690.0, 1200.0, 720.0);
    assert!(stranded(frame, &[MAIN, OWN]));
}

#[test]
fn a_window_half_showing_at_a_right_edge_is_not_stranded() {
    // Parked by the user: 500 of 1200 points still on the screen.
    let frame = Rect::new(2060.0, 300.0, 1200.0, 720.0);
    assert!(!stranded(frame, &[MAIN, OWN]));
    // On its own display, and wholly on the user's screen.
    assert!(!stranded(
        Rect::new(8168.0, -2200.0, 1200.0, 720.0),
        &[MAIN, OWN]
    ));
    assert!(!stranded(
        Rect::new(400.0, 300.0, 1200.0, 720.0),
        &[MAIN, OWN]
    ));
}

#[test]
fn a_window_off_every_display_is_stranded() {
    assert!(stranded(
        Rect::new(3000.0, -900.0, 1200.0, 720.0),
        &[MAIN, OWN]
    ));
    // Touching an edge shows nothing.
    assert!(stranded(Rect::new(2560.0, 0.0, 1200.0, 720.0), &[MAIN]));
}

#[test]
fn what_shows_on_two_displays_counts_together() {
    // 60 points on each side of the edge between the left display and
    // the main one: 120 wide in all.
    let frame = Rect::new(-60.0, 300.0, 120.0, 400.0);
    assert!(!stranded(frame, &[LEFT, MAIN]));
    assert!(stranded(frame, &[MAIN]));
}

#[test]
fn displays_left_of_and_above_the_main_one_count() {
    // Wholly on the display above, at negative coordinates.
    assert!(!stranded(
        Rect::new(-400.0, -1000.0, 1200.0, 720.0),
        &[MAIN, ABOVE]
    ));
    // Past the left display's left edge with 30 points showing.
    assert!(stranded(
        Rect::new(-2450.0, 300.0, 1200.0, 720.0),
        &[MAIN, LEFT]
    ));
    // The display above shows a good part of a window over the main
    // display's top edge, which alone shows 30 points.
    let frame = Rect::new(681.0, -690.0, 1200.0, 720.0);
    assert!(!stranded(frame, &[MAIN, ABOVE]));
}

#[test]
fn with_no_display_online_every_window_is_stranded() {
    assert!(stranded(Rect::new(0.0, 0.0, 100.0, 100.0), &[]));
}

#[test]
fn a_window_on_its_own_display_is_home() {
    assert_eq!(place(at(8300.0, -2100.0), OWN, &[MAIN]), Place::Home);
}

#[test]
fn a_window_on_another_display_of_the_app_is_off() {
    // Another session's display, a spare or a twin, right of its own:
    // the agent moving a window there would have moved its record.
    assert_eq!(place(at(9500.0, -2100.0), OWN, &[MAIN]), Place::Off);
}

#[test]
fn a_window_on_a_users_screen_is_there_and_one_on_no_display_is_off() {
    assert_eq!(place(at(400.0, 300.0), OWN, &[MAIN, LEFT]), Place::Users);
    assert_eq!(place(at(-900.0, 300.0), OWN, &[MAIN, LEFT]), Place::Users);
    assert_eq!(place(at(-90000.0, 0.0), OWN, &[MAIN, LEFT]), Place::Off);
    // Half over the main screen's edge, its center past it.
    assert_eq!(place(at(2400.0, 300.0), OWN, &[MAIN]), Place::Off);
}

#[test]
fn a_window_in_no_list_is_gone() {
    assert_eq!(place(None, OWN, &[MAIN]), Place::Gone);
}

#[test]
fn a_window_that_stays_home_is_left_alone() {
    let mut r = Regather::new();
    for pass in 0..PASSES_MS.len() {
        assert_eq!(r.step(1, D, Place::Home, false), Step::Stay);
        assert!(r.runs(pass + 1) || pass + 1 == PASSES_MS.len());
    }
    assert!(!r.runs(PASSES_MS.len()));
}

/// The run of #291 before the fix: the one move failed, and the
/// window stayed off. Now it is tried `MAX_TRIES` times and checked
/// once more before it goes to the user's screen.
#[test]
fn a_put_back_that_fails_is_tried_again_each_pass() {
    let mut r = Regather::new();
    for n in 1..=MAX_TRIES {
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.tries(7, D), n);
    }
    assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
    assert_eq!(r.tries(7, D), 0);
}

/// Home at every look and then where no one sees it: a fall, however
/// late, with every try, in passes past `PASSES_MS`.
#[test]
fn a_window_first_seen_off_in_the_last_pass_is_put_back_not_handed_over() {
    let mut r = Regather::new();
    let last = PASSES_MS.len() - 1;
    for _ in 0..last {
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    }
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    let mut pass = last + 1;
    while r.runs(pass) {
        match r.step(7, D, Place::Off, false) {
            Step::PutBack => {}
            Step::HandToUser => break,
            other => panic!("pass {pass}: {other:?}"),
        }
        pass += 1;
    }
    assert!(pass < MAX_PASSES, "it ran out of passes before its tries");
    assert!(!r.runs(pass + 1));
}

/// `placeheld`: Field opened on the display 1.6 s after the display was
/// made and was home at that change's looks at 2 and 5 s. Then Field
/// moved its window to the user's screen, and the looks at 11 and 12 s
/// put it back. Home since the change, it gets no put back, and after
/// a second look it has left.
#[test]
fn a_window_home_after_the_change_that_goes_off_left_on_its_own() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.tries(7, D), 0);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    // Said once: its record is marked, and it is left alone from then
    // on.
    for _ in 0..MAX_PASSES {
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    }
    assert_eq!(r.tries(7, D), 0);
    assert!(!r.runs(PASSES_MS.len()));
}

#[test]
fn a_window_off_at_the_last_pass_gets_the_look_that_says_it_left() {
    let mut r = Regather::new();
    let last = PASSES_MS.len() - 1;
    for _ in 0..last {
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    }
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert!(r.runs(last + 1), "one more look");
    assert_eq!(wait_before(last + 1), EXTRA_PASS_MS);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    assert!(!r.runs(last + 2));
}

/// On the user's screen for one look only, as when its app shows it
/// there and brings it back: it never left.
#[test]
fn a_window_off_for_one_look_and_home_again_did_not_leave() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

/// The #291 guarantee: a newer display change starts a new regather,
/// and a window that falls off with that change is put back, though
/// the regather before saw it home.
#[test]
fn a_window_that_falls_off_as_the_displays_change_again_is_put_back() {
    let mut first = Regather::new();
    assert_eq!(first.step(7, D, Place::Home, false), Step::Stay);
    // The spare's display change drops it; its regather starts fresh.
    assert_eq!(first.step(7, D, Place::Users, false), Step::Stay);
    let mut second = Regather::new();
    assert_eq!(second.step(7, D, Place::Users, false), Step::PutBack);
    second.after_put_back(7, D, Place::Home);
    assert_eq!(second.step(7, D, Place::Home, false), Step::Back);
}

/// Field after SIGUSR2, or UTM: off when the displays change, put back
/// once, and moved away again by its app 300 ms later. The move
/// landed, so the regather doesn't fight the app with three more.
#[test]
fn a_put_back_that_landed_and_was_undone_is_not_tried_again() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Users, false), Step::PutBack);
    r.after_put_back(7, D, Place::Home);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert!(r.runs(PASSES_MS.len()), "a second look is due");
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    assert_eq!(r.tries(7, D), 0);
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

/// The run of #291: the move answered but the window stayed off. A
/// look right after it that finds the window off changes nothing.
#[test]
fn a_put_back_that_did_not_land_is_tried_again() {
    let mut r = Regather::new();
    for n in 1..=MAX_TRIES {
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        r.after_put_back(7, D, Place::Off);
        assert_eq!(r.tries(7, D), n);
    }
    assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
}

/// A stray from before: its record says it left on its own, so the
/// next display change's regather leaves it on the user's screen.
#[test]
fn a_window_marked_as_left_is_left_alone_by_the_next_regather() {
    let mut r = Regather::new();
    for _ in 0..MAX_PASSES {
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    }
    assert_eq!(r.tries(7, D), 0);
    assert!(!r.runs(PASSES_MS.len()));
    // The other window still falls off and is put back.
    assert_eq!(r.step(8, D, Place::Users, false), Step::PutBack);
}

/// Its app brought it home: the mark goes, and it is watched as any
/// window again.
#[test]
fn a_marked_window_that_is_home_again_loses_the_mark() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    assert_eq!(r.step(7, D, Place::Home, true), Step::Returned);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    // Home since the change: off again is its own doing once more.
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
}

/// Apps and users move windows to a user's screen. On a spare, a twin,
/// another session's display or no display, no one sees the window:
/// it fell there, though it was home since the change or is marked.
#[test]
fn a_window_where_no_one_sees_it_is_put_back_whatever_was_seen_before() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    r.after_put_back(7, D, Place::Off);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Back);
    // On the user's screen and then gone from it to a spare.
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    // The marked one: left on the user's screen, fetched from a spare.
    assert_eq!(r.step(8, D, Place::Users, true), Step::Stay);
    assert_eq!(r.step(8, D, Place::Off, true), Step::PutBack);
    r.after_put_back(8, D, Place::Home);
    assert_eq!(r.step(8, D, Place::Home, true), Step::Returned);
}

/// A marked window fetched from a spare, which its app moves to the
/// user's screen again at once: the put back is settled, and no extra
/// pass waits for a check of it.
#[test]
fn a_marked_window_fetched_and_moved_away_again_keeps_no_pass_running() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Off, true), Step::PutBack);
    r.after_put_back(7, D, Place::Home);
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    assert_eq!(r.tries(7, D), 0);
    assert!(!r.runs(PASSES_MS.len()));
    // Off again, it has every try.
    for _ in 0..MAX_TRIES {
        assert_eq!(r.step(7, D, Place::Off, true), Step::PutBack);
    }
}

/// On the user's screen, then on a spare, then on the user's screen
/// again after its put back: those two looks aren't in a row, and only
/// the next one says it left.
#[test]
fn a_fall_between_two_looks_on_the_users_screen_starts_the_count_over() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    r.after_put_back(7, D, Place::Home);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert!(r.runs(MAX_PASSES - 1), "a second look is due");
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
}

/// Seen on the user's screen once, then off through every try and a
/// return that isn't confirmed: nothing more is due, and the regather
/// ends.
#[test]
fn a_window_seen_away_and_then_stuck_off_keeps_no_pass_running() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    for _ in 0..MAX_TRIES {
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    }
    assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
    assert!(!r.handed(7, D, false));
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

/// A placement drops the mark while a regather runs (`Display::claim`).
/// The window is watched as any other from the next look on: moved away
/// by its app again, it is marked again in the same regather.
#[test]
fn a_mark_dropped_mid_regather_can_be_made_again() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

/// A placement that fails puts the mark back on the record
/// (`Displays::restore_record_on_if`): the window is left alone again,
/// though this regather saw it unmarked and off for a look.
#[test]
fn a_mark_put_back_mid_regather_is_heeded_at_the_next_look() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    // Claimed and not yet moved: the regather helps the placement.
    assert_eq!(r.step(7, D, Place::Users, false), Step::PutBack);
    r.after_put_back(7, D, Place::Home);
    // Its app won, and the record is as before.
    for _ in 0..MAX_PASSES {
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
    }
    assert!(!r.runs(PASSES_MS.len()));
}

#[test]
fn a_marked_window_that_closed_vanishes_as_any_other() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Gone, true), Step::Stay);
    assert_eq!(r.step(7, D, Place::Gone, true), Step::Vanished);
}

#[test]
fn a_window_that_left_and_then_closed_vanishes() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Gone, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Gone, false), Step::Vanished);
}

#[test]
fn a_window_put_back_is_noted_once_it_is_home() {
    let mut r = Regather::new();
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Back);
    assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

#[test]
fn a_window_that_isnt_confirmed_returned_keeps_its_record_and_is_left_alone() {
    let mut r = Regather::new();
    for _ in 0..MAX_TRIES {
        r.step(7, D, Place::Off, false);
    }
    assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
    assert!(!r.handed(7, D, false), "the record stays");
    assert_eq!(r.step(7, D, Place::Off, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Gone, false), Step::Stay);
    assert!(!r.runs(PASSES_MS.len()));
}

#[test]
fn a_window_confirmed_returned_loses_its_record() {
    let mut r = Regather::new();
    assert!(r.handed(7, D, true));
}

#[test]
fn a_window_missing_from_one_pass_only_is_kept() {
    // WindowServer's list may skip a window mid-reconfiguration.
    let mut r = Regather::new();
    assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
    assert!(r.runs(MAX_PASSES - 1), "a second look is due");
    assert_eq!(r.step(3, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
    assert_eq!(r.step(3, D, Place::Home, false), Step::Stay);
}

#[test]
fn a_window_missing_two_passes_in_a_row_vanished_once() {
    let mut r = Regather::new();
    assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
    assert_eq!(r.step(3, D, Place::Gone, false), Step::Vanished);
    assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
}

#[test]
fn a_window_that_vanished_after_falling_off_is_not_handed_over() {
    let mut r = Regather::new();
    assert_eq!(r.step(5, D, Place::Off, false), Step::PutBack);
    assert_eq!(r.step(5, D, Place::Gone, false), Step::Stay);
    assert_eq!(r.step(5, D, Place::Gone, false), Step::Vanished);
    assert_eq!(r.tries(5, D), 0);
    assert_eq!(r.step(5, D, Place::Gone, false), Step::Stay);
}

#[test]
fn windows_are_judged_apart() {
    let mut r = Regather::new();
    assert_eq!(r.step(1, D, Place::Off, false), Step::PutBack);
    assert_eq!(r.step(2, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(1, D, Place::Home, false), Step::Back);
    assert_eq!(r.step(2, D, Place::Home, false), Step::Stay);
}

#[test]
fn a_window_no_longer_recorded_keeps_no_pass_running() {
    let mut r = Regather::new();
    r.step(1, D, Place::Off, false);
    r.step(2, D, Place::Gone, false);
    assert!(r.runs(PASSES_MS.len()));
    r.retain(&[(3, D)]);
    assert!(!r.runs(PASSES_MS.len()));
    assert_eq!(r.tries(1, D), 0);
}

/// Its record moved to display 2 meanwhile, as the agent moving it
/// does: it gets every try there, not a hand-over with none. What was
/// seen of it on display 1 says nothing of it there.
#[test]
fn a_window_whose_record_moved_gets_fresh_tries_on_its_new_display() {
    let mut r = Regather::new();
    for _ in 0..MAX_TRIES {
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
    }
    r.retain(&[(7, 2)]);
    assert_eq!(r.tries(7, D), 0);
    assert_eq!(r.step(7, 2, Place::Off, false), Step::PutBack);
    assert_eq!(r.tries(7, 2), 1);
    // Home on display 1 and then moved by the agent to display 2,
    // where it has yet to land on the user's screen: a fall there.
    assert_eq!(r.step(8, D, Place::Home, false), Step::Stay);
    assert_eq!(r.step(8, 2, Place::Users, false), Step::PutBack);
}

#[test]
fn a_record_moved_without_a_retain_between_still_starts_over() {
    let mut r = Regather::new();
    for _ in 0..MAX_TRIES {
        r.step(7, D, Place::Off, false);
    }
    assert_eq!(r.step(7, 2, Place::Off, false), Step::PutBack);
}

#[test]
fn passes_stop_at_the_cap() {
    let mut r = Regather::new();
    r.step(1, D, Place::Off, false);
    assert!(r.runs(MAX_PASSES - 1));
    assert!(!r.runs(MAX_PASSES));
    assert_eq!(wait_before(0), PASSES_MS[0]);
    assert_eq!(wait_before(PASSES_MS.len()), EXTRA_PASS_MS);
}

#[test]
fn a_window_the_user_may_have_dragged_as_the_displays_changed_stays_there() {
    let mut r = Regather::new();
    r.user_may_have_moved(7, D);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
    assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    // One that fell where no one sees it is put back all the same.
    let mut r = Regather::new();
    r.user_may_have_moved(7, D);
    assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
}
