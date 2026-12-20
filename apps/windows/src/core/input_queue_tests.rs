use super::WindowsCore;
use super::semantic_mock::SemanticMockBackend;
use super::tests::{create_default_display, to_params};
use crate::win::ccd::ScreenRect;
use crate::win::windows::WindowInfo;
use agent_screen_mcp::protocol::{
    ClickRequest, DisplayOnlyRequest, HoldKeyRequest, InputQueueRequest, ScrollRequest,
};
use agent_screen_model::autonomy::{Mode, Setting};
use agent_screen_model::cursor_guard::GuardLayout;
use agent_screen_model::user_activity::Hands;
use std::time::Duration;

fn real_click(display_id: i64, modifiers: Vec<String>) -> ClickRequest {
    ClickRequest {
        display_id,
        x: 120.0,
        y: 120.0,
        button: "left".into(),
        count: 1,
        modifiers,
        real_input: true,
        purpose: Some("open dialog".into()),
        expect_seconds: Some(3),
    }
}

fn queue_req(display_id: i64, action: &str, request_id: Option<u64>) -> InputQueueRequest {
    InputQueueRequest {
        display_id,
        action: action.into(),
        request_id: request_id.map(|id| i64::try_from(id).unwrap()),
        operation: None,
        reason: None,
        timeout: 1.0,
        after: None,
        purpose: None,
        expect_seconds: None,
    }
}

#[test]
fn input_queue_ask_auto_yolo_and_loan_raii_restore_cursor_guard() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 3, "queue-s")["displayId"]
        .as_i64()
        .unwrap();

    assert!(
        backend
            .state
            .lock()
            .guard_layouts
            .last()
            .is_some_and(GuardLayout::is_active)
    );

    let params = to_params(&real_click(display_id, vec!["ctrl".into()]));

    // 1. Default Ask mode returns input_pending with requestId & queue summary.
    let pending = core.dispatch(3, "click", &params).unwrap_err();
    assert_eq!(pending.code, "input_pending");
    let wire = pending.into_wire();
    let req_id = wire["requestId"].as_u64().unwrap();
    assert_eq!(wire["waitingOn"], "userApproval");
    assert!(!wire["queue"].as_array().unwrap().is_empty());

    let status = core
        .dispatch(
            3,
            "inputQueue",
            &to_params(&queue_req(display_id, "status", Some(req_id))),
        )
        .unwrap();
    assert_eq!(status["status"], "queued");

    // 2. Approve queue and retry directly without withdrawing; reuses req_id and runs SendInput.
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));
    let ok = core.dispatch(3, "click", &params).unwrap();
    assert_eq!(ok["route"], "send_input");
    assert_eq!(backend.state.lock().send_clicks.len(), 1);
    assert_eq!(backend.state.lock().send_clicks[0].0, req_id);
    assert_eq!(backend.state.lock().guard_loans, vec![true, false]);

    core.dispatch(
        3,
        "inputQueue",
        &to_params(&queue_req(display_id, "done", None)),
    )
    .unwrap();

    // 3. Auto mode waits when hands are active and runs immediately once AtRest.
    core.set_autonomy_for_test(
        Setting {
            mode: Mode::Auto,
            ..Setting::default()
        },
        Hands {
            idle_ms: 100,
            ..Hands::default()
        },
    );
    let auto_wait = core.dispatch(3, "click", &params).unwrap_err();
    assert_eq!(auto_wait.code, "input_pending");
    assert_eq!(auto_wait.into_wire()["waitingOn"], "userActive");

    core.set_autonomy_for_test(
        Setting {
            mode: Mode::Auto,
            ..Setting::default()
        },
        Hands {
            idle_ms: 10_000,
            ..Hands::default()
        },
    );
    let auto_go = core.dispatch(3, "click", &params).unwrap();
    assert_eq!(auto_go["route"], "send_input");

    // 4. RAII loan guard restores cursor guard even when SendInput fails.
    backend.state.lock().fail_send_input = true;
    core.set_autonomy_for_test(
        Setting {
            mode: Mode::Yolo,
            ..Setting::default()
        },
        Hands {
            idle_ms: 50,
            ..Hands::default()
        },
    );
    let loan_fail = core.dispatch(3, "click", &params).unwrap_err();
    assert_eq!(loan_fail.code, "failed");
    assert_eq!(
        backend.state.lock().guard_loans,
        vec![true, false, true, false, true, false]
    );
    backend.state.lock().fail_send_input = false;

    // 5. endDisplay tears down cursor guard layout cleanly.
    core.dispatch(
        3,
        "endDisplay",
        &to_params(&DisplayOnlyRequest { display_id }),
    )
    .unwrap();
    assert!(
        backend
            .state
            .lock()
            .guard_layouts
            .last()
            .is_some_and(|l| !l.is_active())
    );
}

