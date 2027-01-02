//! `AgentScreen mcp`: the pipe between one MCP client and the app (ADR 0021).
//!
//! It tells the app once per connection what only it can see, the client's
//! environment and its own pid, then forwards JSON-RPC lines both ways. The
//! tools and session detection live in the app, so an app update reaches
//! every session at once.
//!
//! ```text
//! → {"id": 0, "method": "pipe", "params": {"version": 2, "pid": …, "env": {…}, …}}
//! ← {"id": 0, "result": {"version": 2}}
//! ⇄ MCP JSON-RPC lines, unchanged
//! ```

use crate::control::AbortOnDrop;
use crate::diagnostics::BuildIdentity;
use crate::endpoint::{Reader, Writer};
use crate::session::ClientEnv;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};

/// The control protocol version of a pipe's connection. Version 1 is the
/// app-level NDJSON protocol a v1 MCP process speaks (ADR 0005).
pub const PIPE_PROTOCOL_VERSION: u32 = 2;

/// The method of a pipe's first line.
const HELLO_METHOD: &str = "pipe";

/// The id the pipe gives the client's `initialize` when it replays it to a
/// restarted app; the app's reply to it never reaches the client.
const REPLAY_ID: &str = "agent-screen-pipe:replay";

/// How long the pipe waits for the app's answer to its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// What the pipe tells the app on each connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub version: u32,
    /// The pipe's pid, working directory and session variables.
    #[serde(flatten)]
    pub client: ClientEnv,
    /// The process that started the pipe, normally the client.
    #[serde(default)]
    pub parent_pid: u32,
    #[serde(default)]
    pub build: Option<BuildIdentity>,
    /// The pipe connected before and replays the client's handshake.
    #[serde(default)]
    pub resumed: bool,
}

impl Hello {
    /// This process's.
    pub fn current(package_version: &str) -> Self {
        Self {
            version: PIPE_PROTOCOL_VERSION,
            client: ClientEnv {
                connection: Some(crate::session::new_connection_id()),
                ..ClientEnv::current()
            },
            parent_pid: parent_pid(),
            build: Some(crate::diagnostics::build_identity(package_version)),
            resumed: false,
        }
    }

    /// The hello as the first line on a control connection.
    pub fn line(&self) -> Vec<u8> {
        let mut line =
            serde_json::to_vec(&json!({ "id": 0, "method": HELLO_METHOD, "params": self }))
                .expect("hello");
        line.push(b'\n');
        line
    }
}

/// What a connection's first line says, on the app's side.
#[derive(Debug, PartialEq)]
pub enum FirstLine {
    /// A pipe's hello the app can serve.
    Pipe(Hello),
    /// A pipe's hello of a version the app doesn't speak, with the reply
    /// that says so.
    Refused(Vec<u8>),
    /// Anything else: a v1 connection, whose first request this is.
    V1,
}

pub fn first_line(line: &str) -> FirstLine {
    let Ok(Value::Object(request)) = serde_json::from_str::<Value>(line.trim_end()) else {
        return FirstLine::V1;
    };
    if request.get("method").and_then(Value::as_str) != Some(HELLO_METHOD) {
        return FirstLine::V1;
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match serde_json::from_value::<Hello>(params) {
        // A version 2 hello names its connection: without it the session
        // would fall back to the pipe's pid, a v1 process's key.
        Ok(hello)
            if hello.version == PIPE_PROTOCOL_VERSION && hello.client.connection.is_none() =>
        {
            FirstLine::Refused(reply_line(&json!({
                "id": id,
                "error": { "code": "invalid", "message": "bad hello: no connection" }
            })))
        }
        Ok(hello) if hello.version == PIPE_PROTOCOL_VERSION => FirstLine::Pipe(hello),
        Ok(hello) => FirstLine::Refused(reply_line(&json!({
            "id": id,
            "error": {
                "code": "unsupported",
                "message": format!("control protocol {} is not supported; this app speaks {PIPE_PROTOCOL_VERSION}", hello.version),
                "version": PIPE_PROTOCOL_VERSION,
            }
        }))),
        Err(error) => FirstLine::Refused(reply_line(&json!({
            "id": id,
            "error": { "code": "invalid", "message": format!("bad hello: {error}") }
        }))),
    }
}

/// The app's answer to a hello it serves.
pub fn accept_line() -> Vec<u8> {
    reply_line(&json!({ "id": 0, "result": { "version": PIPE_PROTOCOL_VERSION } }))
}

pub(crate) fn reply_line(value: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).expect("reply");
    line.push(b'\n');
    line
}

