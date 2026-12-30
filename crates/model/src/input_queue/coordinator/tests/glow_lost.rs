//! What waited under the Red Glow never runs once the glow is lost, even
//! when it covers every screen again a moment later.

use serde_json::json;

use super::*;
use crate::autonomy::{Busy, ModeWait};
use crate::glow::place::{ASLEEP, DROPPED, NOT_ON_TARGET, NOT_SHOWN, SCREENS_CHANGED, is_lost};
use crate::model::Rect;
use crate::popup_hold::Transient;

/// Three sessions with a request each, in a grant the user allowed (Ask) or
/// the mode opened.
fn granted(mode: Mode) -> (InputQueue, Vec<(Owner, RequestId)>) {
    set_mode(mode);
    let (mut input, a, b) = two();
    let first = submit(&mut input, &a, "one", "Drag", Some(plan(1.0)));
    let second = submit(&mut input, &b, "one", "Drag", Some(plan(2.0)));
    let c = reg(&mut input, 3, 3);
    let third = submit(&mut input, &c, "one", "Drag", Some(plan(3.0)));
    if mode == Mode::Ask {
        approve(&mut input);
    } else {
        assert!(input.open_by_mode(mode));
    }
    assert!(input.queue.grant().is_some());
    (input, vec![(a, first), (b, second), (c, third)])
}

fn assert_dropped(input: &InputQueue, owner: &Owner, id: RequestId) {
    let r = req_status(input, owner, id);
    assert_eq!(r["state"], "stopped", "{r}");
    assert_eq!(r["failure"], DROPPED, "{r}");
    assert_eq!(r["sent"], false);
}

/// The glow covers every screen again: nothing left runs, asks or reopens
/// a grant by itself.
fn assert_nothing_comes_back(input: &mut InputQueue) {
    settle(input);
    assert!(input.queue.grant().is_none());
    input.set_mode_wait(None);
    assert!(!input.mode_wanted());
    let mode = (input.gate.mode)();
    assert!(!input.open_by_mode(mode));
    let approval = input.queue.approval();
    assert!(!input.approve(approval));
    assert!(input.start_loan().is_none());
}

#[test]
fn every_request_of_a_grant_that_lost_the_glow_is_over() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        let (mut input, asked) = granted(mode);
        // One whose call has left is still allowed.
        leave(&mut input, asked[2].1);
        input.glow_lost();
        for (owner, id) in &asked {
            assert_dropped(&input, owner, *id);
        }
        assert_nothing_comes_back(&mut input);

        // A retry reads what came of it. Once read, the same action is new.
        let (owner, old) = &asked[0];
        let retried = submit(&mut input, owner, "one", "Drag", Some(plan(1.0)));
        assert_eq!(retried, *old);
        assert_dropped(&input, owner, retried);
        assert_nothing_comes_back(&mut input);
        leave(&mut input, *old);
        input.read_submission(*old);
        let again = submit(&mut input, owner, "one", "Drag", Some(plan(1.0)));
        assert_ne!(again, *old);
        if mode == Mode::Ask {
            assert!(input.start_loan().is_none(), "it needs its own Allow");
            approve(&mut input);
        } else {
            assert!(input.open_by_mode(mode));
        }
        run_loan(&mut input, again);
        assert_eq!(state(&input, owner, again), "completed");
    }
}

#[test]
fn a_running_loan_says_that_the_glow_went() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        let (mut input, asked) = granted(mode);
        assert_eq!(start_id(&mut input), Some(asked[0].1));
        input.glow_lost();
        assert!(!input.loan_ok.load(Ordering::Relaxed));
        input.finish_loan(asked[0].1, Some("the loan was cancelled".into()), true);
        let r = req_status(&input, &asked[0].0, asked[0].1);
        assert_eq!((&r["state"], &r["sent"]), (&json!("stopped"), &json!(true)));
        assert_eq!(r["failure"], NOT_SHOWN);
        for (owner, id) in &asked[1..] {
            assert_dropped(&input, owner, *id);
        }
        assert!(input.ending().is_some_and(|end| end.restore));
        assert_nothing_comes_back(&mut input);
    }
}

/// The loan's own look right before an event can see the glow lost and back
/// before the shell looks at all.
#[test]
fn a_loan_that_found_the_glow_lost_takes_the_rest_along() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        for why in [ASLEEP, SCREENS_CHANGED, NOT_SHOWN] {
            assert!(is_lost(why));
            let (mut input, asked) = granted(mode);
            assert_eq!(start_id(&mut input), Some(asked[0].1));
            input.finish_loan(asked[0].1, Some(why.into()), false);
            let r = req_status(&input, &asked[0].0, asked[0].1);
            assert_eq!(r["failure"], why);
            for (owner, id) in &asked[1..] {
                assert_dropped(&input, owner, *id);
            }
            assert_nothing_comes_back(&mut input);
        }
        for why in [NOT_ON_TARGET, "the window moved"] {
            assert!(!is_lost(why));
            let (mut input, asked) = granted(mode);
            assert_eq!(start_id(&mut input), Some(asked[0].1));
            input.finish_loan(asked[0].1, Some(why.into()), false);
            run_loan(&mut input, asked[1].1);
            run_loan(&mut input, asked[2].1);
        }
    }
}

#[test]
fn a_popup_hold_and_its_next_click_end_with_the_glow() {
    let menu = Transient {
        window: 77,
        bounds: Rect::new(300.0, 150.0, 240.0, 180.0),
    };
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        let (mut input, a) = one();
        let right = click_plan(7, None, 8, "right_click", "Chat");
        let open = submit(&mut input, &a, "open", "Menu", Some(right));
        assert!(input.open_by_mode(mode));
        assert_eq!(start_id(&mut input), Some(open));
        assert!(input.popup_opened(open, 7, menu));
        input.finish_loan(open, None, true);
        let pick = click_plan(7, Some(7), 7, "left_click", "Chat");
        let choose = submit(&mut input, &a, "pick", "Item", Some(pick));
        input.glow_lost();
        assert!(input.queue.popup_hold().is_none());
        assert_eq!(state(&input, &a, open), "completed");
        assert_dropped(&input, &a, choose);
        assert!(input.ending().is_some_and(|end| end.restore));
        assert_nothing_comes_back(&mut input);
    }
}

/// A request the user has not answered runs only on a new Allow, so it can
/// wait for one, and so can one that waits for the user's hands.
#[test]
fn what_the_glow_never_let_through_waits_on() {
    set_mode(Mode::Yolo);
    let (mut input, a, b) = two();
    protect(&[1]);
    let asks = submit(&mut input, &b, "asks", "Drag", Some(plan(2.0)));
    protect(&[]);
    let runs = submit(&mut input, &a, "runs", "Drag", Some(plan(1.0)));
    assert!(input.open_by_mode(Mode::Yolo));
    input.glow_lost();
    assert_dropped(&input, &a, runs);
    assert_eq!(state(&input, &b, asks), "queued");
    settle(&mut input);
    assert!(input.asks(asks));
    assert!(!input.open_by_mode(Mode::Yolo));
    approve(&mut input);
    run_loan(&mut input, asks);

    let (mut input, a) = one();
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(id);
    input.set_mode_wait(Some(ModeWait::Hands(Busy::Active)));
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
    assert!(input.open_by_mode(Mode::Yolo));
    run_loan(&mut input, id);
}
