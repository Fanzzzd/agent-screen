use super::super::status::seconds;
use super::*;
use crate::input_queue::Status;
use crate::model::Owner as DisplayOwner;
use crate::popup_hold::Next;

fn display_owner(connection: u64) -> DisplayOwner {
    DisplayOwner {
        session_key: format!("session{connection}"),
        client: "Test".into(),
        title: "Queue".into(),
        connection,
    }
}

/// Ask's reference for crossing (d), from 0.1.44: a request asks for
/// the user's Allow, never waits for a mode, and its grant is the
/// user's, which a touch ends without restoring (ADR 0013).
#[test]
fn in_ask_a_request_asks_and_no_mode_opens_a_grant() {
    assert_eq!((gate::THREAD.mode)(), Mode::Ask);
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let id = input
        .submit(owner.clone(), "drag".into(), "Move a card".into(), None)
        .unwrap();
    assert!(input.asks(id));
    assert!(!input.mode_waits(id));
    assert!(!input.mode_wanted());
    assert_eq!(
        input.status(&owner, Some(id), false)["requests"][0]["waitingOn"],
        "approval"
    );
    // A look left from Auto or YOLO doesn't outlive the switch to
    // Ask: the request asks for approval.
    input.waiting_on = Some(crate::autonomy::ModeWait::Hands(
        crate::autonomy::Busy::Active,
    ));
    assert_eq!(
        input.status(&owner, Some(id), false)["requests"][0]["waitingOn"],
        "approval"
    );
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.queue.mode_grant(), None);
    input.revoke();
    assert_eq!(
        input.queue.pending_end().map(|end| end.restore),
        Some(false)
    );
}

#[test]
fn approval_never_reports_an_unexecuted_action_as_completed() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let id = input
        .submit(owner.clone(), "drag".into(), "Move a card".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    let state = input.status(&owner, Some(id), false);
    assert_eq!(state["executorAvailable"], true);
    assert_eq!(state["requests"][0]["state"], "approved");
    assert!(input.queue.active().is_none());
}

/// Ask: the user allowed a click, and the macOS prompt it opened is
/// clicked while that grant is still open. The prompt's click is not
/// in the grant: once the grant ends it shows its own Allow card, and
/// runs only after that Allow (ADR 0032).
#[test]
fn an_each_request_in_an_open_grant_asks_for_its_own_allow() {
    use crate::input_queue::IDLE_MS;
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    input
        .submit(owner.clone(), "click".into(), "Click Save".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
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
    assert_eq!(
        input.status(&owner, Some(prompt), false)["requests"][0]["state"],
        "queued"
    );
    assert_eq!(input.queue.start(now), None);
    // The grant ends by itself: the prompt's click asks, not lapses.
    assert!(input.queue.tick(now + IDLE_MS + 1));
    let end = input.ending().unwrap();
    input.ended(end);
    assert!(input.asks(prompt));
    let state = input.status(&owner, Some(prompt), false);
    assert_eq!(state["requests"][0]["state"], "queued");
    assert_eq!(state["requests"][0]["waitingOn"], "approval");
    assert!(input.approve(input.queue.approval()));
    assert!(input.queue.request(prompt).unwrap().approved);
    assert_eq!(input.queue.start(input.now()), Some(prompt));
}

#[test]
fn an_agent_cannot_see_or_withdraw_another_sessions_request() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    input.register(2, &display_owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let id = input
        .submit(a, "drag".into(), "Private reason".into(), None)
        .unwrap();
    assert!(input.withdraw(&b, id).is_err());
    assert!(
        input.status(&b, None, false)["requests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !input
            .status(&b, None, false)
            .to_string()
            .contains("Private reason")
    );
    assert!(input.owner(1, 2).is_err());
}

#[test]
fn a_closed_connection_cannot_submit_work_after_a_display_is_reused() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let old = input.owner(1, 1).unwrap();
    input.disconnect(1);
    input.register(1, &display_owner(2));
    assert!(
        input
            .submit(old, "late".into(), "Drag".into(), None)
            .is_err()
    );
    assert!(input.owner(1, 2).is_ok());
}

#[test]
fn done_and_closed_owners_do_not_permanently_fill_the_queue() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    for i in 0..crate::input_queue::MAX_SESSION_REQUESTS {
        input
            .submit(owner.clone(), format!("drag{i}"), "Drag".into(), None)
            .unwrap();
    }
    assert!(
        input
            .submit(owner.clone(), "overflow".into(), "Drag".into(), None)
            .is_err()
    );
    input.done(&owner);
    assert_eq!(input.queue.requests().count(), 0);
    input
        .submit(owner, "new".into(), "Drag".into(), None)
        .unwrap();
    input.disconnect(1);
    assert_eq!(input.queue.requests().count(), 0);
    input.register(1, &display_owner(2));
    let owner = input.owner(1, 2).unwrap();
    input
        .submit(owner, "other".into(), "Drag".into(), None)
        .unwrap();
    input.end_display(1);
    assert_eq!(input.queue.requests().count(), 0);
}