#[test]
fn protected_apps_uipi_elevation_and_hold_key_policies() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 5, "policy-s")["displayId"]
        .as_i64()
        .unwrap();

    core.set_autonomy_for_test(
        Setting {
            mode: Mode::Yolo,
            ..Setting::default()
        },
        Hands {
            idle_ms: 10_000,
            ..Hands::default()
        },
    );

    // 1. Protected App blocks background input AND requires user approval even in YOLO.
    backend
        .state
        .lock()
        .process_names
        .insert(4200, r"C:\Program Files\1Password\1Password.exe".into());
    let bg_click = ClickRequest {
        real_input: false,
        ..real_click(display_id, vec![])
    };
    let prot_bg = core
        .dispatch(5, "click", &to_params(&bg_click))
        .unwrap_err();
    assert_eq!(prot_bg.code, "forbidden");

    let prot_real = core
        .dispatch(5, "click", &to_params(&real_click(display_id, vec![])))
        .unwrap_err();
    assert_eq!(prot_real.code, "input_pending");
    assert_eq!(prot_real.into_wire()["waitingOn"], "userApproval");

    // 2. UIPI elevated target is ALWAYS rejected with forbidden + request_help, even in YOLO+unrestricted.
    core.set_autonomy_for_test(
        Setting {
            mode: Mode::Yolo,
            unrestricted: true,
            ..Setting::default()
        },
        Hands {
            idle_ms: 10_000,
            unrestricted: true,
            ..Hands::default()
        },
    );
    backend.state.lock().elevated_pids.insert(4200);
    let uipi_err = core
        .dispatch(5, "click", &to_params(&real_click(display_id, vec![])))
        .unwrap_err();
    assert_eq!(uipi_err.code, "forbidden");
    assert!(uipi_err.message.contains("request_help"));

    // 3. holdKey and modified scroll pass duration/modifiers through guarded SendInput.
    backend.state.lock().elevated_pids.remove(&4200);
    backend
        .state
        .lock()
        .process_names
        .insert(4200, r"C:\Program Files\Sample\sample.exe".into());

    let hold_ok = core
        .dispatch(
            5,
            "holdKey",
            &to_params(&HoldKeyRequest {
                display_id,
                keys: "space".into(),
                seconds: 0.25,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(hold_ok["route"], "send_input");
    assert_eq!(backend.state.lock().send_hold_keys.len(), 1);
    assert_eq!(
        backend.state.lock().send_hold_keys[0].3,
        Duration::from_millis(250)
    );

    let scroll_ok = core
        .dispatch(
            5,
            "scroll",
            &to_params(&ScrollRequest {
                display_id,
                x: 120.0,
                y: 120.0,
                delta_x: 0.0,
                delta_y: 2.0,
                modifiers: vec!["ctrl".into()],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(scroll_ok["route"], "send_input");
    assert_eq!(backend.state.lock().send_scrolls.len(), 1);
    assert_eq!(backend.state.lock().send_scrolls[0].6, vec![0x11]);
}

#[test]
fn two_peers_queuing_simultaneously_never_orphan_earlier_loan() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let disp_a = create_default_display(&core, 10, "peer-a")["displayId"]
        .as_i64()
        .unwrap();
    let disp_b_res = create_default_display(&core, 11, "peer-b");
    let disp_b = disp_b_res["displayId"].as_i64().unwrap();
    let b_x = i32::try_from(disp_b_res["bounds"]["x"].as_i64().unwrap()).unwrap();
    let b_y = i32::try_from(disp_b_res["bounds"]["y"].as_i64().unwrap()).unwrap();
    backend.state.lock().windows.push(WindowInfo {
        hwnd: 9002,
        pid: 4201,
        title: "Peer B App".into(),
        class_name: "SampleClass".into(),
        bounds: ScreenRect::new(b_x + 40, b_y + 40, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    // Peer A queues a foreground request in Ask mode.
    let err_a = core
        .dispatch(10, "click", &to_params(&real_click(disp_a, vec![])))
        .unwrap_err();
    assert_eq!(err_a.code, "input_pending");
    let req_a = err_a.into_wire()["requestId"].as_u64().unwrap();

    // User approves the queue; Peer B calls click BEFORE Peer A retries.
    // Peer B must NOT pop or orphan Peer A's earlier FIFO request!
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));
    let err_b = core
        .dispatch(11, "click", &to_params(&real_click(disp_b, vec![])))
        .unwrap_err();
    assert_eq!(err_b.code, "input_pending");
    assert!(backend.state.lock().send_clicks.is_empty());

    // Peer A's queued request is still `queued` (never orphaned into `running`).
    let status_a = core
        .dispatch(
            10,
            "inputQueue",
            &to_params(&queue_req(disp_a, "status", Some(req_a))),
        )
        .unwrap();
    assert_eq!(status_a["status"], "queued");

    // Now Peer A retries and runs first, followed by Peer B in strict FIFO order.
    let ok_a = core
        .dispatch(10, "click", &to_params(&real_click(disp_a, vec![])))
        .unwrap();
    assert_eq!(ok_a["route"], "send_input");
    let ok_b = core
        .dispatch(11, "click", &to_params(&real_click(disp_b, vec![])))
        .unwrap();
    assert_eq!(ok_b["route"], "send_input");
    assert_eq!(backend.state.lock().send_clicks.len(), 2);
    assert_eq!(backend.state.lock().send_clicks[0].1, 9001);
    assert_eq!(backend.state.lock().send_clicks[1].1, 9002);
}
