use super::*;
use agent_screen_model::input_queue::FrontMethod;
use strum::IntoEnumIterator;

#[test]
fn control_method_catalog_snapshot_matches() {
    let catalog: Vec<String> = ControlMethod::iter()
        .map(|m| {
            let wire = m.as_ref();
            assert_eq!(ControlMethod::parse(wire), Some(m));
            assert_eq!(ControlMethod::log_label(wire), wire);
            format!(
                "{wire} | acting={} rejoin={} replace={} move_replace={} notes={}",
                m.is_acting(),
                m.rejoins_front_queue(),
                m.replaces_front_queue_on_start(),
                m.replaces_front_queue_on_window_move(),
                m.is_app_notes(),
            )
        })
        .collect();
    assert_eq!(ControlMethod::log_label("debugShow"), "debug");
    assert_eq!(ControlMethod::log_label("secret_arbitrary_text"), "unknown");
    insta::assert_json_snapshot!(catalog, @r###"
    [
      "getDiagnostics | acting=false rejoin=false replace=false move_replace=false notes=false",
      "createDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
      "useDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
      "endDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
      "finishDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
      "recordStart | acting=false rejoin=false replace=false move_replace=false notes=false",
      "recordStop | acting=false rejoin=false replace=false move_replace=false notes=false",
      "settle | acting=false rejoin=false replace=false move_replace=false notes=false",
      "screenshot | acting=false rejoin=false replace=false move_replace=false notes=false",
      "click | acting=true rejoin=true replace=false move_replace=false notes=false",
      "mouseDown | acting=true rejoin=false replace=true move_replace=false notes=false",
      "mouseUp | acting=true rejoin=false replace=true move_replace=false notes=false",
      "move | acting=true rejoin=false replace=false move_replace=false notes=false",
      "drag | acting=true rejoin=false replace=true move_replace=false notes=false",
      "scroll | acting=true rejoin=false replace=true move_replace=false notes=false",
      "type | acting=true rejoin=true replace=false move_replace=false notes=false",
      "key | acting=true rejoin=true replace=false move_replace=false notes=false",
      "holdKey | acting=true rejoin=false replace=true move_replace=false notes=false",
      "cursorPosition | acting=false rejoin=false replace=false move_replace=false notes=false",
      "inputQueue | acting=false rejoin=false replace=false move_replace=false notes=false",
      "listWindows | acting=false rejoin=false replace=false move_replace=false notes=false",
      "placeWindow | acting=false rejoin=false replace=false move_replace=true notes=false",
      "setDisposition | acting=false rejoin=false replace=false move_replace=false notes=false",
      "windowAccess | acting=false rejoin=false replace=false move_replace=false notes=false",
      "windowState | acting=false rejoin=false replace=false move_replace=false notes=false",
      "elementAction | acting=true rejoin=true replace=true move_replace=false notes=false",
      "waitForChange | acting=false rejoin=false replace=false move_replace=false notes=false",
      "cancelWaitForChange | acting=false rejoin=false replace=false move_replace=false notes=false",
      "launchApp | acting=true rejoin=false replace=false move_replace=true notes=false",
      "reportContext | acting=false rejoin=false replace=false move_replace=false notes=false",
      "fileReport | acting=false rejoin=false replace=false move_replace=false notes=false",
      "resetPermissions | acting=false rejoin=false replace=false move_replace=false notes=false",
      "agentReady | acting=false rejoin=false replace=false move_replace=false notes=false",
      "requestHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
      "withdrawHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
      "answerHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
      "requestControl | acting=false rejoin=false replace=false move_replace=false notes=false",
      "withdrawControlRequest | acting=false rejoin=false replace=false move_replace=false notes=false",
      "waitForControl | acting=false rejoin=false replace=false move_replace=false notes=false",
      "cancelWaitForControl | acting=false rejoin=false replace=false move_replace=false notes=false",
      "appNotesGet | acting=false rejoin=false replace=false move_replace=false notes=true",
      "appNotesSet | acting=false rejoin=false replace=false move_replace=false notes=true",
      "appNotesDelete | acting=false rejoin=false replace=false move_replace=false notes=true"
    ]
    "###);
}

#[test]
fn control_method_app_predicates_match_expected_sets() {
    let wide: Vec<&str> = ControlMethod::iter()
        .filter(|m| m.is_display_wide())
        .map(Into::into)
        .collect();
    assert_eq!(
        wide,
        vec![
            "settle",
            "screenshot",
            "click",
            "mouseDown",
            "mouseUp",
            "move",
            "drag",
            "scroll",
            "type",
            "key",
            "holdKey",
            "listWindows",
        ]
    );
    assert!(ControlMethod::parse("zoom").is_none());
    assert!(!ControlMethod::ResetPermissions.needs_permissions());
    assert!(!ControlMethod::CancelWaitForControl.needs_permissions());
    assert!(ControlMethod::CreateDisplay.needs_permissions());
    assert!(ControlMethod::Drag.checks_aimed_popup());
    assert!(!ControlMethod::Type.checks_aimed_popup());
    assert!(ControlMethod::Click.clears_shown_popups_on_ok());
    assert!(!ControlMethod::Screenshot.clears_shown_popups_on_ok());
    assert!(!ControlMethod::Move.clears_shown_popups_on_ok());
    assert!(ControlMethod::LaunchApp.focuses_target_window());
    assert!(ControlMethod::WindowAccess.is_recorded_action());
    assert_eq!(ControlMethod::Click.front_queue_verb(), "Click");
    assert_eq!(ControlMethod::Key.front_queue_verb(), "Keys");
    assert_eq!(ControlMethod::Type.front_queue_verb(), "Typing");
    assert!(ControlMethod::EndDisplay.allowed_on_ended_display());
    assert!(ControlMethod::WaitForControl.allowed_on_ended_display());
    assert!(!ControlMethod::Click.allowed_on_ended_display());
}

#[test]
fn every_press_and_key_checks_for_a_closed_menu() {
    let checked: Vec<_> = ControlMethod::iter()
        .filter(|method| method.waits_for_menu_close())
        .map(|method| (method.into(), method.menu_closed_action()))
        .collect::<Vec<(&str, _)>>();
    assert_eq!(
        checked,
        [
            ("click", "click"),
            ("mouseDown", "click"),
            ("type", "typing"),
            ("key", "key"),
            ("holdKey", "key"),
        ]
    );
}

#[test]
fn front_methods_map_both_ways() {
    for fm in [FrontMethod::Click, FrontMethod::Type, FrontMethod::Key] {
        let cm = ControlMethod::from_front_method(fm);
        assert_eq!(cm.front_method(), Some(fm));
    }
    assert_eq!(ControlMethod::Drag.front_method(), None);
}

#[test]
fn display_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "createDisplay": CreateDisplayRequest {
            session_key: "s1".into(),
            client: "Claude Code".into(),
            title: "Work".into(),
            width: Some(1280),
            height: Some(800),
            new: false,
            adopt_groups: Some(vec![AdoptGroup { display: 3, pids: vec![101] }]),
            turns: None,
        },
        "displayOnly": DisplayOnlyRequest { display_id: 7 },
        "followUp": FollowUpRequest { display_id: 7, settle: true, news: true },
        "usePhone": UsePhoneDisplayRequest {
            session_key: "s1".into(),
            client: "Claude Code".into(),
            title: "Phone".into(),
            phone: Some("any".into()),
            user_instruction: Some("open phone".into()),
            reason: None,
            timeout_seconds: Some(60.0),
            purpose: None,
            expect_seconds: None,
        },
        "useScreen": UseScreenDisplayRequest {
            session_key: "s1".into(),
            client: "Claude Code".into(),
            title: "Main".into(),
            screen: Some("main".into()),
            screen_id: None,
            purpose: None,
            expect_seconds: None,
        },
        "zoom": ZoomScreenshotRequest { display_id: 7, region: [1.0, 2.0, 3.0, 4.0] },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "createDisplay": {
            "adoptGroups": [
              {
                "display": 3,
                "pids": [
                  101
                ]
              }
            ],
            "client": "Claude Code",
            "height": 800,
            "new": false,
            "sessionKey": "s1",
            "title": "Work",
            "turns": null,
            "width": 1280
          },
          "displayOnly": {
            "displayId": 7
          },
          "followUp": {
            "displayId": 7,
            "news": true,
            "settle": true
          },
          "usePhone": {
            "client": "Claude Code",
            "phone": "any",
            "reason": null,
            "sessionKey": "s1",
            "timeoutSeconds": 60.0,
            "title": "Phone",
            "userInstruction": "open phone"
          },
          "useScreen": {
            "client": "Claude Code",
            "screen": "main",
            "screenId": null,
            "sessionKey": "s1",
            "title": "Main"
          },
          "zoom": {
            "displayId": 7,
            "region": [
              1.0,
              2.0,
              3.0,
              4.0
            ]
          }
        }
        "###);
    });
}

