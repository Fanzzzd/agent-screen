use super::*;
use crate::phone::Scroll;
use crate::phone::wda::state::{SnapshotMode, with_state};
use crate::phone::wda::stop_tunnels;
use crate::phone::wda::test_support::{
    read_http_request, remote_test_phone, seed_session, write_json_reply,
};
use agent_screen_model::phone::{PhonePlatform, PhoneRoute, ScrollDirection};
use parking_lot::Mutex;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Instant;

/// Perform `req` through the hub, as an agent's action does.
fn perform(info: &PhoneInfo, req: &PhoneAction) -> Result<ActionOutput, String> {
    crate::phone::hub::perform(info, req, false).map_err(Into::into)
}

fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, String> {
    IosWdaDriver.ui_tree(info).map_err(Into::into)
}

#[test]
fn attachment_requires_the_original_wda_route_after_the_first_frame() {
    use crate::phone::{FirstShotError, capture_for_attach};
    use base64::Engine;

    for still_connected in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (info, route) = remote_test_phone(listener.local_addr().unwrap().port());
        seed_session(&info, route, "first", None);
        let png = frame::solid_test_png(8, 8).unwrap();
        let value = base64::engine::general_purpose::STANDARD.encode(&png);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (line, _) = read_http_request(&mut conn);
            assert!(line.starts_with("GET /session/first/screenshot "), "{line}");
            write_json_reply(&mut conn, "200 OK", &json!({"value": value}).to_string());
            if still_connected {
                let (line, _) = read_http_request(&mut conn);
                assert!(line.starts_with("GET /status "), "{line}");
                write_json_reply(&mut conn, "200 OK", r#"{"value":{"ready":true}}"#);
            }
        });
        let (_, result) = capture_for_attach(&info);
        server.join().unwrap();
        stop_tunnels(&info.serial);
        if still_connected {
            assert!(matches!(result, Ok(shot) if shot.png == png));
        } else {
            assert!(matches!(result, Err(FirstShotError::Unavailable(_))));
        }
    }
}

#[test]
fn wda_target_only_constructs_for_wda_routes() {
    for route in PhoneRoute::ALL {
        let info = PhoneInfo {
            id: "ios-usb:test".into(),
            platform: route.platform().unwrap_or(PhonePlatform::IosUsb),
            route,
            name: "Test".into(),
            serial: "test".into(),
            os_version: Some("iOS 27.2".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let target = WdaTarget::from_info(&info);
        let allowed = matches!(route, PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint);
        assert_eq!(
            target.is_some(),
            allowed,
            "WdaTarget construction mismatch for route={route:?}"
        );
    }
}

#[test]
fn launch_app_posts_wda_apps_launch_and_preserves_session_cache() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let req = read_http_request(&mut conn);
        seen_srv.lock().push(req);
        write_json_reply(
            &mut conn,
            "200 OK",
            r#"{"value":null,"sessionId":"s-launch"}"#,
        );
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-launch", None);

    let req = PhoneAction::LaunchApp("com.apple.Preferences".into());
    let out = perform(&info, &req).expect("launch_app should succeed");
    server.join().unwrap();

    assert_eq!(out.note.as_deref(), Some("launched com.apple.Preferences"));
    let requests = seen.lock();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0]
            .0
            .starts_with("POST /session/s-launch/wda/apps/launch "),
        "{:?}",
        requests[0].0
    );
    let parsed: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(parsed, json!({ "bundleId": "com.apple.Preferences" }));
    assert_eq!(
        with_state(|st| st.session(&info.serial, route)).as_deref(),
        Some("s-launch")
    );
    stop_tunnels(&info.serial);
}

