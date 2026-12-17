//! WDA endpoints that act on the phone: screenshots, the element source,
//! W3C touch actions, typing, hardware buttons, and lock/unlock.

use super::PROBE_TIMEOUT;
use super::http::{WdaHttpError, raw_wda_json_pooled, raw_wda_post_pooled};
use super::state::HttpConnSlot;
use base64::Engine as _;
use idevice::provider::IdeviceProvider;
use serde_json::{Value, json};
use std::time::Duration;

/// A W3C viewport coordinate in whole points.
#[expect(
    clippy::cast_possible_truncation,
    reason = "screen points are far inside i64; rounding is the intent"
)]
fn pt(v: f64) -> i64 {
    v.round() as i64
}

pub(super) async fn wda_screenshot(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: Option<&str>,
    timeout: Duration,
) -> Result<Vec<u8>, WdaHttpError> {
    let path = match sid {
        Some(s) => format!("/session/{s}/screenshot"),
        None => "/screenshot".to_string(),
    };
    let val = raw_wda_json_pooled(provider, pool, port, "GET", &path, None, timeout).await?;
    let b64 = val
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| WdaHttpError::other("WDA screenshot returned non-string value"))?;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| WdaHttpError::other(format!("WDA screenshot base64 error: {e}")))
}

pub(super) async fn wda_source(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    timeout: Duration,
) -> Result<String, WdaHttpError> {
    let val = raw_wda_json_pooled(
        provider,
        pool,
        port,
        "GET",
        &format!("/session/{sid}/source"),
        None,
        timeout,
    )
    .await?;
    val.get("value")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| WdaHttpError::other("WDA source returned non-string value"))
}

pub(super) async fn wda_tap(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": pt(x),
                    "y": pt(y),
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

pub(super) async fn wda_double_tap(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": pt(x),
                    "y": pt(y),
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
                { "type": "pause", "duration": 100 },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
pub(super) async fn wda_touch_and_hold(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    duration_ms: u64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": pt(x),
                    "y": pt(y),
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pause", "duration": duration_ms },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

fn wda_swipe_actions_payload(start: (f64, f64), end: (f64, f64), duration_ms: u64) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": pt(start.0),
                    "y": pt(start.1),
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                {
                    "type": "pointerMove",
                    "duration": duration_ms,
                    "x": pt(end.0),
                    "y": pt(end.1),
                    "origin": "viewport",
                },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
pub(super) async fn wda_swipe(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    start: (f64, f64),
    end: (f64, f64),
    duration_ms: u64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let payload = wda_swipe_actions_payload(start, end, duration_ms);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&payload),
        timeout,
    )
    .await
}

pub(super) async fn wda_send_keys(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    text: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let payload = json!({
        "value": text.chars().map(|ch| ch.to_string()).collect::<Vec<_>>(),
        "frequency": 1000,
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/wda/keys"),
        Some(&payload),
        timeout,
    )
    .await
}

pub(super) async fn wda_press_button(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    name: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/wda/pressButton"),
        Some(&json!({ "name": name })),
        timeout,
    )
    .await
}

async fn query_wda_locked(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<bool, String> {
    let val = raw_wda_json_pooled(provider, pool, port, "GET", "/wda/locked", None, timeout)
        .await
        .map_err(|e| e.to_string())?;
    val.get("value")
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("GET /wda/locked returned non-boolean value: {val}"))
}

pub(super) async fn unlock_wda(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    // Session-independent `/wda/unlock` works directly while locked; on HTTP
    // 500 (passcode-locked spinner timeout), return an actionable hint.
    match raw_wda_post_pooled(provider, pool, port, "/wda/unlock", None, timeout).await {
        Ok(()) => Ok(()),
        Err(err) if err.status == Some(500) => Err(WdaHttpError {
            status: Some(500),
            message: format!(
                "iPhone screen woke up, but WDA cannot bypass a passcode lock; unlock the iPhone with Face ID, Touch ID, or passcode ({err})"
            ),
            timed_out: false,
        }),
        Err(err) => Err(err),
    }
}

pub(super) async fn toggle_lock_or_wake(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    match query_wda_locked(provider, pool, port, PROBE_TIMEOUT).await {
        Ok(true) => unlock_wda(provider, pool, port, timeout).await,
        Ok(false) => raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, timeout).await,
        Err(err) => {
            tracing::warn!(
                "ios_usb: GET /wda/locked failed ({err}); defaulting lock toggle to POST /wda/lock"
            );
            raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, timeout).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::runtime::rt;
    use crate::phone::wda::test_support::{read_http_request, tcp_provider, write_json_reply};
    use parking_lot::Mutex;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn power_lock_key_toggles_unlock_when_locked_and_lock_when_unlocked() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // Serve 4 requests: locked? -> true, unlock; then locked? -> false, lock.
            for reply in [
                r#"{"value":true,"sessionId":"s1"}"#,
                r#"{"value":null,"sessionId":"s1"}"#,
                r#"{"value":false,"sessionId":"s1"}"#,
                r#"{"value":null,"sessionId":"s1"}"#,
            ] {
                let (mut conn, _) = listener.accept().unwrap();
                let (first_line, _) = read_http_request(&mut conn);
                seen_srv.lock().push(first_line);
                write_json_reply(&mut conn, "200 OK", reply);
            }
        });

        let provider = tcp_provider("test-toggle");
        rt().block_on(async {
            toggle_lock_or_wake(&provider, None, port, Duration::from_secs(2))
                .await
                .unwrap();
            toggle_lock_or_wake(&provider, None, port, Duration::from_secs(2))
                .await
                .unwrap();
        });
        server.join().unwrap();

        let paths = seen.lock();
        assert_eq!(paths.len(), 4);
        assert!(paths[0].starts_with("GET /wda/locked "), "{paths:?}");
        assert!(paths[1].starts_with("POST /wda/unlock "), "{paths:?}");
        assert!(paths[2].starts_with("GET /wda/locked "), "{paths:?}");
        assert!(paths[3].starts_with("POST /wda/lock "), "{paths:?}");
    }

    #[test]
    fn unlock_wda_stops_after_one_request_on_http_500_passcode_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicU64::new(0));
        let count_srv = Arc::clone(&count);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut conn);
            count_srv.fetch_add(1, Ordering::SeqCst);
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"Device was not unlocked"}}"#,
            );
        });

        let provider = tcp_provider("test-unlock-500");
        let err = rt()
            .block_on(unlock_wda(&provider, None, port, Duration::from_secs(2)))
            .expect_err("HTTP 500 unlock must fail");
        server.join().unwrap();

        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(err.message.contains("passcode"), "{err:?}");
    }
}
