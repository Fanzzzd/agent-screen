use super::super::status::seconds;
use super::*;
use crate::input_queue::Status;
use crate::popup_hold::Next;

fn stopping_click() -> (InputQueue, Owner, RequestId) {
    let (mut input, owner) = one();
    let click = click_plan(1, None, 1, "left_click", "Editor");
    let id = submit(&mut input, &owner, "click", "Click", Some(click));
    let primary = input.submitter_seat(id).unwrap();
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(id));
    input.cancel_wait(id, primary);
    assert_eq!(state(&input, &owner, id), "stopping");
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 0);
    (input, owner, id)
}

#[test]
fn a_wait_joining_during_cleanup_reads_the_withdrawn_click() {
    let (mut input, owner, id) = stopping_click();
    let mut observer = input.attach(id);
    assert!(observer.is_some());
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 1);
    assert!(input.wait_look(Some(id), true, &mut observer, true, false));
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    input.finish_loan(id, None, true);
    assert!(input.ending().is_none());
    assert!(!input.wait_look(Some(id), true, &mut observer, true, false));
    assert!(observer.is_none());
    let result = input.read_wait_result(&displays(&[owner.display]), &owner, id, false);
    let request = &result["requests"][0];
    assert_eq!(request["state"], "stopped");
    assert_eq!(request["stopReason"], "Withdrawn");
    assert_eq!(request["sent"], true);
    assert!(input.queue.request(id).is_none());
    input.ended(input.ending().unwrap());
    assert!(input.ending().is_none());
}

#[test]
fn a_retry_during_cleanup_gets_one_seat_and_retires_the_unsent_click() {
    for with_observer in [false, true] {
        let (mut input, owner, id) = stopping_click();
        let click = click_plan(1, None, 1, "left_click", "Editor");
        assert_eq!(
            submit(&mut input, &owner, "click", "Click", Some(click)),
            id
        );
        let mut retry = input.submitter_seat(id);
        assert!(retry.is_some());
        assert_eq!(input.queue.request(id).unwrap().waiters.count(), 1);
        let mut observer = with_observer.then(|| input.attach(id).unwrap());
        assert!(input.wait_look(Some(id), true, &mut retry, true, false));
        assert!(!input.loan_ok.load(Ordering::Relaxed));
        input.finish_loan(id, None, false);
        assert!(!input.wait_look(Some(id), true, &mut retry, true, false));
        assert!(retry.is_none());
        assert_eq!(
            input.queue.request(id).unwrap().waiters.count(),
            u32::from(with_observer)
        );
        let result = req_status(&input, &owner, id);
        assert_eq!(result["stopReason"], "Withdrawn");
        assert_eq!(result["sent"], false);
        input.read_submission(id);
        if with_observer {
            assert!(input.ending().is_none());
            assert!(!input.wait_look(Some(id), true, &mut observer, true, false));
            let reply = input.read_wait_result(&displays(&[owner.display]), &owner, id, false);
            assert_eq!(reply["requests"][0]["stopReason"], "Withdrawn");
        }
        assert!(input.queue.request(id).is_none());
        input.ended(input.ending().unwrap());
        assert!(input.ending().is_none());
    }
}

#[test]
fn a_terminal_retry_reads_the_decline_without_adding_a_waiter() {
    let (mut input, owner) = one();
    let click = click_plan(1, None, 1, "left_click", "Editor");
    let id = submit(&mut input, &owner, "click", "Click", Some(click.clone()));
    let mut primary = input.submitter_seat(id);
    input.decline(input.queue.approval());
    assert_eq!(
        submit(&mut input, &owner, "click", "Click", Some(click)),
        id
    );
    assert!(input.submitter_seat(id).is_none());
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 1);
    assert!(!input.wait_look(Some(id), true, &mut primary, false, false));
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 0);
    assert_eq!(state(&input, &owner, id), "declined");
}

fn drag(x: f64) -> Plan {
    drag_plan(1, x)
}