#[test]
fn swipe_and_scroll_use_w3c_actions_with_zero_pre_drag_hold() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut conn, _) = listener.accept().unwrap();
            let req = read_http_request(&mut conn);
            seen_srv.lock().push(req);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":null,"sessionId":"s-swipe"}"#,
            );
        }
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-swipe", Some((393.0, 852.0, 3.0)));

    let swipe_req = PhoneAction::Swipe {
        from: (300.0, 1800.0),
        to: (300.0, 600.0),
        duration_ms: Some(420),
    };
    perform(&info, &swipe_req).expect("swipe should succeed");

    let scroll_req = PhoneAction::Scroll(Scroll {
        at: None,
        direction: ScrollDirection::Down,
        amount: Some(3),
    });
    perform(&info, &scroll_req).expect("scroll should succeed");
    server.join().unwrap();

    let requests = seen.lock();
    assert_eq!(requests.len(), 2);
    for (idx, (line, body)) in requests.iter().enumerate() {
        assert!(
            line.starts_with("POST /session/s-swipe/actions "),
            "req {idx} must hit W3C /actions, got {line}"
        );
        let payload: Value = serde_json::from_slice(body).unwrap();
        let steps = payload["actions"][0]["actions"].as_array().unwrap();
        assert_eq!(steps.len(), 4, "no pre-drag pause allowed: {steps:?}");
        assert_eq!(steps[0]["type"], "pointerMove");
        assert_eq!(steps[0]["duration"], 0);
        assert_eq!(steps[1]["type"], "pointerDown");
        assert_eq!(steps[2]["type"], "pointerMove");
        assert_eq!(steps[3]["type"], "pointerUp");
        if idx == 0 {
            assert_eq!(steps[0]["x"], 100);
            assert_eq!(steps[0]["y"], 600);
            assert_eq!(steps[2]["x"], 100);
            assert_eq!(steps[2]["y"], 200);
            assert_eq!(steps[2]["duration"], 420);
        } else {
            assert!(steps[2]["duration"].as_u64().unwrap_or(0) > 0);
        }
    }
    stop_tunnels(&info.serial);
}

#[test]
fn tap_is_single_shot_and_retries_stale_session_but_not_code_41() {
    // 1) Direct 1-shot tap + 2) stale local.pid.0 retry + 3) Code=41 no retry.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let replies = [
            ("200 OK", r#"{"value":null,"sessionId":"s1"}"#),
            (
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"The application local.pid.0 is not running"}}"#,
            ),
            ("200 OK", r#"{"sessionId":"s2","value":{"sessionId":"s2"}}"#),
            ("200 OK", r#"{"value":{}}"#),
            ("200 OK", r#"{"value":null,"sessionId":"s2"}"#),
            (
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
            ),
        ];
        for (status, body) in replies {
            let (mut conn, _) = listener.accept().unwrap();
            let (line, _) = read_http_request(&mut conn);
            seen_srv.lock().push(line);
            write_json_reply(&mut conn, status, body);
        }
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s1", Some((393.0, 852.0, 3.0)));

    let tap = PhoneAction::Tap((300.0, 600.0));

    // 1-shot tap
    perform(&info, &tap).expect("direct tap should succeed in 1 request");
    // Stale session local.pid.0 -> POST /session -> POST /appium/settings -> retry on s2
    perform(&info, &tap).expect("stale session tap should retry once on fresh session");
    // Code=41 -> fails immediately with locked hint, preserves s2
    let locked_err = perform(&info, &tap).expect_err("Code=41 must fail");
    server.join().unwrap();

    assert!(locked_err.contains("locked"), "{locked_err}");
    let paths = seen.lock();
    assert_eq!(paths.len(), 6, "{paths:?}");
    assert!(paths[0].starts_with("POST /session/s1/actions "));
    assert!(paths[1].starts_with("POST /session/s1/actions "));
    assert!(paths[2].starts_with("POST /session "));
    assert!(paths[3].starts_with("POST /session/s2/appium/settings "));
    assert!(paths[4].starts_with("POST /session/s2/actions "));
    assert!(paths[5].starts_with("POST /session/s2/actions "));
    assert_eq!(
        with_state(|st| st.session(&info.serial, route)).as_deref(),
        Some("s2")
    );
    stop_tunnels(&info.serial);
}

#[test]
fn ui_tree_does_not_reset_session_or_retry_on_code_41() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        // 1) Raise snapshot limits to FullTree before /source.
        let (l1, b1) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l1, serde_json::from_slice(&b1).unwrap_or(Value::Null)));
        write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);

        // 2) GET /source returns Code=41 (locked).
        let (l2, b2) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l2, serde_json::from_slice(&b2).unwrap_or(Value::Null)));
        write_json_reply(
            &mut conn,
            "500 Internal Server Error",
            r#"{"value":{"error":"unknown error","message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
        );

        // 3) Interactive snapshot limits (1/1) MUST still be restored even after /source fails.
        let (l3, b3) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l3, serde_json::from_slice(&b3).unwrap_or(Value::Null)));
        write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-tree", Some((393.0, 852.0, 3.0)));

    let err = ui_tree(&info).expect_err("locked ui_tree must fail");
    server.join().unwrap();
    assert!(err.contains("locked"), "{err}");
    let reqs = seen.lock();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    assert!(
        reqs[0]
            .0
            .starts_with("POST /session/s-tree/appium/settings ")
    );
    assert_eq!(reqs[0].1["settings"]["snapshotMaxDepth"], 50);
    assert_eq!(reqs[0].1["settings"]["snapshotMaxChildren"], i32::MAX);
    assert!(reqs[1].0.starts_with("GET /session/s-tree/source "));
    assert!(
        reqs[2]
            .0
            .starts_with("POST /session/s-tree/appium/settings ")
    );
    assert_eq!(reqs[2].1["settings"]["snapshotMaxDepth"], 1);
    assert_eq!(reqs[2].1["settings"]["snapshotMaxChildren"], 1);
    assert_eq!(
        with_state(|st| st.session(&info.serial, route)).as_deref(),
        Some("s-tree")
    );
    assert_eq!(
        with_state(|st| st.snapshot_mode(&info.serial, route)),
        Some(SnapshotMode::Interactive)
    );
    stop_tunnels(&info.serial);
}

