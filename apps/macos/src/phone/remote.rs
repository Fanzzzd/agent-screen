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

use super::{WarnThrottle, android, ios_usb, run_cmd_with_timeout, runtime};
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, PhoneRoute, is_adb_not_connected_error};
use agent_screen_model::remote_phone::{
    DEFAULT_MJPEG_PORT, DEFAULT_WDA_PORT, MeshNetwork, MeshSnapshot, RemoteEndpoint, RemoteKind,
    RemotePhones, classify_host_network, classify_socks5_reply, encode_socks5_connect_request,
    eramesh_socks5_proxy_for as select_eramesh_socks5_proxy, format_host_port,
    is_mesh_daemon_stopped_stderr, parse_eramesh_status, parse_remote_input,
    parse_tailscale_status,
};
use agent_screen_model::wda::normalize_udid;
use idevice::pairing_file::PairingFile;
use idevice::provider::IdeviceProvider;
use idevice::usbmuxd::{Connection, UsbmuxdAddr};
use idevice::{Idevice, IdeviceError};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, Semaphore};

const MESH_CACHE_TTL: Duration = Duration::from_secs(10);
const MESH_CMD_TIMEOUT: Duration = Duration::from_millis(1500);
const ERAMESH_SOCK_NAME: &str = "eramesh.sock";
const ERAMESH_SOCK_MAX_BYTES: u64 = 1024 * 1024;
const ADB_RETRY_BASE: Duration = Duration::from_secs(12);
const ADB_RETRY_MAX: Duration = Duration::from_secs(60);
const REMOTE_PROBE_WORKERS: usize = 6;
const SHARE_MAX_CONNS: usize = 64;
const SHARE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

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

fn adb_backoff() -> &'static Mutex<AdbBackoffTracker> {
    static BACKOFF: OnceLock<Mutex<AdbBackoffTracker>> = OnceLock::new();
    BACKOFF.get_or_init(|| Mutex::new(AdbBackoffTracker::default()))
}

struct AdbProxyBridge {
    local_addr: String,
    proxy_addr: String,
    target_host: String,
    target_port: u16,
    abort: tokio::task::AbortHandle,
}

fn adb_proxy_bridges() -> &'static Mutex<HashMap<String, AdbProxyBridge>> {
    static BRIDGES: OnceLock<Mutex<HashMap<String, AdbProxyBridge>>> = OnceLock::new();
    BRIDGES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

fn check_executable_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        _ => e.to_string(),
    })?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(format!("not executable (mode {mode:#o})"));
        }
    }
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    check_executable_file(path).is_ok()
}

fn disconnect_wireless_logged(addr: &str) {
    if let Err(err) = android::disconnect_wireless(addr) {
        if is_adb_not_connected_error(&err) {
            log::debug!("remote: adb disconnect {addr}: {err}");
        } else {
            log::warn!("remote: adb disconnect {addr} failed: {err}");
        }
    }
}

fn android_last_errors() -> &'static Mutex<HashMap<String, String>> {
    static ERRORS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    ERRORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return the local EraMesh SOCKS5 proxy address to dial `host` through when
/// EraMesh runs in System Proxy mode without an active kernel TUN route.
/// Refreshes the mesh snapshot lazily once if cold (for example during
/// background phone discovery before Add Device has been opened).
pub(crate) fn eramesh_socks5_proxy_for(host: &str) -> Option<String> {
    if classify_host_network(host) != MeshNetwork::EraMesh {
        return None;
    }
    let has_cache = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mesh_cache
        .is_some();
    let mesh = if has_cache {
        cached_mesh()
    } else {
        refresh_mesh(false)
    };
    select_eramesh_socks5_proxy(host, &mesh).map(ToOwned::to_owned)
}

/// Dial `(host, port)` over RFC 1928 SOCKS5 no-auth `CONNECT` through `proxy_addr`.
pub(crate) async fn connect_via_socks5(
    proxy_addr: &str,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let req = encode_socks5_connect_request(host, port)?;
    let proxy = proxy_addr.to_string();
    let host_owned = host.to_string();
    tokio::time::timeout(timeout, async move {
        let mut stream = TcpStream::connect(&proxy)
            .await
            .map_err(|e| format!("EraMesh local proxy {proxy} is unreachable: {e}"))?;
        if let Err(err) = stream.set_nodelay(true) {
            log::warn!("remote: failed to enable TCP_NODELAY on SOCKS5 proxy {proxy}: {err}");
        }
        // SOCKS5 greeting: VER=5, NMETHODS=1, NO AUTHENTICATION (0x00).
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("EraMesh proxy handshake write failed: {e}"))?;
        let mut method_rep = [0u8; 2];
        stream
            .read_exact(&mut method_rep)
            .await
            .map_err(|e| format!("EraMesh proxy handshake read failed: {e}"))?;
        if method_rep[0] != 0x05 || method_rep[1] != 0x00 {
            return Err(format!(
                "EraMesh proxy {proxy} rejected SOCKS5 no-auth (reply {:02x} {:02x})",
                method_rep[0], method_rep[1]
            ));
        }
        stream
            .write_all(&req)
            .await
            .map_err(|e| format!("EraMesh proxy connect request failed: {e}"))?;
        let mut hdr = [0u8; 4];
        stream
            .read_exact(&mut hdr)
            .await
            .map_err(|e| format!("EraMesh proxy connect reply failed: {e}"))?;
        if hdr[0] != 0x05 {
            return Err(format!(
                "EraMesh proxy {proxy} returned invalid SOCKS5 version {:#04x}",
                hdr[0]
            ));
        }
        // Drain BND.ADDR + BND.PORT before checking REP so framing is exact.
        let addr_len = match hdr[3] {
            0x01 => 4usize,
            0x04 => 16usize,
            0x03 => {
                let mut len = [0u8; 1];
                stream
                    .read_exact(&mut len)
                    .await
                    .map_err(|e| format!("EraMesh proxy reply domain len failed: {e}"))?;
                len[0] as usize
            }
            other => {
                return Err(format!(
                    "EraMesh proxy returned unsupported address type {other:#04x}"
                ));
            }
        };
        let mut tail = vec![0u8; addr_len + 2];
        stream
            .read_exact(&mut tail)
            .await
            .map_err(|e| format!("EraMesh proxy reply address read failed: {e}"))?;
        if hdr[1] != 0x00 {
            return Err(classify_socks5_reply(hdr[1], &host_owned, port));
        }
        Ok(stream)
    })
    .await
    .map_err(|_| format!("Timed out connecting to {host}:{port} via EraMesh proxy {proxy_addr}."))?
}

/// Dial `(host, port)` directly, or automatically via EraMesh's local SOCKS5
/// proxy when EraMesh is in System Proxy mode without a kernel TUN route.
pub(crate) async fn connect_tcp_maybe_proxy(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    if let Some(proxy_addr) = eramesh_socks5_proxy_for(host) {
        return connect_via_socks5(&proxy_addr, host, port, timeout).await;
    }
    let stream = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
        .await
        .map_err(|_| format!("Timed out connecting to {host}:{port}."))?
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::ConnectionRefused => format!(
                "Reached {host}, but port {port} refused (start WebDriverAgent or AgentScreen share-ios on the remote side)."
            ),
            std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NetworkUnreachable => {
                format!("Host {host} is unreachable (check Tailscale or EraMesh connection).")
            }
            _ => format!("TCP connect to {host}:{port} failed: {err}"),
        })?;
    if let Err(err) = stream.set_nodelay(true) {
        log::warn!("remote: failed to enable TCP_NODELAY on {host}:{port}: {err}");
    }
    Ok(stream)
}

fn ensure_android_proxy_bridge(ep: &RemoteEndpoint, proxy_addr: &str) -> Result<String, String> {
    let phone_id = ep.phone_id();
    {
        let g = adb_proxy_bridges()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = g.get(&phone_id)
            && existing.proxy_addr == proxy_addr
            && existing.target_host == ep.host
            && existing.target_port == ep.port
        {
            return Ok(existing.local_addr.clone());
        }
    }
    let proxy = proxy_addr.to_string();
    let target_host = ep.host.clone();
    let target_port = ep.port;
    let (local_addr, abort) = runtime::rt().block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind local ADB EraMesh bridge failed: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("read local ADB EraMesh bridge addr failed: {e}"))?
            .to_string();
        let sem = Arc::new(Semaphore::new(16));
        let task = tokio::spawn(async move {
            let mut accept_backoff = Duration::from_millis(50);
            loop {
                let mut inbound = match listener.accept().await {
                    Ok((stream, _)) => {
                        accept_backoff = Duration::from_millis(50);
                        stream
                    }
                    Err(err) => {
                        log::warn!(
                            "remote: EraMesh ADB bridge accept error for {target_host}:{target_port}: {err}; backing off {}ms",
                            accept_backoff.as_millis()
                        );
                        tokio::time::sleep(accept_backoff).await;
                        accept_backoff = (accept_backoff * 2).min(Duration::from_secs(1));
                        continue;
                    }
                };
                let Ok(permit) = sem.clone().try_acquire_owned() else {
                    log::warn!(
                        "remote: EraMesh ADB bridge connection limit reached for {target_host}:{target_port}; dropping connection"
                    );
                    continue;
                };
                let proxy = proxy.clone();
                let host = target_host.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) = inbound.set_nodelay(true) {
                        log::warn!(
                            "remote: EraMesh ADB bridge TCP_NODELAY failed for {host}:{target_port}: {err}"
                        );
                    }
                    match connect_via_socks5(&proxy, &host, target_port, Duration::from_secs(4))
                        .await
                    {
                        Ok(mut outbound) => {
                            if let Err(err) = copy_bidirectional(&mut inbound, &mut outbound).await
                            {
                                if matches!(
                                    err.kind(),
                                    std::io::ErrorKind::BrokenPipe
                                        | std::io::ErrorKind::ConnectionReset
                                        | std::io::ErrorKind::UnexpectedEof
                                ) {
                                    log::debug!(
                                        "remote: EraMesh ADB bridge relay closed for {host}:{target_port}: {err}"
                                    );
                                } else {
                                    log::warn!(
                                        "remote: EraMesh ADB bridge relay error for {host}:{target_port}: {err}"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            warn_throttle().warn(
                                &format!("adb-bridge-socks5:{host}:{target_port}"),
                                &format!(
                                    "remote: EraMesh ADB bridge SOCKS5 connect to {host}:{target_port} via {proxy} failed: {err}"
                                ),
                            );
                        }
                    }
                });
            }
        });
        Ok::<(String, tokio::task::AbortHandle), String>((local_addr, task.abort_handle()))
    })?;
    let mut g = adb_proxy_bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(old) = g.insert(
        phone_id,
        AdbProxyBridge {
            local_addr: local_addr.clone(),
            proxy_addr: proxy_addr.to_string(),
            target_host: ep.host.clone(),
            target_port: ep.port,
            abort,
        },
    ) {
        old.abort.abort();
    }
    Ok(local_addr)
}

