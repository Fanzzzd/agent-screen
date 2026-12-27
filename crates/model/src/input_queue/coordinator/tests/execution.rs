use super::*;

#[test]
fn cancelling_before_drive_detaches_the_seat_in_the_same_step() {
    let (mut input, a) = one();
    let id = submit(
        &mut input,
        &a,
        "menu",
        "Choose",
        Some(menu_item(1, "Electron")),
    );
    let seat = input.submitter_seat(id).unwrap();
    approve(&mut input);
    input.cancel_wait(id, seat);
    assert!(input.start_loan().is_none());
    assert_eq!(state(&input, &a, id), "approved");
    assert!(!input.queue.request(id).unwrap().attached());
    assert!(input.queue.grant().is_some());
}

#[test]
fn only_the_last_cancel_stops_a_loan_and_cleanup_precedes_grant_end() {
    let (mut input, a) = one();
    let id = submit(
        &mut input,
        &a,
        "menu",
        "Choose",
        Some(menu_item(1, "Electron")),
    );
    let first = input.submitter_seat(id).unwrap();
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(id));
    let last = input.attach(id).unwrap();
    input.cancel_wait(id, first);
    assert!(input.loan_ok.load(Ordering::Relaxed));
    input.cancel_wait(id, last);
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    assert_eq!(state(&input, &a, id), "stopping");
    assert_eq!(input.queue.active().unwrap().id, id);
    assert!(input.ending().is_none());
    input.finish_loan(id, None, true);
    assert!(input.queue.request(id).is_none());
    assert!(input.ending().unwrap().restore);
}

#[test]
fn the_last_observer_reads_a_cancelled_callers_click_before_the_grant_ends() {
    let (mut input, a) = one();
    let click = click_plan(1, None, 1, "left_click", "Editor");
    let id = submit(&mut input, &a, "click", "Click", Some(click));
    let primary = input.submitter_seat(id).unwrap();
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(id));
    let mut observer = input.attach(id);
    assert!(observer.is_some());
    input.cancel_wait(id, primary);
    assert!(input.loan_ok.load(Ordering::Relaxed));
    input.finish_loan(id, None, true);
    assert!(input.ending().is_none());
    assert!(!input.wait_look(Some(id), true, &mut observer, false, false));
    let result = input.read_wait_result(&displays(&[a.display]), &a, id, false);
    assert_eq!(result["requests"][0]["state"], "completed");
    assert!(input.queue.request(id).is_none());
    assert!(input.ending().unwrap().restore);
}

#[test]
fn cancellation_after_release_finishes_a_one_shot_grant() {
    let (mut input, a) = one();
    let id = submit(
        &mut input,
        &a,
        "menu",
        "Choose",
        Some(menu_item(1, "Electron")),
    );
    let seat = input.submitter_seat(id).unwrap();
    approve(&mut input);
    run_loan(&mut input, id);
    input.cancel_wait(id, seat);
    assert!(input.queue.request(id).is_none());
    assert!(input.ending().unwrap().restore);
}

#[test]
fn real_input_keeps_display_geometry_from_submission_through_cleanup() {
    let (mut input, a) = one();
    let worker = input.display_geometry();
    let may_tidy = |input: &InputQueue| {
        let allowed =
            crate::spares::tidy_may_change(60.0, 60.0, false, input.holds_geometry(), || true);
        assert_eq!(worker.begin_change().is_some(), allowed);
        allowed
    };
    assert!(may_tidy(&input));
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    assert!(!may_tidy(&input));
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(id));
    assert!(!may_tidy(&input));
    input.finish_loan(id, None, true);
    assert!(input.queue.grant().is_some());
    assert!(!may_tidy(&input));
    idle_out(&mut input);
    assert!(input.ending().is_some());
    assert!(!may_tidy(&input));
    settle(&mut input);
    assert!(may_tidy(&input));
}

#[test]
fn a_loan_waits_for_a_display_change_already_in_progress() {
    let (mut input, a) = one();
    let change = input.display_geometry().begin_change().unwrap();
    let id = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    approve(&mut input);
    assert_eq!(start_id(&mut input), None);
    drop(change);
    assert_eq!(start_id(&mut input), Some(id));
    input.revoke();
    assert!(input.holds_geometry());
}

