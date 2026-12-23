use super::WindowsCore;
use super::routing::{InputRoute, choose_input_route};
use super::semantic_mock::SemanticMockBackend;
use super::tests::{create_default_display, to_params};
use crate::win::cdp::websocket_accept;
use agent_screen_mcp::protocol::{
    ClickRequest, DisplayOnlyRequest, DragRequest, ElementActionRequest, KeyRequest,
    MouseButtonRequest, MoveRequest, ScrollRequest, TypeRequest, WindowStateRequest,
};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

fn element_action_req(display_id: i64, element: i64, action: &str) -> ElementActionRequest {
    ElementActionRequest {
        display_id,
        window_id: 9001,
        element,
        action: action.into(),
        value: None,
        real_input: None,
        root: None,
        max_depth: None,
        purpose: None,
        expect_seconds: None,
    }
}

#[test]
fn choose_input_route_enforces_four_tier_precedence() {
    assert_eq!(choose_input_route(true, false, false), InputRoute::Cdp);
    assert_eq!(
        choose_input_route(false, false, false),
        InputRoute::PostMessage
    );
    assert_eq!(
        choose_input_route(false, false, true),
        InputRoute::SendInput
    );
    assert_eq!(choose_input_route(true, true, false), InputRoute::SendInput);
}

#[test]
fn a_window_without_uia_can_still_return_its_picture() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display = create_default_display(&core, 1, "no-uia");
    backend.state.lock().uia_trees.clear();
    let mut request = WindowStateRequest {
        display_id: display["displayId"].as_i64().unwrap(),
        window_id: 9001,
        root: None,
        max_depth: None,
        image: None,
    };
    let reply = core
        .dispatch(1, "windowState", &to_params(&request))
        .unwrap();
    assert!(reply["data"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(reply.contains_key("treeError") && !reply.contains_key("tree"));
    request.image = Some(false);
    let error = core
        .dispatch(1, "windowState", &to_params(&request))
        .unwrap_err();
    assert_eq!(error.code, "tree_unavailable");
}

#[test]
fn uia_window_state_and_element_actions_cover_patterns_fallback_and_passwords() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 1, "uia-s")["displayId"]
        .as_i64()
        .unwrap();

    // 1. windowState renders tree, redacts passwords, includes cropped PNG.
    let state = core
        .dispatch(
            1,
            "windowState",
            &to_params(&WindowStateRequest {
                display_id,
                window_id: 9001,
                root: None,
                max_depth: None,
                image: None,
            }),
        )
        .unwrap();
    let tree = state["tree"].as_str().unwrap();
    assert!(tree.contains("[1] button \"Submit\""));
    assert!(tree.contains("[2] custom \"CanvasTile\""));
    assert!(tree.contains("[3] textfield \"Notes\" value=\"hello notes\""));
    assert!(tree.contains("[4] textfield \"Password\" password"));
    assert!(!tree.contains("topsecret"));
    assert_eq!(state["mimeType"], "image/png");
    assert!(state["data"].as_str().is_some_and(|s| !s.is_empty()));

    // 2. Semantic press invokes UIA InvokePattern directly.
    let press_ok = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 1, "press")),
        )
        .unwrap();
    assert_eq!(press_ok["route"], "uia");

    // 3. Semantic press on CanvasTile [2] has no UIA pattern -> falls back to coordinate click.
    let fallback = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 2, "press")),
        )
        .unwrap();
    assert_eq!(fallback["route"], "post_message");
    assert!(
        fallback["note"]
            .as_str()
            .unwrap()
            .contains("clicked its center")
    );
    assert_eq!(backend.state.lock().post_clicks.len(), 1);

    core.dispatch(
        1,
        "windowState",
        &to_params(&WindowStateRequest {
            display_id,
            window_id: 9001,
            root: None,
            max_depth: None,
            image: Some(false),
        }),
    )
    .unwrap();
    // 4. read_text returns text + selected; password field refuses read_text when restricted.
    let read = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 3, "read_text")),
        )
        .unwrap();
    assert_eq!(read["text"], "hello notes");
    assert_eq!(read["selected"], "notes");

    let pw_err = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 4, "read_text")),
        )
        .unwrap_err();
    assert_eq!(pw_err.code, "forbidden");

    // 5. increment on slider [5] without RangeValue MUST NOT fall back to clicking.
    let inc_err = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 5, "increment")),
        )
        .unwrap_err();
    assert_eq!(inc_err.code, "failed");
    assert_eq!(backend.state.lock().post_clicks.len(), 1);

    // 6. Stale element index fails with not_found.
    let stale = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 99, "press")),
        )
        .unwrap_err();
    assert_eq!(stale.code, "not_found");
}

