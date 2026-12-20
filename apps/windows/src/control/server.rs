//! Windows Named Pipe control server speaking the same wire protocol as `apps/macos`.
//!
//! Each pipe instance is created with `reject_remote_clients(true)` and a
//! current-user-only DACL (`win::pipe_security::OwnedSecurityDescriptor`).
//! The initial instance also sets `first_pipe_instance(true)` so a second app
//! instance cannot shadow or hijack the control endpoint.
//!
//! Protocol handling mirrors `apps/macos/src/control/server/mod.rs`:
//! - A connection whose first line is a v2 pipe hello (`method: "pipe"`) gets
//!   `accept_line()` and hands the stream to `agent_screen_mcp::host::serve`,
//!   which calls back into `WindowsCore` over an in-process duplex stream bound
//!   to the parent pipe connection ID.
//! - Any other connection is served directly as v1 NDJSON requests bound to its
//!   own connection ID.

use crate::core::{CoreError, WindowsCore};
use agent_screen_mcp::AppLink;
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::line::{Line, read_capped};
use agent_screen_mcp::pipe::FirstLine;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const FIRST_LINE_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_LINE_MAX: usize = 64 * 1024;
const REQUEST_LINE_MAX: usize = 4 * 1024 * 1024;

static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

fn next_connection_id() -> u64 {
    NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Deserialize)]
struct WireRequest {
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Map<String, Value>,
}

/// Tracks in-process v2 sub-stream workers and atomically closes admission on disconnect
/// so no late worker can spawn after cleanup drains and joins the pool.
#[derive(Default)]
struct WorkerPool {
    closed: bool,
    handles: Vec<JoinHandle<()>>,
}

/// Releases all displays owned by `connection` when the control stream ends,
/// even if the connection future is cancelled abruptly before normal cleanup completes.
struct ConnectionCleanup {
    core: Arc<WindowsCore>,
    connection: u64,
    closed: Option<CancellationToken>,
    workers: Option<Arc<Mutex<WorkerPool>>>,
    draining: Vec<JoinHandle<()>>,
    finished: bool,
}

impl ConnectionCleanup {
    fn close_and_drain(&mut self) {
        if let Some(workers) = &self.workers {
            let mut pool = workers.lock();
            pool.closed = true;
            self.draining.append(&mut pool.handles);
        }
        if let Some(token) = &self.closed {
            token.cancel();
        }
        self.core.release_connection(self.connection);
    }

    async fn finish(&mut self) {
        self.close_and_drain();
        // Await `&mut JoinHandle` before popping so cancellation mid-join keeps
        // the in-flight handle in `self.draining` for `Drop` to hand to a reaper.
        while let Some(handle) = self.draining.last_mut() {
            handle.await.ok();
            self.draining.pop();
        }
        self.core.release_connection(self.connection);
        self.core.finish_connection_cleanup(self.connection);
        self.finished = true;
    }
}

impl Drop for ConnectionCleanup {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.close_and_drain();
        let handles = std::mem::take(&mut self.draining);
        if handles.is_empty() {
            self.core.finish_connection_cleanup(self.connection);
            return;
        }
        let core = Arc::clone(&self.core);
        let connection = self.connection;
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                for handle in handles {
                    handle.await.ok();
                }
                core.release_connection(connection);
                core.finish_connection_cleanup(connection);
            });
        } else {
            for handle in &handles {
                handle.abort();
            }
            core.release_connection(connection);
            if handles.iter().all(JoinHandle::is_finished) {
                core.finish_connection_cleanup(connection);
            }
        }
    }
}