#[test]
fn a_forced_change_lets_the_running_loan_end_and_holds_the_next_one_back() {
    let (mut input, a, b) = two();
    let first = submit(&mut input, &a, "drag", "Drag", Some(plan(1.0)));
    let second = submit(&mut input, &b, "drag", "Drag", Some(plan(2.0)));
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(first));
    let geometry = input.display_geometry();
    assert!(geometry.begin_change().is_none());
    let change = geometry.begin_forced_change();
    assert_eq!(req_status(&input, &a, first)["state"], "running");
    input.finish_loan(first, None, true);
    assert_eq!(start_id(&mut input), None);
    drop(change);
    assert_eq!(start_id(&mut input), Some(second));
}

#[test]
fn detached_plans_do_not_pin_geometry_and_waiting_for_an_app_does_not() {
    for plan in [
        click_plan(1, None, 1, "left_click", "Notes"),
        plan(1.0),
        menu_item(1, "Notes"),
        direct_click(1, (1.0, 1.0), false),
    ] {
        let (mut input, a) = one();
        let id = submit(&mut input, &a, "op", "Input", Some(plan));
        assert!(input.holds_geometry());
        leave(&mut input, id);
        assert!(!input.holds_geometry());
        assert!(input.display_geometry().begin_change().is_some());
        input.withdraw(&a, id).unwrap();
        assert!(!input.holds_geometry());
    }
    let (mut input, a) = one();
    submit_front(
        &mut input,
        &a,
        "type",
        "Typing",
        front(FrontMethod::Type, serde_json::json!({}), 1, "Notes"),
    );
    assert!(!input.holds_geometry());
}

/// The executor gets each loan in turn, only during a grant and only while
/// the agent's call waits; how it ended is what the agent sees.
#[test]
fn the_executor_runs_allowed_drags_in_order_and_reports_how_they_ended() {
    let (mut input, a, b) = two();
    let a_id = submit(&mut input, &a, "a", "Drag A", Some(plan(1.0)));
    let b_id = submit(&mut input, &b, "b", "Drag B", Some(plan(2.0)));
    let ask_id = ask(&mut input, &a, "ask", "Ask only");
    assert_eq!(
        state(&input, &a, a_id),
        "stopped",
        "replaced by its session's newer request"
    );
    assert!(
        input.start_loan().is_none(),
        "nothing runs before the user allows it"
    );
    assert!(input.awaits(b_id, false));
    approve(&mut input);
    assert!(
        !input.awaits(ask_id, false),
        "an approval-only request has its answer"
    );
    assert!(input.awaits(b_id, false), "a drag waits for its turn");
    assert_eq!(input.start_loan().unwrap(), (b_id, plan(2.0)));
    assert!(input.loan_ok.load(Ordering::Relaxed));
    assert!(input.start_loan().is_none(), "one loan at a time");
    assert_eq!(state(&input, &b, b_id), "running");
    input.finish_loan(b_id, None, true);
    assert_eq!(state(&input, &b, b_id), "completed");
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    assert!(!input.awaits(b_id, false));
    assert!(
        input.start_loan().is_none(),
        "the approval-only request never runs"
    );

    // A new drag joins the open grant; the user's touch stops it.
    let c_id = submit(&mut input, &b, "c", "Drag C", Some(plan(3.0)));
    assert_eq!(start_id(&mut input), Some(c_id));
    input.revoke();
    assert!(
        !input.loan_ok.load(Ordering::Relaxed),
        "the next event must not go"
    );
    assert_eq!(state(&input, &b, c_id), "stopping");
    assert!(
        input.ending().is_none(),
        "cleanup waits for the executor to let go"
    );
    input.finish_loan(c_id, None, true);
    assert_eq!(state(&input, &b, c_id), "stopped");
    let end = input.ending().unwrap();
    assert!(
        !end.restore,
        "a user who took control keeps the pointer where it is"
    );
    input.ended(end);
    assert!(input.ending().is_none());
}