fn drag(x: f64) -> Plan {
    let target = WindowTarget {
        pid: 1,
        window_id: 1,
    };
    let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
    Plan::Drag(Drag {
        target,
        frame: area,
        drop: target,
        drop_frame: area,
        from_pid: target.pid,
        to_pid: target.pid,
        area,
        from: (x, 100.0),
        to: (x + 50.0, 200.0),
        flags: 0,
        aim: None,
    })
}

/// A grant Auto opened, with one loan of display 1's session running.
fn loan_in_auto() -> (InputQueue, Owner, RequestId) {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let click = input
        .submit(owner.clone(), "a".into(), "Click".into(), Some(drag(10.0)))
        .unwrap();
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(click));
    (input, owner, click)
}

const CARD: Transient = Transient {
    window: 77,
    bounds: Rect::new(300.0, 150.0, 240.0, 180.0),
};

#[test]
fn a_pop_up_a_real_click_opened_holds_the_modes_grant_past_the_clicks_reply() {
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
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
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
    input.done(&owner);
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
}

#[test]
fn a_pop_up_in_a_grant_the_user_opened_is_named_and_not_held() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let click = input
        .submit(owner, "a".into(), "Click".into(), Some(drag(10.0)))
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(click));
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
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
    assert!(input.popup_gone(click, None));
    let held = input.take_held().unwrap();
    assert_eq!((held.pid, held.window, held.acted), (7, 77, false));
    // Read once.
    assert_eq!(input.take_held(), None);

    // The session's next input ran: it may have closed the pop-up.
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
    // Another hold's input marks nothing, and ends nothing.
    assert!(!input.next_input(click + 1, Next::Other, true, true));
    assert!(!input.held.unwrap().acted);
    assert!(input.queue.popup_hold().is_some());
    assert!(input.next_input(click, Next::Other, true, true));
    assert!(input.queue.grant().is_none());
    assert!(input.take_held().unwrap().acted);

    // Its next real click, in the same grant, too.
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    let more = input
        .submit(owner, "b".into(), "Click".into(), Some(drag(20.0)))
        .unwrap();
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(more));
    assert!(input.take_held().unwrap().acted);
}

#[test]
fn typing_keeps_the_hold_and_it_follows_the_apps_results_window() {
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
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
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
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
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    let more = input
        .submit(owner.clone(), "b".into(), "Click".into(), Some(drag(20.0)))
        .unwrap();
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(more));
    input.finish_loan(more, Some("the content changed".into()), false);
    input.loan_done(&owner, more);
    assert!(input.queue.grant().is_some());
    assert_eq!(
        input.queue.popup_hold().map(|hold| hold.request),
        Some(click)
    );
    assert!(input.ending().is_none());
    // One that ran, and opened no pop-up of its own, ends the grant.
    let again = input
        .submit(owner, "c".into(), "Click".into(), Some(drag(30.0)))
        .unwrap();
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(again));
    input.finish_loan(again, None, true);
    assert!(input.queue.grant().is_none());
    assert!(input.ending().is_some_and(|end| end.restore));
}