fn stop_android_proxy_bridge(phone_id: &str) -> Option<String> {
    let old = adb_proxy_bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id)?;
    old.abort.abort();
    Some(old.local_addr)
}

/// Capped exponential backoff after failed `adb connect` attempts:
/// `12s -> 24s -> 48s -> 60s`.
fn adb_backoff_duration(consecutive_failures: u32) -> Duration {
    if consecutive_failures == 0 {
        return Duration::ZERO;
    }
    let shift = consecutive_failures.saturating_sub(1).min(4);
    let secs = ADB_RETRY_BASE
        .as_secs()
        .saturating_mul(1u64 << shift)
        .min(ADB_RETRY_MAX.as_secs());
    Duration::from_secs(secs)
}

#[derive(Clone, Debug, Default)]
struct AdbAttemptState {
    failures: u32,
    last_finished: Option<Instant>,
    in_flight: bool,
    generation: u64,
}

#[derive(Default)]
struct AdbBackoffTracker {
    entries: HashMap<String, AdbAttemptState>,
}

impl AdbBackoffTracker {
    /// If `addr` is eligible at `now`, marks it in-flight and returns its
    /// generation token; returns `None` while already in-flight or inside its
    /// post-completion backoff window.
    fn begin(&mut self, addr: &str, now: Instant) -> Option<u64> {
        let entry = self.entries.entry(addr.to_string()).or_default();
        if entry.in_flight {
            return None;
        }
        if let Some(finished) = entry.last_finished
            && now.saturating_duration_since(finished) < adb_backoff_duration(entry.failures)
        {
            return None;
        }
        entry.in_flight = true;
        Some(entry.generation)
    }

    /// Record attempt completion AFTER the blocking `adb connect` returns.
    /// Ignores stale completions if `reset()` bumped the generation mid-flight.
    fn finish(&mut self, addr: &str, token: u64, succeeded: bool, finished_at: Instant) {
        let Some(entry) = self.entries.get_mut(addr) else {
            return;
        };
        if entry.generation != token {
            return;
        }
        entry.in_flight = false;
        if succeeded {
            entry.failures = 0;
            entry.last_finished = None;
        } else {
            entry.failures = entry.failures.saturating_add(1);
            entry.last_finished = Some(finished_at);
        }
    }

    /// Clear backoff immediately (manual retry, re-add, or observed online).
    fn reset(&mut self, addr: &str) {
        let entry = self.entries.entry(addr.to_string()).or_default();
        entry.failures = 0;
        entry.last_finished = None;
        entry.in_flight = false;
        entry.generation = entry.generation.wrapping_add(1);
    }

    fn remove(&mut self, addr: &str) {
        self.entries.remove(addr);
    }
}

/// Load persisted remote phones from `crates/store` (ADR 0035). Safe to call
/// multiple times; only hits SQLite once.
pub fn load_from_store() {
    let mut g = state().lock().unwrap_or_else(|e| e.into_inner());
    if g.loaded {
        return;
    }
    g.loaded = true;
    if let Some(saved) = crate::state::store().get::<RemotePhones>() {
        g.saved = saved;
    }
}

fn save_to_store(saved: &RemotePhones) {
    if !crate::state::store().put(saved) {
        log::warn!("phone: failed to persist remote-phones record");
    }
}

fn env_endpoints() -> Vec<RemoteEndpoint> {
    let Ok(raw) = std::env::var("AGENTSCREEN_REMOTE_PHONES") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse_remote_input(trimmed, None) {
            Ok(ep) => out.push(ep),
            Err(err) => {
                warn_throttle().warn(
                    &format!("env-remote:{trimmed}"),
                    &format!(
                        "remote: ignoring invalid AGENTSCREEN_REMOTE_PHONES entry {trimmed:?}: {err}"
                    ),
                );
            }
        }
    }
    out
}

/// All active remote endpoints (saved in store + any `AGENTSCREEN_REMOTE_PHONES`).
pub fn endpoints() -> Vec<RemoteEndpoint> {
    load_from_store();
    let mut list = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .saved
        .endpoints
        .clone();
    for ep in env_endpoints() {
        let id = ep.phone_id();
        if !list.iter().any(|existing| existing.phone_id() == id) {
            list.push(ep);
        }
    }
    list
}

/// Look up a configured remote endpoint by `PhoneId`.
pub fn endpoint_for_phone_id(phone_id: &str) -> Option<RemoteEndpoint> {
    endpoints().into_iter().find(|e| e.phone_id() == phone_id)
}

/// Save a remote endpoint to the store and clear any negative retry cooldown.
pub fn add_endpoint(endpoint: RemoteEndpoint) -> RemoteEndpoint {
    load_from_store();
    let raw_addr = endpoint.addr_string();
    let raw_serial = endpoint.serial();
    let mut normalized = RemotePhones::default();
    normalized.upsert(endpoint.clone());
    let saved_ep = normalized.endpoints.pop().unwrap_or(endpoint);
    let mut g = state().lock().unwrap_or_else(|e| e.into_inner());
    g.saved.upsert(saved_ep.clone());
    let snapshot = g.saved.clone();
    drop(g);
    {
        let mut b = adb_backoff().lock().unwrap_or_else(|e| e.into_inner());
        b.reset(&raw_addr);
        if saved_ep.addr_string() != raw_addr {
            b.reset(&saved_ep.addr_string());
        }
    }
    save_to_store(&snapshot);
    if saved_ep.kind == RemoteKind::IosWda {
        ios_usb::invalidate_probe(&raw_serial);
        if saved_ep.serial() != raw_serial {
            ios_usb::invalidate_probe(&saved_ep.serial());
        }
    }
    saved_ep
}

/// Remove a saved remote endpoint by `PhoneId` from the store and retry state
/// without spawning background teardown, returning the removed endpoint so the
/// caller can run [`disconnect_remote`] before refreshing discovery.
pub fn remove_endpoint_returning(phone_id: &str) -> Option<RemoteEndpoint> {
    load_from_store();
    let mut g = state().lock().unwrap_or_else(|e| e.into_inner());
    let ep = g.saved.take_by_id(phone_id)?;
    let snapshot = g.saved.clone();
    drop(g);
    adb_backoff()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&ep.addr_string());
    save_to_store(&snapshot);
    Some(ep)
}

/// Synchronously tear down transport state for a removed remote endpoint
/// (`adb disconnect` for Android, `stop_tunnels` + probe invalidation for iOS
/// WDA). Blocking for Android: call off the main thread.
pub fn disconnect_remote(ep: &RemoteEndpoint) {
    match ep.kind {
        RemoteKind::Android => {
            let pid = ep.phone_id();
            android_last_errors()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pid);
            if let Some(bridge_addr) = stop_android_proxy_bridge(&pid) {
                disconnect_wireless_logged(&bridge_addr);
            }
            let addr = ep.addr_string();
            disconnect_wireless_logged(&addr);
        }
        RemoteKind::IosWda => {
            let serial = ep.serial();
            ios_usb::stop_tunnels(&serial);
            ios_usb::invalidate_probe(&serial);
        }
    }
}

/// Clear cached retry backoff for `phone_id` so the next scan retries immediately.
pub fn retry_endpoint(phone_id: &str) {
    if let Some(ep) = endpoint_for_phone_id(phone_id) {
        match ep.kind {
            RemoteKind::Android => {
                adb_backoff()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reset(&ep.addr_string());
            }
            RemoteKind::IosWda => {
                ios_usb::invalidate_probe(&ep.serial());
            }
        }
    }
}

/// Return the last cached EraMesh/Tailscale snapshot without blocking UI threads.
pub fn cached_mesh() -> MeshSnapshot {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mesh_cache
        .as_ref()
        .map(|(_, s)| s.clone())
        .unwrap_or_default()
}

/// Probe EraMesh and Tailscale status off the main thread, caching for 10 s.
pub fn refresh_mesh(force: bool) -> MeshSnapshot {
    if !force {
        let g = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, snap)) = &g.mesh_cache
            && at.elapsed() < MESH_CACHE_TTL
        {
            return snap.clone();
        }
    }

    let h_era = std::thread::spawn(query_eramesh_status);
    let h_ts = std::thread::spawn(query_tailscale_status);

    let mut snap = MeshSnapshot::default();
    match h_era.join() {
        Ok(Some(json)) => parse_eramesh_status(&json, &mut snap),
        Ok(None) => {}
        Err(_) => log::warn!("remote: EraMesh status probe thread panicked"),
    }
    match h_ts.join() {
        Ok(Some(json)) => parse_tailscale_status(&json, &mut snap),
        Ok(None) => {}
        Err(_) => log::warn!("remote: Tailscale status probe thread panicked"),
    }

    state().lock().unwrap_or_else(|e| e.into_inner()).mesh_cache =
        Some((Instant::now(), snap.clone()));
    snap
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
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some((idx, item)) = next else {
                        break;
                    };
                    let out = f_ref(item);
                    results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((idx, out));
                }
            });
        }
    });
    let mut out = results.into_inner().unwrap_or_else(|e| e.into_inner());
    out.sort_by_key(|(idx, _)| *idx);
    out.into_iter().map(|(_, r)| r).collect()
}

fn mesh_alias_ips_for(ep: &RemoteEndpoint, mesh: &MeshSnapshot) -> Vec<String> {
    if ep.host.parse::<IpAddr>().is_ok() {
        return Vec::new();
    }
    let want = ep.host.trim().trim_end_matches('.').to_ascii_lowercase();
    let mut ips = Vec::new();
    for peer in &mesh.peers {
        let dns_matches = peer
            .dns_name
            .as_deref()
            .is_some_and(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(&want));
        let name_matches = peer.name.trim().eq_ignore_ascii_case(&want);
        if (dns_matches || name_matches)
            && peer.host.parse::<IpAddr>().is_ok()
            && !ips.contains(&peer.host)
        {
            ips.push(peer.host.clone());
        }
    }
    ips
}

fn parse_connected_addr_from_adb_output(out: &str) -> Option<String> {
    let lower = out.to_ascii_lowercase();
    let idx = lower.find("connected to ")?;
    let rest = out[idx + "connected to ".len()..].trim();
    let token = rest.split_whitespace().next()?;
    (!token.is_empty()).then(|| token.to_string())
}

fn find_matching_android_index(
    all: &[PhoneInfo],
    ep: &RemoteEndpoint,
    alias_addrs: &[String],
) -> Option<usize> {
    let id = ep.phone_id();
    if let Some(idx) = all.iter().position(|p| p.id == id) {
        return Some(idx);
    }
    if alias_addrs.is_empty() {
        return None;
    }
    all.iter()
        .position(|p| p.platform == PhonePlatform::Android && alias_addrs.contains(&p.serial))
}

struct AndroidMergeOps<D, C, R> {
    disconnect: D,
    connect: C,
    rediscover: R,
}

