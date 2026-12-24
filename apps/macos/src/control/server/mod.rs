//! Local control channel: newline-delimited JSON over a Unix socket that
//! only the current user can open (mode 0600).
//!
//! A connection whose first line is a pipe's hello carries MCP JSON-RPC
//! from then on, served by an MCP host on this thread (ADR 0021). Any
//! other connection is v1: app-level requests, from an MCP process older
//! than the pipe or from an MCP host here, in process.
//!
//!     → {"id": 1, "method": "createDisplay", "params": {...}}
//!     ← {"id": 1, "result": {...}}
//!     ← {"id": 1, "error": {"code": "not_found", "message": "..."}}
//!
//! Requests on one connection may complete out of order; match them by id.
//! The socket runs on its own thread; requests go to the main thread as
//! `Event`s and replies come back through a oneshot channel.

use agent_screen_mcp::ledger::{Kept, Ledger};
use agent_screen_mcp::line::{Line, read_capped};
use agent_screen_mcp::pipe::FirstLine;
use agent_screen_mcp::{AbortOnDrop, AppLink};
use futures::channel::{mpsc, oneshot};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

pub(crate) mod cast;

/// A request the app refused or could not serve.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub(crate) struct ControlError {
    pub code: &'static str,
    pub message: String,
    /// For `front_blocked`: the app whose front state refused the action,
    /// its pid and name, for the queue (`super::front_queue`).
    pub blocked: Option<Box<(i32, String)>>,
    /// For `input_pending`: structured shared Input Queue summary across sessions (#412).
    pub queue: Option<Vec<Value>>,
    /// The `turns` entries and their note the reply carries (ADR 0030), as
    /// on a result, so the MCP side hears an error's turn news too (#542).
    pub turns: Vec<agent_screen_model::window_turn::Entry>,
    /// Whether any of the action's input went out before the error, for
    /// the Input Queue's status. None when that is not known.
    pub sent: Option<bool>,
}

impl ControlError {
    /// The `error` object of a reply on the wire.
    pub(in crate::control) fn into_wire(self) -> Value {
        // front_blocked is internal: a click, type or key call queues it.
        // Any other call that meets it just failed.
        let (code, current_run) = match self.code {
            "front_blocked" => ("failed", false),
            Self::ENDED_CURRENT_SESSION => ("ended", true),
            code => (code, false),
        };
        let mut err = json!({ "code": code, "message": self.message });
        if current_run {
            err["currentRun"] = json!(true);
        }
        if let Some(queue) = self.queue {
            err["queue"] = json!(queue);
        }
        if !self.turns.is_empty() {
            err["turns"] = agent_screen_model::window_turn::value(&self.turns);
            if let Some(note) = agent_screen_model::window_turn::notes(&self.turns) {
                err["turnsNote"] = json!(note);
            }
        }
        err
    }

    /// Internal `code` for an `ended` reply known by the current running app
    /// to apply to the calling session (its own display or closed by the user).
    /// Serialized on the wire as `"code": "ended", "currentRun": true`.
    const ENDED_CURRENT_SESSION: &'static str = "ended_current_session";

    pub(crate) fn with_code(code: &'static str, m: impl Into<String>) -> Self {
        Self {
            code,
            message: m.into(),
            blocked: None,
            queue: None,
            turns: Vec::new(),
            sent: None,
        }
    }

    pub(crate) fn with_sent(mut self, sent: bool) -> Self {
        self.sent = Some(sent);
        self
    }

    /// For an error on a path that ends before any input, unless it says
    /// what went out itself.
    pub(crate) fn before_input(mut self) -> Self {
        self.sent.get_or_insert(false);
        self
    }

    pub(crate) fn input_pending(m: impl Into<String>, queue: Option<Vec<Value>>) -> Self {
        Self {
            code: "input_pending",
            message: m.into(),
            blocked: None,
            queue,
            turns: Vec::new(),
            sent: None,
        }
    }

