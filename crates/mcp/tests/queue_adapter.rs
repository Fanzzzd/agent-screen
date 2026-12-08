//! Compile the app's actual OS-free queue coordinator into this isolated
//! harness. It exercises lifecycle and projection without linking GPUI,
//! creating a display, or sending input.

use agent_screen_model::model;

/// The app's Autonomy Mode, which reads OS state there: Ask here, and no
/// Protected App, so the coordinator decides as 0.1.44 did. A test sets
/// its own thread's mode and Protected App pids with `set_mode` and
/// `protect`; every test runs on its own thread, so the defaults hold for
/// the rest.
#[allow(dead_code)]
mod autonomy {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static MODE: Cell<agent_screen_model::autonomy::Mode> =
            const { Cell::new(agent_screen_model::autonomy::Mode::Ask) };
        static PROTECTED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    pub fn mode() -> agent_screen_model::autonomy::Mode {
        MODE.with(Cell::get)
    }

    pub fn protected_pid(pid: i32) -> bool {
        PROTECTED.with(|p| p.borrow().contains(&pid))
    }

    pub fn set_mode(mode: agent_screen_model::autonomy::Mode) {
        MODE.with(|m| m.set(mode));
    }

    pub fn protect(pids: &[i32]) {
        PROTECTED.with(|p| *p.borrow_mut() = pids.to_vec());
    }
}

#[path = "../../../apps/macos/src/input_queue.rs"]
mod app_input_queue;

use app_input_queue::{
    Click, Direct, DirectAction, Drag, Front, InputQueue, MenuItem, Plan, WAITING_LINE_MS,
};
use std::sync::atomic::Ordering;

fn owner(connection: u64) -> model::Owner {
    model::Owner {
        session_key: format!("session{connection}"),
        client: "Test".into(),
        title: "Queue".into(),
        connection,
    }
}

#[test]
fn approval_decline_withdraw_done_and_revoke_use_the_app_coordinator() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let a_id = input
        .submit(a.clone(), "a".into(), "Drag A".into(), None)
        .unwrap();
    assert!(input.approval_count() > 0);
    let old_card = input.queue.approval();
    input.decline(old_card);
    assert_eq!(
        input.status(&a, Some(a_id), false)["requests"][0]["state"],
        "declined"
    );
    let b_id = input
        .submit(b.clone(), "b".into(), "Drag B".into(), None)
        .unwrap();
    assert!(!input.approve(old_card));
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.elapsed_seconds(), Some(0));
    // B only asked and nothing waits to run, so the grant idles.
    assert_eq!(input.idle_seconds(), Some(0));
    assert!(input.withdraw(&a, b_id).is_err());
    input.done(&a);
    assert!(input.queue.grant().is_some());
    input.revoke();
    assert!(input.queue.grant().is_none());
    assert_eq!(input.idle_seconds(), None);
    settle(&mut input);
    assert!(input.approve(input.queue.approval()));
    input.done(&b);
    assert!(input.queue.grant().is_none());
    assert!(input.approval_count() == 0);
    input.end_display(1);
    assert!(input.owner(1, 1).is_err());
    assert!(input.owner(2, 2).is_ok());
    input.tick();
}

fn displays(ids: &[u32]) -> model::Displays<()> {
    let mut d = model::Displays::default();
    for &id in ids {
        d.add(
            id,
            format!("d{id}"),
            (800.0, 600.0),
            Some(owner(id.into())),
            (),
        );
    }
    d
}

/// The grant ends on its own after its idle time; the model's clock is
/// moved instead of sleeping 30 seconds.
fn idle_out(input: &mut InputQueue) {
    input
        .queue
        .tick(input.now() + agent_screen_model::input_queue::IDLE_MS);
    input.tick();
    assert!(input.queue.grant().is_none());
}

/// The executor's cleanup after a grant ends, as the shell does it.
fn settle(input: &mut InputQueue) {
    if let Some(end) = input.ending() {
        input.ended(end);
    }
}

fn expire(input: &mut InputQueue) {
    idle_out(input);
    settle(input);
}

