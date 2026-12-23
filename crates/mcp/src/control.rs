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

mod error;
mod launch;

pub use error::{AbortOnDrop, Abortable, ControlError, ErrorCode};

use crate::endpoint::{self, Reader, Writer};
use crate::ledger::Ledger;
use crate::protocol::ControlMethod;
use agent_screen_model::tree::{Scope, TreeBaselines, TreeSnapshot};
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) type Object = Map<String, Value>;

type Reply = Result<Object, ControlError>;

struct Connection {
    writer: Mutex<Writer>,
    shutdown: CancellationToken,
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
    /// One session stream (None) plus disposable input streams (Some).
    /// All streams share the session's display ownership.
    Session(Arc<dyn Fn(Option<CancellationToken>) -> (Reader, Writer) + Send + Sync>),
}

impl AppLink {
    async fn connect(&self, start: bool) -> Result<(Reader, Writer), ControlError> {
        match self {
            Self::InProcess(open) => Ok(open()),
            Self::Session(open) => Ok(open(None)),
            Self::Socket => match endpoint::connect().await {
                Ok(ends) => Ok(ends),
                // The app isn't running: start it, as the user would, and
                // wait for its socket.
                #[cfg(target_os = "macos")]
                Err(first) if start => launch::start_app(first).await,
                #[cfg(target_os = "linux")]
                Err(first) if start => {
                    if !launch::should_launch_linux_app(&first) {
                        return Err(closed(&first.to_string()));
                    }
                    launch::start_app(first).await
                }
                #[cfg(windows)]
                Err(first) if start => {
                    if !launch::should_launch_windows_app(&first) {
                        return Err(closed(&first.to_string()));
                    }
                    launch::start_app(first).await
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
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

const CANCEL_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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
    trees: parking_lot::Mutex<FxHashMap<String, TreeBaselines>>,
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

    pub(crate) fn with_trees<R>(&self, f: impl FnOnce(&mut TreeBaselines) -> R) -> R {
        const MAX_CACHED_SESSIONS: usize = 32;
        let key = SESSION_KEY.try_with(Clone::clone).unwrap_or_default();
        let mut sessions = self.trees.lock();
        if sessions.len() >= MAX_CACHED_SESSIONS && !sessions.contains_key(&key) {
            return f(&mut TreeBaselines::with_capacity(0));
        }
        let trees = sessions.entry(key.clone()).or_default();
        let result = f(trees);
        if trees.is_empty() {
            sessions.remove(&key);
        }
        result
    }

    /// Record a window's latest tree snapshot and return the baseline to diff
    /// against. Truncated snapshots never overwrite a complete baseline.
    pub fn record_tree(
        &self,
        display: i64,
        window: i64,
        scope: Scope,
        snapshot: TreeSnapshot,
    ) -> Option<TreeSnapshot> {
        self.with_trees(|trees| trees.record(display, window, scope, snapshot))
    }

    /// A window's latest stored tree snapshot in a scope.
    pub fn last_tree(&self, display: i64, window: i64, scope: Scope) -> Option<TreeSnapshot> {
        self.with_trees(|trees| trees.get(display, window, scope).cloned())
    }

    /// Drop every cached tree baseline for a window that closed or left.
    pub fn invalidate_window_trees(&self, display: i64, window: i64) {
        self.with_trees(|trees| trees.invalidate_window(display, window));
    }

    /// Drop every cached tree baseline for a display that ended.
    pub fn invalidate_display_trees(&self, display: i64) {
        self.with_trees(|trees| trees.invalidate_display(display));
    }

    /// Invoke a production control method with a typed serializable request.
    pub async fn call<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
    ) -> Result<Object, ControlError> {
        self.call_inner(method, params, OnCancel::Ignore, &CancellationToken::new())
            .await
    }

    /// Invoke a production control method, stopping promptly if `cancel` fires.
    pub async fn call_cancellable<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
        cancel: &CancellationToken,
    ) -> Result<Object, ControlError> {
        self.call_inner(method, params, OnCancel::Ignore, cancel)
            .await
    }

    pub(crate) async fn call_cancellable_wait<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
        cancel: &CancellationToken,
    ) -> Result<Object, ControlError> {
        self.call_inner(method, params, OnCancel::Disconnect, cancel)
            .await
    }

    /// Invoke a long-running wait control method, sending `cancel_method` on
    /// the same open connection if `cancel` fires after the wait request was
    /// written to the wire.
    pub async fn call_with_cancel_method<R: Serialize, C: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
        cancel_method: ControlMethod,
        cancel_params: &C,
        cancel: &CancellationToken,
    ) -> Result<Object, ControlError> {
        let cancel_value = serde_json::to_value(cancel_params)
            .map_err(|e| ControlError::new("failed", e.to_string()))?;
        self.call_inner(
            method,
            params,
            OnCancel::Send(cancel_method, cancel_value),
            cancel,
        )
        .await
    }

