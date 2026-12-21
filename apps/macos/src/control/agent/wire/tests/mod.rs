//! Cross-side ADR 0005 wire contract tests: every typed request struct from
//! `agent_screen_mcp::protocol` is serialized to JSON and decoded through the
//! exact same production parameter readers called by `apps/macos` handlers.

mod shared_contracts;

use super::*;
use crate::control::agent::Params;
use crate::control::agent::launch::Start;
use crate::control::agent::screenshot::zoom_region;
use crate::mac::input::Button;
use crate::model::{Disposition, FrameRequest};
use agent_screen_mcp::ledger::SavedTurn;
use agent_screen_mcp::protocol::{
    AdoptGroup, AgentReadyRequest, AnswerHelpRequest, AppNotesDeleteRequest, AppNotesGetRequest,
    AppNotesSetRequest, CancelWaitForChangeRequest, CancelWaitForControlRequest, ClickRequest,
    ControlMethod, CreateDisplayRequest, DisplayOnlyRequest, DragRequest, ElementActionRequest,
    FileReportRequest, FollowUpRequest, HoldKeyRequest, InputQueueRequest, KeyRequest,
    LaunchAppRequest, ListWindowsRequest, MouseButtonRequest, MoveRequest, PlaceWindowRequest,
    ReportContextRequest, RequestControlRequest, RequestHelpRequest, ScrollRequest,
    SetDispositionRequest, TypeRequest, UsePhoneDisplayRequest, UseScreenDisplayRequest,
    WaitConditionsRequest, WaitElementMatchRequest, WaitForChangeRequest, WaitForControlRequest,
    WindowAccessRequest, WindowStateRequest, ZoomScreenshotRequest,
};
use agent_screen_model::input_queue::Action;
use agent_screen_model::report::{self, Via};
use agent_screen_model::session::Orphans;
use agent_screen_model::tree::{Completeness, TruncationReasons};
use agent_screen_model::watch;
use agent_screen_model::window_turn::{Promise, Turn};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

fn wire(req: &impl Serialize) -> Params {
    serde_json::to_value(req)
        .expect("serialize request")
        .as_object()
        .cloned()
        .expect("request must serialize as JSON object")
}

#[test]
fn create_and_display_only_requests_decode_through_production_parsers() {
    let only = wire(&DisplayOnlyRequest { display_id: 7 });
    assert_eq!(display_id_arg(&Args(&only)).unwrap(), 7);

    let created = wire(&CreateDisplayRequest {
        session_key: "pipe:s1".into(),
        client: "Codex".into(),
        title: "Work".into(),
        width: Some(1440),
        height: Some(900),
        new: true,
        adopt_groups: Some(vec![AdoptGroup {
            display: 3,
            pids: vec![101, 202],
        }]),
        turns: Some(vec![SavedTurn {
            window: 88,
            pid: 101,
            app: "Safari".into(),
            turn: "free".into(),
            from: Some("pipe:peer".into()),
            purpose: Some("check login".into()),
        }]),
    });
    let parsed = create_display_params(&Args(&created)).unwrap();
    assert_eq!(parsed.session_key, "pipe:s1");
    assert_eq!(parsed.client, "Codex");
    assert_eq!(parsed.title, "Work");
    assert_eq!(parsed.asked, (Some(1440.0), Some(900.0)));
    assert!(parsed.new);
    assert_eq!(
        parsed.orphans,
        vec![Orphans {
            display: 3,
            pids: vec![101, 202],
        }]
    );
    let turns = saved_turns_params(7, &Args(&created));
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].holder, 7);
    assert_eq!(turns[0].window, 88);
    assert_eq!(turns[0].pid, 101);
    assert_eq!(turns[0].app, "Safari");
    assert_eq!(turns[0].turn, Turn::Free);
    assert_eq!(turns[0].from.as_deref(), Some("pipe:peer"));
    assert_eq!(turns[0].purpose.as_deref(), Some("check login"));
}

