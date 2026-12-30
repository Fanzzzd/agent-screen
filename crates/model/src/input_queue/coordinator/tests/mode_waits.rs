//! What a request that waits for the Autonomy Mode says, and when its call
//! leaves.

use super::*;
use crate::autonomy::{Blocker, Busy, ModeWait};
use crate::input_queue::Seat;

/// How a call comes to wait again for a request.
type Again = fn(&mut InputQueue, &Owner, RequestId) -> Option<Seat>;

/// Where the glow can't show no wait helps, so a call leaves at once, and
/// its request runs only for a call that waits after it can.
#[test]
fn where_the_glow_cant_show_a_call_leaves_at_once_and_its_request_never_runs_late() {
    let modes = [Mode::Auto, Mode::Yolo];
    let blockers = [Blocker::NoUserScreen, Blocker::GlowUnproven];
    for (mode, blocker) in modes.into_iter().flat_map(|m| blockers.map(|b| (m, b))) {
        set_mode(mode);
        let (mut input, a) = one();
        let click = click_plan(1, None, 1, "left_click", "Editor");
        let id = submit(&mut input, &a, "click", "Click", Some(click));
        let mut seat = input.submitter_seat(id);

        // The user's hands can come to rest: the call keeps waiting.
        input.set_mode_wait(Some(ModeWait::Hands(Busy::Active)));
        assert!(input.wait_look(Some(id), true, &mut seat, false, false));

        input.set_mode_wait(Some(ModeWait::Blocked(blocker)));
        assert!(!input.wait_look(Some(id), true, &mut seat, false, false));
        let r = req_status(&input, &a, id);
        assert_eq!(r["state"], "queued");
        assert_eq!(r["waitingOn"], "detached");
        assert_eq!(r["lastWaitingOn"], blocker.waiting_on());
        assert!(r["timing"]["allowedAt"].is_null());

        // A screen is back: nothing runs for the call that left.
        input.set_mode_wait(None);
        assert!(!input.mode_wanted());
        assert!(!input.open_by_mode(mode));
        assert!(input.start_loan().is_none());

        let mut seat = input.attach(id);
        assert!(input.wait_look(Some(id), true, &mut seat, false, false));
        assert!(input.open_by_mode(mode));
        assert_eq!(start_id(&mut input), Some(id));
    }
}

/// The glow can show again before the call that waits looks: its request
/// still never runs for it. A wait that can help keeps its request.
#[test]
fn a_wait_that_ended_never_runs_even_before_its_call_has_left() {
    let ends = [Blocker::NoUserScreen, Blocker::GlowUnproven];
    let helps = [
        Blocker::Glow,
        Blocker::ArmedHold,
        Blocker::Observer,
        Blocker::Busy,
    ];
    let ends = ends.map(|b| (ModeWait::Blocked(b), true)).into_iter();
    let cases = ends
        .chain(helps.map(|b| (ModeWait::Blocked(b), false)))
        .chain([(ModeWait::Hands(Busy::Active), false)]);
    for (wait, ended) in cases {
        set_mode(Mode::Yolo);
        let (mut input, a) = one();
        let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
        let mut seat = input.submitter_seat(id);
        input.set_mode_wait(Some(wait));
        input.set_mode_wait(None);
        assert_eq!(input.mode_wanted(), !ended, "{wait:?}");
        assert_eq!(input.open_by_mode(Mode::Yolo), !ended, "{wait:?}");
        if ended {
            assert!(input.start_loan().is_none(), "{wait:?}");
            assert!(!input.wait_look(Some(id), true, &mut seat, false, false));
            let mut seat = input.attach(id);
            assert!(input.wait_look(Some(id), true, &mut seat, false, false));
            assert!(input.open_by_mode(Mode::Yolo));
        }
        assert_eq!(start_id(&mut input), Some(id), "{wait:?}");
    }
}

/// The user allowed it on its card, so the mode's glow is not its wait.
#[test]
fn a_mode_that_cant_glow_leaves_a_request_of_ask_alone() {
    set_mode(Mode::Ask);
    let (mut input, a) = one();
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(id);
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::GlowUnproven)));
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
}

/// What held a request back is its own: once its last call has left, neither
/// an idle queue nor a look for another session's request changes it.
#[test]
fn a_detached_request_keeps_what_it_last_waited_on() {
    set_mode(Mode::Yolo);
    let (mut input, a, b) = two();
    let first = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(first);
    let mut other = input.attach(first);
    input.set_mode_wait(Some(ModeWait::Hands(Busy::SystemPrompt)));
    assert!(!input.wait_look(Some(first), true, &mut other, true, false));
    // Another call still waits, so the next look is this request's too.
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::Glow)));
    let r = req_status(&input, &a, first);
    assert_eq!(r["waitingOn"], "glowUnavailable");
    assert!(r["lastWaitingOn"].is_null());
    assert!(!input.wait_look(Some(first), true, &mut seat, true, false));

    let last = |input: &InputQueue| {
        let r = req_status(input, &a, first);
        assert_eq!(r["waitingOn"], "detached");
        r["lastWaitingOn"].clone()
    };
    assert_eq!(last(&input), "glowUnavailable");
    input.set_mode_wait(None);
    assert_eq!(last(&input), "glowUnavailable");
    let second = submit(&mut input, &b, "drag", "Drag", Some(plan(1.0)));
    input.set_mode_wait(Some(ModeWait::Hands(Busy::Active)));
    assert_eq!(req_status(&input, &b, second)["waitingOn"], "userActive");
    assert_eq!(last(&input), "glowUnavailable");

    // The wait of a mode is not Ask's.
    set_mode(Mode::Ask);
    assert!(req_status(&input, &a, first)["lastWaitingOn"].is_null());
}

