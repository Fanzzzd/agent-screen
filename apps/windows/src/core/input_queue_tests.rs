use super::WindowsCore;
use super::semantic_mock::{SAMPLE_PID, SemanticMockBackend};
use super::tests::{create_default_display, to_params};
use crate::win::ccd::ScreenRect;
use crate::win::windows::WindowInfo;
use agent_screen_mcp::protocol::{
    ClickRequest, DisplayOnlyRequest, DragRequest, HoldKeyRequest, InputQueueRequest,
    ScrollRequest, WindowStateRequest,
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
fn input_queue_ask_auto_yolo_and_failed_loans() {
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
    let pid = backend.state.lock().windows[0].pid;
    let display = core.registry.lock().displays[&u64::try_from(display_id).unwrap()].bounds;
    assert_eq!(backend.state.lock().loan_targets, [(pid, display)]);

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
    backend.state.lock().process_names.insert(
        SAMPLE_PID,
        r"C:\Program Files\1Password\1Password.exe".into(),
    );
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
    backend.state.lock().elevated_pids.insert(SAMPLE_PID);
    let uipi_err = core
        .dispatch(5, "click", &to_params(&real_click(display_id, vec![])))
        .unwrap_err();
    assert_eq!(uipi_err.code, "forbidden");
    assert!(uipi_err.message.contains("request_help"));

    // 3. holdKey and modified scroll pass duration/modifiers through guarded SendInput.
    backend.state.lock().elevated_pids.remove(&SAMPLE_PID);
    backend
        .state
        .lock()
        .process_names
        .insert(SAMPLE_PID, r"C:\Program Files\Sample\sample.exe".into());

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
    {
        let mut st = backend.state.lock();
        st.windows.push(WindowInfo {
            hwnd: 9002,
            pid: 4201,
            title: "Peer B App".into(),
            class_name: "SampleClass".into(),
            bounds: ScreenRect::new(b_x + 40, b_y + 40, 800, 600),
            visible: true,
            minimized: false,
            cloaked: false,
        });
        st.process_names
            .insert(4201, r"C:\Program Files\PeerB\peerb.exe".into());
    }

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
    let req_b = err_b.into_wire()["requestId"].as_u64().unwrap();
    assert!(backend.state.lock().send_clicks.is_empty());

    // Wait on Peer B reports ready=false while Peer A holds the FIFO head; Peer A reports ready=true.
    let wait_b = core
        .dispatch(
            11,
            "inputQueue",
            &to_params(&queue_req(disp_b, "wait", Some(req_b))),
        )
        .unwrap();
    assert_eq!(wait_b["ready"], false);
    let wait_a = core
        .dispatch(
            10,
            "inputQueue",
            &to_params(&queue_req(disp_a, "wait", Some(req_a))),
        )
        .unwrap();
    assert_eq!(wait_a["ready"], true);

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

#[test]
fn protected_approval_binds_to_operation_and_unknown_image_fails_closed() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 12, "bind-s")["displayId"]
        .as_i64()
        .unwrap();

    // 1. Unknown process image name fails closed as Protected.
    backend.state.lock().process_names.remove(&SAMPLE_PID);
    let bg_unknown = core
        .dispatch(
            12,
            "click",
            &to_params(&ClickRequest {
                real_input: false,
                ..real_click(display_id, vec![])
            }),
        )
        .unwrap_err();
    assert_eq!(bg_unknown.code, "forbidden");

    // 2. Approved protected click at (120, 120) must NOT authorize a different click at (200, 200).
    let click_a = real_click(display_id, vec![]);
    let mut click_b = real_click(display_id, vec![]);
    click_b.x = 200.0;
    click_b.y = 200.0;

    let pending_a = core
        .dispatch(12, "click", &to_params(&click_a))
        .unwrap_err();
    assert_eq!(pending_a.code, "input_pending");
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));

    // Trying a different coordinate must replace click_a and require fresh approval instead of
    // consuming click_a's approval.
    let pending_b = core
        .dispatch(12, "click", &to_params(&click_b))
        .unwrap_err();
    assert_eq!(pending_b.code, "input_pending");
    assert!(backend.state.lock().send_clicks.is_empty());

    // After releasing the prior grant, approving click_b specifically lets click_b succeed.
    core.dispatch(
        12,
        "inputQueue",
        &to_params(&queue_req(display_id, "done", None)),
    )
    .unwrap();
    let rev_b = core.input_queue_approval();
    assert!(core.allow_input_queue(rev_b));
    let ok_b = core.dispatch(12, "click", &to_params(&click_b)).unwrap();
    assert_eq!(ok_b["route"], "send_input");
    assert_eq!(backend.state.lock().send_clicks.len(), 1);
}