#[test]
fn pointer_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "click": ClickRequest {
            display_id: 7,
            x: 10.0,
            y: 20.0,
            button: "left".into(),
            count: 1,
            modifiers: vec!["shift".into()],
            real_input: false,
            purpose: Some("open menu".into()),
            expect_seconds: Some(15),
        },
        "drag": DragRequest {
            display_id: 7,
            from_x: 1.0,
            from_y: 2.0,
            to_x: 3.0,
            to_y: 4.0,
            modifiers: vec![],
            real_input: true,
            purpose: None,
            expect_seconds: None,
        },
        "mouseButton": MouseButtonRequest {
            display_id: 7,
            modifiers: vec![],
            real_input: false,
            x: Some(5.0),
            y: Some(6.0),
            purpose: None,
            expect_seconds: None,
        },
        "move": MoveRequest { display_id: 7, x: 5.0, y: 6.0, modifiers: vec![], purpose: None, expect_seconds: None },
        "scroll": ScrollRequest {
            display_id: 7,
            x: 10.0,
            y: 20.0,
            delta_x: 0.0,
            delta_y: -3.0,
            modifiers: vec![],
            purpose: None,
            expect_seconds: None,
        },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "click": {
            "button": "left",
            "count": 1,
            "displayId": 7,
            "expectSeconds": 15,
            "modifiers": [
              "shift"
            ],
            "purpose": "open menu",
            "realInput": false,
            "x": 10.0,
            "y": 20.0
          },
          "drag": {
            "displayId": 7,
            "fromX": 1.0,
            "fromY": 2.0,
            "modifiers": [],
            "realInput": true,
            "toX": 3.0,
            "toY": 4.0
          },
          "mouseButton": {
            "displayId": 7,
            "modifiers": [],
            "realInput": false,
            "x": 5.0,
            "y": 6.0
          },
          "move": {
            "displayId": 7,
            "x": 5.0,
            "y": 6.0
          },
          "scroll": {
            "deltaX": 0.0,
            "deltaY": -3.0,
            "displayId": 7,
            "modifiers": [],
            "x": 10.0,
            "y": 20.0
          }
        }
        "###);
    });
}

