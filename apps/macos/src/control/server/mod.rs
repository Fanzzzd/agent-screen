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
use agent_screen_mcp::pipe::FirstLine;
use agent_screen_mcp::{AppLink, serve};
use futures::channel::{mpsc, oneshot};
use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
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

/// The pid of the MCP process each session's connection is for.
static CLIENTS: Mutex<std::collections::BTreeMap<u64, i32>> =
    Mutex::new(std::collections::BTreeMap::new());

fn behind(connection: u64, client: Option<i32>) {
    if let Some(pid) = client {
        CLIENTS.lock().insert(connection, pid);
    }
}

/// The MCP process that `connection` is for, for the app's next run.
pub(crate) fn client_of(connection: u64) -> Option<crate::core::kept::Client> {
    let pid = CLIENTS.lock().get(&connection).copied()?;
    crate::core::kept::Client::of(pid)
}

/// The requests the app works on, and whether it takes more.
#[derive(Default)]
struct Intake {
    state: Mutex<IntakeState>,
    idle: Condvar,
}

#[derive(Default)]
struct IntakeState {
    running: usize,
    closed: bool,
}

static INTAKE: Intake = Intake {
    state: Mutex::new(IntakeState {
        running: 0,
        closed: false,
    }),
    idle: Condvar::new(),
};

/// One request, until its reply.
struct Running<'a>(&'a Intake);

impl Intake {
    fn begin(&self) -> Option<Running<'_>> {
        let mut state = self.state.lock();
        (!state.closed).then(|| {
            state.running += 1;
            Running(self)
        })
    }

    /// True when every request is done.
    fn close(&self, wait: Duration) -> bool {
        let mut state = self.state.lock();
        state.closed = true;
        !self
            .idle
            .wait_while_for(&mut state, |s| s.running > 0, wait)
            .timed_out()
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.running -= 1;
        if state.running == 0 {
            self.0.idle.notify_all();
        }
    }
}

/// Take no request from here on, as the app is about to restart, and give
/// those under way `wait` to finish. One that comes now gets no answer: its
/// MCP process sees the connection close, and says so.
pub(crate) fn close_intake(wait: Duration) {
    if !INTAKE.close(wait) {
        tracing::info!("control: the restart cuts off calls under way");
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

/// At launch: the sessions of displays kept through a restart have them
/// still, so nothing of theirs is left over to adopt.
pub(crate) fn resume_ledger<H>(displays: &crate::model::Displays<H>) {
    keep_ledger(displays);
    if let Some((ledger, _)) = LEDGER.get() {
        for (_, _, session, _) in displays.live_ledger_entries() {
            ledger.adopted(&session);
        }
    }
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

/// The wait after a failed accept.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

/// How often the app looks for orphaned MCP processes.
const SWEEP_EVERY: Duration = Duration::from_secs(30);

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
    let Some((asks, line)) = serve::read_first(&mut reader).await else {
        return;
    };
    match asks {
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
            let ledger = shared.ledger.clone();
            serve::serve_pipe(reader, writer, hello, ledger, |closed| {
                in_process(shared.clone(), closed, peer.map(|p| p.pid))
            })
            .await;
            crate::autonomy::client_closed(connection);
        }
        FirstLine::Refused(reply) => {
            // The refused peer may already be gone.
            writer.write_all(&reply).await.ok();
        }
        FirstLine::V1 => {
            identified(&shared, connection, peer);
            behind(connection, peer.map(|p| p.pid));
            let requests = Requests {
                shared: shared.clone(),
                connection,
                session: true,
            };
            let closed = CancellationToken::new();
            serve::serve_v1(reader, writer, Some(line), requests, closed, None).await;
        }
    }
    lock_peers(&shared).remove(&connection);
}

/// The MCP host's way into the app: each call opens a v1 connection to this
/// handler over in-process streams, which closes when the host lets it go
/// or when `closed` is cancelled.
fn in_process(shared: Arc<Shared>, closed: CancellationToken, client: Option<i32>) -> AppLink {
    let current = AtomicU64::new(0);
    AppLink::Session(Arc::new(move |input_wait| {
        let session = input_wait.is_none();
        let connection = if session {
            let connection = shared.connection();
            current.store(connection, Ordering::Release);
            behind(connection, client);
            connection
        } else {
            current.load(Ordering::Acquire)
        };
        let (host, (reader, writer)) = serve::in_process();
        let requests = Requests {
            shared: shared.clone(),
            connection,
            session,
        };
        let closed = closed.clone();
        tokio::spawn(serve::serve_v1(
            reader, writer, None, requests, closed, input_wait,
        ));
        host
    }))
}

/// A v1 connection's way to the main thread.
struct Requests {
    shared: Arc<Shared>,
    connection: u64,
    /// The connection is its session's own, not one input call's: the app
    /// hears when it closes.
    session: bool,
}

impl serve::App for Requests {
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    fn diagnostics(&self, result: &mut Value) {
        // Why the last displays ended, from memory the main thread
        // doesn't hold (#326).
        result["endedDisplays"] = crate::lifecycle::recent_ends();
        // The feed this app updates from (ADR 0012), for reports.
        result["updateChannel"] = json!(crate::mac::update::channel().as_str());
        result["autonomy"] = crate::autonomy::diagnostics();
        // The displays' classes and Universal Control's stored link,
        // in English, with no UUID and no name.
        result["displays"] = crate::mac::uc::diagnostics();
        // "Displays have separate Spaces" off, recorded only: Agent
        // Screen moves stray windows itself and warns nobody.
        result["sharedSpaces"] = json!(crate::mac::spaces::shared());
    }

    fn request(
        &self,
        method: String,
        params: Map<String, Value>,
        input_wait: &CancellationToken,
    ) -> Option<impl Future<Output = Result<Map<String, Value>, Value>> + Send + 'static> {
        let connection = self.connection;
        let span = tracing::debug_span!(
            "control.request",
            connection,
            method = agent_screen_mcp::protocol::ControlMethod::log_label(&method)
        );
        let (reply, answer) = oneshot::channel();
        let running = INTAKE.begin();
        let request = Event::Request {
            connection,
            method,
            params,
            reply,
            input_wait: input_wait.clone(),
        };
        if running.is_some() {
            self.shared.events.unbounded_send(request).ok()?;
        }
        let answer = async move {
            let Some(_running) = running else {
                return std::future::pending().await;
            };
            answer
                .await
                .unwrap_or_else(|_| Err(ControlError::failed("the app dropped the request")))
                .map_err(ControlError::into_wire)
        };
        Some(answer.instrument(span))
    }

    fn ended(&self) {
        if self.session {
            let connection = self.connection;
            lock_peers(&self.shared).remove(&connection);
            CLIENTS.lock().remove(&connection);
            // The app side is gone at shutdown.
            self.shared
                .events
                .unbounded_send(Event::Closed { connection })
                .ok();
        }
    }
}

#[cfg(test)]
mod tests;
