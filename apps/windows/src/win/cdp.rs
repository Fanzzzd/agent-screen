//! Loopback-only Chrome DevTools Protocol (CDP) client for Chromium, Edge, and
//! Electron windows on Windows.
//!
//! Dispatches background `isTrusted` mouse, wheel, text, and keyboard events via
//! `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, and `Input.insertText`
//! without moving the user's cursor or stealing foreground focus.
//!
//! Implemented directly over `std::net::TcpStream` + RFC 6455 WebSocket so
//! `apps/windows` requires no external HTTP or WebSocket crates.

#[path = "cdp_proto.rs"]
mod proto;

pub use self::proto::websocket_accept;
use self::proto::{
    cdp_button_mask, cdp_button_name, cdp_key_names, read_bounded_line, remaining_until,
};
use crate::win::input::{drag_waypoints, parse_modifier_vk};
use crate::win::windows::{KeyChord, MouseButton};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use thiserror::Error;
use uuid::Uuid;

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HTTP_BYTES: usize = 2 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_UPGRADE_HEADER_BYTES: usize = 16 * 1024;
const MAX_WS_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum CdpError {
    #[error("CDP endpoint must be loopback-only: {0}")]
    NonLoopback(String),
    #[error("invalid CDP URL: {0}")]
    InvalidUrl(String),
    #[error("CDP pre-dispatch failure: {0}")]
    PreDispatch(String),
    #[error("no matching CDP page target found on port {0}")]
    NoTarget(u16),
    #[error("multiple ambiguous CDP page targets matched on port {0}")]
    AmbiguousTarget(u16),
    #[error("CDP I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("CDP protocol error: {0}")]
    Protocol(String),
    #[error("CDP command failed: {0}")]
    Command(String),
    #[error("CDP operation timed out")]
    Timeout,
}

impl CdpError {
    /// True only when the failure happened strictly before any CDP input command
    /// frame was transmitted, making fallback to another input tier safe.
    pub fn is_pre_dispatch(&self) -> bool {
        matches!(
            self,
            Self::NonLoopback(_)
                | Self::InvalidUrl(_)
                | Self::PreDispatch(_)
                | Self::NoTarget(_)
                | Self::AmbiguousTarget(_)
        )
    }
}

/// One debuggable target returned by `GET http://127.0.0.1:<port>/json/list`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpTarget {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub web_socket_debugger_url: Option<String>,
}

/// Parsed loopback WebSocket endpoint (`ws://127.0.0.1:<port><path>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopbackWsUrl {
    pub addr: SocketAddr,
    pub host_header: String,
    pub path: String,
}

/// Validate and parse a `ws://` URL, rejecting non-loopback hosts and HTTP control characters.
pub fn parse_loopback_ws_url(url: &str) -> Result<LoopbackWsUrl, CdpError> {
    if url.bytes().any(|b| !(0x21..=0x7E).contains(&b)) {
        return Err(CdpError::InvalidUrl(
            "CDP URL contains whitespace or control characters".into(),
        ));
    }
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| CdpError::InvalidUrl(format!("expected ws:// scheme in {url}")))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') || path.contains('#') {
        return Err(CdpError::InvalidUrl(url.to_string()));
    }
    let (host, port_str) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (ipv6, tail) = after_bracket
            .split_once(']')
            .ok_or_else(|| CdpError::InvalidUrl(url.to_string()))?;
        let port = tail
            .strip_prefix(':')
            .ok_or_else(|| CdpError::InvalidUrl(url.to_string()))?;
        (ipv6, port)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| CdpError::InvalidUrl(url.to_string()))?
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| CdpError::InvalidUrl(format!("invalid port in {url}")))?;
    if port == 0 {
        return Err(CdpError::InvalidUrl(format!("port 0 in {url}")));
    }
    let ip = match host.to_ascii_lowercase().as_str() {
        "localhost" | "127.0.0.1" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        "::1" => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => return Err(CdpError::NonLoopback(other.to_string())),
    };
    Ok(LoopbackWsUrl {
        addr: SocketAddr::new(ip, port),
        host_header: authority.to_string(),
        path: path.to_string(),
    })
}