    pub(crate) fn invalid(m: impl Into<String>) -> Self {
        Self::with_code("invalid", m)
    }
    pub(crate) fn not_found(m: impl Into<String>) -> Self {
        Self::with_code("not_found", m)
    }
    /// The window the call names is the display's and still open, but
    /// shows nowhere: minimized, of a hidden app, or on another Space.
    pub(crate) fn off_screen(m: impl Into<String>) -> Self {
        Self::with_code("off_screen", m)
    }
    pub(crate) fn ended_for(m: impl Into<String>, current_session: bool) -> Self {
        Self::with_code(
            if current_session {
                Self::ENDED_CURRENT_SESSION
            } else {
                "ended"
            },
            m,
        )
    }
    /// Refused only because the user's window of the target app has
    /// focus, before anything was sent: `front_queue` queues the action.
    /// Never sent to an agent with this code.
    pub(crate) fn front_blocked(m: impl Into<String>) -> Self {
        Self::with_code("front_blocked", m).with_sent(false)
    }
    pub(crate) fn takeover(m: impl Into<String>) -> Self {
        Self::with_code("takeover", m)
    }
    /// Another display's App Turn at the app kept the input out, and
    /// nothing was sent (ADR 0030).
    pub(crate) fn app_busy(m: impl Into<String>) -> Self {
        Self::with_code("app_busy", m).with_sent(false)
    }
    pub(crate) fn failed(m: impl Into<String>) -> Self {
        Self::with_code("failed", m)
    }
}

pub(crate) type Reply = Result<Map<String, Value>, ControlError>;

tokio::task_local! {
    pub(crate) static INPUT_WAIT: CancellationToken;
}

pub(crate) enum Event {
    Request {
        connection: u64,
        method: String,
        params: Map<String, Value>,
        reply: oneshot::Sender<Reply>,
        input_wait: CancellationToken,
    },
    Closed {
        connection: u64,
    },
}

pub(crate) fn socket_path() -> PathBuf {
    let path = agent_screen_mcp::endpoint::socket_path();
    if let Some(base) = path.parent()
        && let Err(e) = fs_err::create_dir_all(base)
            .and_then(|()| fs_err::set_permissions(base, std::fs::Permissions::from_mode(0o700)))
    {
        tracing::warn!("control: couldn't prepare {}: {e}", base.display());
    }
    path
}

/// A socket peer that sent a first line: a pipe's hello, or anything else,
/// taken as a v1 request. A peer that sends nothing, as another launch of
/// the app checking the socket, is never one. Being a peer doesn't get a
/// process ended: the sweep's checks of its parent, command line and pid
/// version do the protecting.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Peer {
    pid: i32,
    /// Its pid version when it connected, from its audit token.
    version: Option<u32>,
}

/// What the orphan sweep asks macOS about a process, and how it ends one.
/// Tests give their own.
trait Processes: Send + Sync {
    fn parent(&self, pid: i32) -> Option<i32>;
    fn executable(&self, pid: i32) -> Option<PathBuf>;
    fn arguments(&self, pid: i32) -> Option<Vec<String>>;
    /// The pid version of the process that has `pid` now.
    fn version(&self, pid: i32) -> Option<u32>;
    fn terminate(&self, pid: i32) -> bool;
}

struct Mac;

impl Processes for Mac {
    fn parent(&self, pid: i32) -> Option<i32> {
        crate::mac::app::parent_pid(pid)
    }
    fn executable(&self, pid: i32) -> Option<PathBuf> {
        crate::mac::app::process_path(pid)
    }
    fn arguments(&self, pid: i32) -> Option<Vec<String>> {
        crate::mac::app::arguments(pid)
    }
    fn version(&self, pid: i32) -> Option<u32> {
        crate::mac::app::pid_version(pid)
    }
    fn terminate(&self, pid: i32) -> bool {
        // SAFETY: a signal to one pid, checked to be the peer's process.
        unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
    }
}

/// What every connection's task shares: where requests go, the next
/// connection id, the MCP peers for the orphan sweep, and the display
/// ledger the MCP hosts share.
struct Shared {
    events: mpsc::UnboundedSender<Event>,
    next: AtomicU64,
    peers: Mutex<HashMap<u64, Peer>>,
    ledger: Arc<Ledger>,
    processes: Box<dyn Processes>,
    /// The app's pid, which the sweep never ends.
    app: i32,
    /// The only user whose processes may connect.
    uid: u32,
}