/// Only the parts of a JSON-RPC line the pipe looks at.
#[derive(Deserialize, Default)]
struct Head {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<HeadParams>,
}

#[derive(serde::Deserialize, Default)]
struct HeadParams {
    /// The tool a tools/call names.
    #[serde(default)]
    name: Option<String>,
}

fn head(line: &[u8]) -> Head {
    serde_json::from_slice(line).unwrap_or_default()
}

/// A request the app hasn't answered: its id, its method and, for a tool
/// call, the tool.
#[derive(Clone)]
struct Pending {
    id: Value,
    method: String,
    tool: Option<String>,
}

/// The client's requests the app hasn't answered, by id; `None` once the
/// app's connection closed.
type Inflight = Arc<Mutex<Option<HashMap<String, Pending>>>>;

/// Pending synthetic `initialize` replay on one connection, cleared as soon as
/// `forward` consumes its reply (or exits on EOF).
type ReplayPending = Arc<Mutex<Option<oneshot::Sender<()>>>>;

/// An answer to a request the app can't serve: an error result the model
/// can read for a tool call, a JSON-RPC error for anything else.
fn failure(id: &Value, method: &str, message: &str) -> Vec<u8> {
    let message = format!("unavailable: {message}");
    reply_line(&if method == "tools/call" {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "content": [{ "type": "text", "text": message }], "isError": true }
        })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": message } })
    })
}

const CLOSED: &str = "The Agent Screen app closed the connection. Call the tool again.";
/// For a call the app may have run before its connection closed: repeating
/// one that types, launches or asks the user could do it twice.
const MAY_HAVE_RUN: &str = "The Agent Screen app closed the connection while this call ran, so it may or may not have taken effect. Before you repeat it, check with a screenshot, get_window_state or list_windows.";

/// What to tell the client about a request the app's closed connection
/// left unanswered: a read-only tool is safe to call again.
fn unanswered(pending: &Pending) -> &'static str {
    match pending.tool.as_deref() {
        Some(tool) if !crate::tools::read_only(tool) => MAY_HAVE_RUN,
        _ => CLOSED,
    }
}
const NO_ANSWER: &str = "The Agent Screen app did not answer in time. Call the tool again; if it keeps failing, ask the user to quit and reopen Agent Screen.";
const TOO_OLD: &str = "The running Agent Screen app is older than this MCP server and can't serve it. Ask the user to quit and reopen Agent Screen.";

struct App {
    writer: Writer,
    inflight: Inflight,
    replay: ReplayPending,
    replay_done: Option<oneshot::Receiver<()>>,
}

/// If a client request uses the same JSON-RPC id as an in-flight synthetic
/// `initialize` replay on this connection, wait for the app's replay reply to
/// arrive first so the two replies can never collide or be swapped.
async fn await_colliding_replay(
    current: &mut App,
    request_id: Option<&Value>,
    answer_within: Duration,
) -> Result<(), &'static str> {
    if request_id != Some(&json!(REPLAY_ID)) {
        return Ok(());
    }
    let Some(done) = current.replay_done.take() else {
        return Ok(());
    };
    match tokio::time::timeout(answer_within, done).await {
        Ok(Ok(()) | Err(_)) => Ok(()),
        Err(_) => Err(NO_ANSWER),
    }
}

/// Forward lines between the client and the app until the client closes its
/// end. `connect` reaches the app, starting it when it isn't running; its
/// error is the message the client's request gets.
pub async fn run<CR, CW, F, Fut>(
    client_in: CR,
    client_out: CW,
    hello: Hello,
    connect: F,
) -> std::io::Result<()>
where
    CR: AsyncRead + Unpin,
    CW: AsyncWrite + Unpin + Send + 'static,
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(Reader, Writer), String>>,
{
    run_within(HELLO_TIMEOUT, client_in, client_out, hello, connect).await
}