#[test]
fn a_grants_end_forgets_the_pop_up_it_was_held_for() {
    let (mut input, owner, click) = loan_in_auto();
    assert!(input.popup_opened(click, 7, CARD));
    input.finish_loan(click, None, true);
    input.loan_done(&owner, click);
    assert!(input.popup_gone(click, None));
    let end = input.ending().unwrap();
    input.ended(end);
    assert_eq!(input.take_held(), None);
}

#[test]
fn giving_a_window_away_stops_the_requests_aimed_at_it() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let on_it = input
        .submit(owner, "a".into(), "Drag".into(), Some(drag(10.0)))
        .unwrap();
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
    let mut input = queue();
    input.register(1, &display_owner(1));
    input.register(2, &display_owner(2));
    let first = input.owner(1, 1).unwrap();
    let second = input.owner(2, 2).unwrap();
    let a = input
        .submit(first.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
        .unwrap();
    let b = input
        .submit(second, "b".into(), "Drag".into(), Some(drag(20.0)))
        .unwrap();
    assert!(input.ran().is_empty());
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(a));
    input.finish_loan(a, None, true);
    // The agent read its result: the request goes, its step stays.
    input.loan_done(&first, a);
    assert!(input.queue.request(a).is_none());
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(b));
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
#[expect(clippy::float_cmp, reason = "exact float equality in timing test")]
fn a_finished_request_reports_when_it_was_asked_allowed_started_and_ended() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let id = input
        .submit(owner.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
        .unwrap();
    let asked = &input.status(&owner, Some(id), false)["requests"][0];
    let before = wall_now();
    assert!(asked["timing"]["askedAt"].as_u64().unwrap() <= before);
    assert!(asked["timing"]["askedAt"].as_u64().unwrap() + 60_000 > before);
    assert!(asked["timing"]["allowedAt"].is_null());
    assert!(asked["elapsedSeconds"].as_f64().is_some());
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(id));
    input.finish_loan(id, None, true);
    let state = input.status(&owner, Some(id), false);
    let r = &state["requests"][0];
    assert_eq!(r["state"], "completed");
    let timing = &r["timing"];
    for key in ["askedAt", "allowedAt", "startedAt", "endedAt"] {
        assert!(timing[key].as_u64().is_some(), "{key}: {timing}");
    }
    for key in ["approvalMs", "turnMs", "runMs"] {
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
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let id = input
        .submit(owner, "a".into(), "Drag".into(), Some(drag(10.0)))
        .unwrap();
    let mut registered = input.counts_submitter(id);
    assert!(registered);
    assert!(input.wait_look(Some(id), true, &mut registered, false, false));
    // The user takes the display over: the call answers input_pending,
    // and gives up its place.
    input.takeover(1, true);
    assert!(!input.wait_look(Some(id), true, &mut registered, false, true));
    assert!(!registered);
    assert_eq!(input.queue.request(id).unwrap().waiters, 0);
    // Leaving again changes nothing.
    assert!(!input.wait_look(Some(id), true, &mut registered, true, false));
    assert_eq!(input.queue.request(id).unwrap().waiters, 0);
    // Handed back and allowed, the drag no call waits for doesn't run.
    input.takeover(1, false);
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan(), None);
    assert_eq!(input.queue.request(id).unwrap().status, Status::Queued);
}

#[test]
fn a_click_runs_only_while_a_call_still_waits_for_it() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let id = input
        .submit(owner.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
        .unwrap();
    let mut first = input.counts_submitter(id);
    let mut second = input.attach(id);
    assert!(first && second);
    // The second call's time is up; the first still waits.
    assert!(!input.wait_look(Some(id), true, &mut second, true, false));
    assert!(input.queue.request(id).unwrap().attached());
    // Then the first's: one deadline decides that it leaves and that it
    // detaches, before its answer is read.
    assert!(!input.wait_look(Some(id), true, &mut first, true, false));
    assert!(!input.queue.request(id).unwrap().attached());
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan(), None);
    // A request with no plan never counted its caller.
    let ask = input.submit(owner, "b".into(), "Ask".into(), None).unwrap();
    assert!(!input.counts_submitter(ask) && !input.attach(ask));
}