#[test]
fn empty_type_is_noop_without_wda_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let (info, _) = remote_test_phone(port);
    let req = PhoneAction::Type(String::new());
    let out = perform(&info, &req).expect("empty Type must be a no-op");
    assert!(out.note.is_none());
    assert!(
        listener.accept().is_err(),
        "empty Type must not connect to WDA"
    );
}

#[test]
fn perform_succeeds_with_none_shot_when_post_action_screenshot_fails() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let (line1, _) = read_http_request(&mut conn);
        assert!(
            line1.starts_with("POST /session/s-shot/actions "),
            "{line1}"
        );
        write_json_reply(&mut conn, "200 OK", r#"{"value":null}"#);

        let (line2, _) = read_http_request(&mut conn);
        assert!(
            line2.starts_with("GET /session/s-shot/screenshot "),
            "{line2}"
        );
        write_json_reply(
            &mut conn,
            "500 Internal Server Error",
            r#"{"value":{"message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
        );
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-shot", Some((393.0, 852.0, 3.0)));

    let req = PhoneAction::Tap((300.0, 600.0));
    let out = crate::phone::perform(&info, &req, true)
        .expect("tap must succeed even if post-action capture fails");
    server.join().unwrap();
    assert!(out.shot.is_none());
    stop_tunnels(&info.serial);
}

