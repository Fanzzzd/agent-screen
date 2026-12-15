use super::*;

#[test]
fn approval_decline_withdraw_done_and_revoke_use_the_app_coordinator() {
    let (mut input, a, b) = two();
    let a_id = ask(&mut input, &a, "a", "Drag A");
    assert!(input.approval_count() > 0);
    let old_card = input.queue.approval();
    input.decline(old_card);
    assert_eq!(state(&input, &a, a_id), "declined");
    let b_id = ask(&mut input, &b, "b", "Drag B");
    assert!(!input.approve(old_card));
    approve(&mut input);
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
    approve(&mut input);
    input.done(&b);
    assert!(input.queue.grant().is_none());
    assert_eq!(input.approval_count(), 0);
    input.end_display(1);
    assert!(input.owner(1, 1).is_err());
    assert!(input.owner(2, 2).is_ok());
    input.tick();
}

#[test]
fn an_approved_batch_is_not_asked_again_when_its_unexecuted_grant_idles_out() {
    let (mut input, a, b) = two();
    let d = displays(&[1, 2]);
    let a_id = ask(&mut input, &a, "a", "Drag A");
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&d), Some(1));
    approve(&mut input);
    expire(&mut input);
    assert!(
        input.approval_count() == 0,
        "the user already allowed this request; asking again repeats the card and notification"
    );
    assert_eq!(input.card_display(&d), None);
    // The agent sees that nothing ran and that no card will ask again.
    let status = input.status(&a, Some(a_id), false);
    assert_eq!(status["requests"][0]["state"], "approval_lapsed");
    assert_eq!(status["executorAvailable"], true);
    // A new request asks again, for its whole batch.
    ask(&mut input, &b, "b", "Drag B");
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&d), Some(2));
    approve(&mut input);
    expire(&mut input);
    assert_eq!(input.approval_count(), 0);
    // A revocation takes the approval back.
    ask(&mut input, &a, "a2", "Drag A again");
    approve(&mut input);
    input.revoke();
    assert!(input.approval_count() > 0);
}

#[test]
fn a_request_from_a_takeover_display_is_still_asked_after_the_grant() {
    let (mut input, a, b) = two();
    ask(&mut input, &a, "a", "Drag A");
    input.takeover(2, true);
    ask(&mut input, &b, "b", "Drag B");
    approve(&mut input);
    expire(&mut input);
    input.takeover(2, false);
    // The grant never covered display 2, which was in a Takeover.
    assert!(input.approval_count() > 0);
    assert_eq!(input.card_display(&displays(&[1, 2])), Some(2));
}

/// A request the user allowed whose grant ended with nothing run is not
/// asked about again, so the agent must not be told to keep waiting.
#[test]
fn a_lapsed_approval_is_its_own_state_and_ends_the_wait() {
    let (mut input, a) = one();
    let id = ask(&mut input, &a, "drag", "Drag");
    assert_eq!(state(&input, &a, id), "queued");
    assert!(input.awaits(id, false));
    approve(&mut input);
    assert_eq!(state(&input, &a, id), "approved");
    expire(&mut input);
    let lapsed = req_status(&input, &a, id);
    assert_eq!(lapsed["state"], "approval_lapsed");
    assert!(lapsed["next"].is_string());
    assert!(!input.awaits(id, false));
    // The same token is the same request: no new prompt, no wait.
    let retry = ask(&mut input, &a, "drag", "Drag");
    assert_eq!(retry, id);
    assert_eq!(state(&input, &a, id), "approval_lapsed");
    assert_eq!(input.approval_count(), 0);
    // A new token replaces it and is asked about.
    let other = ask(&mut input, &a, "other", "Drag");
    assert_ne!(other, id);
    assert_eq!(state(&input, &a, id), "stopped");
    assert_eq!(state(&input, &a, other), "queued");
    assert!(input.approval_count() > 0);
    approve(&mut input);
    expire(&mut input);
    assert_eq!(state(&input, &a, other), "approval_lapsed");
    // Withdrawing and asking again starts a fresh request the card asks about.
    input.withdraw(&a, other).unwrap();
    let again = ask(&mut input, &a, "other", "Drag");
    assert_ne!(again, other);
    assert_eq!(state(&input, &a, again), "queued");
    assert!(input.approval_count() > 0);
    // A revocation takes the approval back: the card asks again.
    approve(&mut input);
    expire(&mut input);
    assert_eq!(state(&input, &a, again), "approval_lapsed");
    input.revoke();
    assert_eq!(state(&input, &a, again), "queued");
    assert!(input.approval_count() > 0);
}

#[test]
fn ended_or_withdrawn_approved_requests_leave_the_approved_set() {
    let (mut input, a, b) = two();
    let a_id = ask(&mut input, &a, "a", "Drag");
    let b_id = ask(&mut input, &b, "b", "Drag");
    approve(&mut input);
    input.end_display(1);
    input.withdraw(&b, b_id).unwrap();
    expire(&mut input);
    assert!(!input.approved.contains(&a_id));
    assert!(!input.approved.contains(&b_id));
    let c = reg(&mut input, 1, 3);
    let c_id = ask(&mut input, &c, "a", "Drag");
    assert_eq!(state(&input, &c, c_id), "queued");
    assert!(input.approval_count() > 0);
}