#[test]
fn an_approved_batch_is_not_asked_again_when_its_unexecuted_grant_idles_out() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let d = displays(&[1, 2]);
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let a_id = input
        .submit(a.clone(), "a".into(), "Drag A".into(), None)
        .unwrap();
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&d), Some(1));
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert!(
        input.approval_count() == 0,
        "the user already allowed this request; asking again repeats the card and notification"
    );
    assert_eq!(input.card_display(&d), None);
    // The agent sees that nothing ran and that no card will ask again.
    let state = input.status(&a, Some(a_id), false);
    assert_eq!(state["requests"][0]["state"], "approval_lapsed");
    assert_eq!(state["executorAvailable"], true);
    // A new request asks again, for its whole batch.
    input
        .submit(b.clone(), "b".into(), "Drag B".into(), None)
        .unwrap();
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&d), Some(2));
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert!(input.approval_count() == 0);
    // A revocation takes the approval back.
    input
        .submit(a.clone(), "a2".into(), "Drag A again".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    input.revoke();
    assert!(input.approval_count() > 0);
}

#[test]
fn a_request_from_a_takeover_display_is_still_asked_after_the_grant() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    input.submit(a, "a".into(), "Drag A".into(), None).unwrap();
    input.takeover(2, true);
    input.submit(b, "b".into(), "Drag B".into(), None).unwrap();
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    input.takeover(2, false);
    // The grant never covered display 2, which was in a Takeover.
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&displays(&[1, 2])), Some(2));
}

fn state(input: &InputQueue, owner: &agent_screen_model::input_queue::Owner, id: u64) -> String {
    input.status(owner, Some(id), false)["requests"][0]["state"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A request the user allowed whose grant ended with nothing run is not
/// asked about again, so the agent must not be told to keep waiting.
#[test]
fn a_lapsed_approval_is_its_own_state_and_ends_the_wait() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "drag".into(), "Drag".into(), None)
        .unwrap();
    assert_eq!(state(&input, &a, id), "queued");
    assert!(input.awaits(id, false));
    assert!(input.approve(input.queue.approval()));
    assert_eq!(state(&input, &a, id), "approved");
    expire(&mut input);
    let lapsed = input.status(&a, Some(id), false);
    assert_eq!(lapsed["requests"][0]["state"], "approval_lapsed");
    assert!(lapsed["requests"][0]["next"].is_string());
    assert!(!input.awaits(id, false));
    // The same token is the same request: no new prompt, no wait.
    let retry = input
        .submit(a.clone(), "drag".into(), "Drag".into(), None)
        .unwrap();
    assert_eq!(retry, id);
    assert_eq!(state(&input, &a, id), "approval_lapsed");
    assert!(input.approval_count() == 0);
    // A new token replaces it and is asked about.
    let other = input
        .submit(a.clone(), "other".into(), "Drag".into(), None)
        .unwrap();
    assert_ne!(other, id);
    assert_eq!(state(&input, &a, id), "stopped");
    assert_eq!(state(&input, &a, other), "queued");
    assert!(input.approval_count() > 0);
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert_eq!(state(&input, &a, other), "approval_lapsed");
    // Withdrawing and asking again starts a fresh request the card asks about.
    input.withdraw(&a, other).unwrap();
    let again = input
        .submit(a.clone(), "other".into(), "Drag".into(), None)
        .unwrap();
    assert_ne!(again, other);
    assert_eq!(state(&input, &a, again), "queued");
    assert!(input.approval_count() > 0);
    // A revocation takes the approval back: the card asks again.
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert_eq!(state(&input, &a, again), "approval_lapsed");
    input.revoke();
    assert_eq!(state(&input, &a, again), "queued");
    assert!(input.approval_count() > 0);
}

#[test]
fn ended_or_withdrawn_approved_requests_leave_the_approved_set() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let a_id = input
        .submit(a.clone(), "a".into(), "Drag".into(), None)
        .unwrap();
    let b_id = input
        .submit(b.clone(), "b".into(), "Drag".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    input.end_display(1);
    input.withdraw(&b, b_id).unwrap();
    expire(&mut input);
    assert!(!input.approved.contains(&a_id));
    assert!(!input.approved.contains(&b_id));
    input.register(1, &owner(3));
    let c = input.owner(1, 3).unwrap();
    let c_id = input
        .submit(c.clone(), "a".into(), "Drag".into(), None)
        .unwrap();
    assert_eq!(state(&input, &c, c_id), "queued");
    assert!(input.approval_count() > 0);
}