/// Serve one stream (a Named Pipe client or an in-process duplex channel) using
/// the v2 pipe hello / v1 NDJSON framing protocol.
pub async fn serve_connection<R, W>(
    reader: R,
    mut writer: W,
    core: Arc<WindowsCore>,
    ledger: Arc<Ledger>,
    shutdown: CancellationToken,
) where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let connection = next_connection_id();
    let closed = shutdown.child_token();
    let workers = Arc::new(Mutex::new(WorkerPool::default()));
    let mut cleanup = ConnectionCleanup {
        core: Arc::clone(&core),
        connection,
        closed: Some(closed.clone()),
        workers: Some(Arc::clone(&workers)),
        draining: Vec::new(),
        finished: false,
    };
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(
        FIRST_LINE_TIMEOUT,
        read_capped(&mut reader, &mut bytes, FIRST_LINE_MAX),
    )
    .await;
    let Ok(Ok(Line::Read)) = read else {
        cleanup.finish().await;
        return;
    };
    let first = String::from_utf8_lossy(&bytes).into_owned();
    match agent_screen_mcp::pipe::first_line(&first) {
        FirstLine::Pipe(hello) => {
            if writer
                .write_all(&agent_screen_mcp::pipe::accept_line())
                .await
                .is_err()
            {
                cleanup.finish().await;
                return;
            }
            let link = in_process_link(
                Arc::clone(&core),
                closed.clone(),
                connection,
                Arc::clone(&workers),
            );
            let client = agent_screen_mcp::host::Client::piped(hello);
            tokio::select! {
                () = shutdown.cancelled() => {}
                res = agent_screen_mcp::host::serve(reader, writer, client, link, ledger) => {
                    if let Err(err) = res {
                        tracing::info!("control: pipe ended: {err}");
                    }
                }
            }
            cleanup.finish().await;
        }
        FirstLine::Refused(reply) => {
            writer.write_all(&reply).await.ok();
            cleanup.finish().await;
        }
        FirstLine::V1 => {
            serve_v1(
                reader,
                writer,
                Some(first),
                Arc::clone(&core),
                connection,
                shutdown,
            )
            .await;
            cleanup.finish().await;
        }
    }
}

fn in_process_link(
    core: Arc<WindowsCore>,
    closed: CancellationToken,
    connection: u64,
    workers: Arc<Mutex<WorkerPool>>,
) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 20);
        let (app_writes, host_reads) = tokio::io::duplex(1 << 20);
        let mut pool = workers.lock();
        if pool.closed {
            // Connection is already tearing down: drop server ends for immediate EOF
            // without spawning any late worker.
            return (Box::new(host_reads), Box::new(host_writes));
        }
        pool.handles.retain(|h| !h.is_finished());
        let core = core.clone();
        let closed = closed.clone();
        let handle = tokio::spawn(async move {
            serve_v1(
                BufReader::new(app_reads),
                app_writes,
                None,
                core,
                connection,
                closed,
            )
            .await;
        });
        pool.handles.push(handle);
        (Box::new(host_reads), Box::new(host_writes))
    }))
}

async fn serve_v1<R, W>(
    mut reader: BufReader<R>,
    mut writer: W,
    pending_first: Option<String>,
    core: Arc<WindowsCore>,
    connection: u64,
    shutdown: CancellationToken,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if let Some(line) = pending_first
        && !handle_v1_line(&line, &core, connection, &mut writer).await
    {
        return;
    }
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let step = tokio::select! {
            () = shutdown.cancelled() => break,
            res = read_capped(&mut reader, &mut buf, REQUEST_LINE_MAX) => res,
        };
        match step {
            Ok(Line::Read) => {
                let line = String::from_utf8_lossy(&buf);
                if !handle_v1_line(&line, &core, connection, &mut writer).await {
                    break;
                }
            }
            Ok(Line::End) => break,
            Ok(Line::TooLong) => {
                let reply = json!({
                    "id": Value::Null,
                    "error": CoreError::invalid("request line exceeds 4 MiB limit").into_wire(),
                });
                write_json_line(&mut writer, &reply).await.ok();
                break;
            }
            Err(_) => break,
        }
    }
}

async fn handle_v1_line<W: AsyncWrite + Unpin>(
    line: &str,
    core: &Arc<WindowsCore>,
    connection: u64,
    writer: &mut W,
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    let reply = match serde_json::from_str::<WireRequest>(trimmed) {
        Ok(req) => match core.dispatch(connection, &req.method, &req.params) {
            Ok(result) => json!({ "id": req.id, "result": Value::Object(result) }),
            Err(err) => json!({ "id": req.id, "error": err.into_wire() }),
        },
        Err(err) => json!({
            "id": Value::Null,
            "error": CoreError::invalid(format!("malformed JSON request: {err}")).into_wire(),
        }),
    };
    write_json_line(writer, &reply).await.is_ok()
}

async fn write_json_line<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) -> io::Result<()> {
    let mut encoded = serde_json::to_vec(value).map_err(io::Error::other)?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await
}