/// Ask's reference for crossing (d), from 0.1.44: a request asks for
/// the user's Allow, never waits for a mode, and its grant is the
/// user's, which a touch ends without restoring (ADR 0013).
#[test]
fn in_ask_a_request_asks_and_no_mode_opens_a_grant() {
    assert_eq!((gate::THREAD.mode)(), Mode::Ask);
    let (mut input, owner) = one();
    let id = ask(&mut input, &owner, "drag", "Move a card");
    assert!(input.asks(id));
    assert!(!input.mode_waits(id));
    assert!(!input.mode_wanted());
    assert_eq!(req_status(&input, &owner, id)["waitingOn"], "approval");
    // A look left from Auto or YOLO doesn't outlive the switch to
    // Ask: the request asks for approval.
    input.waiting_on = Some(crate::autonomy::ModeWait::Hands(
        crate::autonomy::Busy::Active,
    ));
    assert_eq!(req_status(&input, &owner, id)["waitingOn"], "approval");
    approve(&mut input);
    assert_eq!(input.queue.mode_grant(), None);
    input.revoke();
    assert_eq!(
        input.queue.pending_end().map(|end| end.restore),
        Some(false)
    );
}

#[test]
fn approval_never_reports_an_unexecuted_action_as_completed() {
    let (mut input, owner) = one();
    let id = ask(&mut input, &owner, "drag", "Move a card");
    approve(&mut input);
    let status = input.status(&owner, Some(id), false);
    assert_eq!(status["executorAvailable"], true);
    assert_eq!(status["requests"][0]["state"], "approved");
    assert!(input.queue.active().is_none());
}

/// Ask: the user allowed a click, and the macOS prompt it opened is
/// clicked while that grant is still open. The prompt's click is not
/// in the grant: once the grant ends it shows its own Allow card, and
/// runs only after that Allow (ADR 0032).
#[test]
fn an_each_request_in_an_open_grant_asks_for_its_own_allow() {
    use crate::input_queue::IDLE_MS;
    let (mut input, owner) = one();
    ask(&mut input, &owner, "click", "Click Save");
    approve(&mut input);
    let now = input.now();
    let prompt = input
        .queue
        .enqueue_each(
            owner.clone(),
            "click-prompt".into(),
            "Click Allow in the macOS prompt".into(),
            now,
        )
        .unwrap();
    input.tick();
    assert!(input.queue.grant().is_some_and(|g| g.admits(&owner)));
    let r = input.queue.request(prompt).unwrap();
    assert!(!input.queue.grant_covers(r));
    assert!(!input.approved.contains(&prompt));
    assert_eq!(state(&input, &owner, prompt), "queued");
    assert_eq!(input.queue.start(now), None);
    // The grant ends by itself: the prompt's click asks, not lapses.
    assert!(input.queue.tick(now + IDLE_MS + 1));
    let end = input.ending().unwrap();
    input.ended(end);
    assert!(input.asks(prompt));
    let req = req_status(&input, &owner, prompt);
    assert_eq!(req["state"], "queued");
    assert_eq!(req["waitingOn"], "approval");
    approve(&mut input);
    assert!(input.queue.request(prompt).unwrap().approved);
    assert_eq!(input.queue.start(input.now()), Some(prompt));
}

#[test]
fn an_agent_cannot_see_or_withdraw_another_sessions_request() {
    let (mut input, a, b) = two();
    let id = ask(&mut input, &a, "drag", "Private reason");
    assert!(input.withdraw(&b, id).is_err());
    let b_status = input.status(&b, None, false);
    assert!(b_status["requests"].as_array().unwrap().is_empty());
    assert!(!b_status.to_string().contains("Private reason"));
    assert!(input.owner(1, 2).is_err());
}

#[test]
fn a_closed_connection_cannot_submit_work_after_a_display_is_reused() {
    let (mut input, old) = one();
    input.disconnect(1);
    input.register(1, &owner(2));
    assert!(
        input
            .submit(old, "late".into(), "Drag".into(), None)
            .is_err()
    );
    assert!(input.owner(1, 2).is_ok());
}

#[test]
fn done_and_closed_owners_do_not_permanently_fill_the_queue() {
    let (mut input, who) = one();
    for i in 0..crate::input_queue::MAX_SESSION_REQUESTS {
        ask(&mut input, &who, &format!("drag{i}"), "Drag");
    }
    assert!(
        input
            .submit(who.clone(), "overflow".into(), "Drag".into(), None)
            .is_err()
    );
    input.done(&who);
    assert_eq!(input.queue.requests().count(), 0);
    ask(&mut input, &who, "new", "Drag");
    input.disconnect(1);
    assert_eq!(input.queue.requests().count(), 0);
    let who = reg(&mut input, 1, 2);
    ask(&mut input, &who, "other", "Drag");
    input.end_display(1);
    assert_eq!(input.queue.requests().count(), 0);
}