#[test]
fn live_hands_probe_and_idle_grant_expiration_reconcile_cleanly() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 13, "hands-s")["displayId"]
        .as_i64()
        .unwrap();
    let params = to_params(&real_click(display_id, vec![]));

    // Drive through production `backend.probe_user_hands` (no `test_hands` override).
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Auto,
        ..Setting::default()
    });
    backend.state.lock().hands = Hands {
        idle_ms: 100,
        ..Hands::default()
    };
    let wait = core.dispatch(13, "click", &params).unwrap_err();
    assert_eq!(wait.code, "input_pending");
    assert_eq!(wait.into_wire()["waitingOn"], "userActive");

    // Once idle reaches AtRest, Auto runs via live hands.
    backend.state.lock().hands = Hands {
        idle_ms: 10_000,
        ..Hands::default()
    };
    assert_eq!(
        core.dispatch(13, "click", &params).unwrap()["route"],
        "send_input"
    );

    // In YOLO mode, physical button held MUST block with buttonHeld even if idle is high.
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Yolo,
        ..Setting::default()
    });
    backend.state.lock().hands = Hands {
        idle_ms: 10_000,
        button_down: true,
        ..Hands::default()
    };
    let held = core.dispatch(13, "click", &params).unwrap_err();
    assert_eq!(held.code, "input_pending");
    assert_eq!(held.into_wire()["waitingOn"], "userActive");

    // Idle grant expiration: open a user grant in Ask mode, advance clock past IDLE_MS so
    // `enqueue_for` ticks the expired grant into `pending_end`, and verify subsequent grants open.
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Ask,
        ..Setting::default()
    });
    backend.state.lock().hands = Hands {
        idle_ms: 10_000,
        ..Hands::default()
    };
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));
    // Consume the approved click so the user grant becomes idle.
    assert_eq!(
        core.dispatch(13, "click", &params).unwrap()["route"],
        "send_input"
    );
    // Advance clock past Queue idle timeout (60s) and switch to Auto; pending_end must reconcile!
    core.advance_queue_clock_for_test(120_000);
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Auto,
        ..Setting::default()
    });
    assert_eq!(
        core.dispatch(13, "click", &params).unwrap()["route"],
        "send_input"
    );

    // Physical input timestamp advance revokes an approved user grant even when idle_ms grows
    // (e.g. approved at idle=10ms, user interacts, retry arrives at idle=100ms).
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Ask,
        ..Setting::default()
    });
    {
        let mut st = backend.state.lock();
        st.hands = Hands {
            idle_ms: 10,
            ..Hands::default()
        };
        st.last_input_stamp = Some(1000);
    }
    let pending_stamp = core.dispatch(13, "click", &params).unwrap_err();
    assert_eq!(pending_stamp.code, "input_pending");
    let rev_stamp = core.input_queue_approval();
    assert!(core.allow_input_queue(rev_stamp));
    // Simulate physical input after approval: timestamp changes 1000 -> 1200, idle grows 10 -> 100.
    {
        let mut st = backend.state.lock();
        st.hands = Hands {
            idle_ms: 100,
            ..Hands::default()
        };
        st.last_input_stamp = Some(1200);
    }
    let revoked = core.dispatch(13, "click", &params).unwrap_err();
    assert_eq!(revoked.code, "input_pending");
}