#[test]
fn a_detached_drag_does_not_run_until_its_call_waits_again() {
    let (mut input, a) = one();
    let id = submit(&mut input, &a, "a", "Drag", Some(plan(1.0)));
    leave(&mut input, id);
    approve(&mut input);
    assert!(input.start_loan().is_none());
    input.attach(id);
    assert_eq!(start_id(&mut input), Some(id));
    input.finish_loan(id, Some("the window left the display".into()), false);
    let r = req_status(&input, &a, id);
    assert_eq!(r["state"], "stopped");
    assert_eq!(r["stopReason"], "Failed");
    assert_eq!(r["failure"], "the window left the display");
    // Nothing left to run: the grant idles out and ends normally.
    idle_out(&mut input);
    let end = input.ending().unwrap();
    assert!(
        end.restore,
        "a normal end puts the pointer and front app back"
    );
    input.ended(end);
}

#[test]
fn a_takeover_or_an_ended_display_stops_the_running_loan() {
    let (mut input, a) = one();
    let id = submit(&mut input, &a, "a", "Drag", Some(plan(1.0)));
    approve(&mut input);
    input.start_loan().unwrap();
    input.takeover(1, true);
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    input.finish_loan(id, None, true);
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["stopReason"],
        "Takeover"
    );
    input.takeover(1, false);
    let id = submit(&mut input, &a, "b", "Drag", Some(plan(2.0)));
    input.start_loan().unwrap();
    input.end_display(1);
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    assert!(
        input.queue.request(id).is_some(),
        "kept until the executor lets go"
    );
    input.finish_loan(id, None, true);
    assert!(
        input.queue.request(id).is_none(),
        "ended owners release their record after cleanup"
    );
}

/// A stopped request's status says whether its loan sent anything, so the
/// reply claims a click only when there was one.
#[test]
fn a_stopped_menu_item_says_whether_anything_was_sent() {
    for sent in [false, true] {
        let (mut input, a, _) = two();
        let item = Some(menu_item(1, "Electron"));
        let id = submit(&mut input, &a, "menu", "Choose", item);
        let status = |input: &InputQueue| input.status(&a, Some(id), true)["requests"][0].clone();
        assert!(status(&input)["sent"].is_null());
        approve(&mut input);
        input.start_loan().unwrap();
        input.finish_loan(id, Some("the menu item is disabled".into()), sent);
        assert_eq!(status(&input)["state"], "stopped");
        assert_eq!(status(&input)["sent"], sent);
    }
}

/// A menu item chosen with a real click is a loan like a drag. Once its call
/// has read the result, the result goes and the session is done: with
/// nothing else waiting, the grant ends and puts the pointer and front app
/// back. Another session's waiting drag keeps the grant open.
#[test]
fn a_menu_item_loan_ends_its_grant_when_nothing_else_waits() {
    let (mut input, a, b) = two();
    let item = menu_item(1, "Electron");
    if let Plan::MenuItem(menu) = &item {
        assert_eq!(menu.path.titles(), ["Go", "Previous view"]);
    }
    let id = submit(&mut input, &a, "menu", "Choose", Some(item.clone()));
    let drag = submit(&mut input, &b, "drag", "Drag", Some(plan(1.0)));
    assert_eq!(input.plan(id), Some(&item));
    approve(&mut input);
    assert_eq!(input.start_loan(), Some((id, item.clone())));
    input.finish_loan(id, None, true);
    assert_eq!(state(&input, &a, id), "completed");
    input.loan_done(&a, id);
    assert!(
        input.queue.request(id).is_none(),
        "the same press made again is a new request"
    );
    assert!(
        input.queue.grant().is_some(),
        "the other session's drag still waits"
    );
    run_loan(&mut input, drag);

    // Alone, the menu loan ends the grant as soon as its call is done.
    let id = submit(&mut input, &a, "menu", "Choose", Some(item));
    run_loan(&mut input, id);
    input.done(&b);
    input.loan_done(&a, id);
    let end = input.ending().expect("the grant ends with nothing waiting");
    assert!(
        end.restore,
        "a normal end puts the pointer and front app back"
    );
    input.ended(end);
}