#[test]
fn extended_post_message_gestures_and_cursor_position_tracking_work() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 2, "pm-s")["displayId"]
        .as_i64()
        .unwrap();

    // Before first pointer action: cursorPosition reports onDisplay = false.
    let before = core
        .dispatch(
            2,
            "cursorPosition",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(before["onDisplay"], false);

    // move + cursorPosition + mouseDown/mouseUp (reusing tracked pos) + scroll + in-window drag.
    let mv = core
        .dispatch(
            2,
            "move",
            &to_params(&MoveRequest {
                display_id,
                x: 200.0,
                y: 180.0,
                modifiers: vec![],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(mv["route"], "post_message");

    // Modified move without CDP is rejected rather than silently dropping modifiers.
    let mv_mod_err = core
        .dispatch(
            2,
            "move",
            &to_params(&MoveRequest {
                display_id,
                x: 200.0,
                y: 180.0,
                modifiers: vec!["shift".into()],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(mv_mod_err.code, "invalid");

    let at = core
        .dispatch(
            2,
            "cursorPosition",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(at["x"], 200.0);
    assert_eq!(at["y"], 180.0);

    let btn_req = MouseButtonRequest {
        display_id,
        modifiers: vec![],
        real_input: false,
        x: None,
        y: None,
        purpose: None,
        expect_seconds: None,
    };
    core.dispatch(2, "mouseDown", &to_params(&btn_req)).unwrap();
    core.dispatch(2, "mouseUp", &to_params(&btn_req)).unwrap();
    core.dispatch(
        2,
        "scroll",
        &to_params(&ScrollRequest {
            display_id,
            x: 200.0,
            y: 180.0,
            delta_x: 0.0,
            delta_y: -3.0,
            modifiers: vec![],
            purpose: None,
            expect_seconds: None,
        }),
    )
    .unwrap();
    let dr = core
        .dispatch(
            2,
            "drag",
            &to_params(&DragRequest {
                display_id,
                from_x: 150.0,
                from_y: 150.0,
                to_x: 350.0,
                to_y: 250.0,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(dr["route"], "post_message");

    let st = backend.state.lock();
    assert_eq!(st.post_moves.len(), 1);
    assert_eq!(st.post_buttons.len(), 2);
    assert_eq!(st.post_scrolls.len(), 1);
    assert_eq!(st.post_drags.len(), 1);
}

fn spawn_single_click_cdp_server(
    listener: TcpListener,
    port: u16,
) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        {
            let (mut http, _) = listener.accept().unwrap();
            let mut r = BufReader::new(http.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let body = serde_json::to_string(&json!([{
                "id": "tab-1",
                "type": "page",
                "title": "Sample App",
                "url": "http://localhost/",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/tab-1")
            }]))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            http.write_all(resp.as_bytes()).unwrap();
            http.flush().unwrap();
        }
        let (ws, _) = listener.accept().unwrap();
        let mut w = ws.try_clone().unwrap();
        let mut r = BufReader::new(ws);
        let mut key = String::new();
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-key")
            {
                key = v.trim().to_string();
            }
        }
        let accept = websocket_accept(&key);
        let upgrade = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        w.write_all(upgrade.as_bytes()).unwrap();
        w.flush().unwrap();

        let mut methods = Vec::new();
        for _ in 0..3 {
            let mut hdr = [0u8; 2];
            r.read_exact(&mut hdr).unwrap();
            let mut len = usize::from(hdr[1] & 0x7F);
            if len == 126 {
                let mut ext = [0u8; 2];
                r.read_exact(&mut ext).unwrap();
                len = usize::from(u16::from_be_bytes(ext));
            }
            let mut mask = [0u8; 4];
            r.read_exact(&mut mask).unwrap();
            let mut data = vec![0u8; len];
            r.read_exact(&mut data).unwrap();
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
            let msg: Value = serde_json::from_slice(&data).unwrap();
            methods.push(msg["method"].as_str().unwrap().to_string());
            let reply = format!(r#"{{"id":{},"result":{{}}}}"#, msg["id"].as_u64().unwrap());
            let bytes = reply.as_bytes();
            let mut frame = vec![0x81, u8::try_from(bytes.len()).unwrap()];
            frame.extend_from_slice(bytes);
            w.write_all(&frame).unwrap();
            w.flush().unwrap();
        }
        methods
    })
}

#[test]
fn loopback_cdp_tier_routes_click_and_falls_back_safely_on_disconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = spawn_single_click_cdp_server(listener, port);

    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 4, "cdp-s")["displayId"]
        .as_i64()
        .unwrap();
    core.register_cdp_window_port(9001, port).unwrap();

    // First click hits real loopback CDP server!
    let cdp_click = core
        .dispatch(
            4,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 120.0,
                y: 120.0,
                button: "left".into(),
                count: 1,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(cdp_click["route"], "cdp");
    assert!(backend.state.lock().post_clicks.is_empty());

    let methods = server.join().unwrap();
    assert_eq!(methods.len(), 3);

    // Server closed -> unmodified type/key fall back to PostMessage; modified scroll falls
    // back to guarded SendInput (input_pending in Ask mode), never dropping modifiers.
    let fb_type = core
        .dispatch(
            4,
            "type",
            &to_params(&TypeRequest {
                display_id,
                text: "fallback".into(),
                via_input_method: false,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(fb_type["route"], "post_message");

    let fb_key = core
        .dispatch(
            4,
            "key",
            &to_params(&KeyRequest {
                display_id,
                keys: "Return".into(),
                via_input_method: false,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(fb_key["route"], "post_message");

    let fb_mod_scroll = core
        .dispatch(
            4,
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
        .unwrap_err();
    assert_eq!(fb_mod_scroll.code, "input_pending");
    assert!(backend.state.lock().post_scrolls.is_empty());
    assert_eq!(backend.state.lock().post_texts.len(), 1);
    assert_eq!(backend.state.lock().post_keys.len(), 1);
}

#[test]
fn protected_app_blocks_semantic_uia_even_with_real_input_and_rejects_split_send_input_button() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 6, "prot-uia-s")["displayId"]
        .as_i64()
        .unwrap();

    // Populate element table while unprotected, then mark the process as Protected.
    core.dispatch(
        6,
        "windowState",
        &to_params(&WindowStateRequest {
            display_id,
            window_id: 9001,
            root: None,
            max_depth: None,
            image: Some(false),
        }),
    )
    .unwrap();
    backend
        .state
        .lock()
        .process_names
        .insert(4200, r"C:\Program Files\1Password\1Password.exe".into());

    // 1. Semantic UIA `press` with `real_input: true` MUST still be forbidden (no UIA bypass).
    let mut press_real = element_action_req(display_id, 1, "press");
    press_real.real_input = Some(true);
    let err = core
        .dispatch(6, "elementAction", &to_params(&press_real))
        .unwrap_err();
    assert_eq!(err.code, "forbidden");
    assert!(backend.state.lock().uia_actions.is_empty());

    // 2. Pointer `click` with `real_input: true` routes to Input Queue approval (`input_pending`).
    let mut click_real = element_action_req(display_id, 1, "click");
    click_real.real_input = Some(true);
    let pending = core
        .dispatch(6, "elementAction", &to_params(&click_real))
        .unwrap_err();
    assert_eq!(pending.code, "input_pending");

    // 3. Split mouseDown over foreground SendInput is rejected with `invalid`.
    backend
        .state
        .lock()
        .process_names
        .insert(4200, r"C:\Program Files\Sample\sample.exe".into());
    let split_err = core
        .dispatch(
            6,
            "mouseDown",
            &to_params(&MouseButtonRequest {
                display_id,
                modifiers: vec![],
                real_input: true,
                x: Some(120.0),
                y: Some(120.0),
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(split_err.code, "invalid");
}

#[test]
fn cdp_in_flight_failure_does_not_fallback_to_post_message() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        // 1. Serve /json/list with matching target.
        {
            let (mut http, _) = listener.accept().unwrap();
            let mut r = BufReader::new(http.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let body = serde_json::to_string(&json!([{
                "id": "tab-1",
                "type": "page",
                "title": "Sample App",
                "url": "http://localhost/",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/tab-1")
            }]))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            http.write_all(resp.as_bytes()).unwrap();
            http.flush().unwrap();
        }
        // 2. Complete WS handshake, read one command frame, then drop connection mid-flight.
        let (ws, _) = listener.accept().unwrap();
        let mut w = ws.try_clone().unwrap();
        let mut r = BufReader::new(ws);
        let mut key = String::new();
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-key")
            {
                key = v.trim().to_string();
            }
        }
        let accept = websocket_accept(&key);
        let upgrade = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        w.write_all(upgrade.as_bytes()).unwrap();
        w.flush().unwrap();
        let mut hdr = [0u8; 2];
        r.read_exact(&mut hdr).ok();
        // Drop immediately without sending response -> post-dispatch I/O error!
    });

    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 7, "cdp-drop")["displayId"]
        .as_i64()
        .unwrap();
    core.register_cdp_window_port(9001, port).unwrap();

    let err = core
        .dispatch(
            7,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 120.0,
                y: 120.0,
                button: "left".into(),
                count: 1,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "failed");
    assert!(
        backend.state.lock().post_clicks.is_empty(),
        "mid-flight CDP failure must NOT fall back to PostMessage"
    );
    server.join().unwrap();
}

fn stale_reuse(change_title: bool) {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 1, "reuse")["displayId"]
        .as_i64()
        .unwrap();
    let read = || {
        core.dispatch(
            1,
            "windowState",
            &to_params(&WindowStateRequest {
                display_id,
                window_id: 9001,
                root: None,
                max_depth: None,
                image: Some(false),
            }),
        )
        .unwrap()
    };
    read();
    let mut edit = element_action_req(display_id, 3, "insert_text");
    edit.value = Some("draft".into());
    let type_text = || core.dispatch(1, "elementAction", &to_params(&edit));
    type_text().unwrap();
    type_text().unwrap();
    if change_title {
        backend.state.lock().windows[0].title = "Another chat".into();
    } else {
        core.dispatch(
            1,
            "key",
            &to_params(&KeyRequest {
                display_id,
                keys: "Return".into(),
                via_input_method: false,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    }
    let err = type_text().unwrap_err();
    assert_eq!(err.code, "stale_element");
    assert!(!err.message.contains("Notes") && !err.message.contains("Another chat"));
    assert_eq!(backend.state.lock().uia_actions.len(), 2);
    read();
    type_text().unwrap();
    let weak = std::sync::Arc::downgrade(&backend);
    backend.state.lock().uia_find_hook = Some(std::sync::Arc::new(move || {
        weak.upgrade().unwrap().state.lock().windows[0].title = "Changed during lookup".into();
    }));
    assert_eq!(type_text().unwrap_err().code, "stale_element");
    assert_eq!(backend.state.lock().uia_actions.len(), 3);
}

#[test]
fn stale_reuse_after_title_change() {
    stale_reuse(true);
}
#[test]
fn stale_reuse_after_return() {
    stale_reuse(false);
}
