//! Unix control socket listener supporting both piped MCP hosts (`FirstLine::Pipe`)
//! and direct v1 NDJSON control clients (`FirstLine::V1`).

use super::dispatch::handle_request;
use super::{ControlError, Reply};
use crate::core::Core;
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::line::{Line, read_capped};
use agent_screen_mcp::pipe::FirstLine;
use agent_screen_mcp::{AbortOnDrop, AppLink};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const FIRST_LINE_WITHIN: Duration = Duration::from_secs(10);
const FIRST_LINE_MAX: usize = 1 << 20;
const LINE_MAX: usize = 16 << 20;
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

struct Shared {
    core: Arc<Core>,
    ledger: Arc<Ledger>,
    next_conn: AtomicU64,
    uid: u32,
}

impl Shared {
    fn next_connection(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }
}

#[derive(Deserialize)]
struct RpcRequest {
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Bind the per-instance control socket (mode 0600) and serve until `shutdown` cancels.
pub(crate) async fn run(core: Arc<Core>, shutdown: CancellationToken) -> anyhow::Result<()> {
    let path = prepare_socket_path()?;
    if std::os::unix::net::UnixStream::connect(&path).is_ok() {
        anyhow::bail!(
            "another Agent Screen daemon is listening on {}",
            path.display()
        );
    }
    fs_err::remove_file(&path).ok();
    let listener = UnixListener::bind(&path)?;
    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

    let ledger = Arc::new(Ledger::persistent(crate::state::store()));

    // SAFETY: `getuid()` has no preconditions and always succeeds.
    let uid = unsafe { libc::getuid() };
    let shared = Arc::new(Shared {
        core,
        ledger,
        next_conn: AtomicU64::new(1),
        uid,
    });

    tracing::info!("control socket listening on {}", path.display());
    let mut tasks = JoinSet::new();

    loop {
        while tasks.try_join_next().is_some() {}
        tokio::select! {
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let conn = shared.next_connection();
                        let shared = shared.clone();
                        tasks.spawn(async move {
                            accept_connection(stream, conn, shared).await;
                        });
                    }
                    Err(error) => {
                        tracing::warn!("control accept failed: {error}");
                        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    }
                }
            }
        }
    }

    fs_err::remove_file(&path).ok();
    Ok(())
}

fn prepare_socket_path() -> anyhow::Result<PathBuf> {
    let path = agent_screen_mcp::endpoint::socket_path();
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
        fs_err::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).ok();
    }
    Ok(path)
}

struct UntilEnd<R> {
    inner: R,
    closed: CancellationToken,
}

impl<R: AsyncRead + Unpin> AsyncRead for UntilEnd<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        if let std::task::Poll::Ready(result) = &polled
            && (result.is_err() || (buf.filled().len() == before && buf.remaining() > 0))
        {
            self.closed.cancel();
        }
        polled
    }
}

async fn accept_connection(stream: UnixStream, connection: u64, shared: Arc<Shared>) {
    let creds = stream.peer_cred().ok();
    if creds.as_ref().map(tokio::net::unix::UCred::uid) != Some(shared.uid) {
        tracing::warn!("control: refused connection {connection} from another user");
        return;
    }

    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(
        FIRST_LINE_WITHIN,
        read_capped(&mut reader, &mut bytes, FIRST_LINE_MAX),
    )
    .await;
    if !matches!(read, Ok(Ok(Line::Read))) {
        return;
    }
    let first = String::from_utf8_lossy(&bytes).into_owned();
    match agent_screen_mcp::pipe::first_line(&first) {
        FirstLine::Pipe(hello) => {
            serve_pipe(reader, writer, hello, connection, shared).await;
        }
        FirstLine::Refused(reply) => {
            writer.write_all(&reply).await.ok();
        }
        FirstLine::V1 => {
            serve_v1(reader, writer, Some(first), connection, shared, None).await;
        }
    }
}

