//! Loopback-only, read-only HTTP server for previewing live Agent Displays in a
//! local browser (`127.0.0.1:<port>/d/<token>`), see Web Preview in `CONTEXT.md` (ADR 0019).

mod encode;
mod feed;
mod http;
#[cfg(test)]
mod tests;

use self::feed::Registry;
use crate::mac::capture::Latest;
use crate::model::DisplayId;
use agent_screen_model::web_preview::{PreviewToken, TOKEN_BYTES};
use futures::channel::mpsc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::c_void;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const STREAM_FPS: i32 = 8;
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(125);
const INITIAL_FRAME_WAIT: Duration = Duration::from_millis(1500);
const FIRST_SEND_TIMEOUT: Duration = Duration::from_secs(4);
const FRAME_LEASE_GRACE: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);
/// Connections served at once; a further one is closed at once.
const MAX_CONNECTIONS: usize = 32;

pub(crate) enum Event {
    Subscribe {
        display: DisplayId,
        fps: i32,
        pixels: (u32, u32),
        reply: oneshot::Sender<Option<Arc<Latest>>>,
    },
    Unsubscribe {
        display: DisplayId,
    },
}

struct ServerState {
    port: u16,
    events: mpsc::UnboundedSender<Event>,
    registry: Mutex<Registry>,
    runtime: tokio::runtime::Handle,
}

static SERVER: OnceLock<Arc<ServerState>> = OnceLock::new();

unsafe extern "C" {
    fn arc4random_buf(buf: *mut c_void, nbytes: usize);
}

fn random_token_bytes() -> [u8; TOKEN_BYTES] {
    let mut out = [0u8; TOKEN_BYTES];
    // SAFETY: the pointer and length describe `out`, which is writable for exactly that many bytes.
    unsafe { arc4random_buf(out.as_mut_ptr().cast(), out.len()) };
    out
}

#[derive(Serialize)]
struct WebStateFile {
    port: u16,
    pid: u32,
}

#[derive(Deserialize)]
struct WebStateOwner {
    pid: u32,
}

fn owns_state_file(contents: &str, pid: u32) -> bool {
    let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(contents) else {
        return false;
    };
    serde_json::from_value::<WebStateOwner>(value).is_ok_and(|state| state.pid == pid)
}

fn write_state_file(port: u16) -> std::io::Result<()> {
    let path = agent_screen_mcp::endpoint::web_state_path();
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
        fs_err::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let body = serde_json::to_string(&WebStateFile {
        port,
        pid: std::process::id(),
    })
    .map_err(std::io::Error::other)?;
    fs_err::write(&tmp, body)?;
    fs_err::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).ok();
    fs_err::rename(&tmp, &path)?;
    Ok(())
}

/// Write the state file again, after a panic the app lived through
/// removed it.
pub(crate) fn restore_state() {
    if let Some(state) = SERVER.get()
        && let Err(error) = write_state_file(state.port)
    {
        tracing::warn!("web preview: couldn't write its state file again: {error}");
    }
}

/// Remove this process's web preview state file on shutdown or panic.
pub(crate) fn delete_state() {
    let path = agent_screen_mcp::endpoint::web_state_path();
    let Ok(contents) = fs_err::read_to_string(&path) else {
        return;
    };
    if owns_state_file(&contents, std::process::id()) {
        fs_err::remove_file(path).ok();
    }
}

/// The port it listens on, for `start` in the app's next run.
pub(crate) fn port() -> Option<u16> {
    SERVER.get().map(|state| state.port)
}