#[test]
fn use_display_and_capture_requests_decode_through_production_parsers() {
    let screen = wire(&UseScreenDisplayRequest {
        session_key: "pipe:s1".into(),
        client: "Codex".into(),
        title: "Main".into(),
        screen: Some("Built-in".into()),
        screen_id: Some(1),
        purpose: Some("inspect desktop".into()),
        expect_seconds: Some(25),
    });
    let parsed_screen = use_screen_params(&Args(&screen)).unwrap();
    assert_eq!(parsed_screen.session_key, "pipe:s1");
    assert_eq!(parsed_screen.client, "Codex");
    assert_eq!(parsed_screen.title.as_deref(), Some("Main"));
    assert_eq!(parsed_screen.selector.screen.as_deref(), Some("Built-in"));
    assert_eq!(parsed_screen.selector.screen_id, Some(1));
    assert_eq!(parsed_screen.purpose.as_deref(), Some("inspect desktop"));
    assert_eq!(parsed_screen.expect_secs, Some(25));

    let phone = wire(&UsePhoneDisplayRequest {
        session_key: "pipe:s1".into(),
        client: "Codex".into(),
        title: "iPhone".into(),
        phone: Some("any".into()),
        user_instruction: Some("open my phone".into()),
        reason: Some("verify layout".into()),
        timeout_seconds: Some(45.0),
        purpose: Some("mobile check".into()),
        expect_seconds: Some(30),
    });
    let parsed_phone = use_phone_params(&Args(&phone)).unwrap();
    assert_eq!(parsed_phone.selector, "any");
    assert_eq!(parsed_phone.session_key.as_deref(), Some("pipe:s1"));
    assert_eq!(parsed_phone.client, "Codex");
    assert_eq!(parsed_phone.title, "iPhone");
    assert_eq!(
        parsed_phone.user_instruction.as_deref(),
        Some("open my phone")
    );
    assert_eq!(parsed_phone.reason.as_deref(), Some("verify layout"));
    assert_eq!(parsed_phone.timeout_secs.to_bits(), 45.0_f64.to_bits());
    assert_eq!(parsed_phone.purpose.as_deref(), Some("mobile check"));
    assert_eq!(parsed_phone.expect_secs, Some(30));

    let zoom = wire(&ZoomScreenshotRequest {
        display_id: 7,
        region: [10.0, 20.0, 310.0, 420.0],
    });
    assert_eq!(display_id_arg(&Args(&zoom)).unwrap(), 7);
    let rect = zoom_region(&Args(&zoom), 1.0, (1280.0, 800.0))
        .unwrap()
        .expect("zoom region decoded");
    assert_eq!(rect, crate::model::Rect::new(10.0, 20.0, 300.0, 400.0));

    let follow = wire(&FollowUpRequest {
        display_id: 7,
        settle: true,
        news: true,
    });
    assert_eq!(display_id_arg(&Args(&follow)).unwrap(), 7);
    let shot_opts = screenshot_params(&Args(&follow));
    assert!(shot_opts.settle);
    assert!(shot_opts.news);
}