/// Query `GET http://127.0.0.1:<port>/json/list` to discover debuggable CDP targets.
pub fn discover_targets(port: u16) -> Result<Vec<CdpTarget>, CdpError> {
    if port == 0 {
        return Err(CdpError::InvalidUrl("CDP port must be non-zero".into()));
    }
    let deadline = Instant::now() + IO_TIMEOUT;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
        .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
    stream
        .set_write_timeout(Some(
            remaining_until(deadline).map_err(|e| CdpError::PreDispatch(e.to_string()))?,
        ))
        .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
    let request =
        format!("GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| CdpError::PreDispatch(e.to_string()))?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let rem = remaining_until(deadline).map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        stream
            .set_read_timeout(Some(rem))
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        let n = stream
            .read(&mut chunk)
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > MAX_HTTP_BYTES {
            return Err(CdpError::PreDispatch(
                "HTTP /json/list response too large".into(),
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| CdpError::PreDispatch("malformed HTTP response".into()))?;
    let header_text = std::str::from_utf8(&raw[..split])
        .map_err(|_| CdpError::PreDispatch("non-UTF-8 HTTP headers".into()))?;
    let status_line = header_text.lines().next().unwrap_or_default();
    if !status_line.contains(" 200 ") {
        return Err(CdpError::PreDispatch(format!(
            "unexpected HTTP status: {status_line}"
        )));
    }
    let chunked = header_text.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let body_slice = &raw[split + 4..];
    let body = if chunked {
        decode_chunked_body(body_slice).map_err(|e| CdpError::PreDispatch(e.to_string()))?
    } else {
        body_slice.to_vec()
    };
    serde_json::from_slice(&body)
        .map_err(|err| CdpError::PreDispatch(format!("invalid /json/list JSON: {err}")))
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, CdpError> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err(CdpError::Protocol("truncated chunked HTTP body".into()));
        };
        let size_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| CdpError::Protocol("invalid chunk size".into()))?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| CdpError::Protocol("bad hex chunk size".into()))?;
        data = &data[crlf + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 || out.len().saturating_add(size) > MAX_HTTP_BYTES {
            return Err(CdpError::Protocol("chunked body out of bounds".into()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// Select an unambiguous `page` target from `targets` matching `title_hint`.
///
/// Never falls back to an unrelated page when `title_hint` does not match, and
/// rejects ambiguous multi-page matches so input never lands in the wrong tab.
pub fn select_page_target<'a>(
    targets: &'a [CdpTarget],
    title_hint: Option<&str>,
    port: u16,
) -> Result<&'a CdpTarget, CdpError> {
    let pages: Vec<&CdpTarget> = targets
        .iter()
        .filter(|t| t.kind == "page" && t.web_socket_debugger_url.is_some())
        .collect();
    if let Some(hint) = title_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = hint.to_ascii_lowercase();
        let exact: Vec<&CdpTarget> = pages
            .iter()
            .copied()
            .filter(|t| t.title.trim().eq_ignore_ascii_case(hint))
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0]);
        }
        if exact.len() > 1 {
            return Err(CdpError::AmbiguousTarget(port));
        }
        let partial: Vec<&CdpTarget> = pages
            .iter()
            .copied()
            .filter(|t| {
                let t_title = t.title.trim().to_ascii_lowercase();
                !t_title.is_empty() && (lower.contains(&t_title) || t_title.contains(&lower))
            })
            .collect();
        return match partial.len() {
            1 => Ok(partial[0]),
            0 => Err(CdpError::NoTarget(port)),
            _ => Err(CdpError::AmbiguousTarget(port)),
        };
    }
    match pages.len() {
        1 => Ok(pages[0]),
        0 => Err(CdpError::NoTarget(port)),
        _ => Err(CdpError::AmbiguousTarget(port)),
    }
}

/// Map modifier names (`alt`, `ctrl`, `meta`/`win`, `shift`) into CDP's bitmask:
/// `Alt = 1, Ctrl = 2, Meta = 4, Shift = 8`.
pub fn cdp_modifiers_mask(modifiers: &[String]) -> u8 {
    let mut mask = 0u8;
    for name in modifiers {
        match parse_modifier_vk(name) {
            Some(0x12) => mask |= 1,
            Some(0x11) => mask |= 2,
            Some(0x5B) => mask |= 4,
            Some(0x10) => mask |= 8,
            _ => {}
        }
    }
    mask
}