impl Shared {
    fn new(
        events: mpsc::UnboundedSender<Event>,
        ledger: Arc<Ledger>,
        processes: Box<dyn Processes>,
    ) -> Self {
        Self {
            events,
            next: AtomicU64::new(1),
            peers: Mutex::default(),
            ledger,
            processes,
            app: crate::num::own_pid(),
            // SAFETY: getuid has no preconditions.
            uid: unsafe { libc::getuid() },
        }
    }

    fn connection(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }
}

/// The app's display ledger, which the MCP hosts read, with the live
/// displays it was last told of.
static LEDGER: std::sync::OnceLock<(Arc<Ledger>, Mutex<Vec<agent_screen_mcp::ledger::Live>>)> =
    std::sync::OnceLock::new();

/// Keep the ledger in step with the model: its live displays and the apps
/// still theirs (`Displays::live_ledger_entries`), so after a restart no display
/// adopts an app the user took back or one of a display that had ended
/// (ADR 0021). The store's own thread writes, only when they changed or the
/// last write failed; a reply waits on the returned `Kept` for what an earlier call left too.
pub(crate) fn keep_ledger<H>(displays: &crate::model::Displays<H>) -> Kept {
    LEDGER
        .get()
        .map(|(ledger, seen)| keep(ledger, seen, displays))
        .unwrap_or_default()
}

fn keep<H>(
    ledger: &Ledger,
    seen: &Mutex<Vec<agent_screen_mcp::ledger::Live>>,
    displays: &crate::model::Displays<H>,
) -> Kept {
    // Window Turns, and the session each window goes back to (ADR 0030).
    let saved = displays.turn_saved();
    let live: Vec<agent_screen_mcp::ledger::Live> = displays
        .live_ledger_entries()
        .into_iter()
        .map(|(id, kind, session, apps)| agent_screen_mcp::ledger::Live {
            display: u64::from(id),
            kind,
            session,
            apps: apps.into_iter().map(i64::from).collect(),
            turns: saved
                .iter()
                .filter(|t| t.holder == id)
                .map(|t| agent_screen_mcp::ledger::SavedTurn {
                    window: t.window,
                    pid: i64::from(t.pid),
                    app: t.app.clone(),
                    turn: t.turn.as_str().into(),
                    from: t.from.clone(),
                    purpose: t.purpose.clone(),
                })
                .collect(),
        })
        .collect();
    let mut seen = seen.lock();
    if *seen == live && !ledger.save_failed() {
        return ledger.kept();
    }
    let kept = ledger.sync_later(&live);
    *seen = live;
    kept
}

/// How long a new connection may take to send its first line, and how long
/// that line may be: a pipe's hello or a v1 request.
const FIRST_LINE_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);
const FIRST_LINE_MAX: usize = 1 << 20;
/// The longest v1 request line.
const LINE_MAX: usize = 16 << 20;
/// The wait after a failed accept.
const ACCEPT_ERROR_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);

/// How often the app looks for orphaned MCP processes.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Start listening. Events arrive on the returned receiver.
pub(crate) fn start() -> anyhow::Result<mpsc::UnboundedReceiver<Event>> {
    let path = socket_path();
    // A live socket belongs to another running Agent Screen; replacing it
    // would cut that one off from every agent.
    if std::os::unix::net::UnixStream::connect(&path).is_ok() {
        anyhow::bail!("another Agent Screen is listening on {}", path.display());
    }
    // A stale socket file may or may not exist; `bind` reports a real problem.
    fs_err::remove_file(&path).ok();
    let std_listener = std::os::unix::net::UnixListener::bind(&path)?;
    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    std_listener.set_nonblocking(true)?;
    let (events, rx) = mpsc::unbounded();
    let ledger = Arc::new(Ledger::persistent(crate::state::store()));
    // A second start keeps the first ledger.
    LEDGER.set((ledger.clone(), Mutex::default())).ok();
    let shared = Arc::new(Shared::new(events, ledger, Box::new(Mac)));
    std::thread::Builder::new()
        .name("agent-screen-control".into())
        .spawn(move || {
            // The MCP hosts run their tools here too: two workers, so one
            // session's slow call never holds up another's.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("agent-screen-control")
                .enable_all()
                .build()
                .expect("control runtime");
            runtime.block_on(async move {
                let listener = UnixListener::from_std(std_listener).expect("control listener");
                let mut tasks = JoinSet::new();
                let sweeper = shared.clone();
                tasks.spawn(async move {
                    let mut every = tokio::time::interval(SWEEP_EVERY);
                    loop {
                        every.tick().await;
                        sweep_orphans(&sweeper);
                    }
                });
                loop {
                    while tasks.try_join_next().is_some() {}
                    let stream = match listener.accept().await {
                        Ok((stream, _)) => stream,
                        // Out of descriptors, accept fails at once each
                        // time: wait rather than spin a worker (#288).
                        Err(error) => {
                            tracing::warn!("control: accept failed: {error}");
                            tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                            continue;
                        }
                    };
                    let connection = shared.connection();
                    tasks.spawn(
                        accept(stream, connection, shared.clone())
                            .instrument(tracing::info_span!("control.connection", connection)),
                    );
                }
            });
        })?;
    Ok(rx)
}