#[test]
fn a_takeover_during_the_grant_keeps_the_request_allowed() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "a".into(), "Drag".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    input.takeover(1, true);
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["state"],
        "takeover"
    );
    expire(&mut input);
    input.takeover(1, false);
    assert_eq!(state(&input, &a, id), "approval_lapsed");
    assert!(input.approval_count() == 0);
}

#[test]
fn a_help_request_outranks_an_open_grant_card() {
    use agent_screen_model::card::{self, Card};
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let mut d = displays(&[1, 2]);
    let b = input.owner(2, 2).unwrap();
    input.submit(b, "b".into(), "Drag".into(), None).unwrap();
    assert!(input.approve(input.queue.approval()));
    let pick = |d: &model::Displays<()>, input: &InputQueue| {
        card::select(d, None, input.card_display(d), false)
    };
    assert_eq!(pick(&d, &input), Some(Card::Input(2)));
    d.request_help(1, "Sign in".into(), Vec::new(), true)
        .unwrap();
    assert_eq!(pick(&d, &input), Some(Card::Help(1)));
    d.request_help(2, "Code".into(), Vec::new(), true).unwrap();
    d.withdraw_help(1);
    assert_eq!(pick(&d, &input), Some(Card::Help(2)));
    d.withdraw_help(2);
    assert_eq!(pick(&d, &input), Some(Card::Input(2)));
}

/// The card a new request brings lists every waiting request, a lapsed one
/// included, so Not Now answers the whole batch the user saw.
#[test]
fn not_now_on_a_later_card_declines_a_lapsed_request_it_lists() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    input.register(2, &owner(2));
    let a = input.owner(1, 1).unwrap();
    let b = input.owner(2, 2).unwrap();
    let a_id = input
        .submit(a.clone(), "a".into(), "Drag".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert_eq!(state(&input, &a, a_id), "approval_lapsed");
    let b_id = input
        .submit(b.clone(), "b".into(), "Drag".into(), None)
        .unwrap();
    assert!(input.approval_count() > 0);
    let listed: Vec<_> = input.queue.waiting().map(|r| r.id).collect();
    assert_eq!(listed, vec![a_id, b_id]);
    input.decline(input.queue.approval());
    assert_eq!(state(&input, &a, a_id), "declined");
    assert_eq!(state(&input, &b, b_id), "declined");
}

fn plan(x: f64) -> Plan {
    Plan::Drag(Drag {
        target: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        frame: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        drop: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        drop_frame: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        from_pid: 1,
        to_pid: 1,
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        from: (x, 10.0),
        to: (x + 50.0, 10.0),
        flags: 0,
        aim: None,
    })
}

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

/// Ask's reference (ADR 0025): with the mode at Ask no tile says it waits
/// for the user's hands, and the oldest front request is the one a hold
/// would serve. A grant the mode opens admits the waiting drag and ends,
/// once it ran, with restoration.
#[test]
fn the_mode_hooks_keep_asks_decisions_and_a_mode_grant_restores() {
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    assert!(!input.hands_line(1));
    input.hands_preview.insert(1);
    assert!(input.hands_line(1), "the preview shows the line");
    input.hands_preview.clear();
    let front = Front {
        method: "click".into(),
        params: serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        pid: 42,
        app: "Dia".into(),
        look: None,
    };
    input
        .submit_front(a.clone(), "click 1 2".into(), "Click in Dia".into(), front)
        .unwrap();
    assert_eq!(input.first_front(), Some((1, 42)));
    let id = input
        .submit(a.clone(), "drag".into(), "Drag A".into(), Some(plan(1.0)))
        .unwrap();
    assert!(input.asks(id), "Ask shows the card");
    assert!(input.open_by_mode(agent_screen_model::autonomy::Mode::Auto));
    assert_eq!(
        input.queue.mode_grant(),
        Some(agent_screen_model::autonomy::Mode::Auto)
    );
    let (loan, _) = input.start_loan().expect("the drag runs");
    assert_eq!(loan, id);
    input.finish_loan(id, None, true);
    assert_eq!(input.ending().map(|end| end.restore), Some(true));
}

