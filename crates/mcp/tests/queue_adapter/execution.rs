use super::*;

/// The executor gets each loan in turn, only during a grant and only while
/// the agent's call waits; how it ended is what the agent sees.
#[test]
fn the_executor_runs_allowed_drags_in_order_and_reports_how_they_ended() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let a_id = input
        .submit(a.clone(), "a".into(), "Drag A".into(), Some(plan(1.0)))
        .unwrap();
    let b_id = input
        .submit(b.clone(), "b".into(), "Drag B".into(), Some(plan(2.0)))
        .unwrap();
    let ask = input
        .submit(a.clone(), "ask".into(), "Ask only".into(), None)
        .unwrap();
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
    assert!(input.approve(input.queue.approval()));
    assert!(
        !input.awaits(ask, false),
        "an approval-only request has its answer"
    );
    assert!(input.awaits(b_id, false), "a drag waits for its turn");
    let (id, p) = input.start_loan().unwrap();
    assert_eq!((id, p), (b_id, plan(2.0)));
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
    let c_id = input
        .submit(b.clone(), "c".into(), "Drag C".into(), Some(plan(3.0)))
        .unwrap();
    assert_eq!(input.start_loan().map(|l| l.0), Some(c_id));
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
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "a".into(), "Drag".into(), Some(plan(1.0)))
        .unwrap();
    input.detach(id);
    assert!(input.approve(input.queue.approval()));
    assert!(input.start_loan().is_none());
    input.attach(id);
    assert_eq!(input.start_loan().map(|l| l.0), Some(id));
    input.finish_loan(id, Some("the window left the display".into()), false);
    let s = input.status(&a, Some(id), false);
    assert_eq!(s["requests"][0]["state"], "stopped");
    assert_eq!(s["requests"][0]["stopReason"], "Failed");
    assert_eq!(s["requests"][0]["failure"], "the window left the display");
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
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "a".into(), "Drag".into(), Some(plan(1.0)))
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    input.start_loan().unwrap();
    input.takeover(1, true);
    assert!(!input.loan_ok.load(Ordering::Relaxed));
    input.finish_loan(id, None, true);
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["stopReason"],
        "Takeover"
    );
    input.takeover(1, false);
    let id = input
        .submit(a.clone(), "b".into(), "Drag".into(), Some(plan(2.0)))
        .unwrap();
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

/// A menu item chosen with a real click is a loan like a drag. Once its call
/// has read the result, the result goes and the session is done: with
/// nothing else waiting, the grant ends and puts the pointer and front app
/// back. Another session's waiting drag keeps the grant open.
#[test]
fn a_menu_item_loan_ends_its_grant_when_nothing_else_waits() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let item = Plan::MenuItem(MenuItem {
        target: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        app: "Electron".into(),
        path: vec![(3, "Go".into()), (0, "Previous view".into())],
    });
    if let Plan::MenuItem(menu) = &item {
        assert_eq!(menu.titles(), ["Go", "Previous view"]);
    }
    let id = input
        .submit(
            a.clone(),
            "menu".into(),
            "Choose".into(),
            Some(item.clone()),
        )
        .unwrap();
    let drag = input
        .submit(b.clone(), "drag".into(), "Drag".into(), Some(plan(1.0)))
        .unwrap();
    assert_eq!(input.plan(id), Some(&item));
    assert!(input.approve(input.queue.approval()));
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
    assert_eq!(input.start_loan().map(|l| l.0), Some(drag));
    input.finish_loan(drag, None, true);

    // Alone, the menu loan ends the grant as soon as its call is done.
    let id = input
        .submit(
            a.clone(),
            "menu".into(),
            "Choose".into(),
            Some(item.clone()),
        )
        .unwrap();
    assert_eq!(input.start_loan().map(|l| l.0), Some(id));
    input.finish_loan(id, None, true);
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
    use agent_screen_model::real_click;
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let click = Plan::Click(Click {
        target: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        frame: model::Rect::new(100.0, 100.0, 400.0, 300.0),
        menu: None,
        ax_pid: 1,
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        at: (300.0, 250.0),
        click: real_click::Click::of_action("double_click").unwrap(),
        flags: 0,
        app: "WeCom".into(),
        title: None,
        region: model::Rect::new(0.0, 0.0, 4.0, 4.0),
        look: vec![0; 48],
        element: None,
        asked_ms: 0,
        aim: None,
    });
    let token = || {
        real_click::operation(
            7,
            (300.0, 250.0),
            real_click::Click::of_action("double_click").unwrap(),
            0,
        )
    };
    let declined = input
        .submit(a.clone(), token(), "Click".into(), Some(click.clone()))
        .unwrap();
    input.decline(input.queue.approval());
    let again = input
        .submit(a.clone(), token(), "Click".into(), Some(click.clone()))
        .unwrap();
    assert_eq!(again, declined, "the same click finds its declined request");
    assert_eq!(state(&input, &a, again), "declined");
    assert_eq!(input.start_loan(), None, "nothing runs once declined");

    let other = real_click::operation(
        7,
        (310.0, 250.0),
        real_click::Click::of_action("left_click").unwrap(),
        0,
    );
    let id = input
        .submit(a.clone(), other, "Click".into(), Some(click.clone()))
        .unwrap();
    assert_ne!(id, declined);
    assert_eq!(input.start_loan(), None, "nothing runs before approval");
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan(), Some((id, click.clone())));
    input.finish_loan(id, None, true);
    assert_eq!(state(&input, &a, id), "completed");
    input.loan_done(&a, id);
    assert!(input.queue.request(id).is_none());
    let end = input.ending().expect("the grant ends with nothing waiting");
    assert!(end.restore);
    input.ended(end);
}