/// A grant Auto opened, with one loan of display 1's session running.
fn loan_in_auto() -> (InputQueue, Owner, RequestId) {
    let (mut input, owner) = one();
    let click = submit(&mut input, &owner, "a", "Click", Some(drag(10.0)));
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(click));
    (input, owner, click)
}

const CARD: Transient = Transient {
    window: 77,
    bounds: Rect::new(300.0, 150.0, 240.0, 180.0),
};

fn opened_popup() -> (InputQueue, Owner, RequestId) {
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    (input, owner, click)
}

fn held_popup() -> (InputQueue, Owner, RequestId) {
    let (mut input, owner, click) = opened_popup();
    input.loan_done(&owner, click);
    (input, owner, click)
}

fn right_click() -> Plan {
    click_plan(7, None, 8, "right_click", "Chat")
}

#[test]
fn a_real_right_click_needs_a_grant_that_can_hold_the_menu() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        for protected in [false, true] {
            protect(if protected { &[8] } else { &[] });
            let (mut input, owner) = one();
            let result = input.submit(
                owner.clone(),
                "open".into(),
                "Menu".into(),
                Some(right_click()),
            );
            if protected || mode == Mode::Ask {
                assert_eq!(result, Err(crate::real_click::NO_MENU_CLICK.into()));
                assert_eq!(input.queue.requests().count(), 0);
                continue;
            }
            let open = result.unwrap();
            assert!(input.open_by_mode(mode));
            assert_eq!(start_id(&mut input), Some(open));
            assert!(input.popup_opened(open, 7, CARD));
            input.finish_loan(open, None, true);
            input.loan_done(&owner, open);
            assert_eq!(input.queue.mode_grant(), Some(mode));
            let pick = click_plan(7, Some(7), 7, "left_click", "Chat");
            let choose = submit(&mut input, &owner, "pick", "Item", Some(pick));
            assert_eq!(start_id(&mut input), Some(choose));
            input.finish_loan(choose, None, true);
            assert!(input.ending().is_some_and(|end| end.restore));
        }
    }
}

#[test]
fn allow_before_or_after_a_real_right_click_queues_never_runs_it() {
    set_mode(Mode::Auto);
    let (mut input, owner) = one();
    let open = submit(&mut input, &owner, "open", "Menu", Some(right_click()));
    let mut seat = input.submitter_seat(open);
    approve(&mut input);
    let next = input.submit(
        owner.clone(),
        "other".into(),
        "Menu".into(),
        Some(right_click()),
    );
    assert_eq!(next, Err(crate::real_click::NO_MENU_CLICK.into()));
    assert!(input.start_loan().is_none());
    assert!(input.queue.active().is_none());
    assert_eq!(
        req_status(&input, &owner, open)["failure"],
        crate::real_click::NO_MENU_CLICK
    );
    assert!(!input.wait_look(Some(open), true, &mut seat, false, false));
    input.read_submission(open);
    let end = input.ending().expect("no other request needs the grant");
    assert!(!end.restore, "a refused right click never took the pointer");
    assert!(!end.loaned);
}

#[test]
fn revoked_allow_cannot_revive_a_waiting_right_click_in_a_later_mode_grant() {
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        let (mut input, a, b) = two();
        let first = submit(&mut input, &a, "first", "Drag", Some(drag(1.0)));
        let open = submit(&mut input, &b, "open", "Menu", Some(right_click()));
        approve(&mut input);
        assert_eq!(start_id(&mut input), Some(first));
        input.revoke();
        input.finish_loan(first, None, false);
        settle(&mut input);
        let fresh = submit(&mut input, &a, "fresh", "Drag", Some(drag(2.0)));
        assert!(input.open_by_mode(mode));
        assert_eq!(start_id(&mut input), Some(fresh));
        assert_eq!(
            req_status(&input, &b, open)["failure"],
            crate::real_click::NO_MENU_CLICK
        );
        assert!(input.queue.request(open).unwrap().times.started.is_none());
    }
}

