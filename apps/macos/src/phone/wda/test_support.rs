//! Fake WDA server helpers shared by the WDA adapter's tests.

use super::route::{TcpWdaProvider, WdaRoute};
use super::state::with_state;
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, PhoneRoute, ios_usb_id};
use agent_screen_model::remote_phone::DEFAULT_MJPEG_PORT;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub(super) fn tcp_provider(label: &str) -> TcpWdaProvider {
    TcpWdaProvider::new("127.0.0.1", Duration::from_secs(2), label.to_string())
}

/// A remote WDA phone served by a fake server on localhost `port`.
pub(super) fn remote_test_phone(port: u16) -> (PhoneInfo, WdaRoute) {
    let serial = format!("remote://127.0.0.1:{port}");
    let route = WdaRoute::RemoteTcp {
        http_port: port,
        mjpeg_port: DEFAULT_MJPEG_PORT,
    };
    let info = PhoneInfo {
        id: ios_usb_id(&serial),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosWdaEndpoint,
        name: "Test iPhone".into(),
        serial,
        os_version: Some("iOS 18.4".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    (info, route)
}

/// Seed `info`'s cached session `sid` (settings already applied) and, when
/// given, its screen metrics, so a test starts with no setup requests.
pub(super) fn seed_session(
    info: &PhoneInfo,
    route: WdaRoute,
    sid: &str,
    metric: Option<(f64, f64, f64)>,
) {
    with_state(|st| {
        st.record_session(&info.serial, route, sid.into());
        st.mark_session_configured(&info.serial, route, sid);
        if let Some(metric) = metric {
            st.record_metric(&info.serial, route, metric);
        }
    });
}

pub(super) fn read_http_request_with_headers(conn: &mut TcpStream) -> (String, String, Vec<u8>) {
    conn.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let mut raw = Vec::new();
    let mut chunk = [0u8; 2048];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if header_end.is_none()
            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let head = String::from_utf8_lossy(&raw[..pos]);
            content_len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
        }
        if let Some(he) = header_end
            && raw.len() >= he + content_len
        {
            break;
        }
    }
    let he = header_end.unwrap_or(raw.len());
    let headers = String::from_utf8_lossy(&raw[..he]).to_string();
    let first_line = headers.lines().next().unwrap_or("").to_string();
    let body = if he + content_len <= raw.len() {
        raw[he..he + content_len].to_vec()
    } else {
        raw[he..].to_vec()
    };
    (first_line, headers, body)
}

pub(super) fn read_http_request(conn: &mut TcpStream) -> (String, Vec<u8>) {
    let (first_line, _, body) = read_http_request_with_headers(conn);
    (first_line, body)
}

pub(super) fn write_json_reply(conn: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    conn.write_all(resp.as_bytes()).ok();
    conn.flush().ok();
}
