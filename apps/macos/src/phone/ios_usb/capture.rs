//! Use the same WebDriverAgent route for the first screenshot and its liveness check.
use super::{HTTP_TIMEOUT, ResolvedPort, require_wda_port, scale_for, state, wda_get_for};
use crate::phone::{PhoneShot, frame};
use base64::Engine;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(super) const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) enum FirstShotError {
    Screenshot(String),
    Unavailable(String),
}

/// Keep the route with the response so a recheck cannot switch tunnels.
#[derive(Clone, Copy)]
pub(crate) struct RouteCheck {
    pub(crate) order: u64,
    route: Option<ResolvedPort>,
}

impl RouteCheck {
    pub(crate) fn unrouted() -> Self {
        Self::record(None)
    }

    fn record(route: Option<ResolvedPort>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            order: NEXT.fetch_add(1, Ordering::Relaxed),
            route,
        }
    }

    pub(crate) fn recheck(self, udid: &str) -> (Self, Result<(), FirstShotError>) {
        let result = self
            .route
            .ok_or_else(|| "no USB route".to_string())
            .and_then(|route| wda_get_for(udid, route, "/status", STATUS_TIMEOUT).map(|_| ()));
        let check = Self::record(self.route);
        (
            check,
            result.map_err(|reason| {
                unavailable(
                    udid,
                    format!("WebDriverAgent lost the USB connection during attachment: {reason}"),
                )
            }),
        )
    }
}

fn unavailable(udid: &str, reason: String) -> FirstShotError {
    // A short-lived discovery tunnel may have cached a positive probe.
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .probes
        .remove(udid);
    FirstShotError::Unavailable(reason)
}

pub(crate) fn capture_for_attach(udid: &str) -> (RouteCheck, Result<PhoneShot, FirstShotError>) {
    match require_wda_port(udid) {
        Ok(route) => first_shot(udid, route),
        Err(reason) => (RouteCheck::unrouted(), Err(unavailable(udid, reason))),
    }
}

fn first_shot(udid: &str, route: ResolvedPort) -> (RouteCheck, Result<PhoneShot, FirstShotError>) {
    let response = wda_get_for(udid, route, "/screenshot", HTTP_TIMEOUT);
    // Record the response before base64 decoding, scale queries and UI decoding.
    let check = RouteCheck::record(Some(route));
    match response.and_then(|resp| decode_shot(udid, route, &resp)) {
        Ok(shot) => (check, Ok(shot)),
        Err(error) => {
            let (check, status) = check.recheck(udid);
            (check, status.and(Err(FirstShotError::Screenshot(error))))
        }
    }
}

pub(crate) fn capture(udid: &str) -> Result<PhoneShot, String> {
    let route = require_wda_port(udid)?;
    let resp = wda_get_for(udid, route, "/screenshot", HTTP_TIMEOUT)?;
    decode_shot(udid, route, &resp)
}

fn decode_shot(udid: &str, route: ResolvedPort, resp: &Value) -> Result<PhoneShot, String> {
    let b64 = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /screenshot returned no image value".to_string())?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid WDA screenshot base64: {e}"))?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "WDA screenshot was not a valid PNG".to_string())?;
    let _ = scale_for(route, udid, Some((width, height)));
    Ok(PhoneShot { png, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn usb_attach_orders_the_shot_before_scale_lookup_and_rechecks_the_original_route() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let route = ResolvedPort {
            port: listener.local_addr().unwrap().port(),
            epoch: u64::MAX, // Keep this test's session and metrics out of the cache.
            shared: false,
        };
        let server = std::thread::spawn(move || {
            let receive = |path: &str| {
                let (stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&stream).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("GET {path} HTTP/1.1")
                );
                while !lines.next().unwrap().unwrap().is_empty() {}
                stream
            };
            let reply = |mut stream: std::net::TcpStream, body: &str| {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            };
            let png = frame::solid_test_png(4, 4).unwrap();
            let image = base64::engine::general_purpose::STANDARD.encode(png);
            reply(receive("/screenshot"), &format!(r#"{{"value":"{image}"}}"#));

            // Another attempt observes loss after the shot, during the size lookup.
            let status = receive("/status");
            let loss = RouteCheck::unrouted();
            reply(status, r#"{"sessionId":"test"}"#);
            reply(
                receive("/session/test/wda/screen"),
                r#"{"value":{"scale":1,"screenSize":{"width":4,"height":4}}}"#,
            );
            drop(receive("/status"));
            loss
        });
        let (shot, result) = first_shot("test-order", route);
        assert!(result.is_ok());
        let (retry, status) = shot.recheck("test-order");
        assert!(matches!(status, Err(FirstShotError::Unavailable(_))));
        let loss = server.join().unwrap();
        assert!(shot.order < loss.order && loss.order < retry.order);
    }

    #[test]
    fn usb_attach_distinguishes_a_lost_route_from_a_slow_status_after_a_bad_screenshot() {
        for connected in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let route = ResolvedPort {
                port: listener.local_addr().unwrap().port(),
                epoch: 0,
                shared: false,
            };
            let server = std::thread::spawn(move || {
                for path in ["/screenshot", "/status"] {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut lines = BufReader::new(&stream).lines();
                    assert_eq!(
                        lines.next().unwrap().unwrap(),
                        format!("GET {path} HTTP/1.1")
                    );
                    while !lines.next().unwrap().unwrap().is_empty() {}
                    if !connected {
                        break;
                    }
                    if path == "/status" {
                        std::thread::sleep(Duration::from_millis(800));
                    }
                    // Valid status response, but no screenshot image.
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                        .unwrap();
                }
            });
            let (_, result) = first_shot("test-attach", route);
            if connected {
                assert!(matches!(result, Err(FirstShotError::Screenshot(_))));
            } else {
                assert!(matches!(result, Err(FirstShotError::Unavailable(_))));
            }
            server.join().unwrap();
        }
    }
}