/// Map Win32 virtual-key modifier codes into CDP's bitmask.
pub fn cdp_modifiers_from_vks(vks: &[u16]) -> u8 {
    let mut mask = 0u8;
    for &vk in vks {
        match vk {
            0x12 => mask |= 1,
            0x11 => mask |= 2,
            0x5B | 0x5C => mask |= 4,
            0x10 => mask |= 8,
            _ => {}
        }
    }
    mask
}

/// Live RFC 6455 loopback CDP session.
pub struct CdpSession {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
}

impl CdpSession {
    /// Discover the target page on `127.0.0.1:<port>` and open a WebSocket CDP session.
    pub fn connect_port(port: u16, title_hint: Option<&str>) -> Result<Self, CdpError> {
        let targets = discover_targets(port)?;
        let target = select_page_target(&targets, title_hint, port)?;
        let ws_url = target
            .web_socket_debugger_url
            .as_deref()
            .ok_or(CdpError::NoTarget(port))?;
        Self::connect_ws(ws_url)
    }

    /// Connect directly to a loopback `ws://` CDP WebSocket URL and validate handshake.
    pub fn connect_ws(ws_url: &str) -> Result<Self, CdpError> {
        let parsed = parse_loopback_ws_url(ws_url)?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let stream = TcpStream::connect_timeout(&parsed.addr, IO_TIMEOUT)
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        let rem = remaining_until(deadline).map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        stream
            .set_write_timeout(Some(rem))
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        let mut writer = stream
            .try_clone()
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        let mut reader = BufReader::new(stream);

        let nonce = *Uuid::new_v4().as_bytes();
        let ws_key = base64::engine::general_purpose::STANDARD.encode(nonce);
        let expected_accept = websocket_accept(&ws_key);

        let upgrade = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n",
            parsed.path, parsed.host_header, ws_key
        );
        writer
            .write_all(upgrade.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;

        let status = read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES, deadline)
            .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
        if !status.contains(" 101 ") {
            return Err(CdpError::PreDispatch(format!(
                "WebSocket upgrade rejected: {}",
                status.trim()
            )));
        }
        let mut accept_header = None;
        let mut header_bytes = status.len();
        loop {
            let line = read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES, deadline)
                .map_err(|e| CdpError::PreDispatch(e.to_string()))?;
            let n = line.len();
            header_bytes = header_bytes.saturating_add(n);
            if n == 0 || header_bytes > MAX_UPGRADE_HEADER_BYTES {
                return Err(CdpError::PreDispatch(
                    "malformed WebSocket upgrade headers".into(),
                ));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
            {
                accept_header = Some(v.trim().to_string());
            }
        }
        if accept_header.as_deref() != Some(expected_accept.as_str()) {
            return Err(CdpError::PreDispatch(
                "Sec-WebSocket-Accept mismatch in handshake".into(),
            ));
        }