/// A click with the user's pointer (ADR 0013, "Clicks"): declined, the
/// same click asked again finds the declined request and nothing runs;
/// allowed, it runs once, and when its call has read the result the
/// grant ends at once and puts the pointer and front app back.
#[test]
fn a_click_loan_runs_only_when_allowed_and_ends_its_grant() {
    use crate::real_click;
    let (mut input, a) = one();
    let click = click_plan(1, None, 1, "double_click", "WeCom");
    let token = real_click::operation(
        7,
        (300.0, 250.0),
        real_click::Click::of_action("double_click").unwrap(),
        0,
    );
    let declined = submit(&mut input, &a, &token, "Click", Some(click.clone()));
    input.decline(input.queue.approval());
    let again = submit(&mut input, &a, &token, "Click", Some(click.clone()));
    assert_eq!(again, declined, "the same click finds its declined request");
    assert_eq!(state(&input, &a, again), "declined");
    assert_eq!(input.start_loan(), None, "nothing runs once declined");

    let other = real_click::operation(
        7,
        (310.0, 250.0),
        real_click::Click::of_action("left_click").unwrap(),
        0,
    );
    let id = submit(&mut input, &a, &other, "Click", Some(click.clone()));
    assert_ne!(id, declined);
    assert_eq!(input.start_loan(), None, "nothing runs before approval");
    approve(&mut input);
    assert_eq!(input.start_loan(), Some((id, click)));
    input.finish_loan(id, None, true);
    assert_eq!(state(&input, &a, id), "completed");
    input.loan_done(&a, id);
    assert!(input.queue.request(id).is_none());
    let end = input.ending().expect("the grant ends with nothing waiting");
    assert!(end.restore);
    input.ended(end);
}

#[test]
fn an_unsent_click_reports_the_covering_window_and_recovery_advice() {
    let (mut input, owner) = one();
    let click = click_plan(1, None, 1, "left_click", "WeCom");
    let id = submit(&mut input, &owner, "click", "Click", Some(click));
    approve(&mut input);
    let Some((_, Plan::Click(plan))) = input.start_loan() else {
        panic!("expected an approved click")
    };
    let popup = WindowTarget {
        window_id: 8,
        ..plan.target
    };
    let failure = crate::real_click::check_host(plan.target, popup)
        .err()
        .map(str::to_owned);
    input.finish_loan(id, failure, false);
    let status = req_status(&input, &owner, id);
    assert_eq!(status["state"], "stopped");
    let why = status["failure"].as_str().expect("click refusal");
    assert!(why.contains("same app") && why.contains("screenshot"));
}

#[test]
fn a_popup_veto_after_the_first_click_does_not_report_nothing_sent() {
    use crate::open_menu::{AIM_GONE, AIM_GONE_AFTER_PRESS, press_reaches};
    use crate::real_click::Event::{Down, Move, Up};

    for (veto_at, expected) in [(1, AIM_GONE), (2, AIM_GONE_AFTER_PRESS)] {
        let (mut input, owner) = one();
        let Plan::Click(mut click) = click_plan(1, Some(1), 1, "double_click", "App") else {
            panic!("expected a click")
        };
        click.aim = Some(8);
        let id = submit(
            &mut input,
            &owner,
            "double",
            "Click",
            Some(Plan::Click(click)),
        );
        approve(&mut input);
        let Some((_, Plan::Click(plan))) = input.start_loan() else {
            panic!("expected an approved click")
        };
        let mut sent = Vec::new();
        for event in plan.click.events() {
            let hit = if event == Down(veto_at) {
                (7, 7)
            } else {
                (8, 8)
            };
            if !press_reaches(plan.aim.unwrap(), Some(hit)) {
                input.finish_loan(id, Some(AIM_GONE.into()), sent.contains(&Down(1)));
                break;
            }
            sent.push(event);
        }
        if veto_at == 2 {
            assert_eq!(sent, [Move, Down(1), Up(1)]);
        }
        let status = req_status(&input, &owner, id);
        assert_eq!(status["state"], "stopped");
        assert_eq!(status["failure"], expected);
    }
}