#[test]
fn direct_user_display_plan_tracks_ended_only_direct() {
    use agent_screen_model::keychord::KeyChord;
    use agent_screen_model::real_click::{Button, Click as RealClick};

    let area = model::Rect::new(0.0, 0.0, 1440.0, 900.0);
    let chord = KeyChord::parse("return").unwrap();
    let actions = [
        DirectAction::Click {
            at: (100.0, 200.0),
            click: RealClick::new(Button::Left, 1).unwrap(),
            flags: 0,
        },
        DirectAction::Move {
            at: (120.0, 220.0),
            flags: 0,
        },
        DirectAction::Drag {
            from: (10.0, 10.0),
            to: (50.0, 50.0),
            button: Button::Left,
            flags: 0,
        },
        DirectAction::Scroll {
            at: (100.0, 200.0),
            delta: (0.0, -3.0),
            flags: 0,
        },
        DirectAction::Type { text: "ok".into() },
        DirectAction::Key {
            chords: vec![chord],
            label: "return".into(),
        },
        DirectAction::HoldKey {
            chord,
            duration_ms: 100,
            label: "return".into(),
        },
        DirectAction::Element {
            token: 1,
            window: model::WindowTarget {
                pid: 42,
                window_id: 99,
            },
            element: 3,
            action: "press".into(),
            value: None,
        },
    ];

    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    for (i, action) in actions.into_iter().enumerate() {
        let direct = Plan::Direct(Direct {
            area,
            display_name: "Built-in Retina Display".into(),
            target_pids: None,
            to_pids: None,
            action,
            needs_allow: false,
        });
        let id = input
            .submit(
                a.clone(),
                format!("direct-{i}"),
                "Direct".into(),
                Some(direct),
            )
            .unwrap();
        assert!(input.open_by_mode(agent_screen_model::autonomy::Mode::Auto));
        let (loan, _) = input.start_loan().expect("direct loan starts");
        assert_eq!(loan, id);
        input.finish_loan(id, None, true);
        assert!(
            input.take_ended_only_direct(),
            "direct-only grant records ended_only_direct"
        );
        assert!(
            !input.take_ended_only_direct(),
            "ended_only_direct is consumed once"
        );
        settle(&mut input);
    }
}

#[test]
fn a_direct_plan_that_needs_allow_runs_only_on_the_users_allow() {
    let area = model::Rect {
        x: 0.0,
        y: 0.0,
        width: 1440.0,
        height: 900.0,
    };
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let prompt = Plan::Direct(Direct {
        area,
        display_name: "Built-in Retina Display".into(),
        target_pids: Some(agent_screen_model::direct_input::EndpointPids::host_only(
            77,
        )),
        to_pids: None,
        action: DirectAction::Click {
            at: (700.0, 400.0),
            click: agent_screen_model::real_click::Click::new(
                agent_screen_model::real_click::Button::Left,
                1,
            )
            .unwrap(),
            flags: 0,
        },
        needs_allow: true,
    });
    let id = input
        .submit(
            a.clone(),
            "direct-prompt".into(),
            "Click".into(),
            Some(prompt),
        )
        .unwrap();
    let r = input.queue.request(id).unwrap();
    assert!(r.each && r.ask_only && !r.approved);
    // The mode opens no grant for it, and the card asks the user.
    assert!(!input.open_by_mode(agent_screen_model::autonomy::Mode::Yolo));
    assert!(input.start_loan().is_none());
    assert!(input.asks(id));
    // The user's Allow covers this very request.
    assert!(input.queue.allow(input.queue.approval(), input.now()));
    assert!(input.queue.request(id).unwrap().approved);
    let (loan, _) = input.start_loan().expect("allowed direct loan starts");
    assert_eq!(loan, id);
    input.finish_loan(id, None, true);
}

