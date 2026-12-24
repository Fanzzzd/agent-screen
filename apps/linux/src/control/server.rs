//! Unix control socket listener supporting both piped MCP hosts (`FirstLine::Pipe`)
//! and direct v1 NDJSON control clients (`FirstLine::V1`).

use super::dispatch::handle_request;
use super::{ControlError, Params};
use crate::core::Core;
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::pipe::FirstLine;
use agent_screen_mcp::{AppLink, serve};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

pub(super) struct Shared {
    core: Arc<Core>,
    ledger: Arc<Ledger>,
    next_conn: AtomicU64,
    uid: u32,
}

impl Shared {
    pub(super) fn new(core: Arc<Core>, ledger: Arc<Ledger>) -> Arc<Self> {
        // SAFETY: `getuid()` has no preconditions and always succeeds.
        let uid = unsafe { libc::getuid() };
        Arc::new(Self {
            core,
            ledger,
            next_conn: AtomicU64::new(1),
            uid,
        })
    }

    fn next_connection(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }
}

/// A session's connection, as the core knows it. Its stream and the streams
/// of its input calls share it. The core lets go of it once all of them have
/// ended, so that no request still running can take it up again.
struct Connection {
    shared: Arc<Shared>,
    id: u64,
    /// The session's stream ended, which ends its input calls too.
    closed: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.core.connection_closed(self.id);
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
    let shared = Shared::new(core, ledger);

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
            let connection = Arc::new(Connection {
                shared,
                id: connection,
                closed: CancellationToken::new(),
            });
            serve_v1(reader, writer, Some(line), connection, None).await;
        }
    }
}

/// The MCP host's way into the app: its session's stream, and one stream for
/// each input call, whose end cancels that call alone.
pub(super) fn in_process_link(shared: Arc<Shared>, closed: CancellationToken) -> AppLink {
    let current = Mutex::new(Weak::new());
    AppLink::Session(Arc::new(move |input_wait| {
        let (host, (reader, writer)) = serve::in_process();
        let connection = if input_wait.is_none() {
            let session = Arc::new(Connection {
                shared: shared.clone(),
                id: shared.next_connection(),
                closed: closed.child_token(),
            });
            *current.lock() = Arc::downgrade(&session);
            Some(session)
        } else {
            current.lock().upgrade()
        };
        // An input call without its session finds its stream closed.
        if let Some(connection) = connection {
            tokio::spawn(serve_v1(reader, writer, None, connection, input_wait));
        }
        host
    }))
}

/// One stream's requests.
struct Requests {
    connection: Arc<Connection>,
    /// The stream is its session's own, not one input call's.
    session: bool,
}

impl serve::App for Requests {
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    fn diagnostics(&self, result: &mut Value) {
        result["platform"] = json!("linux");
        result["displays"] = json!(self.connection.shared.core.diagnostics_displays());
    }

    fn request(
        &self,
        method: String,
        params: Params,
        input_wait: &CancellationToken,
    ) -> Option<impl Future<Output = Result<Params, Value>> + Send + 'static> {
        let core = self.connection.shared.core.clone();
        let ledger = self.connection.shared.ledger.clone();
        let connection = self.connection.id;
        let input_wait = input_wait.clone();
        Some(async move {
            // Dropping the request drops its input, which the input thread
            // then stops, letting go of any key or button it pressed. The
            // cancellation comes first: a request that ends at the same time
            // must not keep a button down for a caller who hears otherwise.
            let reply = tokio::select! {
                biased;
                () = input_wait.cancelled() => Err(ControlError::cancelled()),
                reply = handle_request(core, ledger, connection, &method, params) => reply,
            };
            reply.map_err(ControlError::into_wire)
        })
    }

    fn ended(&self) {
        if self.session {
            self.connection.closed.cancel();
        }
    }
}

/// Serve one stream of `connection`. With an `input_wait` it is one input
/// call's own.
async fn serve_v1<R, W>(
    reader: BufReader<R>,
    writer: W,
    first: Option<String>,
    connection: Arc<Connection>,
    input_wait: Option<CancellationToken>,
) where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let closed = connection.closed.clone();
    let requests = Requests {
        connection,
        session: input_wait.is_none(),
    };
    serve::serve_v1(reader, writer, first, requests, closed, input_wait).await;
}