/// A click refused twice in a row because what was under its point
/// changed is counted, so the agent hears that the area keeps changing.
#[test]
fn a_click_refused_for_changing_content_counts_its_repeats() {
    let (mut input, a) = one();
    assert_eq!(input.content_changed(&a, Some("click:7:1,2:left:1:0")), 1);
    assert_eq!(input.content_changed(&a, Some("click:7:1,2:left:1:0")), 2);
    assert_eq!(input.content_changed(&a, Some("click:7:9,9:left:1:0")), 1);
    assert_eq!(input.content_changed(&a, None), 0);
    assert_eq!(input.content_changed(&a, Some("click:7:9,9:left:1:0")), 1);
}

#[test]
fn a_retried_element_action_finds_its_queued_click_even_past_the_operation_cut() {
    let (mut input, a) = one();
    let req = front(
        FrontMethod::Click,
        serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        42,
        "Dia",
    );
    // A set_value-sized call, longer than the queue keeps of an operation.
    let operation = format!("elementAction {}", "x".repeat(4000));
    assert_eq!(input.retry_front(&a, &operation), None);
    let id = submit_front(&mut input, &a, &operation, "Press in Dia", req);
    assert_eq!(input.retry_front(&a, &operation), Some(id));
    assert_eq!(input.retry_front(&a, "elementAction {}"), None);
}

#[test]
fn a_front_request_runs_when_its_app_leaves_the_front_without_asking() {
    let (mut input, a) = one();
    let req = front(
        FrontMethod::Click,
        serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        42,
        "Dia",
    );
    let id = submit_front(&mut input, &a, "click 10 20", "Click in Dia", req.clone());
    // No card asks and no notification: it needs no approval.
    assert_eq!(input.approval_count(), 0);
    assert_eq!(input.front(id), Some(&req));
    assert_eq!(state(&input, &a, id), "waiting_for_app");
    assert!(input.awaits(id, false));
    // Not yet 15 s: no line on the card.
    assert_eq!(input.waiting_line(1), None);
    assert!(!input.waiting_changed());
    assert!(input.start_front(id));
    input.requeue_front(id);
    assert!(input.start_front(id));
    input.finish_front(id, None, Some(true));
    assert_eq!(state(&input, &a, id), "completed");
    input.forget(id);
    assert!(input.front(id).is_none());
}

#[test]
fn a_waiting_line_shows_after_15_s_and_goes_with_the_next_action() {
    let (mut input, a) = one();
    // Half of a call's 30 s, so the user can let it continue meanwhile.
    assert_eq!(WAITING_LINE_MS, 15_000);
    input.preview_waiting(a.clone(), "Dia".into()).unwrap();
    assert_eq!(input.waiting_line(1).as_deref(), Some("Dia"));
    assert_eq!(input.waiting_count(), 1);
    assert!(input.waiting_changed());
    assert!(!input.waiting_changed());
    input.replace_fronts(&a);
    assert_eq!(input.waiting_line(1), None);
    assert!(input.waiting_changed());
}

#[test]
fn a_failed_front_request_says_why() {
    let (mut input, a) = one();
    let req = front(
        FrontMethod::Key,
        serde_json::json!({ "displayId": 1, "keys": "cmd+l" }),
        42,
        "Dia",
    );
    let id = submit_front(&mut input, &a, "key cmd+l", "Keys in Dia", req);
    assert!(input.start_front(id));
    input.finish_front(id, Some("the window left the display".into()), Some(false));
    let r = req_status(&input, &a, id);
    assert_eq!(r["state"], "stopped");
    assert_eq!(r["failure"], "the window left the display");
}

/// A front request can stop with part of its text typed, and its status
/// says so; one that never started sent nothing, whatever its run says.
#[test]
fn a_stopped_front_request_says_what_its_run_knows_of_its_input() {
    let (mut input, a) = one();
    let mut end = |started: bool, sent: Option<bool>| {
        let params = serde_json::json!({ "displayId": 1, "text": "hello" });
        let req = front(FrontMethod::Type, params, 42, "Dia");
        let id = submit_front(&mut input, &a, "type hello", "Text in Dia", req);
        assert!(!started || input.start_front(id));
        input.finish_front(id, Some("typed 3 of 5 characters".into()), sent);
        let r = req_status(&input, &a, id);
        assert_eq!(r["state"], "stopped");
        input.forget(id);
        r["sent"].clone()
    };
    assert_eq!(end(true, Some(true)), true);
    assert_eq!(end(true, Some(false)), false);
    assert!(end(true, None).is_null());
    assert_eq!(end(false, None), false);
}