#[test]
fn click_and_move_requests_decode_real_input_and_modifiers() {
    let click = wire(&ClickRequest {
        display_id: 7,
        x: 40.0,
        y: 50.0,
        button: "right".into(),
        count: 2,
        modifiers: vec!["cmd".into(), "shift".into()],
        real_input: true,
        purpose: Some("open context menu".into()),
        expect_seconds: Some(10),
    });
    assert_eq!(display_id_arg(&Args(&click)).unwrap(), 7);
    assert_eq!(point_xy(&Args(&click)).unwrap(), (40.0, 50.0));
    let parsed_click = click_params(&Args(&click)).unwrap();
    assert_eq!(parsed_click.button, Button::Right);
    assert_eq!(parsed_click.count, 2);
    assert!(parsed_click.modifiers.command && parsed_click.modifiers.shift);
    assert!(parsed_click.real_input);
    assert_eq!(
        purpose_arg(&Args(&click)).unwrap().as_deref(),
        Some("open context menu")
    );
    assert_eq!(expect_seconds_arg(&Args(&click)).unwrap(), Some(10));
    assert!(
        crate::control::front_queue::operation(ControlMethod::Click, &Args(&click))
            .starts_with("click ")
    );

    let moved = wire(&MoveRequest {
        display_id: 7,
        x: 15.0,
        y: 25.0,
        modifiers: vec!["shift".into()],
        purpose: Some("hover".into()),
        expect_seconds: Some(5),
    });
    assert_eq!(display_id_arg(&Args(&moved)).unwrap(), 7);
    assert_eq!(point_xy(&Args(&moved)).unwrap(), (15.0, 25.0));
    assert!(modifiers(&Args(&moved)).unwrap().shift);
    assert_eq!(
        purpose_arg(&Args(&moved)).unwrap().as_deref(),
        Some("hover")
    );
    assert_eq!(expect_seconds_arg(&Args(&moved)).unwrap(), Some(5));
}

#[test]
fn drag_button_and_scroll_requests_decode_real_input_and_modifiers() {
    let drag = wire(&DragRequest {
        display_id: 7,
        from_x: 10.0,
        from_y: 20.0,
        to_x: 110.0,
        to_y: 220.0,
        modifiers: vec!["shift".into(), "alt".into()],
        real_input: true,
        purpose: Some("resize card".into()),
        expect_seconds: Some(15),
    });
    assert_eq!(display_id_arg(&Args(&drag)).unwrap(), 7);
    let parsed_drag = drag_params(&Args(&drag)).unwrap();
    assert_eq!(parsed_drag.from, (10.0, 20.0));
    assert_eq!(parsed_drag.to, (110.0, 220.0));
    assert!(parsed_drag.modifiers.shift && parsed_drag.modifiers.alt);
    assert!(parsed_drag.real_input);
    assert_eq!(
        purpose_arg(&Args(&drag)).unwrap().as_deref(),
        Some("resize card")
    );
    assert_eq!(expect_seconds_arg(&Args(&drag)).unwrap(), Some(15));

    let button = wire(&MouseButtonRequest {
        display_id: 7,
        modifiers: vec!["ctrl".into()],
        real_input: true,
        x: Some(33.0),
        y: Some(44.0),
        purpose: Some("start drag".into()),
        expect_seconds: Some(12),
    });
    assert_eq!(display_id_arg(&Args(&button)).unwrap(), 7);
    let parsed_button = mouse_button_params(&Args(&button)).unwrap();
    assert_eq!(parsed_button.point, Some((33.0, 44.0)));
    assert!(parsed_button.modifiers.control);
    assert!(parsed_button.real_input);
    assert_eq!(
        purpose_arg(&Args(&button)).unwrap().as_deref(),
        Some("start drag")
    );
    assert_eq!(expect_seconds_arg(&Args(&button)).unwrap(), Some(12));

    let scroll = wire(&ScrollRequest {
        display_id: 7,
        x: 12.0,
        y: 34.0,
        delta_x: -1.0,
        delta_y: 5.0,
        modifiers: vec!["cmd".into()],
        purpose: Some("zoom canvas".into()),
        expect_seconds: Some(8),
    });
    assert_eq!(display_id_arg(&Args(&scroll)).unwrap(), 7);
    assert_eq!(point_xy(&Args(&scroll)).unwrap(), (12.0, 34.0));
    let parsed_scroll = scroll_params(&Args(&scroll)).unwrap();
    assert_eq!(parsed_scroll.delta, (-1.0, 5.0));
    assert!(parsed_scroll.modifiers.command);
    assert_eq!(
        purpose_arg(&Args(&scroll)).unwrap().as_deref(),
        Some("zoom canvas")
    );
    assert_eq!(expect_seconds_arg(&Args(&scroll)).unwrap(), Some(8));
}

