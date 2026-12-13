use super::*;
use crate::phone::runtime::rt;
use crate::phone::wda::state::{http_conn_slot, with_state};
use crate::phone::wda::stop_tunnels;
use crate::phone::wda::test_support::{
    read_http_request, remote_test_phone, tcp_provider, write_json_reply,
};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[test]
fn wda_scale_uses_standalone_screens_and_propagates_errors_without_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_srv = Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        // 1) Error on /wda/screens -> propagated immediately, zero /wda/screen fallback.
        let (mut c1, _) = listener.accept().unwrap();
        let (line1, _) = read_http_request(&mut c1);
        seen_srv.lock().unwrap().push(line1);
        write_json_reply(
            &mut c1,
            "500 Internal Server Error",
            r#"{"value":{"message":"screens unavailable"}}"#,
        );

        // 2) Success on /wda/screens -> cached in the phone's WdaConn.
        let (mut c2, _) = listener.accept().unwrap();
        let (line2, _) = read_http_request(&mut c2);
        seen_srv.lock().unwrap().push(line2);
        write_json_reply(
            &mut c2,
            "200 OK",
            r#"{"value":[{"displayId":1,"isMain":true,"scale":2,"bounds":{"x":0,"y":0,"width":750,"height":1334}}]}"#,
        );
    });

    let (info, route) = remote_test_phone(port);
    let provider = tcp_provider("test-scale");
    let err = rt()
        .block_on(wda_scale(&info.serial, route, &provider, None, port))
        .expect_err("wda_scale must propagate /wda/screens errors without silent (3.0, 3.0)");
    assert!(err.message.contains("screens unavailable"), "{err:?}");
    assert!(
        with_state(|st| st.metric(&info.serial, route)).is_none(),
        "failed scale must never be cached"
    );

    let scale = rt()
        .block_on(wda_scale(&info.serial, route, &provider, None, port))
        .expect("wda_scale should succeed once /wda/screens answers");
    let cached = rt()
        .block_on(wda_scale(&info.serial, route, &provider, None, port))
        .expect("cached wda_scale must not hit WDA again");
    server.join().unwrap();

    assert_eq!(scale, (2.0, 2.0));
    assert_eq!(cached, (2.0, 2.0));
    let paths = seen.lock().unwrap();
    assert_eq!(paths.len(), 2, "{paths:?}");
    assert!(paths[0].starts_with("GET /wda/screens "));
    assert!(paths[1].starts_with("GET /wda/screens "));
    stop_tunnels(&info.serial);
}

#[test]
fn parse_wda_screens_value_selects_main_screen_and_rejects_invalid_payloads() {
    let payload = json!({
        "value": [
            {
                "displayId": 2,
                "isMain": false,
                "scale": 2,
                "bounds": { "x": 0, "y": 0, "width": 1920, "height": 1080 }
            },
            {
                "displayId": 1,
                "isMain": true,
                "scale": 3,
                "bounds": { "x": 0, "y": 0, "width": 1179, "height": 2556 }
            }
        ]
    });
    assert_eq!(parse_wda_screens_value(&payload), Ok((393.0, 852.0, 3.0)));
    assert!(parse_wda_screens_value(&json!({"value": []})).is_err());
    assert!(
        parse_wda_screens_value(&json!({
            "value": [{"isMain": true, "scale": 0, "bounds": {"width": 1179, "height": 2556}}]
        }))
        .is_err()
    );
}

#[test]
fn wda_session_settings_applied_once_per_sid_and_reapplied_on_sid_change() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let settings_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = settings_hits.clone();

    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        for expected_path in [
            "/session/sid-a/appium/settings",
            "/session/sid-b/appium/settings",
        ] {
            let (head, body) = read_http_request(&mut conn);
            assert!(head.contains(&format!("POST {expected_path} HTTP/1.1")));
            let json: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["settings"]["waitForIdleTimeout"], 0);
            assert_eq!(json["settings"]["animationCoolOffTimeout"], 0);
            assert_eq!(json["settings"]["maxTypingFrequency"], 1000);
            assert_eq!(json["settings"]["snapshotMaxDepth"], 1);
            assert_eq!(json["settings"]["snapshotMaxChildren"], 1);
            assert_eq!(json["settings"]["mjpegServerFramerate"], 60);
            assert_eq!(json["settings"]["mjpegScalingFactor"], 100);
            assert_eq!(json["settings"]["mjpegFixOrientation"], false);
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
        }
    });

    let (info, route) = remote_test_phone(port);
    let provider = tcp_provider("test-settings");
    let pool = http_conn_slot(&info.serial, route, port);

    rt().block_on(async {
        apply_session_settings_if_needed(
            &info.serial,
            route,
            &provider,
            pool.as_ref(),
            port,
            "sid-a",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        // Second call for the same sid must be a cached no-op.
        apply_session_settings_if_needed(
            &info.serial,
            route,
            &provider,
            pool.as_ref(),
            port,
            "sid-a",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(settings_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // New sessionId re-applies settings once.
        apply_session_settings_if_needed(
            &info.serial,
            route,
            &provider,
            pool.as_ref(),
            port,
            "sid-b",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(settings_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    });

    server.join().unwrap();
    stop_tunnels(&info.serial);
}
