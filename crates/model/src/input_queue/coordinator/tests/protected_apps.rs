use super::*;

struct GateGuard;

impl GateGuard {
    fn new(mode: Mode, pids: &[i32]) -> Self {
        set_mode(mode);
        protect(pids);
        Self
    }
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        set_mode(Mode::Ask);
        protect(&[]);
    }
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

fn drag_between(source: i32, drop: i32) -> Plan {
    drag_hosted(source, source, drop, drop)
}

fn click_with(target: i32, menu: Option<i32>, ax_pid: i32) -> Plan {
    click_plan(target, menu, ax_pid, "left_click", "App")
}

/// Submits `plan` for session 1 on display 1 and returns its id.
fn submit_plan(input: &mut InputQueue, plan: Plan) -> u64 {
    submit_as(input, 1, plan)
}

/// Submits `plan` for session `n` on display `n`. Sessions each have one
/// waiting action: a later one of the same session replaces the earlier.
fn submit_as(input: &mut InputQueue, n: u32, plan: Plan) -> u64 {
    let conn = u64::from(n);
    let existing = input.owner(n, conn);
    let who = existing.unwrap_or_else(|_| reg(input, n, conn));
    submit(input, &who, "op", "Reason", Some(plan))
}

fn two_shared() -> (InputQueue, Owner, Owner) {
    let mut input = queue();
    let shared = owner(1);
    input.register(1, &shared);
    input.register(2, &shared);
    let on_1 = input.owner(1, 1).unwrap();
    let on_2 = input.owner(2, 1).unwrap();
    (input, on_1, on_2)
}