/// The grant a mode opened ends for want of a glow: the reason, found while
/// the grant is still open, is the request's.
#[test]
fn a_grant_that_ends_with_no_glow_tells_its_request_why() {
    set_mode(Mode::Yolo);
    let (mut input, a) = one();
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(id);
    assert!(input.open_by_mode(Mode::Yolo));
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::Glow)));
    input.revoke();
    settle(&mut input);
    assert_eq!(req_status(&input, &a, id)["waitingOn"], "glowUnavailable");
    assert!(!input.wait_look(Some(id), true, &mut seat, true, false));
    assert_eq!(
        req_status(&input, &a, id)["lastWaitingOn"],
        "glowUnavailable"
    );
}

/// Only a look made while a call waits can end that call's wait: one that
/// comes as a screen is back is not turned away by what an earlier call met.
#[test]
fn a_new_wait_is_not_ended_by_an_earlier_calls_missing_screen() {
    let no_screen = Some(ModeWait::Blocked(Blocker::NoUserScreen));
    set_mode(Mode::Auto);
    let (mut input, a, b) = two();
    let first = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(first);
    input.set_mode_wait(no_screen);
    assert!(!input.wait_look(Some(first), true, &mut seat, false, false));

    // A new request, before any look.
    let second = submit(&mut input, &b, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(second);
    assert_eq!(req_status(&input, &b, second)["waitingOn"], "pending");
    assert!(input.wait_look(Some(second), true, &mut seat, false, false));
    input.set_mode_wait(no_screen);
    assert!(!input.wait_look(Some(second), true, &mut seat, false, false));

    // `input_queue wait`, a retried action and a repeated ask wait anew.
    let ways: [Again; 3] = [
        |input, _, id| input.attach(id),
        |input, a, id| {
            assert_eq!(input.join(a, "drag"), Some(id));
            input.submitter_seat(id)
        },
        |input, a, id| {
            assert_eq!(submit(input, a, "drag", "Drag", Some(plan(1.0))), id);
            input.submitter_seat(id)
        },
    ];
    for again in ways {
        let mut seat = again(&mut input, &a, first);
        assert!(seat.is_some());
        let r = req_status(&input, &a, first);
        assert_eq!(r["waitingOn"], "pending");
        assert!(r["lastWaitingOn"].is_null());
        assert!(input.wait_look(Some(first), true, &mut seat, false, false));
        // Still no screen: this wait's own look ends it.
        input.set_mode_wait(no_screen);
        assert!(!input.wait_look(Some(first), true, &mut seat, false, false));
    }

    // A screen is back: the wait goes on until the grant opens.
    let mut seat = input.attach(first);
    assert!(input.wait_look(Some(first), true, &mut seat, false, false));
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(first));
}

/// A stalled click leaves nothing behind: another session that later gets a
/// display with the same id meets only what holds real input back then.
#[test]
fn a_stalled_click_does_not_hold_back_the_next_session_on_a_reused_display() {
    set_mode(Mode::Yolo);
    let (mut input, a) = one();
    let left = click_plan(1, None, 1, "left_click", "Editor");
    let first = submit(&mut input, &a, "left", "Click", Some(left));
    // The screens go as the grant opens: it ends with no loan, and the
    // next look says why.
    assert!(input.open_by_mode(Mode::Yolo));
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::Glow)));
    input.revoke();
    settle(&mut input);
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::NoUserScreen)));
    let mut seat = input.submitter_seat(first);
    assert!(!input.wait_look(Some(first), true, &mut seat, false, false));
    assert_eq!(input.withdraw(&a, first), Ok(true));
    assert_eq!(req_status(&input, &a, first)["sent"], false);
    input.end_display(1);

    let b = reg(&mut input, 1, 2);
    let right = |app| Some(click_plan(9, None, 9, "right_click", app));
    let second = submit(&mut input, &b, "right", "Menu", right("Chat"));
    let mut seat = input.submitter_seat(second);
    input.set_mode_wait(Some(ModeWait::Blocked(Blocker::NoUserScreen)));
    assert!(!input.wait_look(Some(second), true, &mut seat, false, false));
    let r = req_status(&input, &b, second);
    assert_eq!(r["state"], "queued");
    assert_eq!(r["lastWaitingOn"], "noUserScreen");
    assert!(input.start_loan().is_none());

    // A screen is back: the new session's next right click runs, alone.
    input.set_mode_wait(None);
    assert_eq!(input.withdraw(&b, second), Ok(true));
    let third = submit(&mut input, &b, "again", "Menu", right("Chat"));
    assert!(input.open_by_mode(Mode::Yolo));
    run_loan(&mut input, third);
    assert_eq!(state(&input, &b, third), "completed");
    assert!(input.start_loan().is_none());
}