#[test]
fn converting_a_mode_grant_stops_a_right_click_behind_the_running_loan() {
    set_mode(Mode::Auto);
    protect(&[99]);
    let (mut input, a, b) = two();
    let c = reg(&mut input, 3, 3);
    let first = submit(&mut input, &a, "first", "Drag", Some(drag(1.0)));
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(first));
    let open = submit(&mut input, &b, "open", "Menu", Some(right_click()));
    let protected = click_plan(99, None, 99, "left_click", "Protected");
    submit(&mut input, &c, "protected", "Click", Some(protected));
    approve(&mut input);
    assert_eq!(
        req_status(&input, &b, open)["failure"],
        crate::real_click::NO_MENU_CLICK
    );
    assert!(input.loan_ok.load(Ordering::Relaxed));
    input.revoke();
    input.finish_loan(first, None, false);
    settle(&mut input);
    assert!(!input.open_by_mode(Mode::Auto));
}

#[test]
fn switching_to_ask_before_a_grant_stops_only_the_waiting_right_click() {
    set_mode(Mode::Auto);
    let (mut input, a, b) = two();
    input.waiting_on = Some(crate::autonomy::ModeWait::Hands(
        crate::autonomy::Busy::Active,
    ));
    let open = submit(&mut input, &a, "open", "Menu", Some(right_click()));
    let ordinary = submit(&mut input, &b, "drag", "Drag", Some(drag(1.0)));
    assert_eq!(req_status(&input, &a, open)["waitingOn"], "userActive");
    assert!(input.queue.grant().is_none());

    set_mode(Mode::Ask);
    assert!(!input.asks(open));
    assert!(input.tick());
    assert_eq!(state(&input, &a, open), "stopped");
    assert_eq!(
        req_status(&input, &a, open)["failure"],
        crate::real_click::NO_MENU_CLICK
    );
    assert!(input.queue.request(open).unwrap().times.started.is_none());
    assert_eq!(input.approval_count(), 1);
    assert!(input.asks(ordinary));
    approve(&mut input);
    run_loan(&mut input, ordinary);
}

#[test]
fn hands_line_offers_allow_only_for_work_that_can_run_without_a_popup_hold() {
    set_mode(Mode::Auto);
    let (mut input, a, b) = two();
    let open = submit(&mut input, &a, "open", "Menu", Some(right_click()));
    gate::advance_ms(30_000);
    assert!(!input.hands_line(a.display));
    assert!(input.mode_waits(open));

    let move_item = submit(&mut input, &b, "move", "Drag", Some(drag(1.0)));
    gate::advance_ms(29_999);
    assert!(!input.hands_line(b.display));
    gate::advance_ms(1);
    assert!(!input.hands_line(a.display));
    assert!(input.hands_line(b.display));
    assert!(input.approve_hands(b.display, input.queue.approval()));
    run_loan(&mut input, move_item);
    input.loan_done(&b, move_item);
    settle(&mut input);

    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(open));
}

#[test]
fn hands_approval_stops_only_right_clicks_on_its_display_even_before_dispatch() {
    set_mode(Mode::Auto);
    let (mut input, a, b) = two();
    let here = submit(&mut input, &a, "here", "Menu", Some(right_click()));
    let there = submit(&mut input, &b, "there", "Menu", Some(right_click()));
    assert!(input.approve_hands(a.display, input.queue.approval()));
    input.revoke();
    settle(&mut input);
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(there));
    assert_eq!(
        req_status(&input, &a, here)["failure"],
        crate::real_click::NO_MENU_CLICK
    );
}

#[test]
fn converting_a_running_right_click_to_allow_stops_further_events() {
    set_mode(Mode::Yolo);
    protect(&[1]);
    let (mut input, a, b) = two();
    let id = submit(&mut input, &a, "open", "Menu", Some(right_click()));
    assert!(input.open_by_mode(Mode::Yolo));
    assert_eq!(start_id(&mut input), Some(id));
    assert!(input.loan_ok.load(Ordering::Relaxed));
    submit(&mut input, &b, "drag", "Drag", Some(drag(1.0)));
    approve(&mut input);
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    assert!(!input.popup_opened(id, 7, CARD));
}

#[test]
fn a_pop_up_a_real_click_opened_holds_the_modes_grant_past_the_clicks_reply() {
    let (mut input, owner, click) = opened_popup();
    assert_eq!(input.popup_of(click), Some((CARD, true)));
    // The click's call read its result and declared the session done:
    // the grant stays, for the agent's next action in the pop-up.
    input.loan_done(&owner, click);
    assert!(input.queue.grant().is_some());
    assert!(input.ending().is_none());
    let status = input.status(&owner, None, false);
    assert_eq!(status["popupHold"]["windowId"], 77);
    assert_eq!(status["popupHold"]["displayId"], 1);
    // The Input Bar counts the hold toward its cap, not the idle time.
    assert_eq!(input.popup_hold_seconds(), Some(0));
    // The next input ran, or the pop-up closed.
    assert!(input.popup_gone(click, None));
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
    assert!(input.status(&owner, None, false)["popupHold"].is_null());
    assert_eq!(input.popup_hold_seconds(), None);
}