        Ok(Self {
            reader,
            writer,
            next_id: 1,
        })
    }

    /// Send one CDP command and wait for its matching JSON-RPC response, skipping events.
    pub fn send_command(&mut self, method: &str, params: &Value) -> Result<Value, CdpError> {
        let deadline = Instant::now() + IO_TIMEOUT;
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let payload = serde_json::to_vec(&json!({
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| CdpError::Protocol(e.to_string()))?;
        self.write_frame(0x1, &payload, deadline)?;

        for _ in 0..256 {
            let text = self.read_text_message(deadline)?;
            let msg: Value = serde_json::from_str(&text)
                .map_err(|e| CdpError::Protocol(format!("invalid CDP JSON: {e}")))?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("CDP error");
                return Err(CdpError::Command(message.to_string()));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
        Err(CdpError::Protocol(format!(
            "CDP response for id {id} ({method}) did not arrive"
        )))
    }

    pub fn dispatch_click(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        modifiers: u8,
    ) -> Result<(), CdpError> {
        let btn = cdp_button_name(button);
        self.send_command(
            "Input.dispatchMouseEvent",
            &json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "modifiers": modifiers,
            }),
        )?;
        for click_index in 1..=count.max(1) {
            self.send_command(
                "Input.dispatchMouseEvent",
                &json!({
                    "type": "mousePressed",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "buttons": cdp_button_mask(button),
                    "clickCount": click_index,
                    "modifiers": modifiers,
                }),
            )?;
            self.send_command(
                "Input.dispatchMouseEvent",
                &json!({
                    "type": "mouseReleased",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "buttons": 0,
                    "clickCount": click_index,
                    "modifiers": modifiers,
                }),
            )?;
        }
        Ok(())
    }

    pub fn dispatch_move(&mut self, x: f64, y: f64, modifiers: u8) -> Result<(), CdpError> {
        self.send_command(
            "Input.dispatchMouseEvent",
            &json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "modifiers": modifiers,
            }),
        )?;
        Ok(())
    }

    pub fn dispatch_mouse_button(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        down: bool,
        modifiers: u8,
    ) -> Result<(), CdpError> {
        self.send_command(
            "Input.dispatchMouseEvent",
            &json!({
                "type": if down { "mousePressed" } else { "mouseReleased" },
                "x": x,
                "y": y,
                "button": cdp_button_name(button),
                "buttons": if down { cdp_button_mask(button) } else { 0 },
                "clickCount": 1,
                "modifiers": modifiers,
            }),
        )?;
        Ok(())
    }

    pub fn dispatch_drag(
        &mut self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        modifiers: u8,
    ) -> Result<(), CdpError> {
        self.dispatch_mouse_button(from_x, from_y, MouseButton::Left, true, modifiers)?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped viewport coordinates fit in i32 for waypoint interpolation"
        )]
        let points = drag_waypoints(
            from_x.round() as i32,
            from_y.round() as i32,
            to_x.round() as i32,
            to_y.round() as i32,
            8,
        );
        for (sx, sy) in points {
            self.send_command(
                "Input.dispatchMouseEvent",
                &json!({
                    "type": "mouseMoved",
                    "x": f64::from(sx),
                    "y": f64::from(sy),
                    "button": "left",
                    "buttons": 1,
                    "modifiers": modifiers,
                }),
            )?;
        }
        self.dispatch_mouse_button(to_x, to_y, MouseButton::Left, false, modifiers)
    }

    pub fn dispatch_scroll(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: u8,
    ) -> Result<(), CdpError> {
        // CDP `deltaY > 0` scrolls down; Agent Screen `delta_y > 0` scrolls up (Win32 WHEEL_DELTA).
        self.send_command(
            "Input.dispatchMouseEvent",
            &json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": delta_x * 120.0,
                "deltaY": -delta_y * 120.0,
                "modifiers": modifiers,
            }),
        )?;
        Ok(())
    }

    pub fn dispatch_insert_text(&mut self, text: &str) -> Result<(), CdpError> {
        self.send_command("Input.insertText", &json!({ "text": text }))?;
        Ok(())
    }

    pub fn dispatch_key_chord(&mut self, chord: &KeyChord) -> Result<(), CdpError> {
        let modifiers = cdp_modifiers_from_vks(&chord.modifiers);
        let (key_name, code_name) = cdp_key_names(chord.key);
        self.send_command(
            "Input.dispatchKeyEvent",
            &json!({
                "type": "rawKeyDown",
                "windowsVirtualKeyCode": chord.key,
                "nativeVirtualKeyCode": chord.key,
                "key": key_name,
                "code": code_name,
                "modifiers": modifiers,
            }),
        )?;
        self.send_command(
            "Input.dispatchKeyEvent",
            &json!({
                "type": "keyUp",
                "windowsVirtualKeyCode": chord.key,
                "nativeVirtualKeyCode": chord.key,
                "key": key_name,
                "code": code_name,
                "modifiers": modifiers,
            }),
        )?;
        Ok(())
    }

    fn write_frame(
        &mut self,
        opcode: u8,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<(), CdpError> {
        let rem = remaining_until(deadline).map_err(|_| CdpError::Timeout)?;
        self.writer.set_write_timeout(Some(rem))?;
        let mask_bytes = Uuid::new_v4().as_bytes()[0..4]
            .try_into()
            .unwrap_or([0x12, 0x34, 0x56, 0x78]);
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0F));
        let len = payload.len();
        if len < 126 {
            header.push(0x80 | u8::try_from(len).unwrap_or(0));
        } else if let Ok(short_len) = u16::try_from(len) {
            header.push(0x80 | 0x7E);
            header.extend_from_slice(&short_len.to_be_bytes());
        } else {
            header.push(0x80 | 0x7F);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        header.extend_from_slice(&mask_bytes);
        self.writer.write_all(&header)?;

        let mut masked = Vec::with_capacity(len);
        for (idx, &byte) in payload.iter().enumerate() {
            masked.push(byte ^ mask_bytes[idx & 3]);
        }
        self.writer.write_all(&masked)?;
        self.writer.flush()?;
        Ok(())
    }

    fn read_text_message(&mut self, deadline: Instant) -> Result<String, CdpError> {
        let mut assembled = Vec::new();
        let mut in_fragment = false;
        loop {
            let (fin, opcode, payload) = self.read_frame(deadline)?;
            match opcode {
                0x8 => return Err(CdpError::Protocol("CDP WebSocket closed by peer".into())),
                0x9 => {
                    // RFC 6455 Ping -> reply with Pong carrying the same payload.
                    self.write_frame(0xA, &payload, deadline)?;
                }
                0xA => {}
                0x1 => {
                    if in_fragment {
                        return Err(CdpError::Protocol("unexpected new text frame".into()));
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(assembled)
                            .map_err(|_| CdpError::Protocol("non-UTF-8 CDP frame".into()));
                    }
                    in_fragment = true;
                }
                0x0 => {
                    if !in_fragment {
                        return Err(CdpError::Protocol("unexpected continuation frame".into()));
                    }
                    if assembled.len().saturating_add(payload.len()) > MAX_WS_FRAME_BYTES {
                        return Err(CdpError::Protocol("fragmented CDP frame too large".into()));
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(assembled)
                            .map_err(|_| CdpError::Protocol("non-UTF-8 CDP frame".into()));
                    }
                }
                other => {
                    return Err(CdpError::Protocol(format!(
                        "unsupported WebSocket opcode 0x{other:x}"
                    )));
                }
            }
        }
    }

    fn read_exact_deadline(&mut self, buf: &mut [u8], deadline: Instant) -> Result<(), CdpError> {
        let rem = remaining_until(deadline).map_err(|_| CdpError::Timeout)?;
        self.reader.get_ref().set_read_timeout(Some(rem))?;
        self.reader.read_exact(buf).map_err(|err| {
            if matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                CdpError::Timeout
            } else {
                CdpError::Io(err)
            }
        })
    }

    fn read_frame(&mut self, deadline: Instant) -> Result<(bool, u8, Vec<u8>), CdpError> {
        let mut head = [0u8; 2];
        self.read_exact_deadline(&mut head, deadline)?;
        let fin = (head[0] & 0x80) != 0;
        let rsv = head[0] & 0x70;
        if rsv != 0 {
            return Err(CdpError::Protocol(
                "non-zero WebSocket RSV bits without negotiated extension".into(),
            ));
        }
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        if masked {
            return Err(CdpError::Protocol(
                "server-to-client WebSocket frame must not be masked".into(),
            ));
        }
        let len_code = head[1] & 0x7F;
        let payload_len = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                self.read_exact_deadline(&mut ext, deadline)?;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                self.read_exact_deadline(&mut ext, deadline)?;
                let raw = u64::from_be_bytes(ext);
                usize::try_from(raw)
                    .map_err(|_| CdpError::Protocol("WebSocket frame exceeds usize".into()))?
            }
            _ => unreachable!(),
        };
        let is_control = (opcode & 0x08) != 0;
        if is_control && (!fin || payload_len > 125) {
            return Err(CdpError::Protocol(
                "invalid RFC 6455 control frame (fragmented or >125 bytes)".into(),
            ));
        }
        if payload_len > MAX_WS_FRAME_BYTES {
            return Err(CdpError::Protocol(
                "WebSocket frame exceeds 4 MiB cap".into(),
            ));
        }
        let mut payload = vec![0u8; payload_len];
        self.read_exact_deadline(&mut payload, deadline)?;
        Ok((fin, opcode, payload))
    }
}

#[cfg(test)]
#[path = "cdp_tests.rs"]
mod tests;
