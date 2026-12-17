//! Bounded HTTP/1.1 JSON client for WebDriverAgent: keep-alive sockets
//! pooled per phone, exact `Content-Length` and chunked framing, a 16 MiB
//! response cap, and W3C/JSONWP error extraction.

#[cfg(test)]
mod tests;

use super::state::HttpConnSlot;
use idevice::provider::IdeviceProvider;
use idevice::{Idevice, IdeviceError};
use serde_json::Value;
use std::borrow::Cow;
use std::time::Duration;

const MAX_WDA_HEADER_BYTES: usize = 64 * 1024;
const MAX_WDA_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct WdaHttpError {
    pub(super) status: Option<u16>,
    pub(super) message: String,
    pub(super) timed_out: bool,
}

impl std::fmt::Display for WdaHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl WdaHttpError {
    pub(super) fn other(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            timed_out: false,
        }
    }

    /// `XCTest` refused UI automation, which means the phone is locked.
    pub(super) fn is_code_41(&self) -> bool {
        is_wda_locked_error(&self.message)
    }

    pub(super) fn is_stale_session(&self) -> bool {
        !self.timed_out && !self.is_code_41() && is_stale_session_msg(&self.message)
    }
}

pub(super) fn is_wda_locked_error(msg: &str) -> bool {
    msg.contains("Not authorized for performing UI testing actions") || msg.contains("Code=41")
}

fn is_stale_session_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("invalid session")
        || lower.contains("session does not exist")
        || lower.contains("no such session")
        || lower.contains("local.pid.0")
}

fn extract_wda_error_message(val: &Value) -> Option<String> {
    let inner = val.get("value")?;
    match inner {
        Value::Object(obj) => {
            let err = obj.get("error").and_then(Value::as_str);
            let msg = obj.get("message").and_then(Value::as_str);
            match (err, msg) {
                (Some(e), Some(m)) if !e.is_empty() && !m.is_empty() => Some(format!("{e}: {m}")),
                (_, Some(m)) if !m.is_empty() => Some(m.to_string()),
                (Some(e), _) if !e.is_empty() => Some(e.to_string()),
                _ => Some(inner.to_string()),
            }
        }
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// Decode a chunked body. `Ok(None)` while it is incomplete; otherwise the
/// body and how many bytes of `data` it used.
fn try_decode_chunked_with_len(
    data: &[u8],
    max_bytes: usize,
) -> Result<Option<(Vec<u8>, usize)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let Some(line_rel) = data[i..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let line = std::str::from_utf8(&data[i..i + line_rel])
            .map_err(|_| "invalid UTF-8 in chunk size line".to_string())?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() {
            return Err("empty chunk size".to_string());
        }
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size '{size_hex}'"))?;
        i += line_rel + 2;
        if size == 0 {
            if data[i..].starts_with(b"\r\n") {
                return Ok(Some((out, i + 2)));
            }
            if data[i..].len() < 2 {
                return Ok(None);
            }
            if let Some(pos) = data[i..].windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(Some((out, i + pos + 4)));
            }
            return Ok(None);
        }
        if out.len().saturating_add(size) > max_bytes {
            return Err(format!("chunked response exceeds {max_bytes} bytes"));
        }
        let Some(chunk_end) = i.checked_add(size).and_then(|e| e.checked_add(2)) else {
            return Err("chunk size overflow".to_string());
        };
        if data.len() < chunk_end {
            return Ok(None);
        }
        if &data[i + size..chunk_end] != b"\r\n" {
            return Err("missing CRLF after chunk data".to_string());
        }
        out.extend_from_slice(&data[i..i + size]);
        i = chunk_end;
    }
}

/// How one request/response exchange failed. `Io` means the socket itself
/// failed, so a pooled socket may just have gone stale.
#[derive(Debug)]
enum WdaRoundtripError {
    Io(WdaHttpError),
    Http(WdaHttpError),
    /// A complete response that reports an error; `bool` says whether the
    /// socket can serve another request.
    HttpWithReusable(WdaHttpError, bool),
}

fn http_err(message: String) -> WdaRoundtripError {
    WdaRoundtripError::Http(WdaHttpError::other(message))
}

/// What the response headers say about framing and the connection.
#[derive(Default)]
struct ResponseHead {
    header_end: usize,
    status: Option<u16>,
    content_len: Option<usize>,
    chunked: bool,
    /// The peer keeps the connection open after this response.
    persistent: bool,
}

