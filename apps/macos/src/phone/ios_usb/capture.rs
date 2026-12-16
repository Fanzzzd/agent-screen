//! Use the same WebDriverAgent route for the first screenshot and its liveness check.
use super::{HTTP_TIMEOUT, ResolvedPort, require_wda_port, scale_for, state, wda_get_for};
use crate::phone::{PhoneShot, frame};
use base64::Engine;
use serde_json::Value;
use std::time::Duration;

pub(super) const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) enum FirstShotError {
    Screenshot(String),
    Unavailable(String),
}

pub(crate) fn capture_for_attach(udid: &str) -> Result<PhoneShot, FirstShotError> {
    let result = require_wda_port(udid)
        .map_err(FirstShotError::Unavailable)
        .and_then(|route| first_shot(udid, route));
    if matches!(result, Err(FirstShotError::Unavailable(_))) {
        // A short-lived discovery tunnel may have cached a positive probe.
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .probes
            .remove(udid);
    }
    result
}

fn first_shot(udid: &str, route: ResolvedPort) -> Result<PhoneShot, FirstShotError> {
    capture_on(udid, route).map_err(|error| {
        // A screenshot error alone (e.g. a malformed PNG) says nothing about input.
        match wda_get_for(udid, route, "/status", STATUS_TIMEOUT) {
            Ok(_) => FirstShotError::Screenshot(error),
            Err(reason) => FirstShotError::Unavailable(format!(
                "WebDriverAgent lost the USB connection during attachment: {reason}"
            )),
        }
    })
}

pub(crate) fn capture(udid: &str) -> Result<PhoneShot, String> {
    capture_on(udid, require_wda_port(udid)?)
}

fn capture_on(udid: &str, route: ResolvedPort) -> Result<PhoneShot, String> {
    let resp = wda_get_for(udid, route, "/screenshot", HTTP_TIMEOUT)?;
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
            let result = first_shot("test-attach", route);
            if connected {
                assert!(matches!(result, Err(FirstShotError::Screenshot(_))));
            } else {
                assert!(matches!(result, Err(FirstShotError::Unavailable(_))));
            }
            server.join().unwrap();
        }
    }
}