#[test]
fn a_takeover_during_the_grant_keeps_the_request_allowed() {
    let (mut input, a) = one();
    let id = ask(&mut input, &a, "a", "Drag");
    approve(&mut input);
    input.takeover(1, true);
    assert_eq!(
        input.status(&a, Some(id), true)["requests"][0]["state"],
        "takeover"
    );
    expire(&mut input);
    input.takeover(1, false);
    assert_eq!(state(&input, &a, id), "approval_lapsed");
    assert_eq!(input.approval_count(), 0);
}

#[test]
fn a_help_request_outranks_an_open_grant_card() {
    use crate::card::{self, Card};
    let (mut input, _, b) = two();
    let mut d = displays(&[1, 2]);
    ask(&mut input, &b, "b", "Drag");
    approve(&mut input);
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
    let (mut input, a, b) = two();
    let a_id = ask(&mut input, &a, "a", "Drag");
    approve(&mut input);
    expire(&mut input);
    assert_eq!(state(&input, &a, a_id), "approval_lapsed");
    let b_id = ask(&mut input, &b, "b", "Drag");
    assert!(input.approval_count() > 0);
    let listed: Vec<_> = input.queue.waiting().map(|r| r.id).collect();
    assert_eq!(listed, vec![a_id, b_id]);
    input.decline(input.queue.approval());
    assert_eq!(state(&input, &a, a_id), "declined");
    assert_eq!(state(&input, &b, b_id), "declined");
}

/// Ask's reference (ADR 0025): with the mode at Ask no tile says it waits
/// for the user's hands, and the oldest front request is the one a hold
/// would serve. A grant the mode opens admits the waiting drag and ends,
/// once it ran, with restoration.
#[test]
fn the_mode_hooks_keep_asks_decisions_and_a_mode_grant_restores() {
    let (mut input, a) = one();
    assert!(!input.hands_line(1));
    input.hands_preview.insert(1);
    assert!(input.hands_line(1), "the preview shows the line");
    input.hands_preview.clear();
    let req = front(
        FrontMethod::Click,
        serde_json::json!({ "displayId": 1, "x": 10, "y": 20 }),
        42,
        "Dia",
    );
    submit_front(&mut input, &a, "click 1 2", "Click in Dia", req);
    assert_eq!(input.first_front(), Some((1, 42)));
    let id = submit(&mut input, &a, "drag", "Drag A", Some(plan(1.0)));
    assert!(input.asks(id), "Ask shows the card");
    assert!(input.open_by_mode(Mode::Auto));
    assert_eq!(input.queue.mode_grant(), Some(Mode::Auto));
    run_loan(&mut input, id);
    assert_eq!(input.ending().map(|end| end.restore), Some(true));
}

#[test]
fn direct_user_display_plan_tracks_ended_only_direct() {
    use crate::keychord::KeyChord;
    use crate::real_click::{Button, Click as RealClick};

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
            window: WindowTarget {
                pid: 42,
                window_id: 99,
            },
            element: 3,
            action: "press".into(),
            value: None,
        },
    ];

    let (mut input, a) = one();
    for (i, action) in actions.into_iter().enumerate() {
        let id = submit(
            &mut input,
            &a,
            &format!("direct-{i}"),
            "Direct",
            Some(direct_plan(None, action, false)),
        );
        assert!(input.open_by_mode(Mode::Auto));
        run_loan(&mut input, id);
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
    let (mut input, a) = one();
    let prompt = direct_click(77, (700.0, 400.0), true);
    let id = submit(&mut input, &a, "direct-prompt", "Click", Some(prompt));
    let r = input.queue.request(id).unwrap();
    assert!(r.each && r.ask_only && !r.approved);
    // The mode opens no grant for it, and the card asks the user.
    assert!(!input.open_by_mode(Mode::Yolo));
    assert!(input.start_loan().is_none());
    assert!(input.asks(id));
    // The user's Allow covers this very request.
    assert!(input.queue.allow(input.queue.approval(), input.now()));
    assert!(input.queue.request(id).unwrap().approved);
    run_loan(&mut input, id);
}

#[test]
fn rebind_owner_migrates_same_session_and_retires_element_tokens() {
    let mut input = queue();
    let mut first = owner(1);
    first.session_key = "shared-session".into();
    let mut second = owner(2);
    second.session_key = "shared-session".into();
    let foreign = owner(3);

    input.register(10, &first);
    let a = input.owner(10, 1).unwrap();
    let element_plan = |token| {
        direct_plan(
            Some(42),
            DirectAction::Element {
                token,
                window: WindowTarget {
                    pid: 42,
                    window_id: 99,
                },
                element: 3,
                action: "press".into(),
                value: None,
            },
            false,
        )
    };

    // First submit holds token 77; duplicate submit with the same operation
    // keeps the original plan and immediately retires redundant token 88.
    let id = submit(
        &mut input,
        &a,
        "press:99:3",
        "Press button",
        Some(element_plan(77)),
    );
    let dup = submit(
        &mut input,
        &a,
        "press:99:3",
        "Press button",
        Some(element_plan(88)),
    );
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
    submit(
        &mut input,
        &b,
        "press:99:4",
        "Press next",
        Some(element_plan(99)),
    );
    input.decline(input.queue.approval());
    assert_eq!(input.drain_retired_element_tokens(), vec![99]);

    submit(
        &mut input,
        &b,
        "press:99:5",
        "Press last",
        Some(element_plan(101)),
    );
    input.end_display(10);
    assert_eq!(input.drain_retired_element_tokens(), vec![101]);
}