#[test]
fn input_queue_done_ends_the_hold() {
    let (mut input, owner, _) = held_popup();
    input.done(&owner);
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
}

#[test]
fn a_pop_up_in_a_grant_the_user_opened_is_named_and_not_held() {
    let (mut input, owner) = one();
    let click = submit(&mut input, &owner, "a", "Click", Some(drag(10.0)));
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(click));
    assert!(!input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    assert_eq!(input.popup_of(click), Some((CARD, false)));
    assert!(input.queue.popup_hold().is_none());
    // Nothing held, nothing for the grant's end to learn from.
    assert_eq!(input.take_held(), None);
}

#[test]
fn the_grants_end_reads_the_held_pop_up_and_whether_the_session_acted() {
    // The cap, the user's touch or the closed pop-up ended the hold:
    // the session sent nothing since.
    let (mut input, _, click) = held_popup();
    assert!(input.popup_gone(click, None));
    let held = input.take_held().unwrap();
    assert_eq!((held.pid, held.window, held.acted), (7, 77, false));
    // Read once.
    assert_eq!(input.take_held(), None);

    // The session's next input ran: it may have closed the pop-up.
    let (mut input, _, click) = held_popup();
    // Another hold's input marks nothing, and ends nothing.
    assert!(!input.next_input(click + 1, Next::Other, true, true));
    assert!(!input.held.unwrap().acted);
    assert!(input.queue.popup_hold().is_some());
    assert!(input.next_input(click, Next::Other, true, true));
    assert!(input.queue.grant().is_none());
    assert!(input.take_held().unwrap().acted);

    // Its next real click, in the same grant, too.
    let (mut input, owner, _) = opened_popup();
    let more = submit(&mut input, &owner, "b", "Click", Some(drag(20.0)));
    assert_eq!(start_id(&mut input), Some(more));
    assert!(input.take_held().unwrap().acted);
}

#[test]
fn typing_keeps_the_hold_and_it_follows_the_apps_results_window() {
    let (mut input, owner, click) = held_popup();
    // Select All, then the query: the app stays in front.
    assert!(!input.next_input(click, Next::Typing, true, true));
    assert!(!input.next_input(click, Next::Typing, true, false));
    assert!(input.queue.grant().is_some());
    // The app drew its results in a new window: the hold follows it,
    // and the grant's end reads that one.
    assert!(!input.popup_gone(click, Some(78)));
    assert_eq!(
        input.status(&owner, None, false)["popupHold"]["windowId"],
        78
    );
    assert_eq!(input.held.unwrap().window, 78);
    // Return chose a result and closed them: the front comes back.
    assert!(input.next_input(click, Next::MovesOn, true, false));
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
    let held = input.take_held().unwrap();
    assert_eq!((held.window, held.acted), (78, true));
}

#[test]
fn a_next_input_that_sent_nothing_leaves_the_hold_on() {
    // A background click, refused before its press: the hold stays for
    // the click the agent sends instead.
    let (mut input, owner, click) = held_popup();
    assert!(!input.next_input(click, Next::Other, false, true));
    assert!(input.queue.grant().is_some());
    assert_eq!(
        input.status(&owner, None, false)["popupHold"]["windowId"],
        77
    );
    // It may still have closed the pop-up: nothing is learned from it.
    assert!(input.held.unwrap().acted);
    assert!(input.next_input(click, Next::Other, true, true));
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));

    // A real click, refused by the loan before its press, as when what
    // is under the point changed: the same.
    let (mut input, owner, click) = opened_popup();
    let more = submit(&mut input, &owner, "b", "Click", Some(drag(20.0)));
    assert_eq!(start_id(&mut input), Some(more));
    input.finish_loan(more, Some("the content changed".into()), false);
    input.loan_done(&owner, more);
    assert!(input.queue.grant().is_some());
    assert_eq!(
        input.queue.popup_hold().map(|hold| hold.request),
        Some(click)
    );
    assert!(input.ending().is_none());
    // One that ran, and opened no pop-up of its own, ends the grant.
    let again = submit(&mut input, &owner, "c", "Click", Some(drag(30.0)));
    run_loan(&mut input, again);
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
}

