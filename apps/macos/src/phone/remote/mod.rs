//! Remote phone discovery and mesh integration for EraMesh and Tailscale.
//!
//! - Persists user-configured remote Android (`adb connect`) and remote iOS
//!   (`WebDriverAgent` over TCP) endpoints in `crates/store` (`remote-phones`).
//! - Queries local EraMesh directly over `eramesh.sock` (working with both
//!   `EraMesh.app` and CLI daemons) and Tailscale (`tailscale status --json`)
//!   read-only so Add Device surfaces mesh peers and active `adb` / `wda`
//!   forwards in one click.
//! - Provides `AgentScreen share-ios` to bridge a local USB iPhone's WDA HTTP
//!   and MJPEG ports onto TCP (default `127.0.0.1` for `eramesh export set`,
//!   or `--bind eramesh` / `--bind tailscale` / `--bind <IP>`).
//!
//! `endpoints` keeps the saved list, `mesh_probe` reads EraMesh and Tailscale,
//! `mesh_merge` connects remote Android endpoints and folds them into
//! discovery, `adb_bridge` carries `adb` through EraMesh's SOCKS5 proxy (`net`)
//! with retry backoff, and `share_ios` is the `AgentScreen share-ios` command.

mod adb_bridge;
mod endpoints;
mod mesh_merge;
mod mesh_probe;
mod net;
mod share_ios;

use crate::phone::WarnThrottle;
use agent_screen_model::remote_phone::{MeshSnapshot, RemoteEndpoint, RemotePhones};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

pub(crate) use endpoints::{
    add_endpoint, cached_mesh, disconnect_remote, discover_remote_ios, endpoint_for_phone_id,
    endpoints, load_from_store, refresh_mesh, remove_endpoint_returning, retry_endpoint,
};
pub(crate) use mesh_merge::merge_remote_android;
pub(crate) use net::connect_tcp_maybe_proxy;
pub(crate) use share_ios::share_ios_cli;

const REMOTE_PROBE_WORKERS: usize = 6;

#[derive(Default)]
struct RemoteState {
    saved: RemotePhones,
    loaded: bool,
    mesh_cache: Option<(Instant, MeshSnapshot)>,
}

fn state() -> &'static Mutex<RemoteState> {
    static STATE: OnceLock<Mutex<RemoteState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RemoteState::default()))
}
fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

fn android_last_errors() -> &'static Mutex<HashMap<String, String>> {
    static ERRORS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    ERRORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Execute `f` over `items` in parallel using at most `max_workers` scoped
/// threads, preserving input order.
fn run_parallel_bounded<T, R, F>(items: Vec<T>, max_workers: usize, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 || max_workers <= 1 {
        return items.into_iter().map(f).collect();
    }
    let worker_count = items.len().min(max_workers);
    let queue = Mutex::new(items.into_iter().enumerate());
    let results: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::new());
    let f_ref = &f;
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let queue = &queue;
            let results = &results;
            scope.spawn(move || {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                    let Some((idx, item)) = next else {
                        break;
                    };
                    let out = f_ref(item);
                    results
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((idx, out));
                }
            });
        }
    });
    let mut out = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    out.sort_by_key(|(idx, _)| *idx);
    out.into_iter().map(|(_, r)| r).collect()
}

/// Diagnostics snapshot for `debugPhones`.
pub(crate) fn debug_state() -> Value {
    let mesh = cached_mesh();
    let saved: Vec<Value> = endpoints().iter().map(RemoteEndpoint::to_json).collect();
    json!({
        "eramesh": {
            "running": mesh.eramesh_running,
            "self": mesh.eramesh_self,
            "ip": mesh.eramesh_ip,
            "proxy": mesh.eramesh_proxy_addr,
            "tunnel": mesh.eramesh_tunnel_active,
        },
        "tailscale": {
            "running": mesh.tailscale_running,
            "self": mesh.tailscale_self,
            "ip": mesh.tailscale_ip,
        },
        "forwards": mesh.forwards.len(),
        "peers": mesh.peers.len(),
        "saved": saved,
    })
}