fn parse_head(
    head: &str,
    header_end: usize,
    path: &str,
) -> Result<ResponseHead, WdaRoundtripError> {
    let status_line = head.lines().next().unwrap_or("");
    let http_10 = status_line.trim_start().starts_with("HTTP/1.0");
    let (mut wants_close, mut wants_keep_alive) = (false, false);
    let mut out = ResponseHead {
        header_end,
        status: status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok()),
        ..ResponseHead::default()
    };
    for (key, value) in head.lines().filter_map(|line| line.split_once(':')) {
        let key = key.trim();
        if key.eq_ignore_ascii_case("transfer-encoding") {
            if value
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
            {
                out.chunked = true;
            }
        } else if key.eq_ignore_ascii_case("content-length") {
            if out.content_len.is_none() {
                let raw_len = value.trim();
                let parsed = raw_len.parse::<usize>().map_err(|e| {
                    http_err(format!(
                        "malformed WDA Content-Length '{raw_len}' on {path}: {e}"
                    ))
                })?;
                out.content_len = Some(parsed);
            }
        } else if key.eq_ignore_ascii_case("connection") {
            for tok in value.split(',').map(str::trim) {
                if tok.eq_ignore_ascii_case("close") {
                    wants_close = true;
                } else if tok.eq_ignore_ascii_case("keep-alive") {
                    wants_keep_alive = true;
                }
            }
        }
    }
    out.persistent = !wants_close && (!http_10 || wants_keep_alive);
    if !out.chunked
        && let Some(cl) = out.content_len
        && cl > MAX_WDA_RESPONSE_BYTES
    {
        return Err(http_err(format!(
            "WDA response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes ({cl})"
        )));
    }
    Ok(out)
}

/// A chunked body decoded, and how many bytes it took on the wire.
type ChunkedBody = (Vec<u8>, usize);

/// Whether the bytes read so far hold the whole response.
enum Progress {
    Incomplete,
    /// Complete; carries the decoded body when chunked.
    Complete(Option<ChunkedBody>),
}

/// The bytes read for one response, before its body is framed.
struct RawResponse {
    bytes: Vec<u8>,
    head: Option<ResponseHead>,
    /// The decoded body and its length on the wire, when chunked.
    chunked_body: Option<ChunkedBody>,
    saw_eof: bool,
}

/// Whether `resp` holds the whole body `head` announces.
fn body_complete(
    resp: &[u8],
    head: &ResponseHead,
    path: &str,
) -> Result<Progress, WdaRoundtripError> {
    let he = head.header_end;
    if head.chunked {
        if resp.len() - he > MAX_WDA_RESPONSE_BYTES + 1024 * 1024 {
            return Err(http_err(format!(
                "WDA chunked response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes"
            )));
        }
        return match try_decode_chunked_with_len(&resp[he..], MAX_WDA_RESPONSE_BYTES) {
            Ok(Some(decoded)) => Ok(Progress::Complete(Some(decoded))),
            Ok(None) => Ok(Progress::Incomplete),
            Err(e) => Err(http_err(format!("WDA chunked decode error on {path}: {e}"))),
        };
    }
    if let Some(cl) = head.content_len {
        return Ok(if resp.len() >= he.saturating_add(cl) {
            Progress::Complete(None)
        } else {
            Progress::Incomplete
        });
    }
    if resp.len() - he > MAX_WDA_RESPONSE_BYTES {
        return Err(http_err(format!(
            "WDA response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes"
        )));
    }
    Ok(Progress::Incomplete)
}

/// Read until the body is complete or the peer closes the socket.
async fn read_response(idev: &mut Idevice, path: &str) -> Result<RawResponse, WdaRoundtripError> {
    let mut resp = Vec::new();
    let mut head: Option<ResponseHead> = None;
    loop {
        let chunk = idev.read_any(8192).await.map_err(|e| {
            WdaRoundtripError::Io(WdaHttpError::other(format!(
                "WDA read failed on {path}: {e}"
            )))
        })?;
        if chunk.is_empty() {
            return Ok(RawResponse {
                bytes: resp,
                head,
                chunked_body: None,
                saw_eof: true,
            });
        }
        resp.extend_from_slice(&chunk);
        if head.is_none() {
            if let Some(pos) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                let text = String::from_utf8_lossy(&resp[..pos]);
                head = Some(parse_head(&text, pos + 4, path)?);
            } else if resp.len() > MAX_WDA_HEADER_BYTES {
                return Err(http_err(format!(
                    "WDA response headers too large on {path}"
                )));
            }
        }
        if let Some(h) = &head
            && let Progress::Complete(chunked_body) = body_complete(&resp, h, path)?
        {
            return Ok(RawResponse {
                bytes: resp,
                head,
                chunked_body,
                saw_eof: false,
            });
        }
    }
}