#[test]
fn paused_displays_are_not_presented_as_approved() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    input.register(2, &display_owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let id = input
        .submit(a.clone(), "a".into(), "Drag".into(), None)
        .unwrap();
    input.submit(b, "b".into(), "Drag".into(), None).unwrap();
    input.takeover(1, true);
    assert!(input.approve(input.queue.approval()));
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["state"],
        "takeover"
    );
}

#[test]
fn hidden_lapsed_protected_request_is_not_approved_beside_mode_grant() {
    use crate::input_queue::IDLE_MS;

    let mut input = queue();
    input.register(1, &display_owner(1));
    input.register(2, &display_owner(2));
    input.register(3, &display_owner(3));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let c = input.owner(3, 3).unwrap();
    let protected_direct = |pid: i32, x: f64| {
        Plan::Direct(Direct {
            area: Rect::new(0.0, 0.0, 1280.0, 800.0),
            display_name: "Built-in".into(),
            target_pids: Some(EndpointPids::host_only(pid)),
            to_pids: None,
            action: DirectAction::Click {
                at: (x, 100.0),
                click: crate::real_click::Click::new(crate::real_click::Button::Left, 1).unwrap(),
                flags: 0,
            },
            needs_allow: true,
        })
    };
    // 1. User approves protected request A (without starting it yet), then
    //    its grant expires on idle while A stays queued (lapsed).
    let id_a = input
        .submit(
            a.clone(),
            "a".into(),
            "Protected A".into(),
            Some(protected_direct(101, 10.0)),
        )
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    assert!(input.approved.contains(&id_a));
    // Pause display 1 so A cannot start while the user grant times out on
    // idle, leaving A queued but lapsed (still present in `self.approved`).
    input.takeover(1, true);
    let now = input.now();
    assert!(!input.queue.tick(now));
    assert!(input.queue.tick(now + IDLE_MS + 1));
    if let Some(end) = input.ending() {
        input.ended(end);
    }
    input.takeover(1, false);
    assert!(input.queue.grant().is_none());
    assert!(!input.queue.request(id_a).unwrap().approved);
    assert!(input.approved.contains(&id_a));

    // 2. An unprotected request opens a mode grant (still running), and a
    //    SECOND protected request B arrives and is shown on the approval
    //    card (A is hidden from the card because `self.approved` still
    //    contains A).
    let unprot = input
        .submit(c, "u".into(), "Unprotected".into(), Some(drag(30.0)))
        .unwrap();
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(unprot));
    let id_b = input
        .submit(
            b,
            "b".into(),
            "Protected B".into(),
            Some(protected_direct(202, 20.0)),
        )
        .unwrap();
    input.tick();
    assert!(input.asks(id_b));
    assert!(!input.asks(id_a));

    // Approving the card must approve B ONLY — never the hidden lapsed A.
    assert!(input.approve(input.queue.approval()));
    assert!(input.queue.request(id_b).unwrap().approved);
    assert!(!input.queue.request(id_a).unwrap().approved);
    assert_eq!(
        input.status(&a, Some(id_a), false)["requests"][0]["state"],
        "approval_lapsed"
    );
}

#[test]
fn long_front_operations_with_same_prefix_never_collide() {
    let mut input = queue();
    input.register(1, &display_owner(1));
    let owner = input.owner(1, 1).unwrap();
    let prefix = "a".repeat(OPERATION_CHARS + 100);
    let op1 = format!("type {{\"text\":\"{prefix}FIRST\"}}");
    let op2 = format!("type {{\"text\":\"{prefix}SECOND\"}}");
    assert_ne!(compact_front_operation(&op1), compact_front_operation(&op2));
    assert!(compact_front_operation(&op1).chars().count() <= OPERATION_CHARS);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let front = Front {
        method: "type".into(),
        params: serde_json::json!({}),
        pid: 100,
        app: "Notes".into(),
        look: None,
    };
    let req1 = input
        .submit_front(owner.clone(), op1.clone(), "Typing".into(), front)
        .unwrap();
    assert_eq!(input.retry_front(&owner, &op1), Some(req1));
    assert_eq!(input.retry_front(&owner, &op2), None);
}
