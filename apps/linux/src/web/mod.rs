//! Loopback-only, read-only HTTP Web Preview server (`http://127.0.0.1:<port>/d/<token>`).

mod http;

use agent_screen_model::model::DisplayId;
use agent_screen_model::web_preview::{PreviewTokens, TOKEN_BYTES};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::net::TcpListener;

const MAX_CONNECTIONS: usize = 32;
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

/// Callback returning a JPEG-encoded frame for a live display.
pub(crate) type FrameSource = Arc<dyn Fn() -> anyhow::Result<Vec<u8>> + Send + Sync>;

pub(super) struct Registry {
    pub(super) tokens: PreviewTokens,
    pub(super) sources: HashMap<DisplayId, FrameSource>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            tokens: PreviewTokens::new(),
            sources: HashMap::new(),
        }
    }
}

pub(super) struct ServerState {
    pub(super) port: u16,
    pub(super) registry: Mutex<Registry>,
}

static SERVER: OnceLock<Arc<ServerState>> = OnceLock::new();

#[derive(Serialize)]
struct WebStateFile {
    port: u16,
    pid: u32,
}

#[derive(Deserialize)]
struct WebStateOwner {
    pid: u32,
}

fn random_token_bytes() -> anyhow::Result<[u8; TOKEN_BYTES]> {
    let mut out = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut out)
        .map_err(|e| anyhow::anyhow!("failed to generate secure preview token entropy: {e}"))?;
    Ok(out)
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

/// Remove this daemon's `web.json` on clean shutdown.
pub(crate) fn delete_state() {
    let path = agent_screen_mcp::endpoint::web_state_path();
    let Ok(contents) = fs_err::read_to_string(&path) else {
        return;
    };
    if let Ok(owner) = serde_json::from_str::<WebStateOwner>(&contents)
        && owner.pid == std::process::id()
    {
        fs_err::remove_file(path).ok();
    }
}

/// Start listening on `127.0.0.1:0` and record the port in `web.json`.
pub(crate) async fn start() -> anyhow::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    write_state_file(port)?;
    let state = Arc::new(ServerState {
        port,
        registry: Mutex::new(Registry::default()),
    });
    SERVER.set(state.clone()).ok();

    tokio::spawn(async move {
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let Ok(slot) = slots.clone().try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let state = state.clone();
                    tokio::spawn(async move {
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

    tracing::info!("web preview listening on http://127.0.0.1:{port}");
    Ok(port)
}

/// Issue a fresh 128-bit token for `display_id` and attach its live frame source.
pub(crate) fn register_display(
    display_id: DisplayId,
    label: impl Into<String>,
    pixels: (u32, u32),
    source: FrameSource,
) -> Option<String> {
    let state = SERVER.get()?;
    let bytes = match random_token_bytes() {
        Ok(b) => b,
        Err(error) => {
            tracing::error!("refusing web preview registration for display {display_id}: {error}");
            return None;
        }
    };
    let mut reg = state.registry.lock();
    let token = reg.tokens.issue(display_id, bytes, label, pixels);
    reg.sources.insert(display_id, source);
    Some(format!("http://127.0.0.1:{}/d/{token}", state.port))
}

/// Expire `display`'s preview token immediately.
pub(crate) fn expire_display(display: DisplayId) {
    if let Some(state) = SERVER.get() {
        let mut reg = state.registry.lock();
        let _ = reg.tokens.expire(display);
        reg.sources.remove(&display);
    }
}

/// Look up the active preview URL for `display`.
pub(crate) fn preview_url(display: DisplayId) -> Option<String> {
    let state = SERVER.get()?;
    let reg = state.registry.lock();
    reg.tokens.url_of(display, state.port)
}