/// An `Io` error when the peer closed the socket, otherwise an `Http` one.
fn eof_or_http(saw_eof: bool, message: String) -> WdaRoundtripError {
    let err = WdaHttpError::other(message);
    if saw_eof {
        WdaRoundtripError::Io(err)
    } else {
        WdaRoundtripError::Http(err)
    }
}

/// The body bytes, where the response ends in `resp`, and whether the
/// response was framed exactly (so the socket can be reused).
fn frame_body<'a>(
    resp: &'a [u8],
    head: &ResponseHead,
    chunked_body: Option<ChunkedBody>,
    saw_eof: bool,
    path: &str,
) -> Result<(Cow<'a, [u8]>, usize, bool), WdaRoundtripError> {
    let he = head.header_end;
    if head.chunked {
        let (decoded, used) = match chunked_body {
            Some(pair) => pair,
            None => try_decode_chunked_with_len(&resp[he..], MAX_WDA_RESPONSE_BYTES)
                .map_err(|e| http_err(format!("WDA chunked decode error on {path}: {e}")))?
                .ok_or_else(|| {
                    eof_or_http(saw_eof, format!("truncated WDA chunked response on {path}"))
                })?,
        };
        let end = he + used;
        return Ok((Cow::Owned(decoded), end, resp.len() == end));
    }
    if let Some(cl) = head.content_len {
        let end = he
            .checked_add(cl)
            .ok_or_else(|| http_err(format!("WDA Content-Length overflow on {path}")))?;
        if resp.len() < end {
            return Err(eof_or_http(
                saw_eof,
                format!(
                    "truncated WDA response on {path} (expected {cl} bytes, got {})",
                    resp.len() - he
                ),
            ));
        }
        return Ok((Cow::Borrowed(&resp[he..end]), end, resp.len() == end));
    }
    Ok((Cow::Borrowed(&resp[he..]), resp.len(), false))
}

/// Turn a framed body into the JSON value, or the WDA error it reports.
fn interpret(
    status: u16,
    body: &[u8],
    reusable: bool,
    path: &str,
) -> Result<(Value, bool), WdaRoundtripError> {
    if !(200..300).contains(&status) {
        let detail = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| extract_wda_error_message(&v))
            .or_else(|| {
                let raw = String::from_utf8_lossy(body).trim().to_string();
                (!raw.is_empty()).then(|| raw.chars().take(240).collect())
            });
        let message = match detail {
            Some(d) => format!("WDA HTTP {status} on {path}: {d}"),
            None => format!("WDA HTTP {status} on {path}"),
        };
        let err = WdaHttpError {
            status: Some(status),
            message,
            timed_out: false,
        };
        // Keep the socket when the error response was framed cleanly.
        return Err(WdaRoundtripError::HttpWithReusable(err, reusable));
    }

    let val: Value = serde_json::from_slice(body).map_err(|e| {
        WdaRoundtripError::HttpWithReusable(
            WdaHttpError::other(format!("WDA JSON error on {path}: {e}")),
            false,
        )
    })?;

    let non_zero_status = match val.get("status") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) if n.as_i64() == Some(0) => None,
        Some(Value::String(s)) if s == "0" => None,
        Some(other) => Some(other.to_string()),
    };
    if let Some(json_status) = non_zero_status {
        let detail =
            extract_wda_error_message(&val).unwrap_or_else(|| format!("status={json_status}"));
        return Err(WdaRoundtripError::HttpWithReusable(
            WdaHttpError {
                status: Some(status),
                message: format!("WDA error (status={json_status}) on {path}: {detail}"),
                timed_out: false,
            },
            reusable,
        ));
    }
    Ok((val, reusable))
}