fn lock_peers(shared: &Shared) -> parking_lot::MutexGuard<'_, HashMap<u64, Peer>> {
    shared.peers.lock()
}

/// End the MCP processes on the socket whose client exited, and log each
/// (ADR 0021). A process whose parent still runs is never touched, nor a
/// pid macOS gave to another process since it connected.
fn sweep_orphans(shared: &Shared) {
    let peers: Vec<(u64, Peer)> = lock_peers(shared).iter().map(|(&c, &p)| (c, p)).collect();
    let ps = &shared.processes;
    for (connection, peer) in peers {
        let pid = peer.pid;
        if pid == shared.app {
            continue;
        }
        // Only processes adopted by launchd (parent == 1) can be orphans.
        // Check parent before reading executable path and KERN_PROCARGS2 argv.
        let parent = ps.parent(pid);
        if parent != Some(1) {
            continue;
        }
        let executable = ps.executable(pid);
        let arguments = ps.arguments(pid);
        let now = agent_screen_model::mcp_process::Peer {
            pid,
            parent,
            executable: executable.as_deref(),
            arguments: arguments.as_deref(),
        };
        if !agent_screen_model::mcp_process::is_orphan(&now, shared.app) {
            continue;
        }
        // The process read above is the one that connected.
        if peer.version.is_none() || ps.version(pid) != peer.version {
            continue;
        }
        let sent = ps.terminate(pid);
        crate::lifecycle::line(&format!(
            "ended orphaned MCP process {pid} on connection {connection}: its client exited (signal sent: {sent})"
        ));
        lock_peers(shared).remove(&connection);
    }
}

/// Note `peer` as an MCP process on `connection`, then sweep.
fn identified(shared: &Shared, connection: u64, peer: Option<Peer>) {
    if let Some(peer) = peer {
        lock_peers(shared).insert(connection, peer);
        sweep_orphans(shared);
    }
}

/// Wraps a pipe's reader: when it reaches the end, `closed` cancels at once,
/// before the MCP host has finished with its calls.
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