#[test]
fn a_grants_end_forgets_the_pop_up_it_was_held_for() {
    let (mut input, _, click) = held_popup();
    assert!(input.popup_gone(click, None));
    let end = input.ending().unwrap();
    input.ended(end);
    assert_eq!(input.take_held(), None);
}

#[test]
fn giving_a_window_away_stops_the_requests_aimed_at_it() {
    let (mut input, owner) = one();
    let on_it = submit(&mut input, &owner, "a", "Drag", Some(drag(10.0)));
    // Another window, or the same window id on another display, is
    // left alone.
    assert_eq!(input.window_given(1, 2), 0);
    assert_eq!(input.window_given(2, 1), 0);
    assert_eq!(
        input.queue.request(on_it).map(|r| r.status),
        Some(Status::Queued)
    );
    assert_eq!(input.window_given(1, 1), 1);
    assert_eq!(
        input.queue.request(on_it).map(|r| r.status),
        Some(Status::Stopped(crate::input_queue::Stop::Withdrawn))
    );
}

#[test]
fn a_grant_keeps_the_loans_it_ran_in_order_until_it_ends() {
    let (mut input, first, second) = two();
    let a = submit(&mut input, &first, "a", "Drag", Some(drag(10.0)));
    let b = submit(&mut input, &second, "b", "Drag", Some(drag(20.0)));
    assert!(input.ran().is_empty());
    approve(&mut input);
    run_loan(&mut input, a);
    // The agent read its result: the request goes, its step stays.
    input.loan_done(&first, a);
    assert!(input.queue.request(a).is_none());
    assert_eq!(start_id(&mut input), Some(b));
    let ran: Vec<_> = input
        .ran()
        .iter()
        .map(|(id, d, p)| (*id, *d, p.clone()))
        .collect();
    assert_eq!(ran, vec![(a, 1, drag(10.0)), (b, 2, drag(20.0))]);
    input.finish_loan(b, None, true);
    input.revoke();
    assert!(input.queue.grant().is_none());
    assert!(input.ran().is_empty());
}

#[test]
fn a_finished_request_reports_when_it_was_asked_allowed_started_and_ended() {
    let (mut input, owner) = one();
    let id = submit(&mut input, &owner, "a", "Drag", Some(drag(10.0)));
    let asked = req_status(&input, &owner, id);
    let before = gate::wall_ms();
    assert!(asked["timing"]["askedAt"].as_u64().unwrap() <= before);
    assert!(asked["timing"]["askedAt"].as_u64().unwrap() + 60_000 > before);
    assert!(asked["timing"]["allowedAt"].is_null());
    assert!(asked["elapsedSeconds"].as_f64().is_some());
    gate::advance_ms(10);
    approve(&mut input);
    gate::advance_ms(15);
    run_loan(&mut input, id);
    let r = req_status(&input, &owner, id);
    assert_eq!(r["state"], "completed");
    let timing = &r["timing"];
    for key in [
        "askedAt",
        "allowedAt",
        "startedAt",
        "endedAt",
        "approvalMs",
        "turnMs",
        "runMs",
    ] {
        assert!(timing[key].as_u64().is_some(), "{key}: {timing}");
    }
    assert!(
        timing["endedAt"].as_u64() >= timing["startedAt"].as_u64()
            && timing["startedAt"].as_u64() >= timing["allowedAt"].as_u64()
            && timing["allowedAt"].as_u64() >= timing["askedAt"].as_u64()
    );
    assert_eq!(seconds(1_250), 1.2);
}

#[test]
fn a_call_that_leaves_for_a_takeover_leaves_its_request_detached() {
    let (mut input, owner) = one();
    let id = submit(&mut input, &owner, "a", "Drag", Some(drag(10.0)));
    let mut seat = input.submitter_seat(id);
    assert!(seat.is_some());
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
    // The user takes the display over: the call answers input_pending,
    // and gives up its place.
    input.takeover(1, true);
    assert!(!input.wait_look(Some(id), true, &mut seat, false, true));
    assert!(seat.is_none());
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 0);
    // Leaving again changes nothing.
    assert!(!input.wait_look(Some(id), true, &mut seat, true, false));
    assert_eq!(input.queue.request(id).unwrap().waiters.count(), 0);
    // Handed back and allowed, the drag no call waits for doesn't run.
    input.takeover(1, false);
    approve(&mut input);
    assert_eq!(input.start_loan(), None);
    assert_eq!(input.queue.request(id).unwrap().status, Status::Queued);
}