/// A click refused twice in a row because what was under its point
/// changed is counted, so the agent hears that the area keeps changing.
#[test]
fn a_click_refused_for_changing_content_counts_its_repeats() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    assert_eq!(input.content_changed(&a, Some("click:7:1,2:left:1:0")), 1);
    assert_eq!(input.content_changed(&a, Some("click:7:1,2:left:1:0")), 2);
    assert_eq!(input.content_changed(&a, Some("click:7:9,9:left:1:0")), 1);
    assert_eq!(input.content_changed(&a, None), 0);
    assert_eq!(input.content_changed(&a, Some("click:7:9,9:left:1:0")), 1);
}

#[test]
fn a_retried_element_action_finds_its_queued_click_even_past_the_operation_cut() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let front = Front {
        method: "click".into(),
        params: serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        pid: 42,
        app: "Dia".into(),
        look: None,
    };
    // A set_value-sized call, longer than the queue keeps of an operation.
    let operation = format!("elementAction {}", "x".repeat(4000));
    assert_eq!(input.retry_front(&a, &operation), None);
    let id = input
        .submit_front(a.clone(), operation.clone(), "Press in Dia".into(), front)
        .unwrap();
    assert_eq!(input.retry_front(&a, &operation), Some(id));
    assert_eq!(input.retry_front(&a, "elementAction {}"), None);
}

#[test]
fn a_front_request_runs_when_its_app_leaves_the_front_without_asking() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let front = Front {
        method: "click".into(),
        params: serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        pid: 42,
        app: "Dia".into(),
        look: None,
    };
    let id = input
        .submit_front(
            a.clone(),
            "click 10 20".into(),
            "Click in Dia".into(),
            front.clone(),
        )
        .unwrap();
    // No card asks and no notification: it needs no approval.
    assert_eq!(input.approval_count(), 0);
    assert_eq!(input.front(id), Some(&front));
    assert_eq!(
        input.status(&a, Some(id), false)["requests"][0]["state"],
        "waiting_for_app"
    );
    assert!(input.awaits(id, false));
    // Not yet 30 s: no line on the card.
    assert_eq!(input.waiting_line(1), None);
    assert!(!input.waiting_changed());
    assert!(input.start_front(id));
    input.requeue_front(id);
    assert!(input.start_front(id));
    input.finish_front(id, None);
    assert_eq!(
        input.status(&a, Some(id), false)["requests"][0]["state"],
        "completed"
    );
    input.forget(id);
    assert!(input.front(id).is_none());
}

#[test]
fn a_waiting_line_shows_after_30_s_and_goes_with_the_next_action() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    assert_eq!(WAITING_LINE_MS, 30_000);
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
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let front = Front {
        method: "key".into(),
        params: serde_json::json!({ "displayId": 1, "keys": "cmd+l" }),
        pid: 42,
        app: "Dia".into(),
        look: None,
    };
    let id = input
        .submit_front(a.clone(), "key cmd+l".into(), "Keys in Dia".into(), front)
        .unwrap();
    assert!(input.start_front(id));
    input.finish_front(id, Some("the window left the display".into()));
    let state = input.status(&a, Some(id), false);
    assert_eq!(state["requests"][0]["state"], "stopped");
    assert_eq!(
        state["requests"][0]["failure"],
        "the window left the display"
    );
}

#[test]
fn a_background_run_keeps_its_outcome_for_the_next_call() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let front = Front {
        method: "key".into(),
        params: serde_json::json!({ "displayId": 1, "keys": "x" }),
        pid: 42,
        app: "Dia".into(),
        look: None,
    };
    let id = input
        .submit_front(a.clone(), "key x".into(), "Keys in Dia".into(), front)
        .unwrap();
    assert!(input.age(id).is_some());
    input.detach(id);
    // One background run per request.
    assert!(input.drive(id));
    assert!(!input.drive(id));
    assert!(input.start_front(id));
    input.finish_front(id, None);
    let mut answer = serde_json::Map::new();
    answer.insert("requestId".into(), serde_json::json!(id));
    input.keep_outcome(id, Ok(answer.clone()));
    // Kept until a call reads it, once.
    assert_eq!(input.take_outcome(id), Some(Ok(answer)));
    assert_eq!(input.take_outcome(id), None);
    // A newer action forgets the finished request and what it kept.
    input.keep_outcome(id, Err(("failed", "not sent".into())));
    input.replace_fronts(&a);
    assert!(input.front(id).is_none());
    assert_eq!(input.take_outcome(id), None);
}

#[test]
fn a_front_hold_counts_the_actions_on_its_app_and_stops_new_ones_as_it_ends() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let front = |pid: i32| Front {
        method: "key".into(),
        params: serde_json::json!({ "keys": "x" }),
        pid,
        app: "Dia".into(),
        look: None,
    };
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let on_dia = input
        .submit_front(a, "key x".into(), "Keys in Dia".into(), front(42))
        .unwrap();
    input
        .submit_front(b, "key y".into(), "Keys in Notes".into(), front(43))
        .unwrap();
    // Scripts see the waiting line at once.
    assert_eq!(input.waiting_line(1), None);
    input.set_line_ms_for_tests(1);
    std::thread::sleep(std::time::Duration::from_millis(5));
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
    input.finish_front(on_dia, None);
    assert_eq!(input.running_on(1, 42), 0);
    assert_eq!(input.pending_on(1, 42), 0);
    input.clear_hold();
    assert!(input.hold().is_none());
    assert!(input.may_start(2, 42));
}