    async fn call_inner<R: Serialize>(
        &self,
        method: ControlMethod,
        params: &R,
        on_cancel: OnCancel,
        cancel: &CancellationToken,
    ) -> Result<Object, ControlError> {
        if cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
        let value =
            serde_json::to_value(params).map_err(|e| ControlError::new("failed", e.to_string()))?;
        let connection = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ControlError::cancelled()),
            res = self.open() => res?,
        };
        if let (OnCancel::Disconnect, AppLink::Session(open)) = (&on_cancel, &self.link) {
            let token = cancel.child_token();
            let (reader, writer) = open(Some(token.clone()));
            let _end = token.drop_guard();
            return self
                .call_on_cancellable(&attach(reader, writer), method, value, cancel)
                .await;
        }
        let outcome = self.call_wire(&connection, method, value, cancel).await;
        if matches!(outcome, Ok(WireCall::CancelledAfterSend))
            && matches!(on_cancel, OnCancel::Disconnect)
        {
            invalidate(&connection, "the input wait was cancelled");
        }
        if !connection.open.load(Ordering::Acquire) {
            let mut slot = self.connection.lock().await;
            if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &connection)) {
                *slot = None;
            }
        }
        match outcome? {
            WireCall::Replied(reply) => reply,
            WireCall::CancelledBeforeSend => Err(ControlError::cancelled()),
            WireCall::CancelledAfterSend => {
                if let OnCancel::Send(cancel_method, cancel_value) = on_cancel {
                    self.send_cancel_bounded(
                        &connection,
                        cancel_method,
                        cancel_value,
                        CANCEL_ACK_TIMEOUT,
                    )
                    .await;
                }
                Err(ControlError::cancelled())
            }
        }
    }

    async fn send_cancel_bounded(
        &self,
        connection: &Connection,
        cancel_method: ControlMethod,
        cancel_value: Value,
        timeout: std::time::Duration,
    ) {
        let ack_cancel = CancellationToken::new();
        let ack_timer = ack_cancel.clone();
        let _timer = AbortOnDrop(tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            ack_timer.cancel();
        }));
        self.call_on_cancellable(connection, cancel_method, cancel_value, &ack_cancel)
            .await
            .ok();
    }

    #[cfg(test)]
    async fn call_on(
        &self,
        connection: &Connection,
        method: ControlMethod,
        params: Value,
    ) -> Result<Object, ControlError> {
        self.call_on_cancellable(connection, method, params, &CancellationToken::new())
            .await
    }

    async fn call_on_cancellable(
        &self,
        connection: &Connection,
        method: ControlMethod,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Object, ControlError> {
        match self.call_wire(connection, method, params, cancel).await? {
            WireCall::Replied(reply) => reply,
            WireCall::CancelledBeforeSend | WireCall::CancelledAfterSend => {
                Err(ControlError::cancelled())
            }
        }
    }

    async fn call_wire(
        &self,
        connection: &Connection,
        method: ControlMethod,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<WireCall, ControlError> {
        let (id, rx) = match self
            .send_cancellable(connection, method, params, cancel)
            .await?
        {
            SentRequest::Sent { id, rx } => (id, rx),
            SentRequest::CancelledBeforeWrite | SentRequest::CancelledDuringWrite => {
                return Ok(WireCall::CancelledBeforeSend);
            }
        };
        let mut reply = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                connection.pending.lock().remove(&id);
                return Ok(WireCall::CancelledAfterSend);
            }
            reply = rx => reply.unwrap_or_else(|_| Err(closed("the connection dropped"))),
        };
        collect_reply_turns(&mut reply);
        Ok(WireCall::Replied(reply))
    }

    async fn send_cancellable(
        &self,
        connection: &Connection,
        method: ControlMethod,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<SentRequest, ControlError> {
        if cancel.is_cancelled() {
            return Ok(SentRequest::CancelledBeforeWrite);
        }
        let params = with_session(params);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut line =
            serde_json::to_vec(&json!({ "id": id, "method": method.as_ref(), "params": params }))
                .map_err(|e| ControlError::new("failed", e.to_string()))?;
        line.push(b'\n');
        let mut writer = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(SentRequest::CancelledBeforeWrite),
            () = connection.shutdown.cancelled() => return Err(closed("the connection closed")),
            guard = connection.writer.lock() => guard,
        };
        if cancel.is_cancelled() {
            return Ok(SentRequest::CancelledBeforeWrite);
        }
        let (tx, rx) = oneshot::channel();
        {
            // Under the lock `receive` drains with at its end: a call that
            // comes after the drain hears the connection closed, instead of
            // waiting for an answer that never comes.
            let mut pending = connection.pending.lock();
            if !connection.open.load(Ordering::Acquire) {
                return Err(closed("the connection closed"));
            }
            pending.insert(id, tx);
        }
        let write_result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                invalidate(connection, "the connection closed after a cancelled write");
                return Ok(SentRequest::CancelledDuringWrite);
            }
            () = connection.shutdown.cancelled() => return Err(closed("the connection closed")),
            res = writer.write_all(&line) => res,
        };
        if let Err(error) = write_result {
            invalidate(connection, &error.to_string());
            return Err(closed(&error.to_string()));
        }
        drop(writer);
        Ok(SentRequest::Sent { id, rx })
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
                        .is_some_and(|c| c.open.load(Ordering::Acquire));
                    if !open {
                        let _ = control.open_running().await;
                    }
                }
            });
        }
        *self.greeting.lock() = Some((method, params));
        let slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| c.open.load(Ordering::Acquire)) {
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
        connection
            .shutdown
            .run_until_cancelled(async {
                connection.writer.lock().await.write_all(&line).await.ok();
            })
            .await;
    }

    async fn open_running(&self) -> Option<Arc<Connection>> {
        self.open_with(false).await.ok()
    }

    async fn open(&self) -> Result<Arc<Connection>, ControlError> {
        self.open_with(true).await
    }

    async fn open_with(&self, start: bool) -> Result<Arc<Connection>, ControlError> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| c.open.load(Ordering::Acquire)) {
            return Ok(connection.clone());
        }
        let (reader, writer) = self.link.connect(start).await?;
        if slot.is_some() {
            self.trees.lock().clear();
        }
        self.ledger.connected();
        let connection = attach(reader, writer);
        self.send_greeting(&connection).await;
        *slot = Some(connection.clone());
        Ok(connection)
    }
}

