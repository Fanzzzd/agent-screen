//! Web Preview's HTTP, read-only by construction (ADR 0019): the one request
//! a connection may make, and the responses. Which frames a display gives is
//! each platform's app's.

use agent_screen_model::web_preview::PAGE_CSP;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_REQUEST_BYTES: usize = 8192;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a reader may take to take one response or one frame.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// What a preview's stream starts with, before its first [`mjpeg_part`].
pub const STREAM_HEAD: &[u8] = b"HTTP/1.1 200 OK\r\n\
Content-Type: multipart/x-mixed-replace; boundary=frame\r\n\
Cache-Control: no-store, no-cache, must-revalidate\r\n\
Pragma: no-cache\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n\
--frame\r\n";

#[derive(Debug, PartialEq, Eq)]
enum Request<'a> {
    Get(&'a str),
    MethodNotAllowed,
    Malformed,
}

fn parse(buf: &[u8]) -> Option<Request<'_>> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let mut parts = head.lines().next()?.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Some(Request::Malformed);
    }
    if method != "GET" {
        return Some(Request::MethodNotAllowed);
    }
    Some(Request::Get(target))
}

async fn read_head(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::with_capacity(1024);
    let read = async {
        loop {
            if stream.read_buf(&mut buf).await? == 0 {
                return Ok(None);
            }
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST_BYTES {
                return Ok(Some(buf));
            }
        }
    };
    tokio::time::timeout(HEADER_READ_TIMEOUT, read)
        .await
        .unwrap_or(Ok(None))
}

/// The path a new connection asks for. None when it asked for nothing this
/// serves, which has been answered.
pub async fn read_target(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let Some(head) = read_head(stream).await? else {
        return Ok(None);
    };
    let (status, body) = match parse(&head) {
        Some(Request::Get(target)) => return Ok(Some(target.to_owned())),
        Some(Request::MethodNotAllowed) => (
            "405 Method Not Allowed\r\nAllow: GET",
            "method not allowed\n",
        ),
        Some(Request::Malformed) | None => ("400 Bad Request", "bad request\n"),
    };
    let kind = "text/plain; charset=utf-8";
    respond(stream, status, kind, body.as_bytes()).await?;
    Ok(None)
}

async fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = response_head(status, content_type, body.len());
    let write = async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.flush().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, write)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "write timed out"))?
}

fn response_head(status: &str, content_type: &str, length: usize) -> String {
    format!(
        "HTTP/1.1 {status}\r\n\
Content-Type: {content_type}\r\n\
Content-Length: {length}\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\
\r\n"
    )
}

fn html() -> String {
    format!("text/html; charset=utf-8\r\nContent-Security-Policy: {PAGE_CSP}")
}

/// Answer with `web_preview::render_page`'s page.
pub async fn page(stream: &mut TcpStream, body: &str) -> io::Result<()> {
    respond(stream, "200 OK", &html(), body.as_bytes()).await
}

/// Answer with `web_preview::render_not_found`'s page: the one 404 for every
/// unknown, malformed or expired token and every unknown path (ADR 0019).
pub async fn not_found(stream: &mut TcpStream, body: &str) -> io::Result<()> {
    respond(stream, "404 Not Found", &html(), body.as_bytes()).await
}

pub async fn jpeg(stream: &mut TcpStream, picture: &[u8]) -> io::Result<()> {
    respond(stream, "200 OK", "image/jpeg", picture).await
}

/// One frame of a stream, with the boundary that ends it.
pub fn mjpeg_part(jpeg: &[u8]) -> Vec<u8> {
    let length = jpeg.len();
    let mut part =
        format!("Content-Type: image/jpeg\r\nContent-Length: {length}\r\n\r\n").into_bytes();
    part.extend_from_slice(jpeg);
    part.extend_from_slice(b"\r\n--frame\r\n");
    part
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_a_get_of_a_path_or_refused() {
        assert_eq!(
            parse(b"GET /d/abc/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            Some(Request::Get("/d/abc/stream"))
        );
        assert_eq!(
            parse(b"POST /d/abc HTTP/1.1\r\n\r\n"),
            Some(Request::MethodNotAllowed)
        );
        assert_eq!(
            parse(b"GET not-a-path HTTP/1.1\r\n\r\n"),
            Some(Request::Malformed)
        );
        assert_eq!(parse(b"GET /incomplete"), None);
    }

    #[test]
    fn a_part_has_its_length_and_ends_with_the_boundary() {
        assert_eq!(
            mjpeg_part(&[0xff, 0xd8, 0xff, 0xd9]),
            b"Content-Type: image/jpeg\r\nContent-Length: 4\r\n\r\n\xff\xd8\xff\xd9\r\n--frame\r\n"
        );
    }

    #[test]
    fn a_page_carries_its_security_policy() {
        assert_eq!(
            response_head("200 OK", &html(), 512),
            format!(
                "HTTP/1.1 200 OK\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Security-Policy: {PAGE_CSP}\r\n\
Content-Length: 512\r\n\
Cache-Control: no-store\r\n\
X-Content-Type-Options: nosniff\r\n\
Connection: close\r\n\r\n"
            )
        );
    }
}
