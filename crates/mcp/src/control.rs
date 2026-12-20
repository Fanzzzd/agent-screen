//! Client for the menu bar app's control socket: newline-delimited JSON.
//!
//! ```text
//! → {"id": 1, "method": "createDisplay", "params": {...}}
//! ← {"id": 1, "result": {...}}
//! ← {"id": 1, "error": {"code": "not_found", "message": "..."}}
//! ```
//!
//! The connection opens on the first call and stays open for the life of the
//! MCP server. The app treats its closing as the end of the Agent Session, so
//! the session's display stops taking input when the MCP server goes away.
//!
//! The MCP server runs in the app and reaches it through an in-process
//! stream; a v1 process (ADR 0021) reaches it through the control socket.

use crate::endpoint::{self, Reader, Writer};
use crate::ledger::Ledger;
use crate::protocol::ControlMethod;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) type Object = Map<String, Value>;

/// Control-socket error codes dispatched on by `crates/mcp` (ADR 0005).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    NotFound,
    OffScreen,
    Ended,
    Unavailable,
    Other,
}

impl ErrorCode {
    pub fn parse(code: &str) -> Self {
        match code {
            "not_found" => Self::NotFound,
            "off_screen" => Self::OffScreen,
            "ended" => Self::Ended,
            "unavailable" => Self::Unavailable,
            _ => Self::Other,
        }
    }
}

/// A request the Agent Screen app refused or could not serve.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ControlError {
    /// `invalid`, `not_found`, `ended`, `takeover`, `failed`, or
    /// `unavailable` when the app is not running.
    pub code: String,
    pub message: String,
    /// For `ended`: true when the current running app confirmed this ending
    /// applies to the calling session (its own display or closed by the user),
    /// so a surviving v1 host must not rewrite it as a prior-run app quit.
    pub current_run: bool,
    /// For `input_pending`: structured shared Input Queue summary across sessions (#412).
    pub queue: Option<Vec<Value>>,
    /// The `turns` entries and `turnsNote` an error reply carried (ADR
    /// 0030), as a result's: collected the same way (#542).
    pub turns: Option<Box<Object>>,
}

impl ControlError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            current_run: false,
            queue: None,
            turns: None,
        }
    }

    pub fn with_current_run(mut self, current_run: bool) -> Self {
        self.current_run = current_run;
        self
    }

    /// The error reply's `turns` and `turnsNote`, when it has entries.
    pub(crate) fn with_turns_of(mut self, error: &Value) -> Self {
        if let Some(entries) = error.get("turns").filter(|t| t.is_array()) {
            let mut turns = Object::new();
            turns.insert("turns".into(), entries.clone());
            if let Some(note) = error.get("turnsNote").filter(|n| n.is_string()) {
                turns.insert("turnsNote".into(), note.clone());
            }
            self.turns = Some(Box::new(turns));
        }
        self
    }

    pub fn with_queue(mut self, queue: Option<Vec<Value>>) -> Self {
        self.queue = queue;
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    pub fn code_kind(&self) -> ErrorCode {
        ErrorCode::parse(&self.code)
    }
}

type Reply = Result<Object, ControlError>;

/// Task handle that can be aborted when an [`AbortOnDrop`] guard is dropped.
pub trait Abortable {
    fn abort_task(&self);
}

impl Abortable for tokio::task::AbortHandle {
    fn abort_task(&self) {
        self.abort();
    }
}

impl<T> Abortable for tokio::task::JoinHandle<T> {
    fn abort_task(&self) {
        self.abort();
    }
}

/// Aborts a spawned Tokio task on drop unless awaited to completion first.
pub struct AbortOnDrop<H: Abortable>(pub H);

impl<H: Abortable> Drop for AbortOnDrop<H> {
    fn drop(&mut self) {
        self.0.abort_task();
    }
}

struct Connection {
    writer: Mutex<Writer>,
    pending: Arc<parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>>,
    open: Arc<AtomicBool>,
    _receive_task: Option<AbortOnDrop<tokio::task::AbortHandle>>,
}

/// How `Control` reaches the app.
#[derive(Clone, Default)]
pub enum AppLink {
    /// The control socket, starting the app when it isn't running: a v1
    /// MCP process.
    #[default]
    Socket,
    /// The app's own connection handler, in the app's process: the MCP host.
    /// Each call opens one connection.
    InProcess(Arc<dyn Fn() -> (Reader, Writer) + Send + Sync>),
}