#[test]
fn keyboard_and_element_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "cancelWait": CancelWaitForChangeRequest { wait_id: 42 },
        "elementAction": ElementActionRequest {
            display_id: 7,
            window_id: 12,
            element: 5,
            action: "press".into(),
            value: None,
            real_input: Some(false),
            root: Some(2),
            max_depth: Some(3),
            purpose: None,
            expect_seconds: None,
        },
        "holdKey": HoldKeyRequest {
            display_id: 7,
            keys: "shift".into(),
            seconds: 1.5,
            purpose: None,
            expect_seconds: None,
        },
        "key": KeyRequest {
            display_id: 7,
            window_id: None,
            keys: "cmd+l".into(),
            via_input_method: false,
            input_source: None,
            purpose: None,
            expect_seconds: None,
        },
        "type": TypeRequest {
            display_id: 7,
            window_id: None,
            text: "hello".into(),
            via_input_method: false,
            input_source: None,
            purpose: None,
            expect_seconds: None,
        },
        "waitForChange": WaitForChangeRequest {
            display_id: 7,
            window_id: 12,
            root: None,
            max_depth: Some(2),
            conditions: WaitConditionsRequest {
                changed: Some(true),
                ..WaitConditionsRequest::default()
            },
            timeout_seconds: 30.0,
            baseline: Some("[1] button".into()),
            baseline_truncated: false,
            baseline_truncation_reasons: Vec::new(),
            wait_id: 9,
        },
        "windowState": WindowStateRequest {
            display_id: 7,
            window_id: 12,
            root: Some(3),
            max_depth: None,
            image: Some(false),
        },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "cancelWait": {
            "waitId": 42
          },
          "elementAction": {
            "action": "press",
            "displayId": 7,
            "element": 5,
            "maxDepth": 3,
            "realInput": false,
            "root": 2,
            "value": null,
            "windowId": 12
          },
          "holdKey": {
            "displayId": 7,
            "keys": "shift",
            "seconds": 1.5
          },
          "key": {
            "displayId": 7,
            "inputSource": null,
            "keys": "cmd+l",
            "viaInputMethod": false
          },
          "type": {
            "displayId": 7,
            "inputSource": null,
            "text": "hello",
            "viaInputMethod": false
          },
          "waitForChange": {
            "baseline": "[1] button",
            "baselineTruncated": false,
            "conditions": {
              "changed": true
            },
            "displayId": 7,
            "maxDepth": 2,
            "root": null,
            "timeoutSeconds": 30.0,
            "waitId": 9,
            "windowId": 12
          },
          "windowState": {
            "displayId": 7,
            "image": false,
            "maxDepth": null,
            "root": 3,
            "windowId": 12
          }
        }
        "###);
    });
}