fn merge_remote_android_with<D, C, R>(
    all: &mut Vec<PhoneInfo>,
    android_endpoints: &[RemoteEndpoint],
    mesh: &MeshSnapshot,
    backoff: &Mutex<AdbBackoffTracker>,
    ops: AndroidMergeOps<D, C, R>,
) where
    D: Fn(&str) + Sync,
    C: Fn(&str) -> Result<String, String> + Sync,
    R: FnOnce() -> Vec<PhoneInfo>,
{
    if android_endpoints.is_empty() {
        return;
    }

    let mut alias_map: HashMap<String, Vec<String>> = HashMap::new();
    for ep in android_endpoints {
        let addrs: Vec<String> = mesh_alias_ips_for(ep, mesh)
            .into_iter()
            .map(|ip| format_host_port(&ip, ep.port))
            .collect();
        alias_map.insert(ep.phone_id(), addrs);
    }

    struct PendingConnect {
        phone_id: String,
        addr: String,
        token: u64,
        disconnect_addrs: Vec<String>,
    }

    let mut pending = Vec::new();
    let now = Instant::now();
    for ep in android_endpoints {
        let id = ep.phone_id();
        let addr = ep.addr_string();
        let aliases = alias_map.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(idx) = find_matching_android_index(all, ep, aliases) {
            if all[idx].available {
                backoff
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reset(&addr);
                continue;
            }
            // Existing entry is offline/unavailable (zombie wireless ADB
            // transport): disconnect before connecting so `adb connect` does
            // not return "already connected" while staying offline.
            let mut disconnect_addrs = vec![addr.clone()];
            if all[idx].serial != addr {
                disconnect_addrs.push(all[idx].serial.clone());
            }
            if let Some(token) = backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .begin(&addr, now)
            {
                pending.push(PendingConnect {
                    phone_id: id,
                    addr,
                    token,
                    disconnect_addrs,
                });
            }
        } else if let Some(token) = backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(&addr, now)
        {
            pending.push(PendingConnect {
                phone_id: id,
                addr,
                token,
                disconnect_addrs: Vec::new(),
            });
        }
    }

    let AndroidMergeOps {
        disconnect,
        connect,
        rediscover,
    } = ops;
    let results = run_parallel_bounded(pending, REMOTE_PROBE_WORKERS, |job| {
        for target in &job.disconnect_addrs {
            disconnect(target);
        }
        let res = connect(&job.addr);
        let finished_at = Instant::now();
        backoff.lock().unwrap_or_else(|e| e.into_inner()).finish(
            &job.addr,
            job.token,
            res.is_ok(),
            finished_at,
        );
        (job.phone_id, job.addr, res)
    });

    let mut connected_new_android = false;
    for (phone_id, addr, res) in results {
        match res {
            Ok(stdout) => {
                connected_new_android = true;
                android_last_errors()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&phone_id);
                if let Some(connected_addr) = parse_connected_addr_from_adb_output(&stdout) {
                    let entry = alias_map.entry(phone_id).or_default();
                    if !entry.contains(&connected_addr) {
                        entry.push(connected_addr);
                    }
                }
            }
            Err(err) => {
                log::warn!("remote: adb connect {addr} failed: {err}");
                android_last_errors()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        phone_id,
                        format!("Remote Android at {addr} failed to connect: {err}"),
                    );
            }
        }
    }

    if connected_new_android {
        let refreshed = rediscover();
        for fresh in refreshed {
            if let Some(existing) = all.iter_mut().find(|p| p.id == fresh.id) {
                *existing = fresh;
            } else {
                all.push(fresh);
            }
        }
    }

    for ep in android_endpoints {
        let id = ep.phone_id();
        let aliases = alias_map.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(idx) = find_matching_android_index(all, ep, aliases) {
            android_last_errors()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            let existing = &mut all[idx];
            existing.route = PhoneRoute::AdbEndpoint;
            if ep.name.is_some() || ep.network != MeshNetwork::Direct {
                let badge = ep.network.label();
                if !existing.name.contains(badge) {
                    if let Some(ref custom) = ep.name {
                        existing.name = format!("{custom} ({badge})");
                    } else {
                        existing.name = format!("{} ({badge})", existing.name);
                    }
                }
            }
        } else {
            let err_detail = android_last_errors()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .cloned();
            let note = err_detail.unwrap_or_else(|| {
                format!(
                    "Remote Android at {} is unreachable over {}. Check your mesh connection and ensure wireless ADB is listening on port {}.",
                    ep.addr_string(),
                    ep.network.label(),
                    ep.port,
                )
            });
            all.push(PhoneInfo {
                id,
                platform: PhonePlatform::Android,
                route: agent_screen_model::phone::PhoneRoute::AdbEndpoint,
                name: ep.display_name(),
                serial: ep.serial(),
                os_version: None,
                screen_size: (1080, 2400),
                available: false,
                status_note: Some(note),
                is_physical: true,
            });
        }
    }
}

/// Connect due remote Android endpoints in parallel and merge them into `all`.
pub(super) fn merge_remote_android(all: &mut Vec<PhoneInfo>) {
    let android_endpoints: Vec<RemoteEndpoint> = endpoints()
        .into_iter()
        .filter(|e| e.kind == RemoteKind::Android)
        .collect();
    if android_endpoints.is_empty() {
        return;
    }
    let has_cache = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mesh_cache
        .is_some();
    let mesh = if has_cache {
        cached_mesh()
    } else {
        refresh_mesh(false)
    };
    // When EraMesh runs in System Proxy mode without a kernel TUN route, bridge
    // EraMesh Android targets over a local loopback forwarder into EraMesh's
    // SOCKS5 proxy so `adb connect` works without requiring root TUN.
    let mut effective_endpoints: Vec<RemoteEndpoint> = Vec::with_capacity(android_endpoints.len());
    let mut bridged_ids: HashMap<String, (String, RemoteEndpoint)> = HashMap::new();
    let mut proxy_failed_endpoints: Vec<(RemoteEndpoint, String)> = Vec::new();
    for ep in &android_endpoints {
        if let Some(proxy_addr) = select_eramesh_socks5_proxy(&ep.host, &mesh) {
            let pid = ep.phone_id();
            let warn_key = format!("eramesh-adb-proxy:{pid}");
            let preflight = runtime::rt().block_on(connect_via_socks5(
                proxy_addr,
                &ep.host,
                ep.port,
                Duration::from_secs(2),
            ));
            match preflight {
                Ok(_probe_stream) => {
                    warn_throttle().clear(&warn_key);
                    android_last_errors()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&pid);
                    match ensure_android_proxy_bridge(ep, proxy_addr) {
                        Ok(local_addr) => {
                            match parse_remote_input(&local_addr, Some(RemoteKind::Android)) {
                                Ok(mut bridged) => {
                                    bridged.name = ep.name.clone();
                                    bridged.network = MeshNetwork::EraMesh;
                                    bridged_ids.insert(bridged.phone_id(), (pid, ep.clone()));
                                    effective_endpoints.push(bridged);
                                    continue;
                                }
                                Err(parse_err) => {
                                    let msg = format!(
                                        "EraMesh ADB bridge produced invalid local address {local_addr:?}: {parse_err}"
                                    );
                                    warn_throttle().warn(&warn_key, &format!("remote: {msg}"));
                                    android_last_errors()
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(pid.clone(), msg.clone());
                                    proxy_failed_endpoints.push((ep.clone(), msg));
                                    continue;
                                }
                            }
                        }
                        Err(bridge_err) => {
                            warn_throttle().warn(
                                &warn_key,
                                &format!(
                                    "remote: failed to start EraMesh ADB proxy bridge for {}: {bridge_err}",
                                    ep.addr_string()
                                ),
                            );
                            android_last_errors()
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(pid.clone(), bridge_err.clone());
                            proxy_failed_endpoints.push((ep.clone(), bridge_err));
                            continue;
                        }
                    }
                }
                Err(reason) => {
                    warn_throttle().warn(
                        &warn_key,
                        &format!(
                            "remote: EraMesh SOCKS5 preflight for {} via {proxy_addr} failed: {reason}",
                            ep.addr_string()
                        ),
                    );
                    android_last_errors()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(pid.clone(), reason.clone());
                    if let Some(old_addr) = stop_android_proxy_bridge(&pid) {
                        disconnect_wireless_logged(&old_addr);
                    }
                    // No kernel TUN route exists in proxy mode; skip a doomed
                    // direct `adb connect` and surface the real SOCKS5 error.
                    proxy_failed_endpoints.push((ep.clone(), reason));
                    continue;
                }
            }
        }
        effective_endpoints.push(ep.clone());
    }
    merge_remote_android_with(
        all,
        &effective_endpoints,
        &mesh,
        adb_backoff(),
        AndroidMergeOps {
            disconnect: disconnect_wireless_logged,
            connect: android::connect_wireless,
            rediscover: android::discover,
        },
    );
    // Preserve stable remote phone IDs and display names for bridged endpoints.
    for info in all.iter_mut() {
        if let Some((canonical_id, orig)) = bridged_ids.get(&info.id) {
            info.id = canonical_id.clone();
            if info.name.contains("127.0.0.1") {
                info.name = orig.display_name();
            }
        }
    }
    // Surface offline cards with the real SOCKS5/bridge error for proxy-mode
    // EraMesh Android targets whose preflight or bridge setup failed.
    for (ep, reason) in proxy_failed_endpoints {
        let id = ep.phone_id();
        if let Some(existing) = all.iter_mut().find(|p| p.id == id) {
            if !existing.available {
                existing.status_note = Some(reason);
            }
        } else {
            all.push(PhoneInfo {
                id,
                platform: PhonePlatform::Android,
                route: agent_screen_model::phone::PhoneRoute::AdbEndpoint,
                name: ep.display_name(),
                serial: ep.serial(),
                os_version: None,
                screen_size: (1080, 2400),
                available: false,
                status_note: Some(reason),
                is_physical: true,
            });
        }
    }
}

/// Probe all configured remote iOS WDA endpoints concurrently in a bounded
/// worker pool so offline peers never stall local USB discovery.
pub(super) fn discover_remote_ios() -> Vec<PhoneInfo> {
    let ios_endpoints: Vec<RemoteEndpoint> = endpoints()
        .into_iter()
        .filter(|e| e.kind == RemoteKind::IosWda)
        .collect();
    run_parallel_bounded(ios_endpoints, REMOTE_PROBE_WORKERS, |ep| {
        let id = ep.phone_id();
        let serial = ep.serial();
        let (available, screen_size, status_note) =
            match ios_usb::probe_remote_endpoint_detailed(&ep) {
                Ok(size) => (true, size, None),
                Err(reason) => (false, (1179, 2556), Some(reason)),
            };
        PhoneInfo {
            id,
            platform: PhonePlatform::IosUsb,
            route: agent_screen_model::phone::PhoneRoute::IosWdaEndpoint,
            name: ep.display_name(),
            serial,
            os_version: None,
            screen_size,
            available,
            status_note,
            is_physical: true,
        }
    })
}