#[test]
fn cross_window_drag_enforces_destination_uipi_and_protected_policy() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 14, "drag-s")["displayId"]
        .as_i64()
        .unwrap();

    // Add a second window on the same display at (2600+1100, -1000) -> local x in [1140, 1540].
    {
        let mut st = backend.state.lock();
        st.windows.push(WindowInfo {
            hwnd: 9010,
            pid: 5500,
            title: "Vault".into(),
            class_name: "VaultClass".into(),
            bounds: ScreenRect::new(3700, -1000, 400, 500),
            visible: true,
            minimized: false,
            cloaked: false,
        });
        st.process_names
            .insert(5500, r"C:\Program Files\1Password\1Password.exe".into());
        st.hands = Hands {
            idle_ms: 10_000,
            ..Hands::default()
        };
    }
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Yolo,
        ..Setting::default()
    });

    let drag_req = DragRequest {
        display_id,
        from_x: 120.0,
        from_y: 120.0,
        to_x: 1200.0,
        to_y: 120.0,
        modifiers: vec![],
        real_input: true,
        purpose: None,
        expect_seconds: None,
    };

    // 1. Protected destination requires user approval even in YOLO mode.
    let prot_drag = core
        .dispatch(14, "drag", &to_params(&drag_req))
        .unwrap_err();
    assert_eq!(prot_drag.code, "input_pending");
    assert_eq!(prot_drag.into_wire()["waitingOn"], "userApproval");

    // Once approved, only the approved window may take the drop.
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));
    core.dispatch(14, "drag", &to_params(&drag_req)).unwrap();
    let onto = backend.state.lock().send_drags[0].2.onto;
    assert_eq!(onto, Some((9010, 5500)));

    // 2. Elevated destination is ALWAYS rejected with forbidden (UIPI).
    backend.state.lock().elevated_pids.insert(5500);
    let elev_drag = core
        .dispatch(14, "drag", &to_params(&drag_req))
        .unwrap_err();
    assert_eq!(elev_drag.code, "forbidden");
    assert!(elev_drag.message.contains("request_help"));

    // 3. A window straddling from the primary monitor onto the Agent Display (without majority
    // overlap on the Agent Display) is rejected before foreground drag injection.
    {
        let mut st = backend.state.lock();
        st.windows.insert(
            0,
            WindowInfo {
                hwnd: 9011,
                pid: 5501,
                title: "Straddling Vault".into(),
                class_name: "VaultClass".into(),
                bounds: ScreenRect::new(2000, -1000, 620, 500),
                visible: true,
                minimized: false,
                cloaked: false,
            },
        );
        st.process_names
            .insert(5501, r"C:\Program Files\1Password\1Password.exe".into());
    }
    let straddle_drag = DragRequest {
        to_x: 20.0,
        to_y: 120.0,
        ..drag_req
    };
    let straddle_err = core
        .dispatch(14, "drag", &to_params(&straddle_drag))
        .unwrap_err();
    assert_eq!(straddle_err.code, "forbidden");
}

#[test]
fn watchdog_ccd_eviction_clears_input_queue_head_and_element_table() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_millis(10));
    let disp_a = create_default_display(&core, 20, "evict-a")["displayId"]
        .as_i64()
        .unwrap();
    let disp_b_res = create_default_display(&core, 21, "evict-b");
    let disp_b = disp_b_res["displayId"].as_i64().unwrap();
    let b_x = i32::try_from(disp_b_res["bounds"]["x"].as_i64().unwrap()).unwrap();
    let b_y = i32::try_from(disp_b_res["bounds"]["y"].as_i64().unwrap()).unwrap();
    {
        let mut st = backend.state.lock();
        st.windows.push(WindowInfo {
            hwnd: 9020,
            pid: 4220,
            title: "Peer B".into(),
            class_name: "SampleClass".into(),
            bounds: ScreenRect::new(b_x + 40, b_y + 40, 800, 600),
            visible: true,
            minimized: false,
            cloaked: false,
        });
        st.process_names
            .insert(4220, r"C:\Program Files\PeerB\peerb.exe".into());
    }

    // Populate element table on disp_a and enqueue disp_a at the FIFO head, followed by disp_b.
    core.dispatch(
        20,
        "windowState",
        &to_params(&WindowStateRequest {
            display_id: disp_a,
            window_id: 9001,
            root: None,
            max_depth: None,
            image: Some(false),
        }),
    )
    .unwrap();
    let _ = core
        .dispatch(20, "click", &to_params(&real_click(disp_a, vec![])))
        .unwrap_err();
    let _ = core
        .dispatch(21, "click", &to_params(&real_click(disp_b, vec![])))
        .unwrap_err();
    let rev = core.input_queue_approval();
    assert!(core.allow_input_queue(rev));

    // Remove disp_a (target_id 100) from CCD and trigger watchdog failures so CCD reconciliation evicts disp_a.
    {
        let mut st = backend.state.lock();
        st.ccd_displays.retain(|d| d.target_id != 100);
        st.fail_ping = true;
    }

    // Wait up to 2s for the watchdog to evict disp_a and unblock disp_b at the FIFO head.
    let mut unblocked = false;
    for _ in 0..40 {
        if core
            .dispatch(21, "click", &to_params(&real_click(disp_b, vec![])))
            .is_ok()
        {
            unblocked = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        unblocked,
        "evicting disp_a must unblock disp_b in input queue"
    );
}