impl AppLink {
    async fn connect(&self, start: bool) -> Result<(Reader, Writer), ControlError> {
        match self {
            Self::InProcess(open) => Ok(open()),
            Self::Socket => match endpoint::connect().await {
                Ok(ends) => Ok(ends),
                // The app isn't running: start it, as the user would, and
                // wait for its socket.
                #[cfg(target_os = "macos")]
                Err(first) if start => start_app(first).await,
                #[cfg(windows)]
                Err(first) if start => {
                    if !should_launch_windows_app(&first) {
                        return Err(closed(&first.to_string()));
                    }
                    start_app(first).await
                }
                #[cfg(not(any(target_os = "macos", windows)))]
                Err(error) if start => Err(ControlError::new(
                    "unavailable",
                    format!(
                        "The Agent Screen app is not running ({error}). Ask the user to start it."
                    ),
                )),
                Err(error) => Err(closed(&error.to_string())),
            },
        }
    }
}

/// The control socket, starting the app when it isn't running.
pub(crate) async fn connect_starting_app() -> Result<(Reader, Writer), ControlError> {
    AppLink::Socket.connect(true).await
}

#[derive(Default)]
pub struct Control {
    link: AppLink,
    connection: Mutex<Option<Arc<Connection>>>,
    next_id: AtomicU64,
    /// Sent first on every connection, so an app that starts or restarts
    /// later still hears it.
    greeting: parking_lot::Mutex<Option<(ControlMethod, Value)>>,
    /// The displays sessions made here and the apps they started, for a
    /// display that ended when the app quit.
    ledger: Arc<Ledger>,
    /// The last element tree each window sent, by display, window and read scope, for
    /// `act_on_element`'s changes and `wait_for_change`, and whether its read
    /// stopped at the element budget.
    trees: parking_lot::Mutex<HashMap<TreeKey, (String, bool)>>,
    /// The App Notes each session was shown (ADR 0037).
    notes_seen: crate::session::NotesSeen,
    /// Cancels background tasks owned by this `Control` when dropped.
    cancel: CancellationToken,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A window's tree in one read scope: display, window and scope.
type TreeKey = (i64, i64, agent_screen_model::tree::Scope);

tokio::task_local! {
    /// The Agent Session whose tool call is running. Every request to the
    /// app names it, so one connection serves several sessions, as Codex
    /// runs them (ADR 0016).
    pub static SESSION_KEY: String;
    /// The `turns` entries and notes the app's replies carried during the
    /// running tool call, for its answer (ADR 0030).
    pub static TURNS: std::cell::RefCell<Turns>;
}

/// The `turns` entries a tool call's replies carried, one per window, and
/// their notes.
#[derive(Default, Debug, Clone, PartialEq)]
pub(crate) struct Turns {
    pub entries: Vec<Value>,
    pub notes: Vec<String>,
}

impl Turns {
    /// Add a reply's entries: a later one for the same window replaces an
    /// earlier one, keeping the earlier `ev` and `why`, which the app
    /// sends once.
    pub(crate) fn add(&mut self, entries: &[Value], note: Option<&str>) {
        for entry in entries {
            let w = entry.get("w");
            match self.entries.iter_mut().find(|e| e.get("w") == w) {
                Some(old) => {
                    let mut new = entry.clone();
                    if new.get("ev").is_none()
                        && let (Some(ev), Value::Object(map)) = (old.get("ev").cloned(), &mut new)
                    {
                        map.insert("ev".into(), ev);
                        if let Some(why) = old.get("why").cloned() {
                            map.insert("why".into(), why);
                        }
                    }
                    *old = new;
                }
                None => self.entries.push(entry.clone()),
            }
        }
        if let Some(note) = note
            && !self.notes.iter().any(|n| n.contains(note))
        {
            self.notes.push(note.to_string());
        }
    }

    /// Note a reply's `turns` and `turnsNote`, inside a tool call.
    fn collect(reply: &Object) {
        let Some(entries) = reply.get("turns").and_then(Value::as_array) else {
            return;
        };
        let note = reply.get("turnsNote").and_then(Value::as_str);
        TURNS.try_with(|t| t.borrow_mut().add(entries, note)).ok();
    }