#[test]
fn a_click_runs_only_while_a_call_still_waits_for_it() {
    let (mut input, owner) = one();
    let id = submit(&mut input, &owner, "a", "Drag", Some(drag(10.0)));
    let mut first = input.submitter_seat(id);
    let mut second = input.attach(id);
    assert!(first.is_some() && second.is_some());
    // The second call's time is up; the first still waits.
    assert!(!input.wait_look(Some(id), true, &mut second, true, false));
    assert!(input.queue.request(id).unwrap().attached());
    // Then the first's: one deadline decides that it leaves and that it
    // detaches, before its answer is read.
    assert!(!input.wait_look(Some(id), true, &mut first, true, false));
    assert!(!input.queue.request(id).unwrap().attached());
    approve(&mut input);
    assert_eq!(input.start_loan(), None);
    // A request with no plan never counted its caller.
    let ask_id = ask(&mut input, &owner, "b", "Ask");
    assert!(input.submitter_seat(ask_id).is_none() && input.attach(ask_id).is_none());
}

#[test]
fn paused_displays_are_not_presented_as_approved() {
    let (mut input, a, b) = two();
    let id = ask(&mut input, &a, "a", "Drag");
    ask(&mut input, &b, "b", "Drag");
    input.takeover(1, true);
    approve(&mut input);
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["state"],
        "takeover"
    );
}

#[test]
fn hidden_lapsed_protected_request_is_not_approved_beside_mode_grant() {
    use crate::input_queue::IDLE_MS;

    let (mut input, a, b) = two();
    let c = reg(&mut input, 3, 3);
    let prot = |pid, x| Some(direct_click(pid, (x, 100.0), true));
    // 1. User approves protected request A (without starting it yet), then
    //    its grant expires on idle while A stays queued (lapsed).
    let id_a = submit(&mut input, &a, "a", "Protected A", prot(101, 10.0));
    approve(&mut input);
    assert!(input.approved.contains(&id_a));
    // Pause display 1 so A cannot start while the user grant times out on
    // idle, leaving A queued but lapsed (still present in `self.approved`).
    input.takeover(1, true);
    let now = input.now();
    assert!(!input.queue.tick(now));
    assert!(input.queue.tick(now + IDLE_MS + 1));
    settle(&mut input);
    input.takeover(1, false);
    assert!(input.queue.grant().is_none());
    assert!(!input.queue.request(id_a).unwrap().approved);
    assert!(input.approved.contains(&id_a));

    // 2. An unprotected request opens a mode grant (still running), and a
    //    SECOND protected request B arrives and is shown on the approval
    //    card (A is hidden from the card because `self.approved` still
    //    contains A).
    let unprot = submit(&mut input, &c, "u", "Unprotected", Some(drag(30.0)));
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(start_id(&mut input), Some(unprot));
    let id_b = submit(&mut input, &b, "b", "Protected B", prot(202, 20.0));
    input.tick();
    assert!(input.asks(id_b));
    assert!(!input.asks(id_a));

    // Approving the card must approve B ONLY — never the hidden lapsed A.
    approve(&mut input);
    assert!(input.queue.request(id_b).unwrap().approved);
    assert!(!input.queue.request(id_a).unwrap().approved);
    assert_eq!(state(&input, &a, id_a), "approval_lapsed");
}

#[test]
fn long_front_operations_with_same_prefix_never_collide() {
    let (mut input, owner) = one();
    let prefix = "a".repeat(OPERATION_CHARS + 100);
    let op1 = format!("type {{\"text\":\"{prefix}FIRST\"}}");
    let op2 = format!("type {{\"text\":\"{prefix}SECOND\"}}");
    assert_ne!(compact_front_operation(&op1), compact_front_operation(&op2));
    assert!(compact_front_operation(&op1).chars().count() <= OPERATION_CHARS);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let req1 = submit_front(
        &mut input,
        &owner,
        &op1,
        "Typing",
        front(FrontMethod::Type, serde_json::json!({}), 100, "Notes"),
    );
    assert_eq!(input.retry_front(&owner, &op1), Some(req1));
    assert_eq!(input.retry_front(&owner, &op2), None);
}
