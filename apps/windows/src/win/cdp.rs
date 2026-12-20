//! Loopback-only Chrome DevTools Protocol (CDP) client for Chromium, Edge, and
//! Electron windows on Windows.
//!
//! Dispatches background `isTrusted` mouse, wheel, text, and keyboard events via
//! `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`, and `Input.insertText`
//! without moving the user's cursor or stealing foreground focus.
//!
//! Implemented directly over `std::net::TcpStream` + RFC 6455 WebSocket so
//! `apps/windows` requires no external HTTP or WebSocket crates.

use crate::win::input::{drag_waypoints, parse_modifier_vk};
use crate::win::windows::{KeyChord, MouseButton};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HTTP_BYTES: usize = 2 * 1024 * 1024;
const MAX_WS_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum CdpError {
    #[error("CDP endpoint must be loopback-only: {0}")]
    NonLoopback(String),
    #[error("invalid CDP URL: {0}")]
    InvalidUrl(String),
    #[error("CDP I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("CDP protocol error: {0}")]
    Protocol(String),
    #[error("CDP command failed: {0}")]
    Command(String),
    #[error("no matching CDP page target found on port {0}")]
    NoTarget(u16),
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

/// Validate and parse a `ws://` URL, rejecting any non-loopback host.
pub fn parse_loopback_ws_url(url: &str) -> Result<LoopbackWsUrl, CdpError> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| CdpError::InvalidUrl(format!("expected ws:// scheme in {url}")))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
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
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let request =
        format!("GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream
        .take((MAX_HTTP_BYTES + 1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_HTTP_BYTES {
        return Err(CdpError::Protocol(
            "HTTP /json/list response too large".into(),
        ));
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| CdpError::Protocol("malformed HTTP response".into()))?;
    let header_text = std::str::from_utf8(&raw[..split])
        .map_err(|_| CdpError::Protocol("non-UTF-8 HTTP headers".into()))?;
    let status_line = header_text.lines().next().unwrap_or_default();
    if !status_line.contains(" 200 ") {
        return Err(CdpError::Protocol(format!(
            "unexpected HTTP status: {status_line}"
        )));
    }
    let chunked = header_text.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let body_slice = &raw[split + 4..];
    let body = if chunked {
        decode_chunked_body(body_slice)?
    } else {
        body_slice.to_vec()
    };
    serde_json::from_slice(&body)
        .map_err(|err| CdpError::Protocol(format!("invalid /json/list JSON: {err}")))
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

/// Select the best `page` target from `targets`, preferring a non-empty `title_hint` match.
pub fn select_page_target<'a>(
    targets: &'a [CdpTarget],
    title_hint: Option<&str>,
) -> Option<&'a CdpTarget> {
    let pages: Vec<&CdpTarget> = targets
        .iter()
        .filter(|t| t.kind == "page" && t.web_socket_debugger_url.is_some())
        .collect();
    if let Some(hint) = title_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = hint.to_ascii_lowercase();
        if let Some(matched) = pages.iter().copied().find(|t| {
            let t_title = t.title.to_ascii_lowercase();
            !t_title.is_empty() && (lower.contains(&t_title) || t_title.contains(&lower))
        }) {
            return Some(matched);
        }
    }
    pages.into_iter().next()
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
        let target = select_page_target(&targets, title_hint).ok_or(CdpError::NoTarget(port))?;
        let ws_url = target
            .web_socket_debugger_url
            .as_deref()
            .ok_or(CdpError::NoTarget(port))?;
        Self::connect_ws(ws_url)
    }

    /// Connect directly to a loopback `ws://` CDP WebSocket URL and validate handshake.
    pub fn connect_ws(ws_url: &str) -> Result<Self, CdpError> {
        let parsed = parse_loopback_ws_url(ws_url)?;
        let stream = TcpStream::connect_timeout(&parsed.addr, IO_TIMEOUT)?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut writer = stream.try_clone()?;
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
        writer.write_all(upgrade.as_bytes())?;
        writer.flush()?;

        let mut status = String::new();
        reader.read_line(&mut status)?;
        if !status.contains(" 101 ") {
            return Err(CdpError::Protocol(format!(
                "WebSocket upgrade rejected: {}",
                status.trim()
            )));
        }
        let mut accept_header = None;
        let mut header_bytes = status.len();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line)?;
            header_bytes += n;
            if n == 0 || header_bytes > 16 * 1024 {
                return Err(CdpError::Protocol(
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
            return Err(CdpError::Protocol(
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
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let payload = serde_json::to_vec(&json!({
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| CdpError::Protocol(e.to_string()))?;
        self.write_frame(0x1, &payload)?;

        for _ in 0..256 {
            let text = self.read_text_message()?;
            let msg: Value = serde_json::from_str(&text)
                .map_err(|e| CdpError::Protocol(format!("invalid CDP JSON: {e}")))?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                // Ignore unsolicited CDP event notifications (`method` frames).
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

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), CdpError> {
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

    fn read_text_message(&mut self) -> Result<String, CdpError> {
        let mut assembled = Vec::new();
        let mut in_fragment = false;
        loop {
            let (fin, opcode, payload) = self.read_frame()?;
            match opcode {
                0x8 => return Err(CdpError::Protocol("CDP WebSocket closed by peer".into())),
                0x9 => {
                    // RFC 6455 Ping -> reply with Pong carrying the same payload.
                    self.write_frame(0xA, &payload)?;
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

    fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), CdpError> {
        let mut head = [0u8; 2];
        self.reader.read_exact(&mut head)?;
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let len_code = head[1] & 0x7F;
        let payload_len = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                self.reader.read_exact(&mut ext)?;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                self.reader.read_exact(&mut ext)?;
                let raw = u64::from_be_bytes(ext);
                usize::try_from(raw)
                    .map_err(|_| CdpError::Protocol("WebSocket frame exceeds usize".into()))?
            }
            _ => unreachable!(),
        };
        if payload_len > MAX_WS_FRAME_BYTES {
            return Err(CdpError::Protocol(
                "WebSocket frame exceeds 4 MiB cap".into(),
            ));
        }
        let mask = if masked {
            let mut key = [0u8; 4];
            self.reader.read_exact(&mut key)?;
            Some(key)
        } else {
            None
        };
        let mut payload = vec![0u8; payload_len];
        self.reader.read_exact(&mut payload)?;
        if let Some(key) = mask {
            for (idx, byte) in payload.iter_mut().enumerate() {
                *byte ^= key[idx & 3];
            }
        }
        Ok((fin, opcode, payload))
    }
}

fn cdp_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

fn cdp_button_mask(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    }
}

fn cdp_key_names(vk: u16) -> (String, String) {
    match vk {
        0x0D => ("Enter".into(), "Enter".into()),
        0x1B => ("Escape".into(), "Escape".into()),
        0x09 => ("Tab".into(), "Tab".into()),
        0x20 => (" ".into(), "Space".into()),
        0x08 => ("Backspace".into(), "Backspace".into()),
        0x2E => ("Delete".into(), "Delete".into()),
        0x25 => ("ArrowLeft".into(), "ArrowLeft".into()),
        0x26 => ("ArrowUp".into(), "ArrowUp".into()),
        0x27 => ("ArrowRight".into(), "ArrowRight".into()),
        0x28 => ("ArrowDown".into(), "ArrowDown".into()),
        0x24 => ("Home".into(), "Home".into()),
        0x23 => ("End".into(), "End".into()),
        0x21 => ("PageUp".into(), "PageUp".into()),
        0x22 => ("PageDown".into(), "PageDown".into()),
        0x41..=0x5A => {
            let ch = char::from(u8::try_from(vk).unwrap_or(b'A'));
            (ch.to_ascii_lowercase().to_string(), format!("Key{ch}"))
        }
        0x30..=0x39 => {
            let ch = char::from(u8::try_from(vk).unwrap_or(b'0'));
            (ch.to_string(), format!("Digit{ch}"))
        }
        0x70..=0x7B => {
            let num = vk - 0x6F;
            (format!("F{num}"), format!("F{num}"))
        }
        _ => ("Unidentified".into(), String::new()),
    }
}

/// Compute RFC 6455 `Sec-WebSocket-Accept = base64(SHA-1(key || WS_GUID))`.
pub fn websocket_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&input);
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// Minimal pure-Rust RFC 3174 SHA-1 used exclusively for RFC 6455 WebSocket handshake.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (idx, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            words[idx] = u32::from_be_bytes(*word);
        }
        for idx in 16..80 {
            words[idx] = (words[idx - 3] ^ words[idx - 8] ^ words[idx - 14] ^ words[idx - 16])
                .rotate_left(1);
        }
        let [mut reg0, mut reg1, mut reg2, mut reg3, mut reg4] = state;
        for (round, &word) in words.iter().enumerate() {
            let (mix, constant) = match round {
                0..=19 => ((reg1 & reg2) | ((!reg1) & reg3), 0x5A82_7999),
                20..=39 => (reg1 ^ reg2 ^ reg3, 0x6ED9_EBA1),
                40..=59 => ((reg1 & reg2) | (reg1 & reg3) | (reg2 & reg3), 0x8F1B_BCDC),
                _ => (reg1 ^ reg2 ^ reg3, 0xCA62_C1D6),
            };
            let next = reg0
                .rotate_left(5)
                .wrapping_add(mix)
                .wrapping_add(reg4)
                .wrapping_add(constant)
                .wrapping_add(word);
            reg4 = reg3;
            reg3 = reg2;
            reg2 = reg1.rotate_left(30);
            reg1 = reg0;
            reg0 = next;
        }
        state[0] = state[0].wrapping_add(reg0);
        state[1] = state[1].wrapping_add(reg1);
        state[2] = state[2].wrapping_add(reg2);
        state[3] = state[3].wrapping_add(reg3);
        state[4] = state[4].wrapping_add(reg4);
    }

    let mut out = [0u8; 20];
    for (idx, word) in state.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
#[path = "cdp_tests.rs"]
mod tests;