#[test]
fn rebind_owner_migrates_same_session_and_retires_element_tokens() {
    let mut input = InputQueue::default();
    let area = model::Rect {
        x: 0.0,
        y: 0.0,
        width: 1440.0,
        height: 900.0,
    };
    let mut first = owner(1);
    first.session_key = "shared-session".into();
    let mut second = owner(2);
    second.session_key = "shared-session".into();
    let foreign = owner(3);

    input.register(10, &first);
    let a = input.owner(10, 1).unwrap();
    let element_plan = |token| {
        Plan::Direct(Direct {
            area,
            display_name: "Built-in Retina Display".into(),
            target_pids: Some(agent_screen_model::direct_input::EndpointPids::host_only(
                42,
            )),
            to_pids: None,
            action: DirectAction::Element {
                token,
                window: model::WindowTarget {
                    pid: 42,
                    window_id: 99,
                },
                element: 3,
                action: "press".into(),
                value: None,
            },
            needs_allow: false,
        })
    };

    // First submit holds token 77; duplicate submit with the same operation
    // keeps the original plan and immediately retires redundant token 88.
    let id = input
        .submit(
            a.clone(),
            "press:99:3".into(),
            "Press button".into(),
            Some(element_plan(77)),
        )
        .unwrap();
    let dup = input
        .submit(
            a.clone(),
            "press:99:3".into(),
            "Press button".into(),
            Some(element_plan(88)),
        )
        .unwrap();
    assert_eq!(dup, id);
    assert_eq!(input.drain_retired_element_tokens(), vec![88]);

    // A foreign session cannot steal ownership via rebind.
    assert!(!input.rebind_owner(10, &foreign));
    assert!(input.owner(10, 1).is_ok());

    // Rebinding to another connection of the same session succeeds, stops the
    // previous connection's queued plan, and retires token 77.
    assert!(input.rebind_owner(10, &second));
    assert!(input.owner(10, 1).is_err());
    let b = input.owner(10, 2).expect("new connection owns display");
    assert_eq!(input.drain_retired_element_tokens(), vec![77]);

    // The new connection can submit fresh element actions, and terminal
    // states (decline or end_display) retire their tokens immediately.
    input
        .submit(
            b.clone(),
            "press:99:4".into(),
            "Press next".into(),
            Some(element_plan(99)),
        )
        .unwrap();
    input.decline(input.queue.approval());
    assert_eq!(input.drain_retired_element_tokens(), vec![99]);

    input
        .submit(
            b,
            "press:99:5".into(),
            "Press last".into(),
            Some(element_plan(101)),
        )
        .unwrap();
    input.end_display(10);
    assert_eq!(input.drain_retired_element_tokens(), vec![101]);
}

fn drag_between(source: i32, drop: i32) -> Plan {
    let Plan::Drag(mut drag) = plan(1.0) else {
        unreachable!()
    };
    drag.target.pid = source;
    drag.drop.pid = drop;
    drag.from_pid = source;
    drag.to_pid = drop;
    Plan::Drag(drag)
}

fn drag_hosted(host_from: i32, from_pid: i32, host_to: i32, to_pid: i32) -> Plan {
    let Plan::Drag(mut drag) = plan(1.0) else {
        unreachable!()
    };
    drag.target.pid = host_from;
    drag.drop.pid = host_to;
    drag.from_pid = from_pid;
    drag.to_pid = to_pid;
    Plan::Drag(drag)
}

fn click_with(target: i32, menu: Option<i32>, ax_pid: i32) -> Plan {
    use agent_screen_model::real_click;
    Plan::Click(Click {
        target: model::WindowTarget {
            pid: target,
            window_id: 7,
        },
        frame: model::Rect::new(100.0, 100.0, 400.0, 300.0),
        menu: menu.map(|pid| {
            (
                model::WindowTarget { pid, window_id: 8 },
                model::Rect::new(120.0, 120.0, 80.0, 80.0),
            )
        }),
        ax_pid,
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        at: (300.0, 250.0),
        click: real_click::Click::of_action("left_click").unwrap(),
        flags: 0,
        app: "App".into(),
        title: None,
        region: model::Rect::new(0.0, 0.0, 4.0, 4.0),
        look: vec![0; 48],
        element: None,
        asked_ms: 0,
        aim: None,
    })
}

/// Submits `plan` for session 1 on display 1 and returns its id.
fn submit_plan(input: &mut InputQueue, plan: Plan) -> u64 {
    submit_as(input, 1, plan)
}

/// Submits `plan` for session `n` on display `n`. Sessions each have one
/// waiting action: a later one of the same session replaces the earlier.
fn submit_as(input: &mut InputQueue, n: u32, plan: Plan) -> u64 {
    if input.owner(n, u64::from(n)).is_err() {
        input.register(n, &owner(u64::from(n)));
    }
    let who = input.owner(n, u64::from(n)).unwrap();
    input
        .submit(who, "op".into(), "Reason".into(), Some(plan))
        .unwrap()
}