#[test]
fn keyboard_requests_decode_ime_and_hold_through_production_parsers() {
    let typed = wire(&TypeRequest {
        display_id: 7,
        text: "nihao".into(),
        via_input_method: true,
        input_source: Some("com.apple.keylayout.ABC".into()),
        purpose: Some("enter query".into()),
        expect_seconds: Some(6),
    });
    assert_eq!(display_id_arg(&Args(&typed)).unwrap(), 7);
    let parsed_type = type_params(&Args(&typed)).unwrap();
    assert_eq!(parsed_type.text, "nihao");
    assert!(parsed_type.via_input_method);
    assert_eq!(
        parsed_type.input_source.as_deref(),
        Some("com.apple.keylayout.ABC")
    );
    assert_eq!(
        purpose_arg(&Args(&typed)).unwrap().as_deref(),
        Some("enter query")
    );
    assert_eq!(expect_seconds_arg(&Args(&typed)).unwrap(), Some(6));

    let key = wire(&KeyRequest {
        display_id: 7,
        keys: "cmd+l".into(),
        via_input_method: true,
        input_source: Some("com.apple.keylayout.ABC".into()),
        purpose: Some("focus address bar".into()),
        expect_seconds: Some(4),
    });
    assert_eq!(display_id_arg(&Args(&key)).unwrap(), 7);
    let parsed_key = key_params(&Args(&key)).unwrap();
    assert_eq!(parsed_key.keys, "cmd+l");
    assert_eq!(parsed_key.chords.len(), 1);
    assert!(parsed_key.via_input_method);
    assert_eq!(
        parsed_key.input_source.as_deref(),
        Some("com.apple.keylayout.ABC")
    );
    assert_eq!(
        purpose_arg(&Args(&key)).unwrap().as_deref(),
        Some("focus address bar")
    );
    assert_eq!(expect_seconds_arg(&Args(&key)).unwrap(), Some(4));

    let hold = wire(&HoldKeyRequest {
        display_id: 7,
        keys: "space".into(),
        seconds: 1.5,
        purpose: Some("pan canvas".into()),
        expect_seconds: Some(3),
    });
    assert_eq!(display_id_arg(&Args(&hold)).unwrap(), 7);
    let parsed_hold = hold_key_params(&Args(&hold)).unwrap();
    assert_eq!(parsed_hold.keys, "space");
    assert_eq!(parsed_hold.seconds.to_bits(), 1.5_f64.to_bits());
    assert_eq!(
        purpose_arg(&Args(&hold)).unwrap().as_deref(),
        Some("pan canvas")
    );
    assert_eq!(expect_seconds_arg(&Args(&hold)).unwrap(), Some(3));
}

#[test]
fn list_place_and_launch_requests_decode_through_production_parsers() {
    let list = wire(&ListWindowsRequest {
        display_id: 7,
        strays: true,
    });
    assert_eq!(display_id_arg(&Args(&list)).unwrap(), 7);
    assert!(list_windows_strays(&Args(&list)));

    let place = wire(&PlaceWindowRequest {
        display_id: 7,
        window_id: Some(42),
        app: Some("Safari".into()),
        timeout_seconds: Some(30.0),
        user_instruction: Some("pick Safari".into()),
        purpose: Some("inspect page".into()),
        expect_seconds: Some(20),
        x: Some(10.0),
        y: Some(20.0),
        width: Some(800.0),
        height: Some(600.0),
    });
    assert_eq!(display_id_arg(&Args(&place)).unwrap(), 7);
    let target = place_target_params(&Args(&place)).unwrap();
    assert_eq!(target.wanted, Some(42));
    assert_eq!(target.app.as_deref(), Some("Safari"));
    assert_eq!(
        target.asked,
        FrameRequest {
            x: Some(10.0),
            y: Some(20.0),
            width: Some(800.0),
            height: Some(600.0),
        }
    );
    let consent = place_consent_params(&Args(&place)).unwrap();
    assert_eq!(consent.words.as_deref(), Some("pick Safari"));
    assert_eq!(consent.timeout, Some(30.0));
    assert_eq!(consent.intent.purpose.as_deref(), Some("inspect page"));
    assert_eq!(consent.intent.expect_secs, Some(20));

    let launch = wire(&LaunchAppRequest {
        display_id: 7,
        app: Some("Safari".into()),
        open: Some("https://example.com".into()),
        arguments: Some(vec!["--private".into()]),
        environment: Some(BTreeMap::from([("FOO".into(), "bar".into())])),
    });
    assert_eq!(display_id_arg(&Args(&launch)).unwrap(), 7);
    let parsed_launch = launch_target_params(&Args(&launch)).unwrap();
    assert_eq!(parsed_launch.app, "Safari");
    assert_eq!(parsed_launch.open.as_deref(), Some("https://example.com"));
    let start = Start::parse(&Args(&launch)).unwrap();
    assert_eq!(start.arguments, vec!["--private"]);
    assert_eq!(start.environment, vec![("FOO".into(), "bar".into())]);
}