/// One socket connection: its first line says whether a pipe or a v1
/// process holds it.
async fn accept(stream: tokio::net::UnixStream, connection: u64, shared: Arc<Shared>) {
    // The socket's mode already keeps other users out; check the peer too.
    let credentials = stream.peer_cred().ok();
    if credentials.as_ref().map(tokio::net::unix::UCred::uid) != Some(shared.uid) {
        tracing::warn!("control: refused connection {connection} from another user");
        return;
    }
    let peer = credentials.and_then(|c| c.pid()).map(|pid| Peer {
        pid,
        version: crate::mac::app::peer_pid_version(stream.as_raw_fd()),
    });
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    // A peer that says nothing, or sends a line with no end, must not
    // hold its task and descriptor for good (#288).
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(
        FIRST_LINE_WITHIN,
        read_capped(&mut reader, &mut bytes, FIRST_LINE_MAX),
    )
    .await;
    if !matches!(read, Ok(Ok(Line::Read))) {
        tracing::debug!("control: connection {connection} sent no first line: {read:?}");
    }
    let first = String::from_utf8_lossy(&bytes).into_owned();
    if matches!(read, Ok(Ok(Line::Read))) {
        match agent_screen_mcp::pipe::first_line(&first) {
            FirstLine::Pipe(hello) => {
                tracing::info!(
                    "control: pipe {} (parent {}) on connection {connection}{}",
                    hello.client.pid,
                    hello.parent_pid,
                    if hello.resumed { ", resumed" } else { "" }
                );
                identified(&shared, connection, peer);
                // The client's app is a Protected App while the pipe lives
                // (ADR 0025).
                let parent = i32::try_from(hello.parent_pid).unwrap_or(0);
                if let Err(e) = tokio::task::spawn_blocking(move || {
                    crate::autonomy::client_connected(connection, parent);
                })
                .await
                {
                    tracing::warn!("control: registering connection {connection} failed: {e}");
                }
                if writer
                    .write_all(&agent_screen_mcp::pipe::accept_line())
                    .await
                    .is_ok()
                {
                    // The host's own connections into the app close when
                    // the pipe does, so the session's Disconnect Grace
                    // starts then, whatever calls the host still holds.
                    let closed = CancellationToken::new();
                    let link = in_process(shared.clone(), closed.clone());
                    let reader = UntilEnd {
                        inner: reader,
                        closed: closed.clone(),
                    };
                    let client = agent_screen_mcp::host::Client::piped(hello);
                    let ledger = shared.ledger.clone();
                    if let Err(error) =
                        agent_screen_mcp::host::serve(reader, writer, client, link, ledger).await
                    {
                        tracing::info!("control: pipe on connection {connection} ended: {error}");
                    }
                    closed.cancel();
                }
                crate::autonomy::client_closed(connection);
            }
            FirstLine::Refused(reply) => {
                // The refused peer may already be gone.
                writer.write_all(&reply).await.ok();
            }
            FirstLine::V1 => {
                identified(&shared, connection, peer);
                let ended = || {
                    lock_peers(&shared).remove(&connection);
                };
                serve(
                    reader,
                    writer,
                    Some(first),
                    connection,
                    &shared.events,
                    StreamLifetime::Socket,
                    ended,
                )
                .await;
            }
        }
    }
    lock_peers(&shared).remove(&connection);
}

/// The MCP host's way into the app: each call opens a v1 connection to this
/// handler over in-process streams, which closes when the host lets it go
/// or when `closed` is cancelled.
fn in_process(shared: Arc<Shared>, closed: CancellationToken) -> AppLink {
    let current = AtomicU64::new(0);
    AppLink::Session(Arc::new(move |input_wait| {
        let connection = if input_wait.is_some() {
            current.load(Ordering::Acquire)
        } else {
            let connection = shared.connection();
            current.store(connection, Ordering::Release);
            connection
        };
        // One stream each way, so dropping the host's writer is an EOF here
        // and the app's closing is one there.
        let (host_writes, app_reads) = tokio::io::duplex(1 << 20);
        let (app_writes, host_reads) = tokio::io::duplex(1 << 20);
        let shared = shared.clone();
        let closed = closed.clone();
        tokio::spawn(async move {
            serve(
                BufReader::new(app_reads),
                app_writes,
                None,
                connection,
                &shared.events,
                StreamLifetime::Host { closed, input_wait },
                || {},
            )
            .await;
        });
        (
            Box::new(host_reads) as agent_screen_mcp::endpoint::Reader,
            Box::new(host_writes) as agent_screen_mcp::endpoint::Writer,
        )
    }))
}

enum StreamLifetime {
    Socket,
    Host {
        closed: CancellationToken,
        input_wait: Option<CancellationToken>,
    },
}