/// `run`, with the app given `answer_within` for each answer the pipe
/// itself waits for.
async fn run_within<CR, CW, F, Fut>(
    answer_within: Duration,
    client_in: CR,
    client_out: CW,
    mut hello: Hello,
    connect: F,
) -> std::io::Result<()>
where
    CR: AsyncRead + Unpin,
    CW: AsyncWrite + Unpin + Send + 'static,
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(Reader, Writer), String>>,
{
    // Lines to the client come from here and from the app's reader, in one
    // task so they never interleave.
    let (to_client, mut outgoing) = mpsc::unbounded_channel::<Vec<u8>>();
    let mut writer = AbortOnDrop(tokio::spawn(async move {
        let mut client_out = client_out;
        while let Some(line) = outgoing.recv().await {
            if client_out.write_all(&line).await.is_err() || client_out.flush().await.is_err() {
                break;
            }
        }
    }));
    let mut forwarders = JoinSet::new();

    let mut client_in = BufReader::new(client_in);
    let mut initialize: Option<Value> = None;
    let mut initialized = false;
    let mut connected_before = false;
    let mut app: Option<App> = None;
    let mut pending_sets: Vec<Inflight> = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match client_in.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if line.last() != Some(&b'\n') {
            line.push(b'\n');
        }
        let Head { id, method, params } = head(&line);
        let request = id.clone().zip(method.clone());
        let tool = params.and_then(|p| p.name);
        match method.as_deref() {
            Some("initialize") => {
                initialize = serde_json::from_slice(&line).ok();
                initialized = false;
            }
            Some("notifications/initialized") => initialized = true,
            _ => {}
        }

        // Register the request before writing it, under the same lock the
        // app's reader takes when the connection closes, so a request is
        // either answered by the app or failed here, never lost.
        let mut registered = false;
        let mut replied = false;
        for _ in 0..2 {
            if app.is_none() {
                // A client that starts over with initialize needs no replay.
                let replaying = method.as_deref() != Some("initialize");
                hello.resumed = connected_before && replaying && initialize.is_some();
                match open(&connect, &hello, answer_within, &to_client, &mut forwarders).await {
                    Ok(mut opened) => {
                        connected_before = true;
                        if hello.resumed
                            && let Some(init) = initialize.as_ref()
                            && !start_replay(&mut opened, init, initialized, method.as_deref())
                                .await
                        {
                            continue;
                        }
                        pending_sets.retain(|set| set.lock().is_some());
                        pending_sets.push(opened.inflight.clone());
                        app = Some(opened);
                    }
                    Err(message) => {
                        if let Some((id, method)) = &request {
                            to_client.send(failure(id, method, &message)).ok();
                        }
                        replied = true;
                        break;
                    }
                }
            }
            let current = app.as_mut().expect("connected");
            if let Err(message) = await_colliding_replay(current, id.as_ref(), answer_within).await
            {
                if let Some((id, method)) = &request {
                    to_client.send(failure(id, method, message)).ok();
                }
                app = None;
                replied = true;
                break;
            }
            {
                let mut inflight = current.inflight.lock();
                if let Some(map) = inflight.as_mut() {
                    if let Some((id, method)) = &request {
                        let tool = (method == "tools/call").then(|| tool.clone()).flatten();
                        map.insert(
                            id.to_string(),
                            Pending {
                                id: id.clone(),
                                method: method.clone(),
                                tool,
                            },
                        );
                    }
                    registered = true;
                }
            }
            // Closed since the last line: connect again.
            if !registered {
                app = None;
                continue;
            }
            if current.writer.write_all(&line).await.is_err() {
                // The reader sees the close too and fails what's in flight.
                app = None;
            }
            break;
        }
        // Closed again before the retry registered: the request was never
        // written, so say so rather than leave the client waiting.
        if !registered
            && !replied
            && let Some((id, method)) = &request
        {
            to_client.send(failure(id, method, CLOSED)).ok();
        }
    }

    shutdown_pipe(app, &pending_sets, &mut forwarders, to_client, &mut writer).await;
    Ok(())
}

async fn shutdown_pipe(
    app: Option<App>,
    pending_sets: &[Inflight],
    forwarders: &mut JoinSet<()>,
    to_client: mpsc::UnboundedSender<Vec<u8>>,
    writer: &mut AbortOnDrop<JoinHandle<()>>,
) {
    // The client is done. Let every connection with in-flight requests finish
    // (or observe EOF and fail them) within one shared grace window, even if a
    // failed write cleared `app` or a reconnect replaced it.
    let waiting = || {
        pending_sets
            .iter()
            .any(|set| set.lock().as_ref().is_some_and(|m| !m.is_empty()))
    };
    if waiting() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && waiting() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    // The app sees the connection close and starts the session's
    // Disconnect Grace.
    if let Some(mut app) = app {
        app.writer.shutdown().await.ok();
    }
    // Stop lingering forwarders before draining any requests that outlived the
    // grace window, then release `to_client` so `writer` flushes and exits.
    forwarders.abort_all();
    while forwarders.join_next().await.is_some() {}
    for set in pending_sets {
        fail_leftover(set, &to_client);
    }
    drop(to_client);
    tokio::time::timeout(Duration::from_secs(1), &mut writer.0)
        .await
        .ok();
}