#[test]
fn unrelated_peer_disconnect_does_not_cancel_active_loan_but_owner_disconnect_does() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend, Duration::from_secs(60));
    let disp_a = create_default_display(&core, 30, "loan-a")["displayId"]
        .as_i64()
        .unwrap();
    let disp_b = create_default_display(&core, 31, "loan-b")["displayId"]
        .as_i64()
        .unwrap();

    // Enqueue and approve a foreground loan owned by connection 30 on disp_a.
    let err = core
        .admit_test_foreground_permit(30, disp_a, SAMPLE_PID, "hold_key:a")
        .expect_err("first request in Ask mode queues");
    assert_eq!(err.code, "input_pending");
    let snap = core.ui_snapshot().queue;
    let ids: Vec<u64> = snap.pending.iter().map(|i| i.request_id).collect();
    assert!(core.allow_input_queue_reviewed(snap.approval, &ids));

    let permit = core
        .admit_test_foreground_permit(30, disp_a, SAMPLE_PID, "hold_key:a")
        .expect("approved foreground loan must admit");
    assert!(!permit.is_cancelled());

    // Ending unrelated disp_b and disconnecting unrelated connection 31 must NOT cancel conn 30's loan.
    core.dispatch(
        31,
        "endDisplay",
        &to_params(&DisplayOnlyRequest { display_id: disp_b }),
    )
    .unwrap();
    core.release_connection(31);
    assert!(
        !permit.is_cancelled(),
        "unrelated peer disconnect must not interrupt another peer's active loan"
    );

    // Disconnecting the loan owner (connection 30) MUST immediately cancel its active loan.
    core.release_connection(30);
    assert!(
        permit.is_cancelled(),
        "loan owner disconnect must cancel its active loan immediately"
    );
}

#[test]
fn display_end_during_probe_user_hands_does_not_re_register_or_mint_permit() {
    use std::sync::{Arc, Barrier};

    let backend = SemanticMockBackend::with_primary_and_window();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let disp_id = create_default_display(&core, 40, "race-s")["displayId"]
        .as_i64()
        .unwrap();

    // Enable YOLO so a resurrected queue owner would otherwise mint a permit immediately.
    core.set_autonomy_mode_only_for_test(Setting {
        mode: Mode::Yolo,
        ..Setting::default()
    });

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    {
        let entered_hook = Arc::clone(&entered);
        let release_hook = Arc::clone(&release);
        backend.state.lock().probe_hands_hook = Some(Arc::new(move || {
            entered_hook.wait();
            release_hook.wait();
        }));
    }

    let core_worker = Arc::clone(&core);
    let params = to_params(&real_click(disp_id, vec![]));
    let handle = std::thread::spawn(move || core_worker.dispatch(40, "click", &params));

    // Wait until admission is paused inside `probe_user_hands` after capturing `ManagedDisplay`.
    entered.wait();
    let core_ender = Arc::clone(&core);
    let ending = std::thread::spawn(move || {
        let params = to_params(&DisplayOnlyRequest {
            display_id: disp_id,
        });
        core_ender.dispatch(40, "endDisplay", &params)
    });
    let display = super::queue::to_model_display_id(disp_id.unsigned_abs());
    while core.queue_state.lock().queue.owner(display).is_some() {
        std::thread::yield_now();
    }
    release.wait();

    ending.join().expect("ending thread").unwrap();
    let err = handle
        .join()
        .expect("worker thread")
        .expect_err("ended display must not re-register or mint a foreground permit");
    assert_eq!(err.code, "failed");
    assert!(
        err.message.contains("no longer registered in input queue"),
        "unexpected error: {err:?}"
    );
    assert!(
        backend.state.lock().send_clicks.is_empty(),
        "ended display must never execute SendInput"
    );
}
