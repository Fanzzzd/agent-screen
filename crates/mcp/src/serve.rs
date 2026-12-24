//! The app's end of a control connection: what its first line asks for, a
//! pipe's MCP host, and v1 requests. Each platform's app brings the socket,
//! the peer check and an [`App`].

use crate::control::{AbortOnDrop, AppLink};
use crate::endpoint::{Reader, Writer};
use crate::ledger::Ledger;
use crate::line::{Line, read_capped};
use crate::pipe::{FirstLine, Hello, accept_line, first_line, reply_line};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, ReadBuf,
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// How long a new connection may take to send its first line, and how long
/// that line may be: a pipe's hello or a v1 request.
const FIRST_LINE_WITHIN: Duration = Duration::from_secs(10);
const FIRST_LINE_MAX: usize = 1 << 20;
/// The longest v1 request line.
const LINE_MAX: usize = 16 << 20;
/// What an in-process stream holds before its writer waits.
const STREAM_BUFFER: usize = 1 << 20;

/// A connection's first line and what it asks for. None from a peer that
/// says nothing in time, or sends a line with no end: it must not hold its
/// task and descriptor for good (#288).
pub async fn read_first<R: AsyncBufRead + Unpin>(reader: &mut R) -> Option<(FirstLine, String)> {
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(
        FIRST_LINE_WITHIN,
        read_capped(reader, &mut bytes, FIRST_LINE_MAX),
    )
    .await;
    if !matches!(read, Ok(Ok(Line::Read))) {
        tracing::debug!("control: no first line: {read:?}");
        return None;
    }
    let line = String::from_utf8_lossy(&bytes).into_owned();
    Some((first_line(&line), line))
}

/// Accept a pipe and serve its MCP client until it leaves. `link` gives the
/// host's way into the app; the token it gets is cancelled when the pipe
/// ends, whatever calls the host still holds, so the session's Disconnect
/// Grace starts then.
pub async fn serve_pipe<R, W>(
    reader: R,
    mut writer: W,
    hello: Hello,
    ledger: Arc<Ledger>,
    link: impl FnOnce(CancellationToken) -> AppLink,
) where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    if writer.write_all(&accept_line()).await.is_err() {
        return;
    }
    let closed = CancellationToken::new();
    let _closes = closed.clone().drop_guard();
    let link = link(closed.clone());
    let reader = UntilEnd {
        inner: reader,
        closed,
    };
    let client = crate::host::Client::piped(hello);
    if let Err(error) = crate::host::serve(reader, writer, client, link, ledger).await {
        tracing::info!("control: pipe ended: {error}");
    }
}

/// Cancels `closed` as soon as the reader ends, before the MCP host has
/// finished with its calls.
struct UntilEnd<R> {
    inner: R,
    closed: CancellationToken,
}

impl<R: AsyncRead + Unpin> AsyncRead for UntilEnd<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(result) = &polled
            && (result.is_err() || (buf.filled().len() == before && buf.remaining() > 0))
        {
            self.closed.cancel();
        }
        polled
    }
}

/// An in-process connection: the host's ends, then the app's. One stream
/// each way, so either side's writer going away is the other's end of input.
pub fn in_process() -> ((Reader, Writer), (BufReader<DuplexStream>, DuplexStream)) {
    let (host_writes, app_reads) = tokio::io::duplex(STREAM_BUFFER);
    let (app_writes, host_reads) = tokio::io::duplex(STREAM_BUFFER);
    (
        (Box::new(host_reads), Box::new(host_writes)),
        (BufReader::new(app_reads), app_writes),
    )
}

/// What answers one v1 connection's requests.
pub trait App {
    /// The app's version, for `getDiagnostics`.
    const VERSION: &'static str;

    /// Add the platform's own fields to a `getDiagnostics` result. It runs on
    /// the connection's task, so it touches no main thread.
    fn diagnostics(&self, result: &mut Value);

    /// Start a request; the future's error is the wire's `error` object.
    /// None when the app no longer takes requests, which ends the connection.
    fn request(
        &self,
        method: String,
        params: Map<String, Value>,
        input_wait: &CancellationToken,
    ) -> Option<impl Future<Output = Result<Map<String, Value>, Value>> + Send + 'static>;

    /// The connection reads no more requests. It runs before the replies
    /// still pending are written or dropped.
    fn ended(&self) {}
}