fn fail_leftover(inflight: &Inflight, to_client: &mpsc::UnboundedSender<Vec<u8>>) {
    let left = inflight.lock().take().unwrap_or_default();
    let mut left: Vec<_> = left.into_values().collect();
    left.sort_by_key(|p| p.id.to_string());
    for pending in left {
        to_client
            .send(failure(&pending.id, &pending.method, unanswered(&pending)))
            .ok();
    }
}

/// Connect, send the hello and read the app's answer; then forward the
/// app's lines to the client from a task tracked in `forwarders`.
async fn open<F, Fut>(
    connect: &F,
    hello: &Hello,
    answer_within: Duration,
    to_client: &mpsc::UnboundedSender<Vec<u8>>,
    forwarders: &mut JoinSet<()>,
) -> Result<App, String>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(Reader, Writer), String>>,
{
    while forwarders.try_join_next().is_some() {}
    let (reader, mut writer) = connect().await?;
    writer
        .write_all(&hello.line())
        .await
        .map_err(|_| CLOSED.to_string())?;
    let mut reader = BufReader::new(reader);
    let mut answer = String::new();
    match tokio::time::timeout(answer_within, reader.read_line(&mut answer)).await {
        Ok(Ok(n)) if n > 0 => {}
        Ok(_) => return Err(CLOSED.into()),
        Err(_) => return Err(NO_ANSWER.into()),
    }
    let Ok(answer) = serde_json::from_str::<Value>(answer.trim_end()) else {
        return Err("Agent Screen sent a malformed handshake reply.".into());
    };
    if answer["result"]["version"].as_u64() != Some(u64::from(PIPE_PROTOCOL_VERSION)) {
        if let Some(error) = answer.get("error") {
            let code = error.get("code").and_then(Value::as_str);
            let message = error.get("message").and_then(Value::as_str).unwrap_or("");
            if code == Some("invalid") && message.starts_with("unknown method") {
                return Err(TOO_OLD.into());
            }
            if !message.is_empty() {
                return Err(message.to_string());
            }
        }
        return Err(TOO_OLD.into());
    }
    let inflight: Inflight = Arc::new(Mutex::new(Some(HashMap::new())));
    let replay: ReplayPending = Arc::new(Mutex::new(None));
    forwarders.spawn(forward(
        reader,
        inflight.clone(),
        replay.clone(),
        to_client.clone(),
    ));
    Ok(App {
        writer,
        inflight,
        replay,
        replay_done: None,
    })
}

/// Send the synthetic `initialize` replay on a resumed connection and arm the
/// per-connection filter. Leaves `opened.replay` intact on write failure so the
/// abandoned forwarder still swallows any late synthetic reply.
async fn start_replay(
    opened: &mut App,
    initialize: &Value,
    initialized: bool,
    current_method: Option<&str>,
) -> bool {
    let notify = initialized && current_method != Some("notifications/initialized");
    let (done_tx, done_rx) = oneshot::channel();
    *opened.replay.lock() = Some(done_tx);
    if replay(&mut opened.writer, initialize, notify).await {
        opened.replay_done = Some(done_rx);
        true
    } else {
        false
    }
}

/// The client's handshake again, for a restarted app, under the pipe's own
/// id. Returns whether the replay write succeeded.
async fn replay(writer: &mut Writer, initialize: &Value, initialized: bool) -> bool {
    let mut initialize = initialize.clone();
    initialize["id"] = json!(REPLAY_ID);
    let mut lines = reply_line(&initialize);
    if initialized {
        lines.extend(reply_line(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        ));
    }
    writer.write_all(&lines).await.is_ok()
}

/// The app's lines to the client, until the app closes the connection;
/// then the client's requests still out fail.
async fn forward(
    mut reader: BufReader<Reader>,
    inflight: Inflight,
    replay: ReplayPending,
    to_client: mpsc::UnboundedSender<Vec<u8>>,
) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.last() != Some(&b'\n') {
            // EOF arrived mid-line: forward only if the final bytes form a
            // complete JSON object; discard truncated fragments so
            // `fail_leftover` emits a single clean JSON-RPC error.
            if !matches!(serde_json::from_slice::<Value>(&line), Ok(Value::Object(_))) {
                break;
            }
            line.push(b'\n');
        }
        let Head { id, method, .. } = head(&line);
        if method.is_none()
            && let Some(id) = id
        {
            if id == json!(REPLAY_ID)
                && let Some(done) = replay.lock().take()
            {
                done.send(()).ok();
                continue;
            }
            if let Some(map) = inflight.lock().as_mut() {
                map.remove(&id.to_string());
            }
        }
        if to_client.send(line.clone()).is_err() {
            break;
        }
    }
    replay.lock().take();
    fail_leftover(&inflight, &to_client);
}

