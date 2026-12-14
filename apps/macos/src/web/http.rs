//! Web Preview HTTP: request parsing, response heads and `serve_connection`, read-only by construction (ADR 0019).

use super::feed::{EncodedFrame, FeedHandle, Resolved, resolve_target};
use super::{
    FIRST_SEND_TIMEOUT, HEADER_READ_TIMEOUT, MAX_REQUEST_BYTES, STREAM_WRITE_TIMEOUT, ServerState,
};
use agent_screen_model::web_preview::{PAGE_CSP, render_not_found, render_page};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::watch;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ParsedRequest<'a> {
    Get(&'a str),
    MethodNotAllowed,
    BadRequest,
}

pub(super) fn parse_http_request(buf: &[u8]) -> Option<ParsedRequest<'_>> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Some(ParsedRequest::BadRequest);
    }
    if method != "GET" {
        return Some(ParsedRequest::MethodNotAllowed);
    }
    Some(ParsedRequest::Get(target))
}

pub(super) fn page_response_head(content_len: usize) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Length: {content_len}\r\n\
Content-Security-Policy: {PAGE_CSP}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n"
    )
}

fn jpeg_response_head(content_len: usize) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
Content-Type: image/jpeg\r\n\
Content-Length: {content_len}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n"
    )
}

/// The one 404 for every unknown, malformed or expired token and every
/// unknown path (ADR 0019): a page that says why a link may have stopped,
/// without telling which. Built per request, in the UI's language now.
fn not_found_response() -> Vec<u8> {
    let body = render_not_found(
        crate::i18n::t("en", "zh-Hans"),
        crate::i18n::t("This preview isn't available", "此预览不可用"),
        crate::i18n::t(
            "The display may have ended, or Agent Screen restarted. Ask the agent for a new link.",
            "显示器可能已结束，或 Agent Screen 已重启。请向 agent 索取新链接。",
        ),
    );
    let mut response = format!(
        "HTTP/1.1 404 Not Found\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Length: {}\r\n\
Content-Security-Policy: {PAGE_CSP}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body.as_bytes());
    response
}

/// Send the ended picture as the stream's last part, giving up after a
/// second for a reader that stopped reading.
async fn send_ended(writer: &mut OwnedWriteHalf) {
    let part = format_mjpeg_part(ended_frame());
    tokio::time::timeout(Duration::from_secs(1), async {
        writer.write_all(&part).await?;
        writer.flush().await
    })
    .await
    .ok();
}

/// The last picture a live preview's stream sends when its display's token
/// expires, so the page doesn't stay on a frame that looks live.
fn ended_frame() -> &'static [u8] {
    match crate::i18n::lang() {
        crate::i18n::Lang::En => include_bytes!("../../assets/web/web-ended-en.jpg"),
        crate::i18n::Lang::ZhHans => include_bytes!("../../assets/web/web-ended-zh.jpg"),
    }
}

fn method_not_allowed_response() -> &'static [u8] {
    b"HTTP/1.1 405 Method Not Allowed\r\n\
Allow: GET\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 19\r\n\
Connection: close\r\n\
\r\n\
method not allowed\n"
}

fn bad_request_response() -> &'static [u8] {
    b"HTTP/1.1 400 Bad Request\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 12\r\n\
Connection: close\r\n\
\r\n\
bad request\n"
}

pub(super) fn format_mjpeg_part(jpeg: &[u8]) -> Vec<u8> {
    let header = format!(
        "Content-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpeg.len()
    );
    let mut out = Vec::with_capacity(header.len() + jpeg.len() + 11);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\r\n--frame\r\n");
    out
}

async fn read_request_head(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_fut = async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok(None);
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(Some(buf));
            }
            if buf.len() >= MAX_REQUEST_BYTES {
                return Ok(Some(buf));
            }
        }
    };
    match tokio::time::timeout(HEADER_READ_TIMEOUT, read_fut).await {
        Ok(res) => res,
        Err(_) => Ok(None),
    }
}

async fn write_response(stream: &mut TcpStream, head: &[u8], body: &[u8]) -> std::io::Result<()> {
    let write_fut = async {
        stream.write_all(head).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await
    };
    match tokio::time::timeout(STREAM_WRITE_TIMEOUT, write_fut).await {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "web preview response write timed out",
        )),
    }
}

async fn write_stream_chunk(writer: &mut OwnedWriteHalf, feed: &FeedHandle, bytes: &[u8]) -> bool {
    write_stream_chunk_timeout(writer, feed, bytes, STREAM_WRITE_TIMEOUT).await
}