#[test]
fn window_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "launchApp": LaunchAppRequest {
            display_id: 7,
            app: Some("Safari".into()),
            open: Some("https://example.com".into()),
            arguments: None,
            environment: None,
        },
        "listWindows": ListWindowsRequest { display_id: 7, strays: false },
        "placeWindow": PlaceWindowRequest {
            display_id: 7,
            window_id: Some(12),
            app: None,
            timeout_seconds: Some(30.0),
            user_instruction: None,
            purpose: Some("inspect".into()),
            expect_seconds: Some(20),
            x: Some(0.0),
            y: Some(0.0),
            width: Some(800.0),
            height: Some(600.0),
        },
        "finishDisplay": FinishDisplayRequest { display_id: 7, disposition: "close".into() },
        "setDisposition": SetDispositionRequest {
            display_id: 7,
            window_id: Some(12),
            disposition: Some("keep".into()),
            turn: Some("free".into()),
            purpose: Some("check inbox".into()),
            in_seconds: Some(30),
            at_step_end: Some(true),
        },
        "windowAccess": WindowAccessRequest {
            display_id: 7,
            action: "grant".into(),
            all: false,
            apps: Some(vec!["Safari".into()]),
            window_id: None,
            user_instruction: Some("use Safari".into()),
        },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "finishDisplay": {
            "displayId": 7,
            "disposition": "close"
          },
          "launchApp": {
            "app": "Safari",
            "arguments": null,
            "displayId": 7,
            "environment": null,
            "open": "https://example.com"
          },
          "listWindows": {
            "displayId": 7,
            "strays": false
          },
          "placeWindow": {
            "app": null,
            "displayId": 7,
            "expectSeconds": 20,
            "height": 600.0,
            "purpose": "inspect",
            "timeoutSeconds": 30.0,
            "userInstruction": null,
            "width": 800.0,
            "windowId": 12,
            "x": 0.0,
            "y": 0.0
          },
          "setDisposition": {
            "atStepEnd": true,
            "displayId": 7,
            "disposition": "keep",
            "inSeconds": 30,
            "purpose": "check inbox",
            "turn": "free",
            "windowId": 12
          },
          "windowAccess": {
            "action": "grant",
            "all": false,
            "apps": [
              "Safari"
            ],
            "displayId": 7,
            "userInstruction": "use Safari",
            "windowId": null
          }
        }
        "###);
    });
}

#[test]
fn session_and_notes_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "agentReady": AgentReadyRequest { client: "Claude Code".into() },
        "appNotesDelete": AppNotesDeleteRequest { bundle_id: "com.apple.TextEdit".into(), reset_defaults: true },
        "appNotesGetAll": AppNotesGetRequest::default(),
        "appNotesGetOne": AppNotesGetRequest { bundle_id: Some("com.apple.TextEdit".into()) },
        "appNotesSet": AppNotesSetRequest { bundle_id: "com.apple.TextEdit".into(), note: "use cmd+s".into(), append: false },
        "fileReport": FileReportRequest {
            session_key: "s1".into(),
            agent: "Claude Code".into(),
            title: "bug".into(),
            fingerprint: "fp1".into(),
            url: "https://example.com".into(),
            body: "details".into(),
            via: "form".into(),
        },
        "reportContext": ReportContextRequest { session_key: "s1".into() },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "agentReady": {
            "client": "Claude Code"
          },
          "appNotesDelete": {
            "bundleId": "com.apple.TextEdit",
            "resetDefaults": true
          },
          "appNotesGetAll": {},
          "appNotesGetOne": {
            "bundleId": "com.apple.TextEdit"
          },
          "appNotesSet": {
            "append": false,
            "bundleId": "com.apple.TextEdit",
            "note": "use cmd+s"
          },
          "fileReport": {
            "agent": "Claude Code",
            "body": "details",
            "fingerprint": "fp1",
            "sessionKey": "s1",
            "title": "bug",
            "url": "https://example.com",
            "via": "form"
          },
          "reportContext": {
            "sessionKey": "s1"
          }
        }
        "###);
    });
}

