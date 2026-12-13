//! Is WDA answering? Liveness checks for setup and the remote mesh, and the
//! cached discovery probe that reads a phone's pixel size without ever
//! creating a session.

use super::http::raw_wda_json_pooled;
use super::route::{WdaRoute, resolve_provider, resolve_wda_route};
use super::session::{apply_session_settings_if_needed, query_wda_screens};
use super::state::{http_conn_slot, with_state};
use super::{PROBE_TIMEOUT, WdaTarget};
use crate::phone::runtime::rt;
use agent_screen_model::remote_phone::RemoteEndpoint;
use serde_json::Value;
use std::time::Duration;

/// Readiness of a USB iPhone on the `IosWda` route for discovery: whether WDA
/// answers, the note to show when it does not, and its pixel size.
pub(crate) async fn usb_status(udid: &str) -> (bool, Option<String>, (u32, u32)) {
    let target = WdaTarget::usb_wda(udid);
    match probe_for_discovery_detailed_async(&target).await {
        Ok(size) => (true, None, size),
        Err(err) => {
            log::debug!("ios_usb {udid}: WDA discovery probe failed: {err}");
            (
                false,
                Some(
                    "Connected over USB, but WebDriverAgent isn't running on this iPhone. Click Start USB Control in Agent Screen, or open iPhone Mirroring on this Mac."
                        .to_string(),
                ),
                (0, 0),
            )
        }
    }
}

/// Pixel size from WDA's point size and scale.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "WDA screens are positive and a few thousand pixels at most"
)]
fn pixels(pw: f64, ph: f64, scale: f64) -> (u32, u32) {
    ((pw * scale).round() as u32, (ph * scale).round() as u32)
}

/// Fast async liveness check for a WDA-routed target (bypasses discovery probe
/// cache). Safe to `.await` from inside `rt().block_on(...)` (e.g. `share-ios`).
pub(crate) async fn probe_now_async(target: &WdaTarget) -> bool {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    let (provider, ports) = match resolve_provider(serial, route, PROBE_TIMEOUT).await {
        Ok(resolved) => resolved,
        Err(err) => {
            log::debug!("ios_usb {serial}: probe_now resolve_provider failed: {err}");
            return false;
        }
    };
    let pool = http_conn_slot(serial, route, ports.http);
    match raw_wda_json_pooled(
        &*provider,
        pool.as_ref(),
        ports.http,
        "GET",
        "/status",
        None,
        PROBE_TIMEOUT,
    )
    .await
    {
        Ok(_) => true,
        Err(err) => {
            log::debug!("ios_usb {serial}: probe_now GET /status failed: {err}");
            false
        }
    }
}

/// Fast synchronous liveness check for a WDA-routed target (bypasses discovery
/// probe cache).
pub(crate) fn probe_now(target: &WdaTarget) -> bool {
    rt().block_on(probe_now_async(target))
}

/// Probe a remote EraMesh/Tailscale iOS WDA endpoint and return its pixel size
/// when reachable, or a human-actionable failure reason when unreachable.
pub(crate) fn probe_remote_endpoint_detailed(
    endpoint: &RemoteEndpoint,
) -> Result<(u32, u32), String> {
    let target = WdaTarget::from_remote_endpoint(endpoint)
        .ok_or_else(|| "endpoint is not a remote iOS WDA target".to_string())?;
    rt().block_on(probe_for_discovery_detailed_async(&target))
        .map_err(|err| {
            if err.is_empty() {
                format!(
                    "Remote iPhone WDA at {} is unreachable over {}. Verify WebDriverAgent (or `AgentScreen share-ios`) is running and reachable over the mesh.",
                    endpoint.addr_string(),
                    endpoint.network.label(),
                )
            } else {
                err
            }
        })
}

async fn probe_for_discovery_detailed_async(target: &WdaTarget) -> Result<(u32, u32), String> {
    let serial = target.serial();
    let epoch = match with_state(|st| st.fresh_probe(serial).ok_or(st.epoch())) {
        Ok(cached) => return cached,
        Err(epoch) => epoch,
    };
    let route = resolve_wda_route(target);
    let result = probe_wda_dimensions_detailed(serial, route, PROBE_TIMEOUT).await;
    with_state(|st| st.record_probe(serial, epoch, &result));
    result
}