    /// Take an error's turn news into the running tool call's: its text's
    /// `turns: [...]` line, kept for an older host, and its fields. They
    /// describe one reply, so an entry for the same window is one entry:
    /// the line's, which can hold the holder's `purpose` and `eta`, with
    /// what only the fields say, such as `ev`, added. Outside a tool call
    /// the text keeps its line.
    fn collect_error(message: &mut String, fields: Option<&Object>) {
        const MARK: &str = "\nturns: ";
        let mut entries: Vec<Value> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut cut = None;
        if let Some(at) = message.rfind(MARK) {
            let tail = &message[at + MARK.len()..];
            let mut values = serde_json::Deserializer::from_str(tail).into_iter::<Value>();
            if let Some(Ok(Value::Array(line))) = values.next() {
                let rest = tail[values.byte_offset()..].trim();
                if !rest.is_empty() {
                    notes.push(rest.to_string());
                }
                entries = line;
                cut = Some(at);
            }
        }
        if let Some(fields) = fields {
            for entry in fields
                .get("turns")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let w = entry.get("w");
                match entries.iter_mut().find(|e| e.get("w") == w) {
                    Some(Value::Object(known)) => {
                        if let Value::Object(more) = entry {
                            for (key, value) in more {
                                known.entry(key.clone()).or_insert_with(|| value.clone());
                            }
                        }
                    }
                    _ => entries.push(entry.clone()),
                }
            }
            if let Some(note) = fields.get("turnsNote").and_then(Value::as_str) {
                notes.push(note.to_string());
            }
        }
        if entries.is_empty() && notes.is_empty() {
            return;
        }
        let added = TURNS.try_with(|t| {
            let mut t = t.borrow_mut();
            t.add(&entries, None);
            for note in &notes {
                t.add(&[], Some(note));
            }
        });
        if added.is_ok()
            && let Some(at) = cut
        {
            message.truncate(at);
        }
    }

    /// The `turns: [...]` line, with the notes after it.
    pub(crate) fn line(&self) -> String {
        let mut line = format!("turns: {}", Value::Array(self.entries.clone()));
        for note in &self.notes {
            line.push(' ');
            line.push_str(note);
        }
        line
    }
}

/// `params` with the running tool call's session key, unless it names one.
fn with_session(mut params: Value) -> Value {
    if let Value::Object(map) = &mut params
        && !map.contains_key("sessionKey")
        && let Ok(key) = SESSION_KEY.try_with(Clone::clone)
    {
        map.insert("sessionKey".into(), Value::String(key));
    }
    params
}

impl Control {
    pub fn new(link: AppLink, ledger: Arc<Ledger>) -> Self {
        Self {
            link,
            connection: Mutex::default(),
            next_id: AtomicU64::default(),
            greeting: parking_lot::Mutex::default(),
            ledger,
            trees: parking_lot::Mutex::default(),
            notes_seen: crate::session::NotesSeen::default(),
            cancel: CancellationToken::new(),
        }
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn notes_seen(&self) -> &crate::session::NotesSeen {
        &self.notes_seen
    }

    /// Keep a window's latest tree, and whether its read was truncated;
    /// the tree before it, if any.
    pub fn swap_tree(
        &self,
        display: i64,
        window: i64,
        scope: agent_screen_model::tree::Scope,
        tree: String,
        truncated: bool,
    ) -> Option<String> {
        self.trees
            .lock()
            .insert((display, window, scope), (tree, truncated))
            .map(|(tree, _)| tree)
    }

    /// A window's latest tree in a scope, and whether its read was
    /// truncated, kept.
    pub fn last_tree(
        &self,
        display: i64,
        window: i64,
        scope: agent_screen_model::tree::Scope,
    ) -> Option<(String, bool)> {
        self.trees.lock().get(&(display, window, scope)).cloned()
    }

    /// Invoke a production control method with a typed serializable request.
    pub async fn call<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
    ) -> Result<Object, ControlError> {
        let value =
            serde_json::to_value(params).map_err(|e| ControlError::new("failed", e.to_string()))?;
        let connection = self.open().await?;
        self.call_on(&connection, method, value).await
    }