#[test]
fn access_and_disposition_requests_decode_through_production_parsers() {
    let access = wire(&WindowAccessRequest {
        display_id: 7,
        action: "return".into(),
        all: false,
        apps: Some(vec!["Safari".into(), "Notes".into()]),
        window_id: Some(42),
        user_instruction: Some("return Safari".into()),
    });
    assert_eq!(display_id_arg(&Args(&access)).unwrap(), 7);
    let parsed_access = window_access_params(&Args(&access)).unwrap();
    assert_eq!(parsed_access.action, "return");
    assert!(!parsed_access.all);
    assert_eq!(parsed_access.apps, vec!["Safari", "Notes"]);
    assert_eq!(parsed_access.window_id, Some(42));
    assert_eq!(parsed_access.words.as_deref(), Some("return Safari"));

    let disp = wire(&SetDispositionRequest {
        display_id: 7,
        window_id: Some(42),
        disposition: Some("keep".into()),
        turn: Some("free".into()),
        purpose: Some("editing".into()),
        in_seconds: Some(30),
        at_step_end: Some(true),
    });
    assert_eq!(display_id_arg(&Args(&disp)).unwrap(), 7);
    assert_eq!(disposition_arg(&Args(&disp)).unwrap(), Disposition::Keep);
    let turn = turn_arg(&Args(&disp)).unwrap();
    assert_eq!(turn, Some(Turn::Free));
    assert_eq!(
        purpose_arg(&Args(&disp)).unwrap().as_deref(),
        Some("editing")
    );
    assert_eq!(
        promise_arg(&Args(&disp), turn).unwrap(),
        Promise {
            in_seconds: Some(30),
            at_step_end: true,
        }
    );
}

#[test]
fn element_requests_decode_through_production_parsers() {
    let state = wire(&WindowStateRequest {
        display_id: 7,
        window_id: 42,
        root: Some(3),
        max_depth: Some(4),
        image: Some(false),
    });
    assert_eq!(display_id_arg(&Args(&state)).unwrap(), 7);
    let parsed_state = window_state_params(&Args(&state)).unwrap();
    assert_eq!(parsed_state.window_id, Some(42));
    assert_eq!(parsed_state.scope.root, Some(3));
    assert_eq!(parsed_state.scope.max_depth, Some(4));
    assert!(!parsed_state.want_image);

    let elem = wire(&ElementActionRequest {
        display_id: 7,
        window_id: 42,
        element: 9,
        action: "press".into(),
        value: Some("ok".into()),
        real_input: Some(true),
        root: Some(2),
        max_depth: Some(5),
        purpose: Some("submit dialog".into()),
        expect_seconds: Some(10),
    });
    assert_eq!(display_id_arg(&Args(&elem)).unwrap(), 7);
    let scope = read_scope(&Args(&elem)).unwrap();
    assert_eq!(scope.root, Some(2));
    assert_eq!(scope.max_depth, Some(5));
    let body = element_action_body(&Args(&elem)).unwrap();
    assert_eq!(body.element, 9);
    assert_eq!(body.action, "press");
    assert_eq!(body.value.as_deref(), Some("ok"));
    assert_eq!(
        real_input_param(&Args(&elem), &body.action).unwrap(),
        Some(true)
    );
    assert_eq!(
        real_input_param(&Args(&elem), "right_click").unwrap(),
        Some(true)
    );
    assert!(real_input_param(&Args(&elem), "click").is_err());
    assert_eq!(
        purpose_arg(&Args(&elem)).unwrap().as_deref(),
        Some("submit dialog")
    );
    assert_eq!(expect_seconds_arg(&Args(&elem)).unwrap(), Some(10));
}