fn key_x(pid: i32) -> Front {
    let params = serde_json::json!({ "displayId": 1, "keys": "x" });
    front(FrontMethod::Key, params, pid, "Dia")
}

#[test]
fn a_second_waiter_reads_the_same_outcome() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    assert!(input.age(id).is_some());
    let mut first = input.submitter_seat(id);
    let mut second = input.attach(id);
    assert!(first.is_some() && second.is_some());
    assert!(input.start_front(id));
    input.finish_front(id, None, Some(true));
    let mut answer = serde_json::Map::new();
    answer.insert("requestId".into(), serde_json::json!(id));
    input.keep_outcome(id, Ok(answer.clone()));
    assert_eq!(
        input.read_front(id, &mut first),
        Some(Ok(answer.clone())),
        "the call that ran it"
    );
    assert!(first.is_none() && input.queue.request(id).is_some());
    // The first call's agent goes on: the same key again is a new one.
    assert_eq!(input.retry_front(&a, "key x"), None);
    submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    assert_eq!(input.read_front(id, &mut second), Some(Ok(answer)));
    // Its last waiter read it: it is gone.
    assert!(input.queue.request(id).is_none());
    assert!(input.front(id).is_none());
}

#[test]
fn an_outcome_no_call_read_waits_for_the_next_one() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    assert!(input.start_front(id));
    // The call went away as its key went out.
    input.finish_front(id, None, Some(true));
    input.keep_outcome(id, Ok(serde_json::Map::new()));
    leave(&mut input, id);
    assert_eq!(input.retry_front(&a, "key x"), Some(id));
    let mut again = input.attach(id);
    assert!(input.read_front(id, &mut again).is_some());
    assert!(input.queue.request(id).is_none());
    // A newer action forgets one that nobody reads.
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    input.finish_front(id, Some("not sent".into()), Some(false));
    input.keep_outcome(id, Err(("failed", "not sent".into())));
    leave(&mut input, id);
    input.replace_fronts(&a);
    assert!(input.front(id).is_none());
}

#[test]
fn a_withdrawn_front_request_stays_until_the_next_action() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    let mut waits = input.submitter_seat(id);
    let mut withdraws = input.attach(id);
    assert_eq!(input.withdraw(&a, id), Ok(true));
    // The call that waited reads it first, and the withdrawing one after.
    assert_eq!(input.read_front(id, &mut waits), None);
    assert!(!input.wait_look(Some(id), true, &mut withdraws, false, false));
    let r = req_status(&input, &a, id);
    assert_eq!(
        (r["state"].as_str(), r["sent"].as_bool()),
        (Some("stopped"), Some(false))
    );
    submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    assert!(input.queue.request(id).is_none());
}

#[test]
fn a_front_wait_that_expires_detaches_in_the_same_step() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    let mut seat = input.submitter_seat(id);
    assert!(seat.is_some());
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
    assert!(req_status(&input, &a, id)["waitingOn"].is_null());
    // The deadline: the same step that decides the answer detaches it, so
    // nothing sends the key between the answer and a withdraw.
    assert!(!input.wait_look(Some(id), true, &mut seat, true, false));
    assert!(seat.is_none());
    assert!(!input.start_front(id));
    let r = req_status(&input, &a, id);
    assert_eq!(r["state"], "waiting_for_app");
    assert_eq!(r["waitingOn"], "detached");
    // `input_queue wait` makes it runnable again.
    assert!(input.attach(id).is_some());
    assert!(input.start_front(id));
}

#[test]
fn a_front_wait_that_expires_mid_send_stays_until_the_run_ends() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    let mut seat = input.submitter_seat(id);
    assert!(input.start_front(id));
    assert!(input.wait_look(Some(id), true, &mut seat, true, false));
    assert_eq!(input.withdraw(&a, id), Ok(true));
    assert_eq!(state(&input, &a, id), "stopping");
    assert!(input.wait_look(Some(id), true, &mut seat, true, true));
    assert!(seat.is_some());
    input.requeue_front(id);
    assert!(!input.wait_look(Some(id), true, &mut seat, true, false));
    assert!(seat.is_none());
    assert_eq!(state(&input, &a, id), "stopped");
}