/// Start listening on `127.0.0.1`, at the last run's `port` when it is
/// still free, write the per-instance state file, and return the stream
/// subscription events for the main thread.
pub(crate) fn start(port: Option<u16>) -> anyhow::Result<mpsc::UnboundedReceiver<Event>> {
    let bind = |port| std::net::TcpListener::bind(("127.0.0.1", port));
    let std_listener = port.map_or_else(|| bind(0), |port| bind(port).or_else(|_| bind(0)))?;
    std_listener.set_nonblocking(true)?;
    let port = std_listener.local_addr()?.port();
    write_state_file(port)?;

    let (events_tx, events_rx) = mpsc::unbounded();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);

    std::thread::Builder::new()
        .name("agent-screen-web".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("agent-screen-web-worker")
                .enable_all()
                .build()
                .expect("tokio runtime for web preview");
            let handle = runtime.handle().clone();
            let state = Arc::new(ServerState {
                port,
                events: events_tx,
                registry: Mutex::new(Registry::default()),
                runtime: handle,
            });
            SERVER.set(state.clone()).ok();
            ready_tx.send(()).ok();

            runtime.block_on(async move {
                let listener = match TcpListener::from_std(std_listener) {
                    Ok(listener) => listener,
                    Err(error) => {
                        tracing::warn!("web preview listener failed: {error}");
                        return;
                    }
                };
                // Any local process may connect, another user's too, and
                // each connection holds a descriptor the control socket and
                // the display records also need (#288).
                let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    while connections.try_join_next().is_some() {}
                    match listener.accept().await {
                        Ok((stream, _)) => {
                            let Ok(slot) = slots.clone().try_acquire_owned() else {
                                tracing::debug!(
                                    "web preview: {MAX_CONNECTIONS} connections open; closing another"
                                );
                                drop(stream);
                                continue;
                            };
                            let state = state.clone();
                            connections.spawn(async move {
                                http::serve_connection(state, stream).await.ok();
                                drop(slot);
                            });
                        }
                        Err(error) => {
                            tracing::debug!("web preview accept failed: {error}");
                            tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                        }
                    }
                }
            });
        })?;

    ready_rx.recv().ok();
    tracing::info!("web preview listening on 127.0.0.1:{port}");
    Ok(events_rx)
}

fn doubled(points: f64) -> u32 {
    crate::num::trunc_u32(points * 2.0)
}

/// Issue a 128-bit token for `display` (`points` in display points), a fresh
/// one unless it has `token` from the last run, and return its loopback URL.
pub(crate) fn register_display(
    display: DisplayId,
    label: impl Into<String>,
    points: (f64, f64),
    token: Option<&str>,
) -> Option<String> {
    let state = SERVER.get()?;
    let pixels = (doubled(points.0), doubled(points.1));
    let mut reg = state.registry.lock();
    if let Some(old_feed) = reg.feeds.remove(&display) {
        old_feed.expire();
        state
            .events
            .unbounded_send(Event::Unsubscribe { display })
            .ok();
    }
    let bytes = token
        .and_then(PreviewToken::parse)
        .map_or_else(random_token_bytes, PreviewToken::bytes);
    let token = reg.tokens.issue(display, bytes, label, pixels);
    Some(format!("http://127.0.0.1:{}/d/{token}", state.port))
}

/// Expire `display`'s token and stop any active web preview feed immediately.
pub(crate) fn expire_display(display: DisplayId) {
    if let Some(state) = SERVER.get() {
        expire_preview(state, display);
    }
}

fn expire_preview(state: &ServerState, display: DisplayId) {
    let mut reg = state.registry.lock();
    let _ = reg.tokens.expire(display);
    if let Some(feed) = reg.feeds.remove(&display) {
        feed.expire();
        state
            .events
            .unbounded_send(Event::Unsubscribe { display })
            .ok();
    }
}

/// The token `display`'s link has, for `register_display` in the app's
/// next run.
pub(crate) fn token(display: DisplayId) -> Option<String> {
    let reg = SERVER.get()?.registry.lock();
    reg.tokens.token_of(display).map(PreviewToken::to_hex)
}

pub(crate) fn preview_url(display: DisplayId) -> Option<String> {
    let state = SERVER.get()?;
    let reg = state.registry.lock();
    reg.tokens.url_of(display, state.port)
}

pub(crate) fn debug_status() -> Value {
    let state_path = agent_screen_mcp::endpoint::web_state_path();
    let (encoded_frames, main_thread_encodes) = encode::counts();
    let Some(state) = SERVER.get() else {
        return json!({
            "port": Value::Null,
            "stateFile": state_path,
            "encodedFrames": encoded_frames,
            "mainThreadEncodes": main_thread_encodes,
            "activeClients": 0,
            "activeFeeds": 0,
            "feedGeneration": Value::Null,
        });
    };
    let reg = state.registry.lock();
    let active_clients: usize = reg
        .feeds
        .values()
        .map(|f| f.active_clients.load(Ordering::Relaxed))
        .sum();
    let feed_generation = reg.feeds.values().next().map(|f| f.generation);
    json!({
        "port": state.port,
        "stateFile": state_path,
        "encodedFrames": encoded_frames,
        "mainThreadEncodes": main_thread_encodes,
        "activeClients": active_clients,
        "activeFeeds": reg.feeds.len(),
        "feedGeneration": feed_generation,
    })
}