#[test]
fn wda_tap_double_tap_and_long_press_use_w3c_actions_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        for _ in 0..3 {
            let (line, body) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .push((line, serde_json::from_slice(&body).unwrap_or(Value::Null)));
            write_json_reply(&mut conn, "200 OK", r#"{"value":null}"#);
        }
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-act", Some((393.0, 852.0, 3.0)));

    let tap = PhoneAction::Tap((300.0, 600.0));
    perform(&info, &tap).expect("tap via /actions");

    let dbl = PhoneAction::DoubleTap((300.0, 600.0));
    perform(&info, &dbl).expect("double tap via /actions");

    let hold = PhoneAction::LongPress {
        at: (300.0, 600.0),
        duration_ms: Some(450),
    };
    perform(&info, &hold).expect("long press via /actions");
    server.join().unwrap();

    let reqs = seen.lock();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    for (line, _) in reqs.iter() {
        assert!(line.starts_with("POST /session/s-act/actions "), "{line}");
    }
    assert_eq!(
        reqs[0].1["actions"][0]["actions"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        reqs[1].1["actions"][0]["actions"].as_array().unwrap().len(),
        6
    );
    assert_eq!(reqs[2].1["actions"][0]["actions"][2]["duration"], 450);
    stop_tunnels(&info.serial);
}

#[test]
fn ui_tree_raises_snapshot_limits_for_source_and_restores_interactive_limits() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let (l1, b1) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l1, serde_json::from_slice(&b1).unwrap_or(Value::Null)));
        write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);

        let (l2, b2) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l2, serde_json::from_slice(&b2).unwrap_or(Value::Null)));
        write_json_reply(
            &mut conn,
            "200 OK",
            r#"{"value":"<XCUIElementTypeApplication name=\"SpringBoard\" x=\"0\" y=\"0\" width=\"393\" height=\"852\" visible=\"true\" enabled=\"true\"/>"}"#,
        );

        let (l3, b3) = read_http_request(&mut conn);
        seen_srv
            .lock()
            .push((l3, serde_json::from_slice(&b3).unwrap_or(Value::Null)));
        write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
    });

    let (info, route) = remote_test_phone(port);
    seed_session(&info, route, "s-ok", Some((393.0, 852.0, 3.0)));

    let tree = ui_tree(&info).expect("ui_tree should succeed");
    server.join().unwrap();
    assert!(!tree.roots.is_empty());

    let reqs = seen.lock();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    assert!(reqs[0].0.starts_with("POST /session/s-ok/appium/settings "));
    assert_eq!(reqs[0].1["settings"]["snapshotMaxDepth"], 50);
    assert_eq!(reqs[0].1["settings"]["snapshotMaxChildren"], i32::MAX);
    assert!(reqs[1].0.starts_with("GET /session/s-ok/source "));
    assert!(reqs[2].0.starts_with("POST /session/s-ok/appium/settings "));
    assert_eq!(reqs[2].1["settings"]["snapshotMaxDepth"], 1);
    assert_eq!(reqs[2].1["settings"]["snapshotMaxChildren"], 1);
    stop_tunnels(&info.serial);
}

/// Discovers connected USB iPhones over `idevice` and captures a screenshot
/// through WebDriverAgent with zero `libimobiledevice`:
/// `AGENTSCREEN_IOS_USB_UDIDS=00008130-… cargo test -p agent-screen
/// phone::wda::driver::tests::live -- --ignored --nocapture`.
#[test]
#[ignore = "needs a connected iPhone running WebDriverAgent"]
fn live() {
    let Ok(wanted) = std::env::var("AGENTSCREEN_IOS_USB_UDIDS") else {
        tracing::info!("SKIP AGENTSCREEN_IOS_USB_UDIDS is not set");
        return;
    };
    let started = Instant::now();
    let found = crate::phone::ios_usb::discover();
    tracing::info!("discover took {:?}", started.elapsed());
    for udid in wanted.split(',').filter(|s| !s.is_empty()) {
        let phone = found
            .iter()
            .find(|p| p.serial == udid)
            .unwrap_or_else(|| panic!("{udid} is not connected"));
        assert!(
            phone.available,
            "{udid}: discovery says {:?}",
            phone.status_note
        );
        let shot = IosWdaDriver.capture(phone).expect("screenshot");
        assert!(shot.width > 0 && shot.height > 0 && !shot.png.is_empty());
        tracing::info!("ok {udid}: {}x{} screenshot", shot.width, shot.height);
    }
}