#[test]
fn the_mode_and_the_waiting_line_skip_detached_fronts() {
    let (mut input, a, b) = two();
    let left = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    submit_front(&mut input, &b, "key x", "Keys in Dia", key_x(43));
    gate::advance_ms(WAITING_LINE_MS);
    assert_eq!(input.first_front(), Some((1, 42)));
    assert_eq!(input.waiting_line(1).as_deref(), Some("Dia"));
    // The first call's time is up: no hold starts for it, the card has
    // nothing to let continue, and a hold going on ends.
    leave(&mut input, left);
    assert_eq!(input.first_front(), Some((2, 43)));
    assert_eq!(input.waits_on(1), None);
    assert_eq!(input.waiting_line(1), None);
    assert_eq!(input.pending_on(1, 42), 0);
    assert_eq!(input.waiting_count(), 1);
    input.attach(left);
    assert_eq!(input.first_front(), Some((1, 42)));
    assert_eq!(input.waits_on(1), Some(42));
    assert_eq!(input.waiting_line(1).as_deref(), Some("Dia"));
    assert_eq!(input.pending_on(1, 42), 1);
    // Nor does either act on a display in a Takeover.
    input.takeover(1, true);
    assert_eq!(input.first_front(), Some((2, 43)));
    assert_eq!(input.waits_on(1), None);
}

#[test]
fn a_front_hold_keeps_the_front_while_a_withdrawn_action_still_stops() {
    let (mut input, a) = one();
    let id = submit_front(&mut input, &a, "key x", "Keys in Dia", key_x(42));
    assert!(input.start_hold(1, 42));
    assert!(input.start_front(id));
    assert_eq!(input.withdraw(&a, id), Ok(true));
    assert_eq!(input.running_on(1, 42), 1);
    assert_eq!(input.pending_on(1, 42), 1);
    input.requeue_front(id);
    assert_eq!(input.running_on(1, 42), 0);
    assert_eq!(input.pending_on(1, 42), 0);
}

#[test]
fn a_front_hold_counts_the_actions_on_its_app_and_stops_new_ones_as_it_ends() {
    let (mut input, a, b) = two();
    let dia = |pid| {
        front(
            FrontMethod::Key,
            serde_json::json!({ "keys": "x" }),
            pid,
            "Dia",
        )
    };
    let on_dia = submit_front(&mut input, &a, "key x", "Keys in Dia", dia(42));
    submit_front(&mut input, &b, "key y", "Keys in Notes", dia(43));
    // Scripts see the waiting line at once.
    assert_eq!(input.waiting_line(1), None);
    input.set_line_ms_for_tests(1);
    gate::advance_ms(5);
    assert_eq!(input.waiting_line(1).as_deref(), Some("Dia"));
    input.set_line_ms_for_tests(0);
    assert_eq!(input.waiting_line(1), None);
    // The display's own app, never another display's.
    assert_eq!(input.waits_on(1), Some(42));
    assert_eq!(input.waits_on(2), Some(43));
    assert_eq!(input.waits_on(3), None);
    assert_eq!(input.pending_on(1, 42), 1);
    assert_eq!(input.pending_on(2, 42), 0);

    assert!(input.start_hold(1, 42));
    assert!(!input.start_hold(2, 43));
    assert!(
        input
            .hold()
            .is_some_and(|h| h.app == 42 && h.display == 1 && !h.ending)
    );
    assert!(input.may_start(1, 42));
    // Another display's action on the held app waits for its own press.
    assert!(!input.may_start(2, 42));
    assert!(input.start_front(on_dia));
    assert_eq!(input.running_on(1, 42), 1);
    assert_eq!(input.pending_on(1, 42), 1);
    // Ending: nothing more starts on its app, others go on.
    input.end_hold();
    assert!(!input.may_start(1, 42));
    assert!(input.may_start(2, 43));
    input.finish_front(on_dia, None, Some(true));
    assert_eq!(input.running_on(1, 42), 0);
    assert_eq!(input.pending_on(1, 42), 0);
    input.clear_hold();
    assert!(input.hold().is_none());
    assert!(input.may_start(2, 42));
}