#[test]
fn watch_requests_decode_through_production_parsers() {
    let wait = wire(&WaitForChangeRequest {
        display_id: 7,
        window_id: 42,
        root: Some(1),
        max_depth: Some(2),
        conditions: WaitConditionsRequest {
            changed: Some(true),
            appears: Some(WaitElementMatchRequest {
                role: None,
                text: Some("Done".into()),
            }),
            disappears: None,
        },
        timeout_seconds: 10.0,
        baseline: Some("[1] button \"Save\"".into()),
        baseline_truncated: true,
        baseline_truncation_reasons: vec!["node_cap".into()],
        wait_id: 99,
    });
    assert_eq!(display_id_arg(&Args(&wait)).unwrap(), 7);
    assert_eq!(wait_id_arg(&Args(&wait)), Some(99));
    let parsed_wait = wait_for_change_params(&Args(&wait)).unwrap();
    assert_eq!(parsed_wait.window_id, Some(42));
    assert_eq!(parsed_wait.scope.root, Some(1));
    assert_eq!(parsed_wait.scope.max_depth, Some(2));
    assert_eq!(parsed_wait.timeout, Duration::from_secs(10));
    assert_eq!(parsed_wait.baseline.as_deref(), Some("[1] button \"Save\""));
    assert_eq!(
        parsed_wait.baseline_completeness,
        Completeness::Truncated(TruncationReasons::NODE_CAP)
    );
    let init = watch::Read::new(
        parsed_wait.baseline.unwrap(),
        parsed_wait.baseline_completeness,
    );
    let mut watcher = watch::Watch::new(parsed_wait.conditions, Some(init));
    let next = watch::Read::complete("[1] button \"Save\"\n[2] statictext \"Done\"");
    assert!(
        watcher
            .read(next)
            .iter()
            .any(|f| matches!(f, watch::Fired::Appeared(_))),
        "decoded wait_for_change conditions must fire Appeared on matching update"
    );

    let cancel = wire(&CancelWaitForChangeRequest { wait_id: 99 });
    assert_eq!(cancel_wait_params(&Args(&cancel)).unwrap(), 99);
}