async fn send_and_recv_wda_json(
    idev: &mut Idevice,
    wire: &[u8],
    path: &str,
) -> Result<(Value, bool), WdaRoundtripError> {
    idev.send_raw(wire).await.map_err(|e| {
        WdaRoundtripError::Io(WdaHttpError::other(format!(
            "WDA write failed on {path}: {e}"
        )))
    })?;
    let RawResponse {
        bytes: resp,
        head,
        chunked_body,
        saw_eof,
    } = read_response(idev, path).await?;

    let Some(head) = head else {
        let msg = if resp.is_empty() && saw_eof {
            format!("unexpected EOF before WDA response headers on {path}")
        } else {
            format!("malformed WDA response on {path}")
        };
        return Err(eof_or_http(saw_eof && resp.is_empty(), msg));
    };
    let status = head
        .status
        .ok_or_else(|| http_err(format!("malformed WDA status on {path}")))?;
    let (body, consumed_end, framed_exactly) =
        frame_body(&resp, &head, chunked_body, saw_eof, path)?;
    let reusable = !saw_eof && framed_exactly && resp.len() == consumed_end && head.persistent;
    interpret(status, &body, reusable, path)
}

async fn connect(provider: &dyn IdeviceProvider, port: u16) -> Result<Idevice, WdaHttpError> {
    provider.connect(port).await.map_err(|e| match e {
        IdeviceError::Socket(io_err) => WdaHttpError::other(io_err.to_string()),
        other => WdaHttpError::other(format!("WDA connect failed: {other}")),
    })
}

/// Return a cleanly framed socket to the pool unless another one got there first.
async fn park(pool: Option<&HttpConnSlot>, idev: Idevice, reusable: bool) {
    if reusable && let Some(slot) = pool {
        let mut guard = slot.lock().await;
        if guard.is_none() {
            *guard = Some(idev);
        }
    }
}

/// Bounded HTTP/1.1 JSON client for WebDriverAgent endpoints: wraps connect +
/// IO inside `timeout`, reuses pooled keep-alive `Idevice` connections when
/// `pool` is provided (transparently reconnecting once on stale socket EOF/error),
/// caps response size at 16 MiB, slices exact `Content-Length`, decodes
/// `Transfer-Encoding: chunked`, and extracts W3C/JSONWP errors.
pub(super) async fn raw_wda_json_pooled(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    method: &str,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<Value, WdaHttpError> {
    let body = match payload {
        Some(v) => serde_json::to_vec(v).map_err(|e| {
            WdaHttpError::other(format!("failed to serialize WDA JSON body for {path}: {e}"))
        })?,
        None if method == "POST" => b"{}".to_vec(),
        None => Vec::new(),
    };
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut wire = Vec::with_capacity(head.len() + body.len());
    wire.extend_from_slice(head.as_bytes());
    wire.extend_from_slice(&body);

    tokio::time::timeout(timeout, async {
        let pooled = match pool {
            Some(slot) => slot.lock().await.take(),
            None => None,
        };
        let (mut idev, from_pool) = match pooled {
            Some(existing) => (existing, true),
            None => (connect(provider, port).await?, false),
        };

        let (idev, res) = match send_and_recv_wda_json(&mut idev, &wire, path).await {
            Err(WdaRoundtripError::Io(io_err)) if from_pool => {
                tracing::debug!(
                    "ios_usb: pooled WDA keep-alive socket closed on {path} ({io_err}); reconnecting once"
                );
                drop(idev);
                let mut fresh = connect(provider, port).await?;
                let res = send_and_recv_wda_json(&mut fresh, &wire, path).await;
                (fresh, res)
            }
            other => (idev, other),
        };
        match res {
            Ok((val, reusable)) => {
                park(pool, idev, reusable).await;
                Ok(val)
            }
            Err(WdaRoundtripError::HttpWithReusable(err, reusable)) => {
                park(pool, idev, reusable).await;
                Err(err)
            }
            Err(WdaRoundtripError::Io(err) | WdaRoundtripError::Http(err)) => Err(err),
        }
    })
    .await
    .map_err(|_| WdaHttpError {
        status: None,
        message: format!("WDA request {path} timed out"),
        timed_out: true,
    })?
}

/// One unpooled request on a fresh socket.
pub(super) async fn raw_wda_json(
    provider: &dyn IdeviceProvider,
    port: u16,
    method: &str,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<Value, WdaHttpError> {
    raw_wda_json_pooled(provider, None, port, method, path, payload, timeout).await
}

pub(super) async fn raw_wda_post_pooled(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    raw_wda_json_pooled(provider, pool, port, "POST", path, payload, timeout)
        .await
        .map(|_| ())
}
