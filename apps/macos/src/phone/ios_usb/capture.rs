//! Use the same WebDriverAgent route for the first screenshot and its liveness check.
use super::{
    HTTP_TIMEOUT, ResolvedPort, query_wda_screen, query_wda_window_size, require_wda_port, state,
    wda_get_for, wda_point_scale,
};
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
    let shot = response
        .and_then(|resp| decode_shot(&resp))
        .map_err(FirstShotError::Screenshot);
    if let Ok(image) = &shot
        && measure_scale(route, udid, (image.width, image.height)).is_some_and(|m| m.has_size)
    {
        return (check, shot);
    }
    // A missing size can mean either unsupported metrics or a dropped route.
    // Only a live status response lets us keep the shot or its capture error.
    let (check, status) = check.recheck(udid);
    (check, status.and(shot))
}

pub(crate) fn capture(udid: &str) -> Result<PhoneShot, String> {
    let route = require_wda_port(udid)?;
    let resp = wda_get_for(udid, route, "/screenshot", HTTP_TIMEOUT)?;
    let shot = decode_shot(&resp)?;
    let _ = measure_scale(route, udid, (shot.width, shot.height));
    Ok(shot)
}

pub(super) struct Measurement {
    pub(super) scale: f64,
    has_size: bool,
}

pub(super) fn measure_scale(
    route: ResolvedPort,
    udid: &str,
    (pw, ph): (u32, u32),
) -> Option<Measurement> {
    if pw == 0 || ph == 0 {
        return None;
    }
    let (reported_scale, screen_pt) = query_wda_screen(route, udid, HTTP_TIMEOUT);
    let logical = screen_pt.or_else(|| query_wda_window_size(route, udid, HTTP_TIMEOUT));
    if reported_scale.is_none() && logical.is_none() {
        return None;
    }
    let scale = wda_point_scale((pw, ph), logical, reported_scale);
    let (lw, lh) = logical.unwrap_or((f64::from(pw) / scale, f64::from(ph) / scale));
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_metric(udid, route, (lw, lh, scale));
    Some(Measurement {
        scale,
        has_size: logical.is_some(),
    })
}

fn decode_shot(resp: &Value) -> Result<PhoneShot, String> {
    let b64 = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /screenshot returned no image value".to_string())?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid WDA screenshot base64: {e}"))?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "WDA screenshot was not a valid PNG".to_string())?;
    Ok(PhoneShot { png, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    fn receive(listener: &TcpListener, path: &str) -> TcpStream {
        let (stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(&stream).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            format!("GET {path} HTTP/1.1")
        );
        while !lines.next().unwrap().unwrap().is_empty() {}
        stream
    }

    fn reply(mut stream: TcpStream, body: &str) {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    fn send_screenshot(stream: TcpStream) {
        let png = frame::solid_test_png(4, 4).unwrap();
        let image = base64::engine::general_purpose::STANDARD.encode(png);
        reply(stream, &format!(r#"{{"value":"{image}"}}"#));
    }

    #[test]
    fn usb_attach_rejects_wda_exiting_after_a_valid_screenshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let route = ResolvedPort {
            port: listener.local_addr().unwrap().port(),
            epoch: u64::MAX,
            shared: false,
        };
        let server = std::thread::spawn(move || {
            let stream = receive(&listener, "/screenshot");
            drop(listener);
            send_screenshot(stream);
        });
        let (_, result) = first_shot("test-exit", route);
        server.join().unwrap();
        assert!(matches!(result, Err(FirstShotError::Unavailable(_))));
    }

    #[test]
    fn usb_attach_keeps_the_shot_when_size_is_missing_but_status_answers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let route = ResolvedPort {
            port: listener.local_addr().unwrap().port(),
            epoch: u64::MAX,
            shared: false,
        };
        let server = std::thread::spawn(move || {
            send_screenshot(receive(&listener, "/screenshot"));
            for path in ["/session/test/wda/screen", "/session/test/window/size"] {
                reply(receive(&listener, "/status"), r#"{"sessionId":"test"}"#);
                reply(receive(&listener, path), r#"{"value":{"scale":2}}"#);
            }
            reply(receive(&listener, "/status"), r#"{"value":{}}"#);
        });
        let (_, result) = first_shot("test-missing-size", route);
        assert!(matches!(
            result,
            Ok(PhoneShot {
                width: 4,
                height: 4,
                ..
            })
        ));
        server.join().unwrap();
    }

    #[test]
    fn usb_attach_orders_the_shot_before_scale_lookup_and_rechecks_the_original_route() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let route = ResolvedPort {
            port: listener.local_addr().unwrap().port(),
            epoch: u64::MAX, // Keep this test's session and metrics out of the cache.
            shared: false,
        };
        let server = std::thread::spawn(move || {
            send_screenshot(receive(&listener, "/screenshot"));

            // Another attempt observes loss after the shot, during the size lookup.
            let status = receive(&listener, "/status");
            let loss = RouteCheck::unrouted();
            reply(status, r#"{"sessionId":"test"}"#);
            reply(
                receive(&listener, "/session/test/wda/screen"),
                r#"{"value":{"scale":1,"screenSize":{"width":4,"height":4}}}"#,
            );
            drop(receive(&listener, "/status"));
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