#[test]
fn a_protected_app_at_either_end_of_a_drag_asks_in_every_mode() {
    use agent_screen_model::autonomy::Mode;
    for mode in [Mode::Auto, Mode::Yolo] {
        for (source, drop) in [(1, 2), (2, 1)] {
            autonomy::set_mode(mode);
            autonomy::protect(&[2]);
            let mut input = InputQueue::default();
            let id = submit_plan(&mut input, drag_between(source, drop));
            assert!(input.queue.request(id).unwrap().ask_only);
            assert!(input.asks(id), "{mode:?} {source}->{drop} shows the card");
            assert!(!input.mode_waits(id));
            assert!(!input.mode_wanted());
            assert!(input.approval_count() > 0);
            assert!(!input.open_by_mode(mode), "the mode opens no grant");
            assert!(input.queue.grant().is_none());
            assert!(input.start_loan().is_none());
            assert!(input.asks(id));
        }
    }
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn a_drag_between_unprotected_apps_runs_under_a_mode_grant() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Auto);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    let id = submit_plan(&mut input, drag_between(1, 3));
    assert!(!input.queue.request(id).unwrap().ask_only);
    assert!(input.mode_waits(id));
    assert!(input.mode_wanted());
    assert!(!input.asks(id));
    assert!(input.open_by_mode(Mode::Auto));
    let (loan, _) = input.start_loan().expect("the drag runs");
    assert_eq!(loan, id);
    input.finish_loan(id, None, true);
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn a_protected_menu_or_hosted_view_in_a_click_asks_in_every_mode() {
    use agent_screen_model::autonomy::Mode;
    autonomy::protect(&[2]);
    for mode in [Mode::Auto, Mode::Yolo] {
        autonomy::set_mode(mode);
        for (name, plan, ask) in [
            ("protected menu", click_with(1, Some(2), 1), true),
            ("protected ax_pid", click_with(1, None, 2), true),
            ("protected target", click_with(2, None, 2), true),
            ("unprotected ax_pid -1", click_with(1, None, -1), false),
            ("unprotected all", click_with(1, Some(3), 4), false),
        ] {
            let mut input = InputQueue::default();
            let id = submit_plan(&mut input, plan);
            assert_eq!(
                input.queue.request(id).unwrap().ask_only,
                ask,
                "{mode:?} {name}"
            );
            assert_eq!(input.asks(id), ask, "{mode:?} {name}");
            assert_eq!(input.mode_waits(id), !ask, "{mode:?} {name}");
            assert_eq!(input.open_by_mode(mode), !ask, "{mode:?} {name}");
        }
    }
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn a_protected_menu_item_asks_in_every_mode() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Yolo);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    let item = MenuItem {
        target: model::WindowTarget {
            pid: 2,
            window_id: 7,
        },
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        app: "Settings".into(),
        path: vec![(3, "Go".into()), (0, "Previous view".into())],
    };
    let id = submit_plan(&mut input, Plan::MenuItem(item));
    assert!(input.queue.request(id).unwrap().ask_only);
    assert!(input.asks(id));
    assert!(!input.open_by_mode(Mode::Yolo));
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