pub(super) async fn write_stream_chunk_timeout(
    writer: &mut OwnedWriteHalf,
    feed: &FeedHandle,
    bytes: &[u8],
    timeout: Duration,
) -> bool {
    let write_fut = tokio::time::timeout(timeout, async {
        writer.write_all(bytes).await?;
        writer.flush().await
    });
    tokio::pin!(write_fut);
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.expired.load(Ordering::Acquire) {
            return false;
        }
        tokio::select! {
            () = &mut stop => {
                if feed.expired.load(Ordering::Acquire) {
                    return false;
                }
            }
            res = &mut write_fut => {
                return matches!(res, Ok(Ok(())));
            }
        }
    }
}

async fn wait_first_frame(
    feed: &FeedHandle,
    rx: &mut watch::Receiver<Option<EncodedFrame>>,
) -> Option<EncodedFrame> {
    let deadline = tokio::time::Instant::now() + FIRST_SEND_TIMEOUT;
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.expired.load(Ordering::Acquire) {
            return None;
        }
        if let Some(frame) = rx.borrow_and_update().clone() {
            return Some(frame);
        }
        tokio::select! {
            () = &mut stop => {
                if feed.expired.load(Ordering::Acquire) {
                    return None;
                }
            }
            res = rx.changed() => {
                res.ok()?;
            }
            () = tokio::time::sleep_until(deadline) => return None,
        }
    }
}

pub(super) async fn serve_connection(
    state: Arc<ServerState>,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    stream.set_nodelay(true).ok();
    let Some(raw) = read_request_head(&mut stream).await? else {
        return Ok(());
    };
    let target = match parse_http_request(&raw) {
        Some(ParsedRequest::Get(target)) => target,
        Some(ParsedRequest::MethodNotAllowed) => {
            return write_response(&mut stream, method_not_allowed_response(), &[]).await;
        }
        Some(ParsedRequest::BadRequest) | None => {
            return write_response(&mut stream, bad_request_response(), &[]).await;
        }
    };

    let Some(resolved) = resolve_target(&state, target) else {
        return write_response(&mut stream, &not_found_response(), &[]).await;
    };

    match resolved {
        Resolved::Page { token, label } => {
            let body = render_page(
                token,
                &label,
                crate::i18n::t("en", "zh-Hans"),
                crate::i18n::t("Read-only preview", "只读预览"),
            );
            let head = page_response_head(body.len());
            write_response(&mut stream, head.as_bytes(), body.as_bytes()).await?;
        }
        Resolved::FrameInstant(data) => {
            let head = jpeg_response_head(data.len());
            write_response(&mut stream, head.as_bytes(), &data).await?;
        }
        Resolved::FrameWait(lease) => {
            let mut rx = lease.feed.frames_rx.clone();
            let Some(first) = wait_first_frame(&lease.feed, &mut rx).await else {
                return write_response(&mut stream, &not_found_response(), &[]).await;
            };
            lease.finish_with_grace();
            let head = jpeg_response_head(first.data.len());
            write_response(&mut stream, head.as_bytes(), &first.data).await?;
        }
        Resolved::Stream(lease) => {
            let mut rx = lease.feed.frames_rx.clone();
            let Some(first) = wait_first_frame(&lease.feed, &mut rx).await else {
                return write_response(&mut stream, &not_found_response(), &[]).await;
            };
            let mut last_seq = first.seq;
            let (mut reader, mut writer) = stream.into_split();
            let stream_head = b"HTTP/1.1 200 OK\r\n\
Content-Type: multipart/x-mixed-replace; boundary=frame\r\n\
Cache-Control: no-store, no-cache, must-revalidate\r\n\
Pragma: no-cache\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n\
--frame\r\n";
            let first_part = format_mjpeg_part(&first.data);
            let mut initial = Vec::with_capacity(stream_head.len() + first_part.len());
            initial.extend_from_slice(stream_head);
            initial.extend_from_slice(&first_part);
            if !write_stream_chunk(&mut writer, &lease.feed, &initial).await {
                return Ok(());
            }

            let mut disconnect_buf = [0u8; 64];
            loop {
                let stop = lease.feed.stop.notified();
                tokio::pin!(stop);
                stop.as_mut().enable();
                if lease.feed.expired.load(Ordering::Acquire) {
                    send_ended(&mut writer).await;
                    break;
                }
                tokio::select! {
                    () = &mut stop => {
                        if lease.feed.expired.load(Ordering::Acquire) {
                            send_ended(&mut writer).await;
                            break;
                        }
                    }
                    eof = reader.read(&mut disconnect_buf) => {
                        match eof {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let maybe_next = rx.borrow_and_update().clone();
                        if let Some(frame) = maybe_next
                            && frame.seq > last_seq
                        {
                            last_seq = frame.seq;
                            let part = format_mjpeg_part(&frame.data);
                            if !write_stream_chunk(&mut writer, &lease.feed, &part).await {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