#[cfg(windows)]
mod windows;

/// The pid of this process's parent.
pub fn parent_pid() -> u32 {
    #[cfg(unix)]
    {
        std::os::unix::process::parent_id()
    }
    #[cfg(windows)]
    {
        windows::parent_pid()
    }
    #[cfg(not(any(unix, windows)))]
    {
        0
    }
}

/// End this process when the parent it started under exits, even if stdin
/// stays open in another process (ADR 0021).
#[cfg_attr(
    any(unix, windows),
    expect(
        clippy::exit,
        reason = "the watcher thread has no caller to return to: the process must end when the client's parent does"
    )
)]
pub fn exit_with_parent() {
    let parent = parent_pid();
    // Unix: already adopted by launchd or init. Windows: PID 0 is System Idle Process.
    #[cfg(unix)]
    if parent <= 1 {
        return;
    }
    #[cfg(not(unix))]
    if parent == 0 {
        return;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    spawn_parent_watch(move || {
        let watched = i32::try_from(parent).is_ok_and(|pid| watch_exit(pid).is_ok());
        if !watched {
            poll_parent(parent);
        }
        std::process::exit(0);
    });
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    spawn_parent_watch(move || {
        poll_parent(parent);
        std::process::exit(0);
    });
    #[cfg(windows)]
    spawn_parent_watch(move || {
        if let Err(error) = windows::watch_exit(parent) {
            writeln!(
                std::io::stderr(),
                "agent-screen-mcp: cannot watch parent process {parent}: {error}"
            )
            .ok();
            return;
        }
        std::process::exit(0);
    });
}

#[cfg(any(unix, windows))]
fn spawn_parent_watch(watch: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new()
        .name("parent-watch".into())
        .spawn(watch)
    {
        writeln!(
            std::io::stderr(),
            "agent-screen-mcp: cannot watch the parent process: {error}"
        )
        .ok();
    }
}

/// Block until `pid` exits, through kqueue.
#[cfg(target_os = "macos")]
pub fn watch_exit(pid: i32) -> std::io::Result<()> {
    let ident =
        usize::try_from(pid).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: plain kqueue calls on a descriptor this function owns.
    unsafe {
        let queue = libc::kqueue();
        if queue < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let change = libc::kevent {
            ident,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        if libc::kevent(
            queue,
            &raw const change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        ) < 0
        {
            let error = std::io::Error::last_os_error();
            libc::close(queue);
            // ESRCH: it exited before the watch began.
            return if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(())
            } else {
                Err(error)
            };
        }
        let mut event: libc::kevent = std::mem::zeroed();
        loop {
            let n = libc::kevent(
                queue,
                std::ptr::null(),
                0,
                &raw mut event,
                1,
                std::ptr::null(),
            );
            if n > 0 {
                break;
            }
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
        libc::close(queue);
    }
    Ok(())
}

/// Block until `pid` exits, through `pidfd_open(2)` + `poll(2)`.
#[cfg(target_os = "linux")]
pub fn watch_exit(pid: i32) -> std::io::Result<()> {
    struct PidFd(libc::c_int);
    impl Drop for PidFd {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open file descriptor owned by `PidFd`.
            unsafe {
                libc::close(self.0);
            }
        }
    }

    // SAFETY: `SYS_pidfd_open` takes `(pid_t, unsigned int)` and returns a new fd or -1.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if raw < 0 {
        let error = std::io::Error::last_os_error();
        // ESRCH: parent exited before the watch began.
        return if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let fd =
        i32::try_from(raw).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    let _guard = PidFd(fd);

    // Re-check ppid after opening the pidfd to close any PID-reuse race.
    if i32::try_from(parent_pid()).ok() != Some(pid) {
        return Ok(());
    }

    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` points to one valid `pollfd` entry for the duration of the call.
        let n = unsafe { libc::poll(&raw mut pfd, 1, -1) };
        if n > 0 {
            return Ok(());
        }
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// Wait until this process is no longer `parent`'s child.
#[cfg(unix)]
fn poll_parent(parent: u32) {
    while parent_pid() == parent {
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests;