/// A v1 connection: app-level NDJSON requests, from a v1 MCP process or an
/// MCP host in this app. `first` is its first line, already read. It ends
/// at the reader's end, or when `closed` is cancelled; then `ended` runs and
/// the app hears the connection closed, before replies still pending.
async fn serve<R, W>(
    mut reader: BufReader<R>,
    mut writer: W,
    first: Option<String>,
    connection: u64,
    events: &mpsc::UnboundedSender<Event>,
    lifetime: StreamLifetime,
    ended: impl FnOnce(),
) where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (closed, input_wait) = match lifetime {
        StreamLifetime::Socket => (None, None),
        StreamLifetime::Host { closed, input_wait } => (Some(closed), input_wait),
    };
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
    let mut line = String::new();
    let mut bytes = Vec::new();
    loop {
        line.clear();
        if let Some(first) = pending.take() {
            line = first;
        } else {
            let read = match closed.as_ref() {
                // The close first: a call still running after the pipe
                // ended may open a connection and send at once, and the
                // app must not serve it.
                Some(closed) => tokio::select! {
                    biased;
                    () = closed.cancelled() => break,
                    read = read_capped(&mut reader, &mut bytes, LINE_MAX) => read,
                },
                None => read_capped(&mut reader, &mut bytes, LINE_MAX).await,
            };
            match read {
                Ok(Line::Read) => {}
                Ok(Line::TooLong) => {
                    tracing::warn!(
                        "control: connection {connection} sent a line over {LINE_MAX} bytes; closing it"
                    );
                    break;
                }
                Ok(Line::End) | Err(_) => break,
            }
            // A line that isn't UTF-8 is no request, as bad JSON isn't; it
            // no longer ends the connection.
            line = String::from_utf8_lossy(&bytes).into_owned();
        }
        let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        let Ok(RpcRequest { id, method, params }) = serde_json::from_value(Value::Object(raw))
        else {
            continue;
        };
        // Diagnostics never registers a session or touches the main/UI thread.
        if let Some(mut reply) = agent_screen_mcp::diagnostics::control_reply(
            id.clone(),
            &method,
            env!("CARGO_PKG_VERSION"),
        ) {
            // Why the last displays ended, from memory the main thread
            // doesn't hold (#326).
            reply["result"]["endedDisplays"] = crate::lifecycle::recent_ends();
            // The feed this app updates from (ADR 0012), for reports.
            reply["result"]["updateChannel"] = json!(crate::mac::update::channel().as_str());
            reply["result"]["autonomy"] = crate::autonomy::diagnostics();
            // The displays' classes and Universal Control's stored link,
            // in English, with no UUID and no name.
            reply["result"]["displays"] = crate::mac::uc::diagnostics();
            // "Displays have separate Spaces" off, recorded only: Agent
            // Screen moves stray windows itself and warns nobody.
            reply["result"]["sharedSpaces"] = json!(crate::mac::spaces::shared());
            let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
            bytes.push(b'\n');
            // The writer ends first when the connection drops.
            lines.send(bytes).ok();
            continue;
        }
        let params = match params {
            Value::Object(params) => params,
            _ => Map::new(),
        };
        if disposable && wait.is_cancelled() {
            break;
        }
        let span = tracing::debug_span!(
            "control.request",
            connection,
            method = agent_screen_mcp::protocol::ControlMethod::log_label(&method)
        );
        let (reply, answer) = oneshot::channel();
        if events
            .unbounded_send(Event::Request {
                connection,
                method,
                params,
                reply,
                input_wait: wait.clone(),
            })
            .is_err()
        {
            break;
        }
        while responders.try_join_next().is_some() {}
        let lines = lines.clone();
        responders.spawn(
            async move {
                let bytes = format_reply_line(&id, answer.await);
                // The writer ends first when the connection drops.
                lines.send(bytes).ok();
            }
            .instrument(span),
        );
    }
    ended();
    // The app side is gone at shutdown.
    wait.cancel();
    if !disposable {
        events.unbounded_send(Event::Closed { connection }).ok();
    }
    drop(lines);
    // Release the read half before draining pending responders so a
    // disconnected client's socket FD is not pinned by a slow reply.
    drop(reader);
    if disposable || closed.as_ref().is_some_and(CancellationToken::is_cancelled) {
        // Its MCP host is gone: nobody reads the replies still pending.
        responders.abort_all();
        write_task.0.abort();
    }
    while responders.join_next().await.is_some() {}
    // An aborted writer reports itself cancelled.
    (&mut write_task.0).await.ok();
}

fn format_reply_line(id: &Value, answer: Result<Reply, oneshot::Canceled>) -> Vec<u8> {
    let message = match answer {
        Ok(Ok(result)) => json!({ "id": id, "result": result }),
        Ok(Err(error)) => json!({ "id": id, "error": error.into_wire() }),
        Err(_) => {
            json!({ "id": id, "error": { "code": "failed", "message": "the app dropped the request" } })
        }
    };
    let mut bytes = serde_json::to_vec(&message).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

#[derive(Deserialize)]
struct RpcRequest {
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

#[cfg(test)]
mod tests;