/// A request that only the user may allow keeps its card both during and
/// after a mode grant for another request owned by the same session.
#[test]
fn an_ask_only_request_waiting_through_a_mode_grant_still_asks_during_and_after_it() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Auto);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    let shared = owner(1);
    input.register(1, &shared);
    input.register(2, &shared);
    let on_1 = input.owner(1, 1).unwrap();
    let on_2 = input.owner(2, 1).unwrap();
    let protected = input
        .submit(
            on_1,
            "prot".into(),
            "Protected drag".into(),
            Some(drag_between(1, 2)),
        )
        .unwrap();
    let plain = input
        .submit(
            on_2,
            "plain".into(),
            "Plain drag".into(),
            Some(drag_between(1, 3)),
        )
        .unwrap();
    let both = displays(&[1, 2]);
    assert!(input.queue.request(protected).unwrap().ask_only);
    assert!(input.queue.request(protected).unwrap().each);
    assert!(!input.queue.request(plain).unwrap().ask_only);
    assert!(input.open_by_mode(Mode::Auto));
    assert!(
        !input.approved.contains(&protected),
        "a mode grant never approves it"
    );
    // Even while the mode grant is open for the same session's unprotected
    // display, the protected request stays asking and claims the card.
    assert!(input.asks(protected), "the card asks during the mode grant");
    assert!(!input.asks(plain));
    assert_eq!(input.approval_count(), 1);
    assert_eq!(input.card_display(&both), Some(1));
    assert_eq!(input.grant_display(&both), Some(1));
    let (loan, _) = input.start_loan().expect("the plain drag runs");
    assert_eq!(
        input.card_display(&both),
        Some(1),
        "the protected request keeps the card while the plain drag runs"
    );
    assert_eq!(loan, plain);
    input.finish_loan(plain, None, true);
    input.tick();
    assert!(!input.approved.contains(&protected));
    idle_out(&mut input);
    settle(&mut input);
    assert!(input.queue.grant().is_none());
    assert_eq!(
        input.queue.request(protected).unwrap().status,
        agent_screen_model::input_queue::Status::Queued
    );
    assert!(input.asks(protected), "the user is still asked after it");
    assert_eq!(input.approval_count(), 1);
    assert_eq!(input.card_display(&both), Some(1));
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

/// A grant Auto or YOLO opened shows no menu-bar card, waiting, running
/// or after its run: the Input Bar names its display instead. A grant the user
/// allowed keeps its card.
#[test]
fn a_mode_grant_shows_no_card_but_the_bar_names_its_display() {
    use agent_screen_model::autonomy::Mode;
    for mode in [Mode::Auto, Mode::Yolo] {
        autonomy::set_mode(mode);
        let mut input = InputQueue::default();
        input.register(1, &owner(1));
        let a = input.owner(1, 1).unwrap();
        let d = displays(&[1]);
        let id = input
            .submit(a.clone(), "a".into(), "Drag A".into(), Some(plan(1.0)))
            .unwrap();
        assert!(input.open_by_mode(mode));
        assert_eq!(input.queue.mode_grant(), Some(mode));
        assert_eq!(input.card_display(&d), None, "{mode:?}: waiting");
        assert_eq!(input.grant_display(&d), Some(1));
        let (loan, _) = input.start_loan().expect("the drag runs");
        assert_eq!(loan, id);
        assert_eq!(input.card_display(&d), None, "{mode:?}: running");
        assert_eq!(input.grant_display(&d), Some(1));
        input.finish_loan(id, None, true);
        input.tick();
        settle(&mut input);
        assert_eq!(input.card_display(&d), None, "{mode:?}: after");
        if input.queue.grant().is_none() {
            assert_eq!(input.grant_display(&d), None);
        }
    }
    autonomy::set_mode(Mode::Ask);
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let d = displays(&[1]);
    let id = input
        .submit(a, "a".into(), "Drag A".into(), Some(plan(1.0)))
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.queue.mode_grant(), None);
    assert_eq!(input.card_display(&d), Some(1), "the user's grant keeps it");
    input.start_loan().expect("the drag runs");
    assert_eq!(input.card_display(&d), Some(1));
    input.finish_loan(id, None, true);
    input.tick();
    assert_eq!(input.card_display(&d), Some(1));
}

