//! Unix control socket listener supporting both piped MCP hosts (`FirstLine::Pipe`)
//! and direct v1 NDJSON control clients (`FirstLine::V1`).

use super::dispatch::handle_request;
use super::{ControlError, Params};
use crate::core::Core;
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::pipe::FirstLine;
use agent_screen_mcp::{AppLink, serve};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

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

async fn accept_connection(stream: UnixStream, connection: u64, shared: Arc<Shared>) {
    let creds = stream.peer_cred().ok();
    if creds.as_ref().map(tokio::net::unix::UCred::uid) != Some(shared.uid) {
        tracing::warn!("control: refused connection {connection} from another user");
        return;
    }

    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let Some((asks, line)) = serve::read_first(&mut reader).await else {
        return;
    };
    match asks {
        FirstLine::Pipe(hello) => {
            tracing::info!(
                "control: pipe {} (parent {}) on connection {connection}",
                hello.client.pid,
                hello.parent_pid
            );
            let ledger = shared.ledger.clone();
            serve::serve_pipe(reader, writer, hello, ledger, |closed| {
                in_process_link(shared, closed)
            })
            .await;
        }
        FirstLine::Refused(reply) => {
            writer.write_all(&reply).await.ok();
        }
        FirstLine::V1 => {
            let closed = CancellationToken::new();
            serve_v1(reader, writer, Some(line), connection, shared, closed).await;
        }
    }
}

fn in_process_link(shared: Arc<Shared>, closed: CancellationToken) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host, (reader, writer)) = serve::in_process();
        let connection = shared.next_connection();
        tokio::spawn(serve_v1(
            reader,
            writer,
            None,
            connection,
            shared.clone(),
            closed.child_token(),
        ));
        host
    }))
}

/// A v1 connection and the requests it runs. Its end cancels `closed`, which
/// stops those requests before the core lets go of the connection.
struct Requests {
    shared: Arc<Shared>,
    connection: u64,
    closed: CancellationToken,
}

impl serve::App for Requests {
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    fn diagnostics(&self, result: &mut Value) {
        result["platform"] = json!("linux");
        result["displays"] = json!(self.shared.core.diagnostics_displays());
    }

    fn request(
        &self,
        method: String,
        params: Params,
        _: &CancellationToken,
    ) -> Option<impl Future<Output = Result<Params, Value>> + Send + 'static> {
        let core = self.shared.core.clone();
        let ledger = self.shared.ledger.clone();
        let connection = self.connection;
        Some(async move {
            handle_request(core, ledger, connection, &method, params)
                .await
                .map_err(ControlError::into_wire)
        })
    }

    fn ended(&self) {
        self.closed.cancel();
    }
}

async fn serve_v1<R, W>(
    reader: BufReader<R>,
    writer: W,
    first: Option<String>,
    connection: u64,
    shared: Arc<Shared>,
    closed: CancellationToken,
) where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let core = shared.core.clone();
    let requests = Requests {
        shared,
        connection,
        closed: closed.clone(),
    };
    serve::serve_v1(reader, writer, first, requests, closed, None).await;
    core.connection_closed(connection);
}