/// Listen on `pipe_name` (e.g. `\\.\pipe\agent-screen`) with a current-user-only DACL
/// and serve concurrent v1/v2 clients until `shutdown` is cancelled.
pub async fn run_named_pipe_server(
    pipe_name: String,
    core: Arc<WindowsCore>,
    shutdown: CancellationToken,
) -> io::Result<()> {
    run_named_pipe_server_with_ready(pipe_name, core, shutdown, None).await
}

/// Listen on `pipe_name` and signal `ready` once the first pipe instance is bound
/// (or immediately with the bind error if another daemon/UI already owns the pipe).
#[cfg(windows)]
pub async fn run_named_pipe_server_with_ready(
    pipe_name: String,
    core: Arc<WindowsCore>,
    shutdown: CancellationToken,
    ready: Option<std::sync::mpsc::Sender<io::Result<()>>>,
) -> io::Result<()> {
    use crate::win::pipe_security::{OwnedSecurityDescriptor, client_process_id};
    use std::os::windows::io::AsHandle as _;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    let notify_err = |ready: &Option<std::sync::mpsc::Sender<io::Result<()>>>, err: &io::Error| {
        if let Some(tx) = ready {
            tx.send(Err(io::Error::new(err.kind(), err.to_string())))
                .ok();
        }
    };

    let descriptor = match OwnedSecurityDescriptor::current_user_only() {
        Ok(desc) => Arc::new(desc),
        Err(err) => {
            notify_err(&ready, &err);
            return Err(err);
        }
    };
    let ledger = Arc::new(Ledger::default());

    let create_instance = |first: bool| -> io::Result<NamedPipeServer> {
        let mut sa = descriptor.security_attributes();
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first)
            .reject_remote_clients(true)
            .in_buffer_size(64 * 1024)
            .out_buffer_size(64 * 1024);
        // SAFETY: `sa` points to `descriptor`'s valid self-relative `SECURITY_DESCRIPTOR`
        // for the synchronous `CreateNamedPipeW` call inside `create_with_security_attributes_raw`.
        unsafe { opts.create_with_security_attributes_raw(&pipe_name, (&raw mut sa).cast()) }
    };

    let mut server = match create_instance(true) {
        Ok(srv) => {
            if let Some(tx) = ready {
                tx.send(Ok(())).ok();
            }
            srv
        }
        Err(err) => {
            notify_err(&ready, &err);
            return Err(err);
        }
    };
    loop {
        let connected = tokio::select! {
            () = shutdown.cancelled() => break,
            res = server.connect() => res,
        };
        if let Err(err) = connected {
            tracing::warn!("control: named pipe accept error: {err}");
            match create_instance(false) {
                Ok(next) => {
                    server = next;
                    continue;
                }
                Err(next_err) => {
                    shutdown.cancel();
                    return Err(next_err);
                }
            }
        }
        let peer_pid = client_process_id(server.as_handle()).ok();
        tracing::debug!("control: accepted named pipe connection from pid {peer_pid:?}");
        let connected_pipe = server;
        match create_instance(false) {
            Ok(next) => server = next,
            Err(next_err) => {
                shutdown.cancel();
                return Err(next_err);
            }
        }

        let core = core.clone();
        let ledger = ledger.clone();
        let conn_shutdown = shutdown.child_token();
        tokio::spawn(async move {
            let (reader, writer) = tokio::io::split(connected_pipe);
            serve_connection(reader, writer, core, ledger, conn_shutdown).await;
        });
    }
    Ok(())
}

/// Listen on `pipe_name` (non-Windows stub that reports unsupported immediately).
#[cfg(not(windows))]
pub async fn run_named_pipe_server_with_ready(
    _pipe_name: String,
    _core: Arc<WindowsCore>,
    _shutdown: CancellationToken,
    ready: Option<std::sync::mpsc::Sender<io::Result<()>>>,
) -> io::Result<()> {
    let msg = "Windows Named Pipe server is only available on Windows";
    if let Some(tx) = ready {
        tx.send(Err(io::Error::new(io::ErrorKind::Unsupported, msg)))
            .ok();
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, msg))
}

#[cfg(test)]
#[path = "server_semantic_tests.rs"]
mod semantic_tests;

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