#[test]
fn a_protected_app_at_either_end_of_a_drag_asks_in_every_mode() {
    let _gate = GateGuard::new(Mode::Ask, &[2]);
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        for (source, drop) in [(1, 2), (2, 1)] {
            let mut input = queue();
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
}

#[test]
fn a_drag_between_unprotected_apps_runs_under_a_mode_grant() {
    let _gate = GateGuard::new(Mode::Auto, &[2]);
    let mut input = queue();
    let id = submit_plan(&mut input, drag_between(1, 3));
    assert!(!input.queue.request(id).unwrap().ask_only);
    assert!(input.mode_waits(id));
    assert!(input.mode_wanted());
    assert!(!input.asks(id));
    assert!(input.open_by_mode(Mode::Auto));
    run_loan(&mut input, id);
}

#[test]
fn a_protected_menu_or_hosted_view_in_a_click_asks_in_every_mode() {
    let _gate = GateGuard::new(Mode::Ask, &[2]);
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        for (name, plan, ask) in [
            ("protected menu", click_with(1, Some(2), 1), true),
            ("protected ax_pid", click_with(1, None, 2), true),
            ("protected target", click_with(2, None, 2), true),
            ("unprotected ax_pid -1", click_with(1, None, -1), false),
            ("unprotected all", click_with(1, Some(3), 4), false),
        ] {
            let mut input = queue();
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
}

#[test]
fn a_protected_menu_item_asks_in_every_mode() {
    let _gate = GateGuard::new(Mode::Yolo, &[2]);
    let mut input = queue();
    let id = submit_plan(&mut input, menu_item(2, "Settings"));
    assert!(input.queue.request(id).unwrap().ask_only);
    assert!(input.asks(id));
    assert!(!input.open_by_mode(Mode::Yolo));
}

/// A request that only the user may allow keeps its card both during and
/// after a mode grant for another request owned by the same session.
#[test]
fn an_ask_only_request_waiting_through_a_mode_grant_still_asks_during_and_after_it() {
    let _gate = GateGuard::new(Mode::Auto, &[2]);
    let (mut input, on_1, on_2) = two_shared();
    let protected = submit(
        &mut input,
        &on_1,
        "prot",
        "Protected drag",
        Some(drag_between(1, 2)),
    );
    let plain = submit(
        &mut input,
        &on_2,
        "plain",
        "Plain drag",
        Some(drag_between(1, 3)),
    );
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
    assert_eq!(start_id(&mut input), Some(plain));
    assert_eq!(
        input.card_display(&both),
        Some(1),
        "the protected request keeps the card while the plain drag runs"
    );
    input.finish_loan(plain, None, true);
    input.tick();
    assert!(!input.approved.contains(&protected));
    expire(&mut input);
    assert!(input.queue.grant().is_none());
    assert_eq!(
        input.queue.request(protected).unwrap().status,
        crate::input_queue::Status::Queued
    );
    assert!(input.asks(protected), "the user is still asked after it");
    assert_eq!(input.approval_count(), 1);
    assert_eq!(input.card_display(&both), Some(1));
}

/// A grant Auto or YOLO opened shows no menu-bar card, waiting, running
/// or after its run: the Input Bar names its display instead. A grant the user
/// allowed keeps its card.
#[test]
fn a_mode_grant_shows_no_card_but_the_bar_names_its_display() {
    let _gate = GateGuard::new(Mode::Ask, &[]);
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        let (mut input, a) = one();
        let d = displays(&[1]);
        let id = submit(&mut input, &a, "a", "Drag A", Some(plan(1.0)));
        assert!(input.open_by_mode(mode));
        assert_eq!(input.queue.mode_grant(), Some(mode));
        assert_eq!(input.card_display(&d), None, "{mode:?}: waiting");
        assert_eq!(input.grant_display(&d), Some(1));
        assert_eq!(start_id(&mut input), Some(id));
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
    set_mode(Mode::Ask);
    let (mut input, a) = one();
    let d = displays(&[1]);
    let id = submit(&mut input, &a, "a", "Drag A", Some(plan(1.0)));
    approve(&mut input);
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
    let _gate = GateGuard::new(Mode::Auto, &[2]);
    let (mut input, a) = one();
    let id = ask(&mut input, &a, "shared-op", "Need mouse");
    assert!(!input.queue.request(id).unwrap().ask_only);
    // Suppose the planless request was approved and lapsed before a protected
    // plan attaches under the same operation key.
    approve(&mut input);
    expire(&mut input);
    assert!(input.approved.contains(&id));

    let retry = submit(
        &mut input,
        &a,
        "shared-op",
        "Drag into protected app",
        Some(drag_between(1, 2)),
    );
    assert_eq!(retry, id);
    let r = input.queue.request(id).unwrap();
    assert!(r.ask_only && r.each && !r.approved);
    assert!(!input.approved.contains(&id));
    assert!(input.asks(id));
    assert!(!input.open_by_mode(Mode::Auto));
    assert!(input.start_loan().is_none());
}

#[test]
fn a_protected_request_does_not_piggyback_on_an_open_user_grant() {
    let _gate = GateGuard::new(Mode::Ask, &[2]);
    let mut input = queue();
    let plain = submit_as(&mut input, 1, drag_between(1, 3));
    approve(&mut input);
    run_loan(&mut input, plain);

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
    approve(&mut input);
    assert_eq!(start_id(&mut input), Some(protected));
}

#[test]
fn a_protected_hosted_drag_endpoint_asks_even_when_host_windows_are_unprotected() {
    let _gate = GateGuard::new(Mode::Ask, &[9]);
    for mode in [Mode::Auto, Mode::Yolo] {
        set_mode(mode);
        for (name, drag) in [
            ("protected hosted source", drag_hosted(1, 9, 3, 3)),
            ("protected hosted destination", drag_hosted(1, 1, 3, 9)),
        ] {
            let mut input = queue();
            let id = submit_plan(&mut input, drag);
            assert!(input.queue.request(id).unwrap().ask_only, "{mode:?} {name}");
            assert!(input.queue.request(id).unwrap().each, "{mode:?} {name}");
            assert!(input.asks(id), "{mode:?} {name}");
            assert!(!input.open_by_mode(mode), "{mode:?} {name}");
        }
    }
}

#[test]
fn retrying_an_approved_planless_request_with_protected_plan_clears_allowed_at_wall_time() {
    let _gate = GateGuard::new(Mode::Auto, &[2]);
    let (mut input, a) = one();
    let id = ask(&mut input, &a, "shared-op", "Need mouse");
    approve(&mut input);
    assert!(req_status(&input, &a, id)["timing"]["allowedAt"].is_u64());
    expire(&mut input);

    let retry = submit(
        &mut input,
        &a,
        "shared-op",
        "Drag into protected app",
        Some(drag_between(1, 2)),
    );
    assert_eq!(retry, id);
    let status = input.status(&a, Some(id), false);
    assert!(
        status["requests"][0]["timing"]["allowedAt"].is_null(),
        "upgraded retry must clear stale allowedAt: {status}"
    );
}

#[test]
fn approve_hands_never_approves_an_unrelated_protected_app_request() {
    let _gate = GateGuard::new(Mode::Auto, &[2]);
    let (mut input, on_1, on_2) = two_shared();
    let plain = submit(
        &mut input,
        &on_1,
        "plain",
        "Plain drag",
        Some(drag_between(1, 3)),
    );
    let protected = submit(
        &mut input,
        &on_2,
        "prot",
        "Protected drag",
        Some(drag_between(1, 2)),
    );

    // Clicking "Let the agent continue" on display 1 admits only display 1's
    // unprotected request, never display 2's Protected App request (even when
    // both belong to the same session).
    assert!(input.approve_hands(1, input.queue.approval()));
    run_loan(&mut input, plain);
    assert!(input.start_loan().is_none());
    assert!(!input.queue.request(protected).unwrap().approved);
    assert!(!input.approved.contains(&protected));

    expire(&mut input);
    assert!(input.asks(protected));
}