    /// Call on the open connection only, never starting the app or opening
    /// another: a cancel means nothing to an app that didn't get the call.
    pub async fn call_open<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
    ) -> Result<Object, ControlError> {
        let value =
            serde_json::to_value(params).map_err(|e| ControlError::new("failed", e.to_string()))?;
        let connection = self
            .connection
            .lock()
            .await
            .clone()
            .filter(|c| c.open.load(Ordering::Relaxed))
            .ok_or_else(|| closed("no open connection"))?;
        self.call_on(&connection, method, value).await
    }

    async fn call_on(
        &self,
        connection: &Connection,
        method: ControlMethod,
        params: Value,
    ) -> Result<Object, ControlError> {
        let params = with_session(params);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        {
            // Under the lock `receive` drains with at its end: a call that
            // comes after the drain hears the connection closed, instead of
            // waiting for an answer that never comes.
            let mut pending = connection.pending.lock();
            if !connection.open.load(Ordering::Relaxed) {
                return Err(closed("the connection closed"));
            }
            pending.insert(id, tx);
        }
        let mut line =
            serde_json::to_vec(&json!({ "id": id, "method": method.as_ref(), "params": params }))
                .map_err(|e| ControlError::new("failed", e.to_string()))?;
        line.push(b'\n');
        if let Err(error) = connection.writer.lock().await.write_all(&line).await {
            connection.pending.lock().remove(&id);
            return Err(closed(&error.to_string()));
        }
        let mut reply = rx
            .await
            .unwrap_or_else(|_| Err(closed("the connection dropped")));
        match &mut reply {
            Ok(object) => Turns::collect(object),
            Err(error) => {
                // The tool's answer says the merged news once
                // (`tools::with_turns`).
                Turns::collect_error(&mut error.message, error.turns.as_deref());
            }
        }
        reply
    }

    /// Tell the app something now if it is running, without starting it,
    /// and again on each later connection. For out-of-process socket clients,
    /// look for the app every 2 s while it is down so one that starts or
    /// restarts later hears it too. In-process hosts run inside the app
    /// itself and need no polling task.
    pub async fn greet<R: Serialize>(self: &Arc<Self>, method: ControlMethod, params: &R) {
        let Ok(params) = serde_json::to_value(params) else {
            return;
        };
        if self.greeting.lock().is_none() && matches!(self.link, AppLink::Socket) {
            let control = Arc::downgrade(self);
            let cancel = self.cancel.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return,
                        () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                    }
                    let Some(control) = control.upgrade() else {
                        return;
                    };
                    let open = control
                        .connection
                        .lock()
                        .await
                        .as_ref()
                        .is_some_and(|c| c.open.load(Ordering::Relaxed));
                    if !open {
                        let _ = control.open_running().await;
                    }
                }
            });
        }
        *self.greeting.lock() = Some((method, params));
        let slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| c.open.load(Ordering::Relaxed)) {
            self.send_greeting(connection).await;
            return;
        }
        drop(slot);
        let _ = self.open_running().await;
    }

    /// Write the greeting without waiting for its reply, which `receive`
    /// drops for want of a pending entry.
    async fn send_greeting(&self, connection: &Connection) {
        let Some((method, params)) = self.greeting.lock().clone() else {
            return;
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let Ok(mut line) =
            serde_json::to_vec(&json!({ "id": id, "method": method.as_ref(), "params": params }))
        else {
            return;
        };
        line.push(b'\n');
        connection.writer.lock().await.write_all(&line).await.ok();
    }

    async fn open_running(&self) -> Option<Arc<Connection>> {
        self.open_with(false).await.ok()
    }

    async fn open(&self) -> Result<Arc<Connection>, ControlError> {
        self.open_with(true).await
    }

    async fn open_with(&self, start: bool) -> Result<Arc<Connection>, ControlError> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| c.open.load(Ordering::Relaxed)) {
            return Ok(connection.clone());
        }
        let (reader, writer) = self.link.connect(start).await?;
        self.ledger.connected();
        let connection = attach(reader, writer);
        self.send_greeting(&connection).await;
        *slot = Some(connection.clone());
        Ok(connection)
    }
}

fn attach(reader: Reader, writer: Writer) -> Arc<Connection> {
    let pending: Arc<parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>> = Arc::default();
    let open = Arc::new(AtomicBool::new(true));
    let receive_task = tokio::spawn(receive(
        BufReader::new(reader),
        pending.clone(),
        open.clone(),
    ));
    Arc::new(Connection {
        writer: Mutex::new(writer),
        pending,
        open,
        _receive_task: Some(AbortOnDrop(receive_task.abort_handle())),
    })
}