async fn probe_wda_dimensions_detailed(
    serial: &str,
    route: WdaRoute,
    timeout: Duration,
) -> Result<(u32, u32), String> {
    let (provider, ports) = resolve_provider(serial, route, timeout).await?;
    let pool = http_conn_slot(serial, route, ports.http);
    let status = raw_wda_json_pooled(
        &*provider,
        pool.as_ref(),
        ports.http,
        "GET",
        "/status",
        None,
        timeout,
    )
    .await
    .map_err(|e| e.message)?;
    // Cache and tune existing sessionId if WDA already has one, but NEVER mutate
    // WDA with `POST /session` during passive discovery.
    if let Some(sid) = status
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        match apply_session_settings_if_needed(
            serial,
            route,
            &*provider,
            pool.as_ref(),
            ports.http,
            sid,
            timeout,
        )
        .await
        {
            Ok(()) => {
                with_state(|st| st.record_session(serial, route, sid.to_string()));
            }
            Err(err) => {
                log::warn!(
                    "ios_usb {serial}: failed to apply WDA session settings during discovery probe for {sid}: {err}"
                );
            }
        }
    }
    // Once standalone `GET /status` succeeded, reuse cached display metrics so
    // steady-state discovery polls make zero main-thread WDA calls.
    if let Some((pw, ph, scale)) = with_state(|st| st.metric(serial, route))
        && pw > 0.0
        && ph > 0.0
    {
        return Ok(pixels(pw, ph, scale));
    }
    // Single canonical metrics path: `.withoutSession.standalone` `GET /wda/screens`
    // (off WDA main thread, 0 AX snapshots, ~2-5 ms).
    match query_wda_screens(&*provider, pool.as_ref(), ports.http, timeout).await {
        Ok((pw, ph, scale)) => {
            with_state(|st| st.record_metric(serial, route, (pw, ph, scale)));
            Ok(pixels(pw, ph, scale))
        }
        Err(err) => {
            log::warn!("ios_usb {serial}: GET /wda/screens failed during discovery: {err}");
            Err(format!("WDA /wda/screens failed: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::wda::test_support::{read_http_request, write_json_reply};
    use crate::phone::wda::{invalidate_probe, stop_tunnels};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn probe_remote(serial: &str) -> Option<(u32, u32)> {
        rt().block_on(probe_for_discovery_detailed_async(&WdaTarget::remote_wda(
            serial,
        )))
        .ok()
    }

    #[test]
    fn probe_now_async_works_inside_rt_block_on_without_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut conn);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":"s-probe"}"#,
            );
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let target = WdaTarget::remote_wda(serial.clone());
        let ok = rt().block_on(async { probe_now_async(&target).await });
        server.join().unwrap();
        assert!(ok);
        stop_tunnels(&serial);
    }

    #[test]
    fn probe_for_discovery_uses_standalone_screens_and_caches_steady_state_polls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // Keep-alive socket handles:
            // 1st probe: GET /status + GET /wda/screens
            // 2nd probe (after invalidate_probe): GET /status ONLY (metrics cached!)
            let (mut conn, _) = listener.accept().unwrap();
            for _ in 0..3 {
                let (line, _) = read_http_request(&mut conn);
                seen_srv.lock().unwrap().push(line.clone());
                if line.starts_with("GET /status ") {
                    write_json_reply(
                        &mut conn,
                        "200 OK",
                        r#"{"value":{"ready":true},"sessionId":null}"#,
                    );
                } else if line.starts_with("GET /wda/screens ") {
                    write_json_reply(
                        &mut conn,
                        "200 OK",
                        r#"{"value":[
                            {"displayId":2,"isMain":false,"scale":2,"bounds":{"x":0,"y":0,"width":1920,"height":1080}},
                            {"displayId":1,"isMain":true,"scale":3,"bounds":{"x":0,"y":0,"width":1179,"height":2556}}
                        ]}"#,
                    );
                } else {
                    write_json_reply(
                        &mut conn,
                        "500 Internal Server Error",
                        r#"{"value":{"message":"unexpected main-thread WDA call"}}"#,
                    );
                }
            }
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let dims1 = probe_remote(&serial);
        invalidate_probe(&serial);
        let dims2 = probe_remote(&serial);
        server.join().unwrap();

        assert_eq!(dims1, Some((1179, 2556)));
        assert_eq!(dims2, Some((1179, 2556)));
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths[0].starts_with("GET /status "));
        assert!(paths[1].starts_with("GET /wda/screens "));
        assert!(paths[2].starts_with("GET /status "));
        assert!(!paths.iter().any(|p| p.starts_with("POST /session")));
        assert!(!paths.iter().any(|p| p.starts_with("GET /wda/screen ")));
        stop_tunnels(&serial);
    }

    #[test]
    fn probe_wda_dimensions_propagates_error_when_wda_screens_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (l1, _) = read_http_request(&mut conn);
            seen_srv.lock().unwrap().push(l1);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":null}"#,
            );

            let (l2, _) = read_http_request(&mut conn);
            seen_srv.lock().unwrap().push(l2);
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"message":"screens unavailable"}}"#,
            );
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let target = WdaTarget::remote_wda(serial.clone());
        let err = rt()
            .block_on(probe_for_discovery_detailed_async(&target))
            .expect_err("failed /wda/screens must propagate error without hardcoded (1179, 2556)");
        server.join().unwrap();
        assert!(err.contains("screens unavailable"), "{err}");
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths[0].starts_with("GET /status "));
        assert!(paths[1].starts_with("GET /wda/screens "));
        stop_tunnels(&serial);
    }
}