enum OnCancel {
    Ignore,
    Disconnect,
    Send(ControlMethod, Value),
}

enum SentRequest {
    Sent {
        id: u64,
        rx: oneshot::Receiver<Reply>,
    },
    CancelledBeforeWrite,
    CancelledDuringWrite,
}

enum WireCall {
    CancelledBeforeSend,
    CancelledAfterSend,
    Replied(Reply),
}

fn drain_pending(
    pending: &parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>,
    open: &AtomicBool,
    reason: &str,
) {
    let mut pending = pending.lock();
    open.store(false, Ordering::Release);
    for (_, reply) in pending.drain() {
        reply.send(Err(closed(reason))).ok();
    }
}

fn invalidate(connection: &Connection, reason: &str) {
    drain_pending(&connection.pending, &connection.open, reason);
    connection.shutdown.cancel();
}

fn attach(reader: Reader, writer: Writer) -> Arc<Connection> {
    let pending: Arc<parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>> = Arc::default();
    let open = Arc::new(AtomicBool::new(true));
    let shutdown = CancellationToken::new();
    let reader_shutdown = shutdown.clone();
    let replies = receive(BufReader::new(reader), pending.clone(), open.clone());
    let receive_task = tokio::spawn(async move {
        reader_shutdown.run_until_cancelled(replies).await;
        reader_shutdown.cancel();
    });
    Arc::new(Connection {
        writer: Mutex::new(writer),
        shutdown,
        pending,
        open,
        _receive_task: Some(AbortOnDrop(receive_task.abort_handle())),
    })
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
    drain_pending(
        &pending,
        &open,
        "The Agent Screen app closed the connection.",
    );
}

fn collect_reply_turns(reply: &mut Reply) {
    match reply {
        Ok(object) => Turns::collect(object),
        Err(error) => {
            // The tool's answer says the merged news once (`tools::with_turns`).
            Turns::collect_error(&mut error.message, error.turns.as_deref());
        }
    }
}

fn closed(detail: &str) -> ControlError {
    ControlError::new("unavailable", detail)
}

#[cfg(test)]
mod tests;