#[test]
fn takeover_and_queue_requests_serialize_to_expected_wire_json() {
    let sample = serde_json::json!({
        "answerHelp": AnswerHelpRequest { display_id: 7, user_instruction: "continue".into() },
        "cancelWaitForControl": CancelWaitForControlRequest { wait_id: 77 },
        "inputQueue": InputQueueRequest {
            display_id: 7,
            action: "wait".into(),
            request_id: Some(9),
            operation: None,
            reason: None,
            timeout: 30.0,
            after: None,
            purpose: None,
            expect_seconds: None,
        },
        "requestControl": RequestControlRequest {
            display_id: 7,
            user_instruction: None,
            control: None,
            reason: Some("done".into()),
            resume: Some("done".into()),
            signal_id: Some(4),
        },
        "requestHelp": RequestHelpRequest {
            display_id: 7,
            reason: "log in".into(),
            steps: Some(vec!["enter 2FA".into()]),
            answers: true,
        },
        "waitForControl": WaitForControlRequest { display_id: 7, timeout_seconds: Some(60.0), done_signals: true, wait_id: 77 },
    });
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(sample, @r###"
        {
          "answerHelp": {
            "displayId": 7,
            "userInstruction": "continue"
          },
          "cancelWaitForControl": {
            "waitId": 77
          },
          "inputQueue": {
            "action": "wait",
            "displayId": 7,
            "operation": null,
            "reason": null,
            "requestId": 9,
            "timeout": 30.0
          },
          "requestControl": {
            "displayId": 7,
            "reason": "done",
            "resume": "done",
            "signalId": 4
          },
          "requestHelp": {
            "answers": true,
            "displayId": 7,
            "reason": "log in",
            "steps": [
              "enter 2FA"
            ]
          },
          "waitForControl": {
            "displayId": 7,
            "doneSignals": true,
            "timeoutSeconds": 60.0,
            "waitId": 77
          }
        }
        "###);
    });
}

#[test]
fn wait_for_change_request_preserves_wire_backwards_compatibility_for_truncation_reasons() {
    // Legacy payload without `baselineTruncationReasons` decodes cleanly.
    let legacy: WaitForChangeRequest = serde_json::from_value(serde_json::json!({
        "displayId": 7,
        "windowId": 12,
        "root": null,
        "maxDepth": null,
        "conditions": { "changed": true },
        "timeoutSeconds": 10.0,
        "baseline": "[1] button",
        "baselineTruncated": true,
        "waitId": 5
    }))
    .expect("legacy WaitForChangeRequest must decode");
    assert!(legacy.baseline_truncated);
    assert!(legacy.baseline_truncation_reasons.is_empty());

    // Modern payload includes `baselineTruncationReasons` only when non-empty.
    let modern = WaitForChangeRequest {
        baseline_truncation_reasons: vec!["node_cap".into(), "partial_read".into()],
        ..legacy
    };
    let serialized = serde_json::to_value(&modern).expect("serialize modern WaitForChangeRequest");
    assert_eq!(serialized["baselineTruncated"], true);
    assert_eq!(
        serialized["baselineTruncationReasons"],
        serde_json::json!(["node_cap", "partial_read"])
    );
}

fn read<T: serde::de::DeserializeOwned>(params: &serde_json::Value) -> Result<T, String> {
    parse(params.as_object().unwrap())
}

#[test]
fn a_request_reads_with_its_defaults() {
    let click: ClickRequest =
        read(&serde_json::json!({ "displayId": 7, "x": 1, "y": 2.5 })).unwrap();
    assert_eq!((click.x, click.y), (1.0, 2.5));
    assert_eq!((click.button.as_str(), click.count), ("left", 1));
    assert!(click.modifiers.is_empty() && !click.real_input);

    let create: CreateDisplayRequest = read(&serde_json::json!({ "sessionKey": "s" })).unwrap();
    assert_eq!(create.client, "agent");

    let hold: HoldKeyRequest =
        read(&serde_json::json!({ "displayId": 7, "keys": "Shift" })).unwrap();
    assert_eq!(hold.seconds, 1.0);
}

#[test]
fn a_malformed_or_missing_field_is_refused() {
    let params = serde_json::json!({ "displayId": 7, "app": "Safari", "arguments": "--help" });
    let refused = read::<LaunchAppRequest>(&params).unwrap_err();
    assert!(refused.contains("invalid type: string"), "{refused}");

    let refused = read::<AppNotesDeleteRequest>(&serde_json::json!({})).unwrap_err();
    assert!(refused.contains("missing field `bundleId`"), "{refused}");

    let refused = read::<ClickRequest>(&serde_json::json!({ "displayId": 7, "x": 1 })).unwrap_err();
    assert!(refused.contains("missing field `y`"), "{refused}");
}
