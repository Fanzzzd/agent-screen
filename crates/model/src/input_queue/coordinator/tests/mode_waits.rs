//! What a request that waits for the Autonomy Mode says, and when its call
//! leaves.

use super::*;
use crate::autonomy::{Blocker, Busy, ModeWait};

/// With the lid closed no wait can help, so a call leaves at once, and its
/// request runs only for a call that waits after a screen is back.
#[test]
fn with_no_user_screen_a_call_leaves_at_once_and_its_request_never_runs_late() {
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        let (mut input, a) = one();
        let click = click_plan(1, None, 1, "left_click", "Editor");
        let id = submit(&mut input, &a, "click", "Click", Some(click));
        let mut seat = input.submitter_seat(id);

        // The user's hands can come to rest: the call keeps waiting.
        input.waiting_on = Some(ModeWait::Hands(Busy::Active));
        assert!(input.wait_look(Some(id), true, &mut seat, false, false));

        input.waiting_on = Some(ModeWait::Blocked(Blocker::NoUserScreen));
        assert!(!input.wait_look(Some(id), true, &mut seat, false, false));
        let r = req_status(&input, &a, id);
        assert_eq!(r["state"], "queued");
        assert_eq!(r["waitingOn"], "detached");
        assert_eq!(r["lastWaitingOn"], "noUserScreen");
        assert!(r["timing"]["allowedAt"].is_null());

        // A screen is back: nothing runs for the call that left.
        input.waiting_on = None;
        assert!(!input.mode_wanted());
        assert!(!input.open_by_mode(mode));
        assert!(input.start_loan().is_none());

        let mut seat = input.attach(id);
        assert!(input.wait_look(Some(id), true, &mut seat, false, false));
        assert!(input.open_by_mode(mode));
        assert_eq!(start_id(&mut input), Some(id));
    }
}

/// A detached request still says what held it back as its call left.
#[test]
fn a_call_that_timed_out_reads_what_it_last_waited_on() {
    set_mode(Mode::Yolo);
    let (mut input, a) = one();
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let mut seat = input.submitter_seat(id);
    assert!(req_status(&input, &a, id)["lastWaitingOn"].is_null());
    assert!(!input.wait_look(Some(id), true, &mut seat, true, false));
    for (wait, name) in [
        (ModeWait::Blocked(Blocker::Glow), "glowUnavailable"),
        (ModeWait::Hands(Busy::SystemPrompt), "systemPrompt"),
    ] {
        input.waiting_on = Some(wait);
        let r = req_status(&input, &a, id);
        assert_eq!(r["waitingOn"], "detached");
        assert_eq!(r["lastWaitingOn"], name);
    }
    // The wait of a mode is not Ask's.
    set_mode(Mode::Ask);
    assert!(req_status(&input, &a, id)["lastWaitingOn"].is_null());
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
    input.waiting_on = Some(ModeWait::Blocked(Blocker::Glow));
    input.revoke();
    settle(&mut input);
    input.waiting_on = Some(ModeWait::Blocked(Blocker::NoUserScreen));
    let mut seat = input.submitter_seat(first);
    assert!(!input.wait_look(Some(first), true, &mut seat, false, false));
    assert_eq!(input.withdraw(&a, first), Ok(true));
    assert_eq!(req_status(&input, &a, first)["sent"], false);
    input.end_display(1);

    let b = reg(&mut input, 1, 2);
    let right = |app| Some(click_plan(9, None, 9, "right_click", app));
    let second = submit(&mut input, &b, "right", "Menu", right("Chat"));
    let mut seat = input.submitter_seat(second);
    assert!(!input.wait_look(Some(second), true, &mut seat, false, false));
    let r = req_status(&input, &b, second);
    assert_eq!(r["state"], "queued");
    assert_eq!(r["lastWaitingOn"], "noUserScreen");
    assert!(input.start_loan().is_none());

    // A screen is back: the new session's next right click runs, alone.
    input.waiting_on = None;
    assert_eq!(input.withdraw(&b, second), Ok(true));
    let third = submit(&mut input, &b, "again", "Menu", right("Chat"));
    assert!(input.open_by_mode(Mode::Yolo));
    run_loan(&mut input, third);
    assert_eq!(state(&input, &b, third), "completed");
    assert!(input.start_loan().is_none());
}