async fn serve_pipe(
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    hello: agent_screen_mcp::pipe::Hello,
    connection: u64,
    shared: Arc<Shared>,
) {
    tracing::info!(
        "control: pipe {} (parent {}) on connection {connection}",
        hello.client.pid,
        hello.parent_pid
    );
    if writer
        .write_all(&agent_screen_mcp::pipe::accept_line())
        .await
        .is_err()
    {
        return;
    }
    let closed = CancellationToken::new();
    let link = in_process_link(shared.clone(), closed.clone());
    let reader = UntilEnd {
        inner: reader,
        closed: closed.clone(),
    };
    let client = agent_screen_mcp::host::Client::piped(hello);
    let ledger = shared.ledger.clone();
    if let Err(error) = agent_screen_mcp::host::serve(reader, writer, client, link, ledger).await {
        tracing::info!("control: pipe {connection} ended: {error}");
    }
    closed.cancel();
}

fn in_process_link(shared: Arc<Shared>, closed: CancellationToken) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 20);
        let (app_writes, host_reads) = tokio::io::duplex(1 << 20);
        let connection = shared.next_connection();
        let shared = shared.clone();
        let closed = closed.clone();
        tokio::spawn(async move {
            serve_v1(
                BufReader::new(app_reads),
                app_writes,
                None,
                connection,
                shared,
                Some(closed),
            )
            .await;
        });
        (
            Box::new(host_reads) as agent_screen_mcp::endpoint::Reader,
            Box::new(host_writes) as agent_screen_mcp::endpoint::Writer,
        )
    }))
}

async fn serve_v1<R, W>(
    mut reader: BufReader<R>,
    mut writer: W,
    first: Option<String>,
    connection: u64,
    shared: Arc<Shared>,
    closed: Option<CancellationToken>,
) where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (lines_tx, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let _write_task = AbortOnDrop(tokio::spawn(async move {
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
        let line = if let Some(first_line) = pending.take() {
            first_line
        } else {
            let read = match closed.as_ref() {
                Some(tok) => tokio::select! {
                    biased;
                    () = tok.cancelled() => break,
                    r = read_capped(&mut reader, &mut bytes, LINE_MAX) => r,
                },
                None => read_capped(&mut reader, &mut bytes, LINE_MAX).await,
            };
            match read {
                Ok(Line::Read) => String::from_utf8_lossy(&bytes).into_owned(),
                Ok(Line::TooLong | Line::End) | Err(_) => break,
            }
        };

        let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        let Ok(RpcRequest { id, method, params }) = serde_json::from_value(Value::Object(raw))
        else {
            continue;
        };

        if let Some(mut reply) = agent_screen_mcp::diagnostics::control_reply(
            id.clone(),
            &method,
            env!("CARGO_PKG_VERSION"),
        ) {
            reply["result"]["platform"] = json!("linux");
            reply["result"]["displays"] = json!(shared.core.diagnostics_displays());
            let mut out = serde_json::to_vec(&reply).unwrap_or_default();
            out.push(b'\n');
            lines_tx.send(out).ok();
            continue;
        }

        let params = match params {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        while responders.try_join_next().is_some() {}
        let tx = lines_tx.clone();
        let core = shared.core.clone();
        let ledger = shared.ledger.clone();
        responders.spawn(async move {
            let reply = handle_request(core, ledger, connection, &method, params).await;
            let encoded = format_reply_line(&id, reply);
            tx.send(encoded).ok();
        });
    }

    responders.abort_all();
    while responders.join_next().await.is_some() {}
    shared.core.connection_closed(connection);
}

fn format_reply_line(id: &Value, reply: Reply) -> Vec<u8> {
    let payload = match reply {
        Ok(result) => json!({ "id": id, "result": Value::Object(result) }),
        Err(err) => json!({ "id": id, "error": err.into_wire() }),
    };
    let mut bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| {
        let fallback = ControlError::failed("failed to serialize reply");
        serde_json::to_vec(&json!({ "id": id, "error": fallback.into_wire() })).unwrap_or_default()
    });
    bytes.push(b'\n');
    bytes
}