#[cfg(target_os = "macos")]
/// Start the Agent Screen app in the background and connect once it listens.
/// The server is the app's own binary, so it opens the bundle around
/// itself; a bare build opens the installed app by bundle id.
async fn start_app(first: std::io::Error) -> Result<(Reader, Writer), ControlError> {
    let unavailable = |detail: String| {
        ControlError::new(
            "unavailable",
            format!(
                "The Agent Screen app is not running and could not be started ({detail}). Ask the user to open Agent Screen."
            ),
        )
    };
    let bundle = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .map(std::path::Path::to_path_buf)
    });
    let mut open = std::process::Command::new("/usr/bin/open");
    open.arg("-g");
    match &bundle {
        Some(app) => open.arg(app),
        None => open.args(["-b", "app.agentscreen.AgentScreen"]),
    };
    let status = open.status().map_err(|e| unavailable(e.to_string()))?;
    if !status.success() {
        return Err(unavailable(format!(
            "open exited with {status}; first error: {first}"
        )));
    }
    for _ in 0..75 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Ok(ends) = endpoint::connect().await {
            return Ok(ends);
        }
    }
    Err(unavailable("it did not answer within 15 s".into()))
}

#[cfg(any(windows, test))]
/// Only launch `AgentScreen.exe` when the control named pipe is absent.
/// `ERROR_PIPE_BUSY` means a server already owns the pipe, so spawning a
/// second app instance would race with it.
fn should_launch_windows_app(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound && !endpoint::is_pipe_busy(error)
}

#[cfg(any(windows, test))]
/// Resolve the Windows `AgentScreen.exe` to launch without fork-looping a
/// standalone `agent-screen-mcp.exe` binary.
fn windows_app_exe_in(
    current: &std::path::Path,
    fallbacks: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    let name = current.file_name().and_then(std::ffi::OsStr::to_str)?;
    if name.eq_ignore_ascii_case("AgentScreen.exe") {
        return Some(current.to_path_buf());
    }
    if let Some(sibling) = current.parent().map(|dir| dir.join("AgentScreen.exe"))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    fallbacks
        .iter()
        .map(|dir| dir.join("AgentScreen.exe"))
        .find(|candidate| candidate.is_file())
}

#[cfg(windows)]
/// Start `AgentScreen.exe` detached with null stdio handles and wait for its
/// named pipe to answer.
async fn start_app(first: std::io::Error) -> Result<(Reader, Writer), ControlError> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let unavailable = |detail: String| {
        ControlError::new(
            "unavailable",
            format!(
                "The Agent Screen app is not running and could not be started ({detail}). Ask the user to open Agent Screen."
            ),
        )
    };
    let mut fallbacks = Vec::new();
    if endpoint::instance().is_none() {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            fallbacks.push(std::path::PathBuf::from(local).join(r"Programs\Agent Screen"));
        }
        if let Some(program_files) = std::env::var_os("PROGRAMFILES") {
            fallbacks.push(std::path::PathBuf::from(program_files).join("Agent Screen"));
        }
    }
    let Some(app) = std::env::current_exe()
        .ok()
        .and_then(|exe| windows_app_exe_in(&exe, &fallbacks))
    else {
        return Err(unavailable(format!(
            "AgentScreen.exe not found; first error: {first}"
        )));
    };
    std::process::Command::new(&app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| unavailable(format!("{}: {e}; first error: {first}", app.display())))?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let sleep = std::time::Duration::from_millis(200).min(deadline - now);
        tokio::time::sleep(sleep).await;
        if let Ok(ends) = endpoint::connect_until(deadline).await {
            return Ok(ends);
        }
    }
    Err(unavailable("it did not answer within 15 s".into()))
}

async fn receive(
    mut reader: BufReader<Reader>,
    pending: Arc<parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>>,
    open: Arc<AtomicBool>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(reply) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        let Some(id) = reply.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let Some(settle) = pending.lock().remove(&id) else {
            continue;
        };
        let outcome = match (reply.get("result"), reply.get("error")) {
            (_, Some(error)) => Err(ControlError::new(
                error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("failed"),
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .with_current_run(
                error
                    .get("currentRun")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
            .with_queue(error.get("queue").and_then(Value::as_array).cloned())
            .with_turns_of(error)),
            (Some(Value::Object(result)), None) => Ok(result.clone()),
            _ => Err(ControlError::new(
                "failed",
                "malformed reply from Agent Screen",
            )),
        };
        settle.send(outcome).ok();
    }
    let mut pending = pending.lock();
    open.store(false, Ordering::Relaxed);
    for (_, settle) in pending.drain() {
        settle
            .send(Err(closed("The Agent Screen app closed the connection.")))
            .ok();
    }
}

fn closed(detail: &str) -> ControlError {
    ControlError::new("unavailable", detail)
}

#[cfg(test)]
mod tests;