/// Diagnostics snapshot for `debugPhones`.
pub fn debug_state() -> Value {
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

fn find_eramesh_bin() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("ERAMESH_BIN").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        match check_executable_file(&p) {
            Ok(()) => {
                warn_throttle().clear("eramesh-env-bin");
                return Some(p);
            }
            Err(reason) => {
                warn_throttle().warn(
                    "eramesh-env-bin",
                    &format!(
                        "remote: ERAMESH_BIN={} is unusable ({reason}); falling back to standard locations",
                        p.display()
                    ),
                );
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local = PathBuf::from(home).join(".local/share/eramesh/bin/eramesh");
        if is_executable_file(&local) {
            return Some(local);
        }
    }
    for path in ["/opt/homebrew/bin/eramesh", "/usr/local/bin/eramesh"] {
        let p = Path::new(path);
        if is_executable_file(p) {
            return Some(p.to_path_buf());
        }
    }
    find_in_path("eramesh")
}

/// Ordered candidate EraMesh state directories (deduplicated):
/// 1. `$ERAMESH_STATE`
/// 2. `desktop.json` `state_dir`
/// 3. `~/Library/Application Support/dev.erasuite.eramesh/mesh` (`EraMesh.app` default)
/// 4. `~/.eramesh` (CLI default)
/// 5. `~/.local/state/eramesh`
fn eramesh_state_dir_candidates(env_state: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut raw = Vec::new();
    if let Some(dir) = env_state
        && !dir.as_os_str().is_empty()
    {
        raw.push(dir.to_path_buf());
    }
    if let Some(home) = home {
        let desktop_cfg =
            home.join("Library/Application Support/dev.erasuite.eramesh/desktop.json");
        match std::fs::read_to_string(&desktop_cfg) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(val) => {
                    warn_throttle().clear("eramesh-desktop-json");
                    if let Some(dir) = val
                        .get("state_dir")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        raw.push(PathBuf::from(dir));
                    }
                }
                Err(err) => {
                    warn_throttle().warn(
                        "eramesh-desktop-json",
                        &format!(
                            "remote: failed to parse EraMesh desktop config {}: {err}",
                            desktop_cfg.display()
                        ),
                    );
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                warn_throttle().warn(
                    "eramesh-desktop-json",
                    &format!(
                        "remote: failed to read EraMesh desktop config {}: {err}",
                        desktop_cfg.display()
                    ),
                );
            }
        }
        raw.push(home.join("Library/Application Support/dev.erasuite.eramesh/mesh"));
        raw.push(home.join(".eramesh"));
        raw.push(home.join(".local/state/eramesh"));
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in raw {
        if seen.insert(dir.clone()) {
            out.push(dir);
        }
    }
    out
}

fn eramesh_socket_path(dir: &Path) -> Option<PathBuf> {
    let sock = dir.join(ERAMESH_SOCK_NAME);
    match std::fs::symlink_metadata(&sock) {
        Ok(meta) => meta.file_type().is_socket().then_some(sock),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warn_throttle().warn(
                &format!("eramesh-sock-stat:{}", sock.display()),
                &format!(
                    "remote: failed to inspect EraMesh socket {}: {err}",
                    sock.display()
                ),
            );
            None
        }
    }
}