#[test]
fn retrying_a_planless_request_with_a_protected_plan_asks_and_blocks_mode_grants() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Auto);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "shared-op".into(), "Need mouse".into(), None)
        .unwrap();
    assert!(!input.queue.request(id).unwrap().ask_only);
    // Suppose the planless request was approved and lapsed before a protected
    // plan attaches under the same operation key.
    assert!(input.approve(input.queue.approval()));
    expire(&mut input);
    assert!(input.approved.contains(&id));

    let retry = input
        .submit(
            a,
            "shared-op".into(),
            "Drag into protected app".into(),
            Some(drag_between(1, 2)),
        )
        .unwrap();
    assert_eq!(retry, id);
    let r = input.queue.request(id).unwrap();
    assert!(r.ask_only);
    assert!(r.each);
    assert!(!r.approved);
    assert!(!input.approved.contains(&id));
    assert!(input.asks(id));
    assert!(!input.open_by_mode(Mode::Auto));
    assert!(input.start_loan().is_none());
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn a_protected_request_does_not_piggyback_on_an_open_user_grant() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    let plain = submit_as(&mut input, 1, drag_between(1, 3));
    assert!(input.approve(input.queue.approval()));
    let (loan, _) = input.start_loan().unwrap();
    assert_eq!(loan, plain);
    input.finish_loan(plain, None, true);

    // While the user's grant is open, a protected request on another display
    // must not run without its own Allow.
    let protected = submit_as(&mut input, 2, drag_between(1, 2));
    assert!(input.queue.request(protected).unwrap().each);
    assert!(!input.queue.request(protected).unwrap().approved);
    assert!(!input.approved.contains(&protected));
    assert!(input.start_loan().is_none());

    // After the user grant ends, the card asks for the protected request.
    expire(&mut input);
    assert!(input.asks(protected));
    assert!(input.approve(input.queue.approval()));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(protected));
    autonomy::protect(&[]);
}

#[test]
fn a_protected_hosted_drag_endpoint_asks_even_when_host_windows_are_unprotected() {
    use agent_screen_model::autonomy::Mode;
    autonomy::protect(&[9]);
    for mode in [Mode::Auto, Mode::Yolo] {
        autonomy::set_mode(mode);
        for (name, drag) in [
            ("protected hosted source", drag_hosted(1, 9, 3, 3)),
            ("protected hosted destination", drag_hosted(1, 1, 3, 9)),
        ] {
            let mut input = InputQueue::default();
            let id = submit_plan(&mut input, drag);
            assert!(input.queue.request(id).unwrap().ask_only, "{mode:?} {name}");
            assert!(input.queue.request(id).unwrap().each, "{mode:?} {name}");
            assert!(input.asks(id), "{mode:?} {name}");
            assert!(!input.open_by_mode(mode), "{mode:?} {name}");
        }
    }
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn retrying_an_approved_planless_request_with_protected_plan_clears_allowed_at_wall_time() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Auto);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    input.register(1, &owner(1));
    let a = input.owner(1, 1).unwrap();
    let id = input
        .submit(a.clone(), "shared-op".into(), "Need mouse".into(), None)
        .unwrap();
    assert!(input.approve(input.queue.approval()));
    assert!(input.status(&a, Some(id), false)["requests"][0]["timing"]["allowedAt"].is_u64());
    expire(&mut input);

    let retry = input
        .submit(
            a.clone(),
            "shared-op".into(),
            "Drag into protected app".into(),
            Some(drag_between(1, 2)),
        )
        .unwrap();
    assert_eq!(retry, id);
    let status = input.status(&a, Some(id), false);
    assert!(
        status["requests"][0]["timing"]["allowedAt"].is_null(),
        "upgraded retry must clear stale allowedAt: {status}"
    );
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}

#[test]
fn approve_hands_never_approves_an_unrelated_protected_app_request() {
    use agent_screen_model::autonomy::Mode;
    autonomy::set_mode(Mode::Auto);
    autonomy::protect(&[2]);
    let mut input = InputQueue::default();
    let shared = owner(1);
    input.register(1, &shared);
    input.register(2, &shared);
    let on_1 = input.owner(1, 1).unwrap();
    let on_2 = input.owner(2, 1).unwrap();
    let plain = input
        .submit(
            on_1,
            "plain".into(),
            "Plain drag".into(),
            Some(drag_between(1, 3)),
        )
        .unwrap();
    let protected = input
        .submit(
            on_2,
            "prot".into(),
            "Protected drag".into(),
            Some(drag_between(1, 2)),
        )
        .unwrap();

    // Clicking "Let the agent continue" on display 1 admits only display 1's
    // unprotected request, never display 2's Protected App request (even when
    // both belong to the same session).
    assert!(input.approve_hands(1, input.queue.approval()));
    assert_eq!(input.start_loan().map(|(id, _)| id), Some(plain));
    input.finish_loan(plain, None, true);
    assert!(input.start_loan().is_none());
    assert!(!input.queue.request(protected).unwrap().approved);
    assert!(!input.approved.contains(&protected));

    expire(&mut input);
    assert!(input.asks(protected));
    autonomy::set_mode(Mode::Ask);
    autonomy::protect(&[]);
}