#[derive(Deserialize)]
struct Request {
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Serve a v1 connection: app-level NDJSON requests, from a v1 MCP process or
/// an MCP host in this app. A line that isn't a request with an id is skipped.
/// `first` is its first line, already read. It ends
/// at the reader's end, or when `closed` is cancelled, which also drops the
/// replies still pending. With an `input_wait` the stream is one call's own:
/// its end cancels the wait and drops its replies too.
pub async fn serve_v1<R, W, A: App>(
    mut reader: R,
    mut writer: W,
    first: Option<String>,
    app: A,
    closed: CancellationToken,
    input_wait: Option<CancellationToken>,
) where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let disposable = input_wait.is_some();
    let wait = input_wait.unwrap_or_default();
    // Replies are written in the order they finish, from one task.
    let (lines, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut write_task = AbortOnDrop(tokio::spawn(async move {
        while let Some(line) = outgoing.recv().await {
            if writer.write_all(&line).await.is_err() {
                break;
            }
        }
    }));
    let mut responders = JoinSet::new();
    let mut pending = first;
    let mut bytes = Vec::new();
    loop {
        let line = if let Some(first) = pending.take() {
            first
        } else {
            // The close first: a call still running after the pipe ended may
            // open a connection and send at once, and the app must not serve
            // it.
            let read = tokio::select! {
                biased;
                () = closed.cancelled() => break,
                read = read_capped(&mut reader, &mut bytes, LINE_MAX) => read,
            };
            match read {
                Ok(Line::Read) => {}
                Ok(Line::TooLong) => {
                    tracing::warn!("control: a line over {LINE_MAX} bytes; closing its connection");
                    break;
                }
                Ok(Line::End) | Err(_) => break,
            }
            String::from_utf8_lossy(&bytes).into_owned()
        };
        // `Request` alone would also read a JSON array.
        let Ok(Value::Object(raw)) = serde_json::from_str(line.trim_end()) else {
            continue;
        };
        let Ok(Request { id, method, params }) = serde_json::from_value(Value::Object(raw)) else {
            continue;
        };
        // Diagnostics never registers a session.
        if let Some(mut reply) = crate::diagnostics::control_reply(id.clone(), &method, A::VERSION)
        {
            app.diagnostics(&mut reply["result"]);
            // The writer ends first when the connection drops.
            lines.send(reply_line(&reply)).ok();
            continue;
        }
        if disposable && wait.is_cancelled() {
            break;
        }
        let params = match params {
            Value::Object(params) => params,
            _ => Map::new(),
        };
        let Some(answer) = app.request(method, params, &wait) else {
            break;
        };
        while responders.try_join_next().is_some() {}
        let lines = lines.clone();
        responders.spawn(async move {
            let reply = match answer.await {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(error) => json!({ "id": id, "error": error }),
            };
            lines.send(reply_line(&reply)).ok();
        });
    }
    wait.cancel();
    app.ended();
    drop(lines);
    // Release the read half before draining pending responders so a
    // disconnected client's descriptor is not pinned by a slow reply.
    drop(reader);
    if disposable || closed.is_cancelled() {
        // Its MCP host is gone: nobody reads the replies still pending.
        responders.abort_all();
        write_task.0.abort();
    }
    while responders.join_next().await.is_some() {}
    // An aborted writer reports itself cancelled.
    (&mut write_task.0).await.ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    struct Echo;

    impl App for Echo {
        const VERSION: &'static str = "1";

        fn diagnostics(&self, _: &mut Value) {}

        fn request(
            &self,
            method: String,
            _: Map<String, Value>,
            _: &CancellationToken,
        ) -> Option<impl Future<Output = Result<Map<String, Value>, Value>> + Send + 'static>
        {
            Some(async move {
                tokio::task::yield_now().await;
                Err(json!(method))
            })
        }
    }

    #[tokio::test]
    async fn only_requests_with_an_id_run_and_a_half_closed_client_gets_its_replies() {
        let ((mut replies, mut requests), (reader, writer)) = in_process();
        let closed = CancellationToken::new();
        tokio::spawn(serve_v1(reader, writer, None, Echo, closed, None));
        for line in [
            "not json",
            r#"[1, "array", {}]"#,
            r#"{"method":"endDisplay","params":{"displayId":7}}"#,
            r#"{"id":3,"method":"ping"}"#,
        ] {
            requests
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }
        drop(requests);
        let mut read = String::new();
        replies.read_to_string(&mut read).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&read).unwrap(),
            json!({ "id": 3, "error": "ping" })
        );
    }
}