#[cfg(unix)]
fn unix_peer_matches_euid(stream: &UnixStream) -> Result<bool, std::io::Error> {
    use std::os::fd::AsRawFd;
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream.as_raw_fd()` is an open Unix domain socket owned by
    // `stream`, `euid`/`egid` are valid stack pointers, and `geteuid` has no
    // preconditions.
    unsafe {
        if libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(euid == libc::geteuid())
    }
}

#[derive(Debug)]
enum ErameshSocketError {
    /// Stale `eramesh.sock` left behind by a stopped daemon (`ECONNREFUSED`).
    ConnectRefused,
    /// Real transport, timeout, ownership, framing, or JSON parse failure.
    Other(String),
}

fn query_eramesh_socket(sock_path: &Path, timeout: Duration) -> Result<Value, ErameshSocketError> {
    let mut stream = UnixStream::connect(sock_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::ConnectionRefused {
            ErameshSocketError::ConnectRefused
        } else {
            ErameshSocketError::Other(format!("connect failed: {err}"))
        }
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| ErameshSocketError::Other(format!("set_read_timeout failed: {e}")))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| ErameshSocketError::Other(format!("set_write_timeout failed: {e}")))?;
    match unix_peer_matches_euid(&stream) {
        Ok(true) => {}
        Ok(false) => {
            return Err(ErameshSocketError::Other(
                "refused socket owned by another user".into(),
            ));
        }
        Err(err) => {
            return Err(ErameshSocketError::Other(format!(
                "getpeereid failed: {err}"
            )));
        }
    }
    stream
        .write_all(b"{\"cmd\":\"status\"}\n")
        .map_err(|e| ErameshSocketError::Other(format!("write failed: {e}")))?;
    stream
        .flush()
        .map_err(|e| ErameshSocketError::Other(format!("flush failed: {e}")))?;

    let mut reader = BufReader::new(stream.take(ERAMESH_SOCK_MAX_BYTES + 1));
    let mut buf = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        let chunk = match reader.fill_buf() {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ErameshSocketError::Other(format!("read failed: {err}"))),
        };
        if chunk.is_empty() {
            break;
        }
        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        }
        let len = chunk.len();
        buf.extend_from_slice(chunk);
        reader.consume(len);
        if buf.len() as u64 > ERAMESH_SOCK_MAX_BYTES {
            return Err(ErameshSocketError::Other(format!(
                "response exceeded {ERAMESH_SOCK_MAX_BYTES} byte limit"
            )));
        }
        if Instant::now() >= deadline {
            return Err(ErameshSocketError::Other("read timed out".into()));
        }
    }
    if buf.is_empty() {
        return Err(ErameshSocketError::Other("empty response".into()));
    }
    if buf.len() as u64 > ERAMESH_SOCK_MAX_BYTES {
        return Err(ErameshSocketError::Other(format!(
            "response exceeded {ERAMESH_SOCK_MAX_BYTES} byte limit"
        )));
    }
    if buf.last() != Some(&b'\n') {
        return Err(ErameshSocketError::Other(
            "response truncated before newline".into(),
        ));
    }
    serde_json::from_slice::<Value>(&buf)
        .map_err(|e| ErameshSocketError::Other(format!("invalid JSON: {e}")))
}

fn eramesh_json_is_active(val: &Value) -> bool {
    let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let running = val.get("running").and_then(Value::as_bool).unwrap_or(true);
    ok && running
}

struct ErameshDirProbe {
    active: Option<Value>,
    saw_error: Option<String>,
}

fn query_eramesh_from_dirs_detailed(dirs: &[PathBuf], timeout: Duration) -> ErameshDirProbe {
    let mut saw_error: Option<String> = None;
    // Prefer directories that actually contain a live `eramesh.sock`.
    for dir in dirs {
        let Some(sock) = eramesh_socket_path(dir) else {
            continue;
        };
        let key = format!("eramesh-sock:{}", sock.display());
        match query_eramesh_socket(&sock, timeout) {
            Ok(val) => {
                warn_throttle().clear(&key);
                if eramesh_json_is_active(&val) {
                    return ErameshDirProbe {
                        active: Some(val),
                        saw_error: None,
                    };
                }
            }
            Err(ErameshSocketError::ConnectRefused) => {
                log::debug!(
                    "remote: stale EraMesh socket {} refused connection",
                    sock.display()
                );
            }
            Err(ErameshSocketError::Other(reason)) => {
                let full = format!("{}: {reason}", sock.display());
                warn_throttle().warn(&key, &format!("remote: EraMesh socket {full}"));
                saw_error = Some(full);
            }
        }
    }
    ErameshDirProbe {
        active: None,
        saw_error,
    }
}

#[cfg(test)]
fn query_eramesh_from_dirs(dirs: &[PathBuf], timeout: Duration) -> Option<Value> {
    query_eramesh_from_dirs_detailed(dirs, timeout).active
}

fn query_eramesh_status() -> Option<Value> {
    let env_state = std::env::var_os("ERAMESH_STATE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let dirs = eramesh_state_dir_candidates(env_state.as_deref(), home.as_deref());

    // 1. Direct `eramesh.sock` query (works with `EraMesh.app` without CLI).
    let probe = query_eramesh_from_dirs_detailed(&dirs, MESH_CMD_TIMEOUT);
    if let Some(val) = probe.active {
        warn_throttle().clear("eramesh-cli");
        return Some(val);
    }

    // 2. Fallback to CLI if installed.
    let bin = find_eramesh_bin()?;
    if let Some(ref sock_err) = probe.saw_error {
        warn_throttle().warn(
            "eramesh-cli-fallback",
            &format!(
                "remote: eramesh.sock failed ({sock_err}); falling back to CLI {}",
                bin.display()
            ),
        );
    }
    let state_dir = dirs
        .iter()
        .find(|d| eramesh_socket_path(d).is_some())
        .or_else(|| dirs.iter().find(|d| d.is_dir()));
    let mut args: Vec<OsString> = vec![OsString::from("status"), OsString::from("--json")];
    if let Some(dir) = state_dir {
        args.push(OsString::from("--state"));
        args.push(dir.as_os_str().to_os_string());
    }
    let out = match run_cmd_with_timeout(&bin, &args, MESH_CMD_TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            warn_throttle().warn(
                "eramesh-cli",
                &format!("remote: {} status --json failed: {err}", bin.display()),
            );
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        if is_mesh_daemon_stopped_stderr(&detail) {
            log::debug!(
                "remote: {} status --json indicates stopped daemon: {detail}",
                bin.display()
            );
            warn_throttle().clear("eramesh-cli");
        } else {
            warn_throttle().warn(
                "eramesh-cli",
                &format!(
                    "remote: {} status --json exited {}{}",
                    bin.display(),
                    out.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                ),
            );
        }
        return None;
    }
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => {
            warn_throttle().clear("eramesh-cli");
            Some(val)
        }
        Err(err) => {
            warn_throttle().warn(
                "eramesh-cli",
                &format!(
                    "remote: {} status --json returned invalid JSON: {err}",
                    bin.display()
                ),
            );
            None
        }
    }
}

fn tailscale_bin_candidates() -> Vec<PathBuf> {
    let mut raw = vec![
        PathBuf::from("/opt/homebrew/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
    ];
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            raw.push(dir.join("tailscale"));
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in raw {
        if !is_executable_file(&p) {
            continue;
        }
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            out.push(p);
        }
    }
    out
}

fn query_tailscale_status_from_bins(bins: &[PathBuf], timeout: Duration) -> Option<Value> {
    let mut fallback: Option<Value> = None;
    let mut real_errors: Vec<String> = Vec::new();
    for bin in bins {
        let out = match run_cmd_with_timeout(bin, &["status", "--json"], timeout) {
            Ok(out) => out,
            Err(err) => {
                real_errors.push(format!("{}: {err}", bin.display()));
                continue;
            }
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            if is_mesh_daemon_stopped_stderr(&detail) {
                log::debug!(
                    "remote: {} status --json indicates stopped/disconnected daemon: {detail}",
                    bin.display()
                );
            } else {
                real_errors.push(format!(
                    "{}: exit {}{}",
                    bin.display(),
                    out.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(" ({detail})")
                    }
                ));
            }
            continue;
        }
        let val = match serde_json::from_slice::<Value>(&out.stdout) {
            Ok(val) => val,
            Err(err) => {
                real_errors.push(format!("{}: invalid JSON ({err})", bin.display()));
                continue;
            }
        };
        if val.get("BackendState").and_then(Value::as_str) == Some("Running") {
            if !real_errors.is_empty() {
                warn_throttle().warn(
                    "tailscale-cli-fallback",
                    &format!(
                        "remote: Tailscale CLI fallback to {} after earlier binary errors: {}",
                        bin.display(),
                        real_errors.join("; ")
                    ),
                );
            } else {
                warn_throttle().clear("tailscale-cli-fallback");
            }
            warn_throttle().clear("tailscale-cli");
            return Some(val);
        }
        if fallback.is_none() {
            fallback = Some(val);
        }
    }
    if fallback.is_some() {
        warn_throttle().clear("tailscale-cli");
    } else if !real_errors.is_empty() {
        warn_throttle().warn(
            "tailscale-cli",
            &format!(
                "remote: tailscale status --json failed: {}",
                real_errors.join("; ")
            ),
        );
    }
    fallback
}

fn query_tailscale_status() -> Option<Value> {
    let bins = tailscale_bin_candidates();
    query_tailscale_status_from_bins(&bins, MESH_CMD_TIMEOUT)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShareBindTarget {
    EraMesh,
    Tailscale,
    Ip(IpAddr),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShareIosConfig {
    udid: Option<String>,
    bind: ShareBindTarget,
    http_port: u16,
    mjpeg_port: u16,
    start_wda: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShareIosArgOutcome {
    Help,
    Run(ShareIosConfig),
}

fn parse_share_ios_args(args: &[String]) -> Result<ShareIosArgOutcome, String> {
    let mut udid: Option<String> = None;
    let mut bind = ShareBindTarget::Ip(IpAddr::from([127, 0, 0, 1]));
    let mut http_port: u16 = DEFAULT_WDA_PORT;
    let mut mjpeg_port: u16 = DEFAULT_MJPEG_PORT;
    let mut start_wda = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(ShareIosArgOutcome::Help),
            "--udid" => {
                let Some(val) = args.get(i + 1).filter(|s| !s.trim().is_empty()) else {
                    return Err("missing value for --udid".into());
                };
                udid = Some(val.clone());
                i += 2;
            }
            "--bind" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --bind".into());
                };
                bind = match val.to_ascii_lowercase().as_str() {
                    "eramesh" | "mesh" => ShareBindTarget::EraMesh,
                    "tailscale" | "ts" => ShareBindTarget::Tailscale,
                    _ => {
                        let stripped = val
                            .trim()
                            .strip_prefix('[')
                            .and_then(|s| s.strip_suffix(']'))
                            .unwrap_or(val.trim());
                        let ip = stripped
                            .parse::<IpAddr>()
                            .map_err(|_| format!("invalid --bind IP '{val}'"))?;
                        ShareBindTarget::Ip(ip)
                    }
                };
                i += 2;
            }
            "--port" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --port".into());
                };
                match val.parse::<u16>() {
                    Ok(p) if p != 0 => {
                        http_port = p;
                        i += 2;
                    }
                    _ => return Err(format!("invalid --port '{val}'")),
                }
            }
            "--mjpeg-port" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --mjpeg-port".into());
                };
                match val.parse::<u16>() {
                    Ok(p) if p != 0 => {
                        mjpeg_port = p;
                        i += 2;
                    }
                    _ => return Err(format!("invalid --mjpeg-port '{val}'")),
                }
            }
            "--start-wda" => {
                start_wda = true;
                i += 1;
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
    }

    if http_port == mjpeg_port {
        return Err(format!(
            "--port and --mjpeg-port cannot both be {http_port}"
        ));
    }

    Ok(ShareIosArgOutcome::Run(ShareIosConfig {
        udid,
        bind,
        http_port,
        mjpeg_port,
        start_wda,
    }))
}

fn format_bind_error(addr: SocketAddr, err: &std::io::Error, bind: &ShareBindTarget) -> String {
    let mut msg = format!("failed to bind {addr}: {err}");
    if err.kind() == std::io::ErrorKind::AddrNotAvailable
        && (*bind == ShareBindTarget::EraMesh
            || classify_host_network(&addr.ip().to_string()) == MeshNetwork::EraMesh)
    {
        msg.push_str(
            "\nhint: EraMesh in proxy mode has no local 10.223.x.y TUN interface. \
             Start EraMesh with `--tun` (Mesh LAN accept mode), or keep `--bind 127.0.0.1` \
             and run `eramesh export set wda=127.0.0.1:8100 mjpeg=127.0.0.1:9100`.",
        );
    }
    msg
}

type ProviderFuture =
    Pin<Box<dyn Future<Output = Result<Arc<dyn IdeviceProvider>, IdeviceError>> + Send>>;
type ResolveProviderFn = Arc<dyn Fn() -> ProviderFuture + Send + Sync>;

struct CachedProvider {
    epoch: u64,
    provider: Arc<dyn IdeviceProvider>,
}

/// Wraps a USB `UsbmuxdProvider` keyed by normalized UDID: tries the cached
/// provider first, and on connect error re-queries `usbmuxd` once (updating
/// the cached provider) so unplug/replug recovers seamlessly when usbmuxd
/// assigns a new numeric `DeviceID`.
struct ReconnectingUsbProvider {
    label: String,
    cached: Arc<RwLock<CachedProvider>>,
    resolve: ResolveProviderFn,
    connect_timeout: Duration,
}

impl ReconnectingUsbProvider {
    fn new(
        label: impl Into<String>,
        initial: Arc<dyn IdeviceProvider>,
        connect_timeout: Duration,
        resolve: ResolveProviderFn,
    ) -> Self {
        Self {
            label: label.into(),
            cached: Arc::new(RwLock::new(CachedProvider {
                epoch: 0,
                provider: initial,
            })),
            resolve,
            connect_timeout,
        }
    }
}

impl std::fmt::Debug for ReconnectingUsbProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconnectingUsbProvider")
            .field("label", &self.label)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

async fn connect_with_timeout(
    provider: &dyn IdeviceProvider,
    port: u16,
    timeout: Duration,
) -> Result<Idevice, IdeviceError> {
    tokio::time::timeout(timeout, provider.connect(port))
        .await
        .map_err(|_| {
            IdeviceError::Socket(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "connect to device:{port} timed out after {}ms",
                    timeout.as_millis()
                ),
            ))
        })?
}

impl IdeviceProvider for ReconnectingUsbProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let cached = self.cached.clone();
        let resolve = self.resolve.clone();
        let timeout = self.connect_timeout;
        Box::pin(async move {
            let (epoch, first) = {
                let g = cached.read().await;
                (g.epoch, g.provider.clone())
            };
            match connect_with_timeout(first.as_ref(), port, timeout).await {
                Ok(idev) => Ok(idev),
                Err(first_err) => {
                    // If another task already refreshed the cached provider
                    // while our first connect failed, reuse it before hitting
                    // usbmuxd again.
                    let already_refreshed = {
                        let g = cached.read().await;
                        (g.epoch != epoch).then(|| g.provider.clone())
                    };
                    if let Some(updated) = already_refreshed {
                        return connect_with_timeout(updated.as_ref(), port, timeout).await;
                    }
                    log::warn!(
                        "share-ios: device:{port} connect failed ({first_err}); re-querying usbmuxd"
                    );
                    let fresh = match tokio::time::timeout(timeout, resolve()).await {
                        Ok(Ok(p)) => p,
                        Ok(Err(err)) => {
                            log::warn!("share-ios: usbmuxd re-lookup failed: {err}");
                            return Err(first_err);
                        }
                        Err(_) => {
                            log::warn!("share-ios: usbmuxd re-lookup timed out");
                            return Err(first_err);
                        }
                    };
                    {
                        let mut g = cached.write().await;
                        if g.epoch == epoch {
                            g.epoch = g.epoch.wrapping_add(1);
                            g.provider = fresh.clone();
                        }
                    }
                    connect_with_timeout(fresh.as_ref(), port, timeout).await
                }
            }
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let cached = self.cached.clone();
        let resolve = self.resolve.clone();
        let timeout = self.connect_timeout;
        Box::pin(async move {
            let (epoch, first) = {
                let g = cached.read().await;
                (g.epoch, g.provider.clone())
            };
            let first_err = match tokio::time::timeout(timeout, first.get_pairing_file()).await {
                Ok(Ok(pf)) => return Ok(pf),
                Ok(Err(e)) => e,
                Err(_) => IdeviceError::Socket(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "get_pairing_file timed out",
                )),
            };
            let already_refreshed = {
                let g = cached.read().await;
                (g.epoch != epoch).then(|| g.provider.clone())
            };
            if let Some(updated) = already_refreshed {
                return updated.get_pairing_file().await;
            }
            log::warn!("share-ios: get_pairing_file failed ({first_err}); re-querying usbmuxd");
            let fresh = match tokio::time::timeout(timeout, resolve()).await {
                Ok(Ok(p)) => p,
                Ok(Err(err)) => {
                    log::warn!("share-ios: usbmuxd re-lookup for pairing file failed: {err}");
                    return Err(first_err);
                }
                Err(_) => {
                    log::warn!("share-ios: usbmuxd re-lookup for pairing file timed out");
                    return Err(first_err);
                }
            };
            {
                let mut g = cached.write().await;
                if g.epoch == epoch {
                    g.epoch = g.epoch.wrapping_add(1);
                    g.provider = fresh.clone();
                }
            }
            fresh.get_pairing_file().await
        })
    }
}

async fn resolve_usb_provider_by_udid(
    addr: UsbmuxdAddr,
    norm_udid: String,
) -> Result<Arc<dyn IdeviceProvider>, IdeviceError> {
    let mut mux = addr.connect(0).await?;
    let devices = mux.get_devices().await?;
    let dev = devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb && normalize_udid(&d.udid) == norm_udid)
        .max_by_key(|d| d.device_id)
        .ok_or(IdeviceError::DeviceNotFound)?;
    Ok(Arc::new(dev.to_provider(addr, "agent-screen-share")))
}

#[cfg(target_os = "macos")]
fn configure_tcp_keepalive(stream: &tokio::net::TcpStream) {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    let enable: libc::c_int = 1;
    let idle_secs: libc::c_int = 30;
    let interval_secs: libc::c_int = 10;
    let count: libc::c_int = 3;
    // SAFETY: `fd` is an open TCP socket owned by `stream`, and each option
    // value is a stack `c_int` of length `size_of::<libc::c_int>()`.
    unsafe {
        let len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        for (name, level, opt, val) in [
            ("SO_KEEPALIVE", libc::SOL_SOCKET, libc::SO_KEEPALIVE, enable),
            (
                "TCP_KEEPALIVE",
                libc::IPPROTO_TCP,
                libc::TCP_KEEPALIVE,
                idle_secs,
            ),
            (
                "TCP_KEEPINTVL",
                libc::IPPROTO_TCP,
                libc::TCP_KEEPINTVL,
                interval_secs,
            ),
            ("TCP_KEEPCNT", libc::IPPROTO_TCP, libc::TCP_KEEPCNT, count),
        ] {
            if libc::setsockopt(fd, level, opt, (&raw const val).cast(), len) != 0 {
                log::warn!(
                    "share-ios: setsockopt({name}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn configure_tcp_keepalive(_stream: &tokio::net::TcpStream) {}

/// CLI entrypoint: `AgentScreen share-ios [--udid UDID] [--bind 127.0.0.1|eramesh|tailscale|IP] [--port 8100] [--mjpeg-port 9100] [--start-wda]`
///
/// Bridges a local USB iPhone's WebDriverAgent HTTP (8100) and MJPEG (9100)
/// ports onto TCP so another Mac running Agent Screen over EraMesh or Tailscale
/// can control the iPhone remotely.
pub fn share_ios_cli(args: &[String]) -> i32 {
    let cfg = match parse_share_ios_args(args) {
        Ok(ShareIosArgOutcome::Help) => {
            println!(
                "usage: AgentScreen share-ios [--udid UDID] [--bind 127.0.0.1|eramesh|tailscale|IP] [--port 8100] [--mjpeg-port 9100] [--start-wda]\n\n\
                 Bridges a USB-connected iPhone's WebDriverAgent HTTP and MJPEG ports onto TCP\n\
                 so another Mac running Agent Screen can control it over EraMesh or Tailscale.\n\
                 Defaults to 127.0.0.1 (safe for `eramesh export set`)."
            );
            return 0;
        }
        Ok(ShareIosArgOutcome::Run(cfg)) => cfg,
        Err(err) => {
            eprintln!("share-ios: {err}");
            return 2;
        }
    };

    let mut mesh_self: Option<String> = None;
    let bind_ip: IpAddr = match cfg.bind {
        ShareBindTarget::EraMesh => {
            let mesh = refresh_mesh(true);
            mesh_self = mesh.eramesh_self;
            match mesh.eramesh_ip.as_deref() {
                Some(raw) => match raw.parse() {
                    Ok(ip) => ip,
                    Err(err) => {
                        eprintln!("share-ios: invalid EraMesh IP {raw:?}: {err}");
                        return 1;
                    }
                },
                None => {
                    eprintln!("share-ios: EraMesh is not running or has no Mesh LAN IP address.");
                    return 1;
                }
            }
        }
        ShareBindTarget::Tailscale => {
            let mesh = refresh_mesh(true);
            match mesh.tailscale_ip.as_deref() {
                Some(raw) => match raw.parse() {
                    Ok(ip) => ip,
                    Err(err) => {
                        eprintln!("share-ios: invalid Tailscale IP {raw:?}: {err}");
                        return 1;
                    }
                },
                None => {
                    eprintln!("share-ios: Tailscale is not running or has no IP address.");
                    return 1;
                }
            }
        }
        ShareBindTarget::Ip(ip) => ip,
    };

    let res: Result<(), String> = runtime::rt().block_on(async move {
        let http_addr = SocketAddr::new(bind_ip, cfg.http_port);
        let mjpeg_addr = SocketAddr::new(bind_ip, cfg.mjpeg_port);
        let http_listener = TcpListener::bind(http_addr)
            .await
            .map_err(|e| format_bind_error(http_addr, &e, &cfg.bind))?;
        let mjpeg_listener = TcpListener::bind(mjpeg_addr)
            .await
            .map_err(|e| format_bind_error(mjpeg_addr, &e, &cfg.bind))?;
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(|e| format!("failed to install SIGTERM handler: {e}"))?;

        let addr = match UsbmuxdAddr::from_env_var() {
            Ok(addr) => addr,
            Err(err) => {
                if std::env::var_os("USBMUXD_SOCKET_ADDRESS").is_some() {
                    log::warn!(
                        "share-ios: USBMUXD_SOCKET_ADDRESS is invalid ({err}); falling back to default usbmuxd socket"
                    );
                }
                UsbmuxdAddr::default()
            }
        };
        let mut mux = tokio::time::timeout(SHARE_CONNECT_TIMEOUT, addr.connect(0))
            .await
            .map_err(|_| "usbmuxd connect timed out".to_string())?
            .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
        let devices = tokio::time::timeout(SHARE_CONNECT_TIMEOUT, mux.get_devices())
            .await
            .map_err(|_| "usbmuxd get_devices timed out".to_string())?
            .map_err(|e| format!("usbmuxd get_devices failed: {e}"))?;
        let usb_devices: Vec<_> = devices
            .into_iter()
            .filter(|d| d.connection_type == Connection::Usb)
            .collect();
        let dev = match cfg.udid {
            Some(ref want) => {
                let want_norm = normalize_udid(want);
                usb_devices
                    .into_iter()
                    .filter(|d| normalize_udid(&d.udid) == want_norm)
                    .max_by_key(|d| d.device_id)
                    .ok_or_else(|| format!("USB iPhone '{want}' not found"))?
            }
            None => usb_devices
                .into_iter()
                .max_by_key(|d| d.device_id)
                .ok_or_else(|| "no USB iPhone connected".to_string())?,
        };
        let norm_udid = normalize_udid(&dev.udid);
        let initial_provider: Arc<dyn IdeviceProvider> =
            Arc::new(dev.to_provider(addr.clone(), "agent-screen-share"));
        let resolve_addr = addr.clone();
        let resolve_udid = norm_udid.clone();
        let provider: Arc<dyn IdeviceProvider> = Arc::new(ReconnectingUsbProvider::new(
            format!("agent-screen-share:{norm_udid}"),
            initial_provider,
            SHARE_CONNECT_TIMEOUT,
            Arc::new(move || {
                let a = resolve_addr.clone();
                let u = resolve_udid.clone();
                Box::pin(resolve_usb_provider_by_udid(a, u))
            }),
        ));

        let usb_target = ios_usb::WdaTarget::usb_wda(&norm_udid);
        let wda_handle = if cfg.start_wda && !ios_usb::probe_now_async(&usb_target).await {
            eprintln!("Starting WebDriverAgent on {norm_udid} via idevice XCTest...");
            match ios_usb::start_installed_wda_async(&norm_udid, Duration::from_secs(30)).await {
                ios_usb::IdeviceWdaStart::Started(h) => {
                    eprintln!("WebDriverAgent is ready on {norm_udid}.");
                    Some(h)
                }
                ios_usb::IdeviceWdaStart::NotInstalled => {
                    return Err("WebDriverAgentRunner is not installed on this iPhone yet. Start USB Control once in Agent Screen to install it.".into());
                }
                ios_usb::IdeviceWdaStart::Failed(err) => {
                    return Err(format!("could not start WDA: {err}"));
                }
            }
        } else {
            None
        };

        println!("Sharing USB iPhone {norm_udid}:");
        println!("  WDA HTTP : {http_addr} -> device:{DEFAULT_WDA_PORT}");
        println!("  MJPEG    : {mjpeg_addr} -> device:{DEFAULT_MJPEG_PORT}");
        if bind_ip.is_loopback() {
            println!("\nExport over EraMesh:");
            println!("  eramesh export set wda={http_addr} mjpeg={mjpeg_addr}");
            let peer = mesh_self.as_deref().unwrap_or("<this-mac>");
            println!("Forward on another Mac:");
            println!("  --forward 127.0.0.1:18100=wda@{peer} --forward 127.0.0.1:19100=mjpeg@{peer}");
        } else {
            let host_port = format_host_port(&bind_ip.to_string(), cfg.http_port);
            println!("\nConnect from Agent Screen on another Mac (Add Device -> Remote):");
            println!("  wda://{host_port}?mjpeg={}", cfg.mjpeg_port);
        }
        println!("\nPress Ctrl-C to stop.");

        let permits = Arc::new(Semaphore::new(SHARE_MAX_CONNS));
        let t_http = tokio::spawn(forward_loop(
            http_listener,
            provider.clone(),
            DEFAULT_WDA_PORT,
            permits.clone(),
            SHARE_CONNECT_TIMEOUT,
        ));
        let t_mjpeg = tokio::spawn(forward_loop(
            mjpeg_listener,
            provider,
            DEFAULT_MJPEG_PORT,
            permits,
            SHARE_CONNECT_TIMEOUT,
        ));

        let wda_wait = async move {
            match wda_handle {
                Some(handle) => handle.wait().await,
                None => std::future::pending().await,
            }
        };

        let exit_res = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\nshare-ios: received SIGINT, shutting down.");
                Ok(())
            }
            _ = sigterm.recv() => {
                eprintln!("\nshare-ios: received SIGTERM, shutting down.");
                Ok(())
            }
            res = wda_wait => match res {
                Ok(()) => Err("WebDriverAgent exited unexpectedly.".to_string()),
                Err(err) => Err(format!("WebDriverAgent exited with error: {err}")),
            },
        };

        t_http.abort();
        t_mjpeg.abort();
        exit_res
    });

    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("share-ios: {err}");
            1
        }
    }
}

async fn forward_loop(
    listener: TcpListener,
    provider: Arc<dyn IdeviceProvider>,
    device_port: u16,
    permits: Arc<Semaphore>,
    connect_timeout: Duration,
) {
    let mut accept_backoff = Duration::from_millis(50);
    loop {
        match listener.accept().await {
            Ok((mut client, peer_addr)) => {
                accept_backoff = Duration::from_millis(50);
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    log::warn!("share-ios: connection limit reached; dropping {peer_addr}");
                    continue;
                };
                if let Err(err) = client.set_nodelay(true) {
                    log::warn!("share-ios: failed to enable TCP_NODELAY for {peer_addr}: {err}");
                }
                configure_tcp_keepalive(&client);
                let provider = provider.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let idev = match tokio::time::timeout(
                        connect_timeout,
                        provider.connect(device_port),
                    )
                    .await
                    {
                        Ok(Ok(idev)) => idev,
                        Ok(Err(err)) => {
                            log::warn!(
                                "share-ios: device:{device_port} connect failed for {peer_addr}: {err}"
                            );
                            return;
                        }
                        Err(_) => {
                            log::warn!(
                                "share-ios: device:{device_port} connect timed out after {}ms for {peer_addr}",
                                connect_timeout.as_millis()
                            );
                            return;
                        }
                    };
                    let Some(mut sock) = idev.get_socket() else {
                        log::warn!(
                            "share-ios: device:{device_port} returned no socket for {peer_addr}"
                        );
                        return;
                    };
                    if let Err(err) = copy_bidirectional(&mut client, sock.as_mut()).await {
                        log::debug!(
                            "share-ios: relay closed for {peer_addr} -> device:{device_port}: {err}"
                        );
                    }
                });
            }
            Err(err) => {
                log::warn!(
                    "share-ios: accept error on device:{device_port} listener: {err}; backing off {}ms",
                    accept_backoff.as_millis()
                );
                tokio::time::sleep(accept_backoff).await;
                accept_backoff = (accept_backoff * 2).min(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn make_temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("as-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[derive(Debug)]
    struct FailingProvider;

    impl IdeviceProvider for FailingProvider {
        fn connect(
            &self,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
            Box::pin(async { Err(IdeviceError::DeviceNotFound) })
        }

        fn label(&self) -> &str {
            "failing-mock"
        }

        fn get_pairing_file(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
            Box::pin(async { Err(IdeviceError::DeviceNotFound) })
        }
    }

    #[derive(Debug)]
    struct LoopbackMockProvider {
        target: SocketAddr,
        delay: Duration,
    }

    impl IdeviceProvider for LoopbackMockProvider {
        fn connect(
            &self,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
            let target = self.target;
            let delay = self.delay;
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let stream = TcpStream::connect(target).await?;
                Ok(Idevice::new(Box::new(stream), "loopback-mock"))
            })
        }

        fn label(&self) -> &str {
            "loopback-mock"
        }

        fn get_pairing_file(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
            Box::pin(async { Err(IdeviceError::NoEstablishedConnection) })
        }
    }

    #[test]
    fn parse_share_ios_args_validates_flags_ports_and_ipv6_bind() {
        let s = |v: &[&str]| v.iter().copied().map(str::to_string).collect::<Vec<_>>();

        assert_eq!(
            parse_share_ios_args(&s(&["--help"])).unwrap(),
            ShareIosArgOutcome::Help
        );

        let def = parse_share_ios_args(&s(&[])).unwrap();
        assert_eq!(
            def,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip(IpAddr::from([127, 0, 0, 1])),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );

        // Missing values must report a missing-value error, not unknown argument.
        for flag in ["--udid", "--bind", "--port", "--mjpeg-port"] {
            let err = parse_share_ios_args(&s(&[flag])).unwrap_err();
            assert!(
                err.contains("missing value"),
                "expected missing-value error for {flag}, got: {err}"
            );
        }

        // Colliding ports rejected before bind.
        assert!(parse_share_ios_args(&s(&["--port", "8100", "--mjpeg-port", "8100"])).is_err());
        assert!(parse_share_ios_args(&s(&["--port", "9100"])).is_err());
        assert!(parse_share_ios_args(&s(&["--port", "0"])).is_err());

        // IPv6 bind literals (bare and bracketed) and mesh selectors.
        let v6_bare = parse_share_ios_args(&s(&["--bind", "fd7a::1"])).unwrap();
        assert_eq!(
            v6_bare,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip("fd7a::1".parse().unwrap()),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );
        let v6_bracketed = parse_share_ios_args(&s(&["--bind", "[::1]", "--start-wda"])).unwrap();
        assert_eq!(
            v6_bracketed,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip("::1".parse().unwrap()),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: true,
            })
        );
        assert_eq!(
            parse_share_ios_args(&s(&["--bind", "eramesh"])).unwrap(),
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::EraMesh,
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );

        let bind_err = format_bind_error(
            "10.223.1.5:8100".parse().unwrap(),
            &std::io::Error::from(std::io::ErrorKind::AddrNotAvailable),
            &ShareBindTarget::EraMesh,
        );
        assert!(bind_err.contains("--tun"));
        assert!(bind_err.contains("eramesh export set"));
    }

    #[test]
    fn adb_backoff_stamps_after_completion_and_escalates_with_cap() {
        assert_eq!(adb_backoff_duration(0), Duration::ZERO);
        assert_eq!(adb_backoff_duration(1), Duration::from_secs(12));
        assert_eq!(adb_backoff_duration(2), Duration::from_secs(24));
        assert_eq!(adb_backoff_duration(3), Duration::from_secs(48));
        assert_eq!(adb_backoff_duration(4), Duration::from_secs(60));
        assert_eq!(adb_backoff_duration(5), Duration::from_secs(60));

        let mut tracker = AdbBackoffTracker::default();
        let addr = "10.223.1.5:5555";
        let t0 = Instant::now();

        let tok1 = tracker.begin(addr, t0).unwrap();
        // Concurrent scan while in-flight is suppressed.
        assert!(tracker.begin(addr, t0 + Duration::from_secs(1)).is_none());
        // Attempt fails 10s later: cooldown must run 12s AFTER t0+10s (= t0+22s).
        tracker.finish(addr, tok1, false, t0 + Duration::from_secs(10));
        assert!(tracker.begin(addr, t0 + Duration::from_secs(15)).is_none());
        assert!(tracker.begin(addr, t0 + Duration::from_secs(21)).is_none());

        let tok2 = tracker.begin(addr, t0 + Duration::from_secs(22)).unwrap();
        tracker.finish(addr, tok2, false, t0 + Duration::from_secs(25));
        // Second failure -> 24s after t0+25s (= t0+49s).
        assert!(tracker.begin(addr, t0 + Duration::from_secs(48)).is_none());
        let tok3 = tracker.begin(addr, t0 + Duration::from_secs(49)).unwrap();

        // Manual retry mid-flight clears backoff and ignores stale failure.
        tracker.reset(addr);
        tracker.finish(addr, tok3, false, t0 + Duration::from_secs(50));
        let tok4 = tracker.begin(addr, t0 + Duration::from_secs(50)).unwrap();
        tracker.finish(addr, tok4, true, t0 + Duration::from_secs(51));
        // Success resets failure counter to 0 so immediate retry is allowed.
        assert!(tracker.begin(addr, t0 + Duration::from_secs(51)).is_some());
    }

    #[test]
    fn merge_remote_android_disconnects_offline_zombie_and_dedups_hostname_ip() {
        let ep_offline = parse_remote_input("10.223.1.5:5555", Some(RemoteKind::Android)).unwrap();
        let ep_dns = parse_remote_input("pixel.mesh:5555", Some(RemoteKind::Android)).unwrap();
        let mesh = MeshSnapshot {
            eramesh_running: true,
            peers: vec![agent_screen_model::remote_phone::MeshPeer {
                network: MeshNetwork::EraMesh,
                name: "pixel".into(),
                host: "10.223.1.9".into(),
                dns_name: Some("pixel.mesh".into()),
                os: Some("android".into()),
                online: true,
                suggested_kind: Some(RemoteKind::Android),
            }],
            ..MeshSnapshot::default()
        };

        let mut all = vec![
            PhoneInfo {
                id: ep_offline.phone_id(),
                platform: PhonePlatform::Android,
                route: agent_screen_model::phone::PhoneRoute::AdbEndpoint,
                name: "Pixel 8".into(),
                serial: "10.223.1.5:5555".into(),
                os_version: None,
                screen_size: (1080, 2400),
                available: false,
                status_note: Some("offline".into()),
                is_physical: true,
            },
            PhoneInfo {
                id: "android:10.223.1.9:5555".into(),
                platform: PhonePlatform::Android,
                route: agent_screen_model::phone::PhoneRoute::Adb,
                name: "Pixel 9".into(),
                serial: "10.223.1.9:5555".into(),
                os_version: Some("Android 15".into()),
                screen_size: (1080, 2400),
                available: true,
                status_note: None,
                is_physical: true,
            },
        ];

        let log_events: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let backoff = Mutex::new(AdbBackoffTracker::default());
        merge_remote_android_with(
            &mut all,
            &[ep_offline.clone(), ep_dns],
            &mesh,
            &backoff,
            AndroidMergeOps {
                disconnect: |addr: &str| {
                    log_events
                        .lock()
                        .unwrap()
                        .push(format!("disconnect:{addr}"));
                },
                connect: |addr: &str| {
                    log_events.lock().unwrap().push(format!("connect:{addr}"));
                    Ok(format!("connected to {addr}"))
                },
                rediscover: || {
                    vec![PhoneInfo {
                        id: ep_offline.phone_id(),
                        platform: PhonePlatform::Android,
                        route: agent_screen_model::phone::PhoneRoute::AdbEndpoint,
                        name: "Pixel 8".into(),
                        serial: "10.223.1.5:5555".into(),
                        os_version: Some("Android 15".into()),
                        screen_size: (1080, 2400),
                        available: true,
                        status_note: None,
                        is_physical: true,
                    }]
                },
            },
        );

        let events = log_events.into_inner().unwrap();
        assert_eq!(
            events,
            vec![
                "disconnect:10.223.1.5:5555".to_string(),
                "connect:10.223.1.5:5555".to_string(),
            ]
        );
        // No duplicate offline ghost card for `pixel.mesh` (deduped onto live 10.223.1.9:5555).
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|p| p.available));
        assert!(all[0].name.contains("EraMesh"));
        assert!(all[1].name.contains("EraMesh"));
    }

    #[test]
    fn eramesh_unix_socket_query_and_state_dir_precedence_without_cli() {
        let home = make_temp_dir("emh");
        let desktop_dir = home.join("Library/Application Support/dev.erasuite.eramesh");
        std::fs::create_dir_all(&desktop_dir).unwrap();
        let custom_dir = home.join("custom-state");
        std::fs::write(
            desktop_dir.join("desktop.json"),
            json!({"state_dir": custom_dir.to_string_lossy()}).to_string(),
        )
        .unwrap();
        let env_dir = home.join("env-state");
        let cands = eramesh_state_dir_candidates(Some(&env_dir), Some(&home));
        assert_eq!(cands[0], env_dir);
        assert_eq!(cands[1], custom_dir);
        assert_eq!(cands[2], desktop_dir.join("mesh"));
        assert_eq!(cands[3], home.join(".eramesh"));
        assert_eq!(cands[4], home.join(".local/state/eramesh"));

        // Live Unix socket test: empty dir and stopped daemon are skipped; live dir answers without CLI.
        let dir_empty = make_temp_dir("em1");
        let dir_stopped = make_temp_dir("em2");
        let dir_live = make_temp_dir("em3");
        let dir_oversize = make_temp_dir("em4");

        let stopped_listener = UnixListener::bind(dir_stopped.join(ERAMESH_SOCK_NAME)).unwrap();
        let stopped_server = std::thread::spawn(move || {
            let (mut conn, _) = stopped_listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let _ = reader.read_line(&mut req);
            let _ = writeln!(conn, r#"{{"running":false,"error":"stopped"}}"#);
        });

        let sock_path = dir_live.join(ERAMESH_SOCK_NAME);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            reader.read_line(&mut req).unwrap();
            assert_eq!(req.trim(), r#"{"cmd":"status"}"#);
            let resp = json!({
                "ok": true,
                "name": "desktop-mac",
                "members": [
                    {"name": "desktop-mac", "me": true, "mesh_ipv4": "10.223.1.2", "connected": true, "expired": false}
                ]
            });
            writeln!(conn, "{resp}").unwrap();
        });

        let val = query_eramesh_from_dirs(
            &[dir_empty.clone(), dir_stopped.clone(), dir_live.clone()],
            Duration::from_secs(2),
        )
        .expect("expected direct Unix socket status response");
        stopped_server.join().unwrap();
        server.join().unwrap();
        assert_eq!(val.get("name").and_then(Value::as_str), Some("desktop-mac"));

        // Oversized (> 1 MiB) responses must be rejected cleanly.
        let oversize_sock = dir_oversize.join(ERAMESH_SOCK_NAME);
        let oversize_listener = UnixListener::bind(&oversize_sock).unwrap();
        let oversize_server = std::thread::spawn(move || {
            let (mut conn, _) = oversize_listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let _ = reader.read_line(&mut req);
            let huge = vec![b'x'; (ERAMESH_SOCK_MAX_BYTES as usize) + 64];
            let _ = conn.write_all(&huge);
            let _ = conn.write_all(b"\n");
        });
        match query_eramesh_socket(&oversize_sock, Duration::from_secs(2)) {
            Err(ErameshSocketError::Other(msg)) => {
                assert!(msg.contains("byte limit"), "unexpected error: {msg}");
            }
            other => panic!("expected oversize socket error, got {other:?}"),
        }
        oversize_server.join().unwrap();

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&dir_empty);
        let _ = std::fs::remove_dir_all(&dir_stopped);
        let _ = std::fs::remove_dir_all(&dir_live);
        let _ = std::fs::remove_dir_all(&dir_oversize);
    }

    #[test]
    fn tailscale_status_falls_through_failing_binary_to_working_one() {
        let dir = make_temp_dir("tsb");
        let bad = dir.join("ts-bad");
        let good = dir.join("ts-good");
        std::fs::write(&bad, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::write(
            &good,
            "#!/bin/sh\necho '{\"BackendState\":\"Running\",\"Self\":{\"HostName\":\"mac\"}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();

        let val = query_tailscale_status_from_bins(&[bad, good], Duration::from_secs(2))
            .expect("expected second tailscale binary to succeed");
        assert_eq!(
            val.get("BackendState").and_then(Value::as_str),
            Some("Running")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconnecting_usb_provider_requeries_once_and_caches_new_device() {
        runtime::rt().block_on(async {
            let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let echo_addr = echo_listener.local_addr().unwrap();
            let accept_task = tokio::spawn(async move {
                for _ in 0..2 {
                    let (mut sock, _) = echo_listener.accept().await.unwrap();
                    let _ = sock.write_all(b"ok").await;
                }
            });

            let resolve_calls = Arc::new(AtomicUsize::new(0));
            let calls_clone = resolve_calls.clone();
            let provider = ReconnectingUsbProvider::new(
                "test-replug",
                Arc::new(FailingProvider),
                Duration::from_secs(2),
                Arc::new(move || {
                    calls_clone.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        Ok(Arc::new(LoopbackMockProvider {
                            target: echo_addr,
                            delay: Duration::ZERO,
                        }) as Arc<dyn IdeviceProvider>)
                    })
                }),
            );

            // First connect fails on stale FailingProvider -> resolves once -> connects.
            let idev1 = provider.connect(8100).await.unwrap();
            assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);
            let mut s1 = idev1.get_socket().unwrap();
            let mut buf = [0u8; 2];
            s1.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ok");

            // Second connect reuses cached refreshed provider with no extra lookup.
            let idev2 = provider.connect(8100).await.unwrap();
            assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);
            let mut s2 = idev2.get_socket().unwrap();
            s2.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ok");

            accept_task.await.unwrap();
        });
    }

    #[test]
    fn forward_loop_enforces_semaphore_cap_connect_timeout_and_cancellation() {
        runtime::rt().block_on(async {
            // 1. Echo relay + Semaphore(1) enforcement.
            let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let backend_addr = backend.local_addr().unwrap();
            let backend_task = tokio::spawn(async move {
                while let Ok((mut s, _)) = backend.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 64];
                        loop {
                            match s.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if s.write_all(&buf[..n]).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }
            });

            let frontend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let frontend_addr = frontend.local_addr().unwrap();
            let provider: Arc<dyn IdeviceProvider> = Arc::new(LoopbackMockProvider {
                target: backend_addr,
                delay: Duration::ZERO,
            });
            let permits = Arc::new(Semaphore::new(1));
            let fwd_task = tokio::spawn(forward_loop(
                frontend,
                provider,
                DEFAULT_WDA_PORT,
                permits.clone(),
                Duration::from_secs(2),
            ));

            // Client 1 occupies the single permit.
            let mut c1 = TcpStream::connect(frontend_addr).await.unwrap();
            c1.write_all(b"ping").await.unwrap();
            let mut resp = [0u8; 4];
            c1.read_exact(&mut resp).await.unwrap();
            assert_eq!(&resp, b"ping");

            // Client 2 arrives while permit is held -> dropped cleanly (EOF/reset).
            let mut c2 = TcpStream::connect(frontend_addr).await.unwrap();
            let mut tmp = [0u8; 8];
            let res = tokio::time::timeout(Duration::from_secs(1), c2.read(&mut tmp))
                .await
                .unwrap();
            assert!(
                matches!(res, Ok(0) | Err(_)),
                "second client should be rejected at semaphore cap, got {res:?}"
            );

            // Dropping client 1 releases the permit so client 3 succeeds.
            drop(c1);
            let wait_deadline = Instant::now() + Duration::from_secs(1);
            while permits.available_permits() == 0 && Instant::now() < wait_deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(permits.available_permits(), 1);
            let mut c3 = TcpStream::connect(frontend_addr).await.unwrap();
            c3.write_all(b"pong").await.unwrap();
            c3.read_exact(&mut resp).await.unwrap();
            assert_eq!(&resp, b"pong");

            fwd_task.abort();
            backend_task.abort();

            // 2. Connect timeout drops hung provider quickly.
            let slow_frontend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let slow_addr = slow_frontend.local_addr().unwrap();
            let slow_provider: Arc<dyn IdeviceProvider> = Arc::new(LoopbackMockProvider {
                target: backend_addr,
                delay: Duration::from_secs(5),
            });
            let slow_task = tokio::spawn(forward_loop(
                slow_frontend,
                slow_provider,
                DEFAULT_WDA_PORT,
                Arc::new(Semaphore::new(4)),
                Duration::from_millis(80),
            ));
            let mut slow_client = TcpStream::connect(slow_addr).await.unwrap();
            let started = Instant::now();
            let res = tokio::time::timeout(Duration::from_secs(2), slow_client.read(&mut tmp))
                .await
                .unwrap();
            assert!(matches!(res, Ok(0) | Err(_)));
            assert!(started.elapsed() < Duration::from_secs(1));
            slow_task.abort();
        });
    }

    #[test]
    fn share_ios_async_preflight_runs_inside_rt_block_on_without_panic() {
        runtime::rt().block_on(async {
            // Bind and immediately release an ephemeral port so connection is
            // refused quickly while exercising `probe_now_async` inside the
            // shared Tokio runtime.
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            let serial = format!("remote://127.0.0.1:{port}");
            let target = ios_usb::WdaTarget::remote_wda(&serial);
            assert!(!ios_usb::probe_now_async(&target).await);
        });
    }

    #[test]
    fn connect_via_socks5_handles_success_host_unreachable_and_refused() {
        runtime::rt().block_on(async {
            async fn spawn_mock_socks5(reply_code: u8) -> (String, tokio::task::JoinHandle<()>) {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap().to_string();
                let task = tokio::spawn(async move {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut greet = [0u8; 3];
                    sock.read_exact(&mut greet).await.unwrap();
                    assert_eq!(greet, [0x05, 0x01, 0x00]);
                    sock.write_all(&[0x05, 0x00]).await.unwrap();
                    let mut req_hdr = [0u8; 4];
                    sock.read_exact(&mut req_hdr).await.unwrap();
                    assert_eq!(&req_hdr[..3], &[0x05, 0x01, 0x00]);
                    let extra = match req_hdr[3] {
                        0x01 => 4 + 2,
                        0x04 => 16 + 2,
                        0x03 => {
                            let mut n = [0u8; 1];
                            sock.read_exact(&mut n).await.unwrap();
                            n[0] as usize + 2
                        }
                        _ => panic!("unexpected atyp"),
                    };
                    let mut rest = vec![0u8; extra];
                    sock.read_exact(&mut rest).await.unwrap();
                    sock.write_all(&[0x05, reply_code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await
                        .unwrap();
                    if reply_code == 0x00 {
                        let mut buf = [0u8; 4];
                        if sock.read_exact(&mut buf).await.is_ok() {
                            let _ = sock.write_all(&buf).await;
                        }
                    }
                });
                (addr, task)
            }

            let (ok_proxy, ok_task) = spawn_mock_socks5(0x00).await;
            let mut stream =
                connect_via_socks5(&ok_proxy, "iphone.mesh", 8100, Duration::from_secs(2))
                    .await
                    .unwrap();
            stream.write_all(b"ping").await.unwrap();
            let mut echo = [0u8; 4];
            stream.read_exact(&mut echo).await.unwrap();
            assert_eq!(&echo, b"ping");
            let _ = ok_task.await;

            let (unreach_proxy, unreach_task) = spawn_mock_socks5(0x04).await;
            let err4 = connect_via_socks5(
                &unreach_proxy,
                "10.223.179.181",
                8100,
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(err4.contains("Mesh LAN"), "unexpected 0x04 error: {err4}");
            let _ = unreach_task.await;

            let (refused_proxy, refused_task) = spawn_mock_socks5(0x05).await;
            let err5 = connect_via_socks5(
                &refused_proxy,
                "10.223.136.171",
                8100,
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(
                err5.contains("port 8100 refused"),
                "unexpected 0x05 error: {err5}"
            );
            let _ = refused_task.await;
        });
    }

    #[test]
    fn merge_remote_android_surfaces_connect_error_detail() {
        let ep = parse_remote_input("100.88.1.50:5555", Some(RemoteKind::Android)).unwrap();
        let mesh = MeshSnapshot::default();
        let mut all = Vec::new();
        let backoff = Mutex::new(AdbBackoffTracker::default());
        merge_remote_android_with(
            &mut all,
            std::slice::from_ref(&ep),
            &mesh,
            &backoff,
            AndroidMergeOps {
                disconnect: |_: &str| {},
                connect: |_: &str| {
                    Err("unable to connect to 100.88.1.50:5555: Connection refused".into())
                },
                rediscover: Vec::new,
            },
        );
        assert_eq!(all.len(), 1);
        assert!(!all[0].available);
        let note = all[0].status_note.as_deref().unwrap_or("");
        assert!(
            note.contains("Connection refused"),
            "expected real adb connect failure in status_note, got: {note}"
        );
        android_last_errors().lock().unwrap().remove(&ep.phone_id());
    }
}