#[test]
fn input_queue_requests_decode_through_production_parsers() {
    let queue_req = wire(&InputQueueRequest {
        display_id: 7,
        action: "request".into(),
        request_id: None,
        operation: Some("drag-slider".into()),
        reason: Some("move slider".into()),
        timeout: 30.0,
        after: None,
        purpose: Some("adjust volume".into()),
        expect_seconds: Some(15),
    });
    assert_eq!(display_id_arg(&Args(&queue_req)).unwrap(), 7);
    let parsed_q = input_queue_params(&Args(&queue_req)).unwrap();
    assert_eq!(parsed_q.action, Action::Request);
    assert_eq!(parsed_q.operation.as_deref(), Some("drag-slider"));
    assert_eq!(parsed_q.reason.as_deref(), Some("move slider"));
    assert_eq!(parsed_q.timeout.to_bits(), 30.0_f64.to_bits());
    assert_eq!(parsed_q.purpose.as_deref(), Some("adjust volume"));
    assert_eq!(parsed_q.expect_secs, Some(15));

    let queue_defer = wire(&InputQueueRequest {
        display_id: 7,
        action: "defer".into(),
        request_id: Some(9),
        operation: None,
        reason: None,
        timeout: 15.0,
        after: Some("Display 2".into()),
        purpose: None,
        expect_seconds: None,
    });
    let parsed_defer = input_queue_params(&Args(&queue_defer)).unwrap();
    assert_eq!(parsed_defer.action, Action::Defer(9));
    assert_eq!(parsed_defer.after.as_deref(), Some("Display 2"));
    assert_eq!(parsed_defer.timeout.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn help_and_control_handover_requests_decode_through_production_parsers() {
    let answer_help = wire(&AnswerHelpRequest {
        display_id: 7,
        user_instruction: "I finished the login, continue".into(),
    });
    assert_eq!(display_id_arg(&Args(&answer_help)).unwrap(), 7);
    assert_eq!(
        answer_help_params(&Args(&answer_help)).unwrap(),
        "I finished the login, continue"
    );

    let req_help = wire(&RequestHelpRequest {
        display_id: 7,
        reason: "Need 2FA code".into(),
        steps: Some(vec!["Enter code".into()]),
        answers: true,
    });
    assert_eq!(display_id_arg(&Args(&req_help)).unwrap(), 7);
    let parsed_help = request_help_params(&Args(&req_help)).unwrap();
    assert_eq!(parsed_help.reason, "Need 2FA code");
    assert_eq!(parsed_help.steps, vec!["Enter code"]);
    assert!(parsed_help.answers);

    let req_ctrl_chat = wire(&RequestControlRequest {
        display_id: 7,
        user_instruction: Some("hand control back to agent".into()),
        control: Some("agent".into()),
        reason: None,
        resume: None,
        signal_id: None,
    });
    assert!(request_control_is_chat(&Args(&req_ctrl_chat)));
    assert_eq!(
        request_control_params(&Args(&req_ctrl_chat)).unwrap(),
        RequestControlParams::Chat {
            words: "hand control back to agent".into(),
            to_user: false,
        }
    );

    let req_ctrl_resume = wire(&RequestControlRequest {
        display_id: 7,
        user_instruction: None,
        control: None,
        reason: None,
        resume: Some("login completed".into()),
        signal_id: Some(4),
    });
    assert!(!request_control_is_chat(&Args(&req_ctrl_resume)));
    assert_eq!(
        request_control_params(&Args(&req_ctrl_resume)).unwrap(),
        RequestControlParams::Resume {
            signal: 4,
            reason: "login completed".into(),
        }
    );

    let req_ctrl_ask = wire(&RequestControlRequest {
        display_id: 7,
        user_instruction: None,
        control: None,
        reason: Some("ready to continue".into()),
        resume: None,
        signal_id: None,
    });
    assert_eq!(
        request_control_params(&Args(&req_ctrl_ask)).unwrap(),
        RequestControlParams::Ask {
            reason: "ready to continue".into(),
        }
    );

    let wait_ctrl = wire(&WaitForControlRequest {
        display_id: 7,
        timeout_seconds: Some(60.0),
        done_signals: true,
        wait_id: 77,
    });
    assert_eq!(display_id_arg(&Args(&wait_ctrl)).unwrap(), 7);
    let parsed_wc = wait_for_control_params(&Args(&wait_ctrl));
    assert_eq!(parsed_wc.timeout_seconds, Some(60.0));
    assert!(parsed_wc.done_signals);
    assert_eq!(parsed_wc.wait_id, Some(77));

    let cancel_ctrl = wire(&CancelWaitForControlRequest { wait_id: 77 });
    assert_eq!(cancel_wait_params(&Args(&cancel_ctrl)).unwrap(), 77);
}

#[test]
fn report_and_app_notes_requests_decode_through_production_parsers() {
    let ready = wire(&AgentReadyRequest {
        client: "Codex".into(),
    });
    assert_eq!(agent_ready_client(&Args(&ready)), "Codex");

    let ctx = wire(&ReportContextRequest {
        session_key: "pipe:s1".into(),
    });
    assert_eq!(report_context_session_key(&Args(&ctx)), "pipe:s1");

    let report_url = format!(
        "https://github.com/{}/issues/new?template={}&title=bug",
        report::REPO,
        report::TEMPLATE
    );
    let file_rep = wire(&FileReportRequest {
        session_key: "pipe:s1".into(),
        agent: "Codex".into(),
        title: "bug title".into(),
        fingerprint: "fp-1".into(),
        url: report_url.clone(),
        body: "details".into(),
        via: "relay".into(),
    });
    let (filing, via) = file_report_params(&Args(&file_rep)).unwrap();
    assert_eq!(filing.agent, "Codex");
    assert_eq!(filing.title, "bug title");
    assert_eq!(filing.fingerprint, "fp-1");
    assert_eq!(filing.url, report_url);
    assert_eq!(filing.body, "details");
    assert_eq!(via, Via::Relay);

    let notes_get = wire(&AppNotesGetRequest {
        bundle_id: Some("com.apple.TextEdit".into()),
    });
    assert_eq!(
        app_notes_get_params(&Args(&notes_get)).unwrap().as_deref(),
        Some("com.apple.TextEdit")
    );
    let notes_set = wire(&AppNotesSetRequest {
        bundle_id: "com.apple.TextEdit".into(),
        note: "use cmd+s".into(),
        append: true,
    });
    assert_eq!(
        app_notes_set_params(&Args(&notes_set)).unwrap(),
        AppNotesSetParams {
            bundle_id: "com.apple.TextEdit".into(),
            note: "use cmd+s".into(),
            append: true,
        }
    );
    let notes_del = wire(&AppNotesDeleteRequest {
        bundle_id: "com.apple.TextEdit".into(),
        reset_defaults: true,
    });
    assert_eq!(
        app_notes_delete_params(&Args(&notes_del)).unwrap(),
        AppNotesDeleteParams {
            bundle_id: Some("com.apple.TextEdit".into()),
            reset_defaults: true,
        }
    );
}

#[test]
fn turn_arg_rejects_non_string_values_and_allows_absent_or_null() {
    for valid in [json!({}), json!({"turn": null})] {
        let map = valid.as_object().unwrap();
        assert_eq!(turn_arg(&Args(map)).unwrap(), None);
    }
    for invalid in [
        json!({"turn": 123}),
        json!({"turn": true}),
        json!({"turn": ["mine"]}),
        json!({"turn": "unknown"}),
    ] {
        let map = invalid.as_object().unwrap();
        assert_eq!(turn_arg(&Args(map)).unwrap_err().code, "invalid");
    }
}

#[test]
fn drag_params_rejects_unknown_button_and_parses_explicit_button() {
    let base = json!({"fromX": 1.0, "fromY": 2.0, "toX": 3.0, "toY": 4.0});
    assert_eq!(
        drag_params(&Args(base.as_object().unwrap()))
            .unwrap()
            .button,
        Button::Left
    );

    let right = json!({"fromX": 1.0, "fromY": 2.0, "toX": 3.0, "toY": 4.0, "button": "right"});
    assert_eq!(
        drag_params(&Args(right.as_object().unwrap()))
            .unwrap()
            .button,
        Button::Right
    );

    for invalid in [
        json!({"fromX": 1.0, "fromY": 2.0, "toX": 3.0, "toY": 4.0, "button": "side"}),
        json!({"fromX": 1.0, "fromY": 2.0, "toX": 3.0, "toY": 4.0, "button": 123}),
    ] {
        assert_eq!(
            drag_params(&Args(invalid.as_object().unwrap()))
                .unwrap_err()
                .code,
            "invalid"
        );
    }

    let non_string_click = json!({"button": 123});
    assert_eq!(
        click_params(&Args(non_string_click.as_object().unwrap()))
            .unwrap_err()
            .code,
        "invalid"
    );
    assert_eq!(
        phone_click_params(&Args(non_string_click.as_object().unwrap()))
            .unwrap_err()
            .code,
        "invalid"
    );
}
