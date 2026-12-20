//! Read-only HTTP handler for Web Preview (`GET /d/<token>`, `/frame.jpg`, `/stream`).

use super::{FrameSource, ServerState};
use agent_screen_model::model::DisplayId;
use agent_screen_model::web_preview::{
    PAGE_CSP, PreviewToken, Route, render_not_found, render_page,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_REQUEST_BYTES: usize = 8192;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_INTERVAL: Duration = Duration::from_millis(125);

#[derive(Debug, PartialEq, Eq)]
enum ParsedRequest<'a> {
    Get(&'a str),
    MethodNotAllowed,
    BadRequest,
}

fn parse_http_request(buf: &[u8]) -> Option<ParsedRequest<'_>> {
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

fn page_response_head(content_len: usize) -> String {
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

fn not_found_response() -> Vec<u8> {
    let body = render_not_found(
        "en",
        "This preview isn't available",
        "The display may have ended, or Agent Screen restarted. Ask the agent for a new link.",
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

fn format_mjpeg_part(jpeg: &[u8]) -> Vec<u8> {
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
    let fut = async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok(None);
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST_BYTES {
                return Ok(Some(buf));
            }
        }
    };
    match tokio::time::timeout(HEADER_READ_TIMEOUT, fut).await {
        Ok(res) => res,
        Err(_) => Ok(None),
    }
}

async fn write_response(stream: &mut TcpStream, head: &[u8], body: &[u8]) -> std::io::Result<()> {
    let fut = async {
        stream.write_all(head).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, fut)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "write timed out"))?
}

enum Target {
    Page {
        token: PreviewToken,
        label: String,
    },
    Frame(FrameSource),
    Stream {
        display: DisplayId,
        source: FrameSource,
    },
}

fn resolve_target(state: &ServerState, target: &str) -> Option<Target> {
    let reg = state.registry.lock();
    let (entry, token, route) = reg.tokens.resolve(target)?;
    let display = entry.display;
    let label = entry.label.clone();
    let source = reg.sources.get(&display)?.clone();
    Some(match route {
        Route::Page => Target::Page { token, label },
        Route::Frame => Target::Frame(source),
        Route::Stream => Target::Stream { display, source },
    })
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
        Some(ParsedRequest::Get(t)) => t,
        Some(ParsedRequest::MethodNotAllowed) => {
            let head = b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET\r\nContent-Type: text/plain\r\nContent-Length: 19\r\nConnection: close\r\n\r\nmethod not allowed\n";
            return write_response(&mut stream, head, &[]).await;
        }
        Some(ParsedRequest::BadRequest) | None => {
            let head = b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\nbad request\n";
            return write_response(&mut stream, head, &[]).await;
        }
    };

    let Some(resolved) = resolve_target(&state, target) else {
        return write_response(&mut stream, &not_found_response(), &[]).await;
    };

    match resolved {
        Target::Page { token, label } => {
            let body = render_page(token, &label, "en", "Read-only preview");
            let head = page_response_head(body.len());
            write_response(&mut stream, head.as_bytes(), body.as_bytes()).await
        }
        Target::Frame(source) => {
            let jpeg = tokio::task::spawn_blocking(move || source()).await;
            let Ok(Ok(bytes)) = jpeg else {
                return write_response(&mut stream, &not_found_response(), &[]).await;
            };
            let head = jpeg_response_head(bytes.len());
            write_response(&mut stream, head.as_bytes(), &bytes).await
        }
        Target::Stream { display, source } => {
            serve_mjpeg_stream(state, stream, display, source).await
        }
    }
}

async fn serve_mjpeg_stream(
    state: Arc<ServerState>,
    stream: TcpStream,
    display: DisplayId,
    source: FrameSource,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let stream_head = b"HTTP/1.1 200 OK\r\n\
Content-Type: multipart/x-mixed-replace; boundary=frame\r\n\
Cache-Control: no-store, no-cache, must-revalidate\r\n\
Pragma: no-cache\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n\
--frame\r\n";
    if writer.write_all(stream_head).await.is_err() {
        return Ok(());
    }

    let mut tick = tokio::time::interval(STREAM_INTERVAL);
    let mut disconnect_buf = [0u8; 32];
    loop {
        tokio::select! {
            eof = reader.read(&mut disconnect_buf) => {
                match eof {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            _ = tick.tick() => {
                if state.registry.lock().tokens.token_of(display).is_none() {
                    break;
                }
                let src = source.clone();
                let Ok(Ok(jpeg)) = tokio::task::spawn_blocking(move || src()).await else {
                    break;
                };
                let part = format_mjpeg_part(&jpeg);
                let write_ok = tokio::time::timeout(WRITE_TIMEOUT, async {
                    writer.write_all(&part).await?;
                    writer.flush().await
                })
                .await;
                if !matches!(write_ok, Ok(Ok(()))) {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_non_get_http() {
        assert_eq!(
            parse_http_request(b"GET /d/abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            Some(ParsedRequest::Get("/d/abc"))
        );
        assert_eq!(
            parse_http_request(b"POST /d/abc HTTP/1.1\r\n\r\n"),
            Some(ParsedRequest::MethodNotAllowed)
        );
        assert_eq!(
            parse_http_request(b"GET bad-path HTTP/1.1\r\n\r\n"),
            Some(ParsedRequest::BadRequest)
        );
    }
}
