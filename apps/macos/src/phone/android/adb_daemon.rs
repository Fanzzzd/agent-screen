//! Pinning ADB transport execution to a single verified ADB daemon connection.
//!
//! ADB allocates `transport_id` from a process-local counter starting at 1, so
//! an external `adb kill-server && adb start-server` can reassign a previously
//! verified `transport_id` to a different phone. Holding a persistent
//! `host:track-devices` TCP stream to the verified daemon and routing verified
//! `adb` commands through a per-epoch loopback proxy lets us detect daemon
//! replacement before forwarding any command and fail closed with an ADB
//! smartsocket `FAIL` response (without allowing `adb` to auto-start a daemon).

use super::adb_peer::{self, DaemonProcessId};
use parking_lot::Mutex;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub(super) const DAEMON_RESTARTED_MSG: &str =
    "ADB daemon restarted; rediscover the phone before continuing";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const WATCH_INTERVAL: Duration = Duration::from_millis(100);
const MAX_SMARTSOCKET_REQ: usize = 64 * 1024;

struct AnchorInner {
    adb_epoch: u64,
    upstream_addr: SocketAddr,
    daemon_pid: DaemonProcessId,
    proxy_port: u16,
    tracker: Mutex<Option<TcpStream>>,
    alive: AtomicBool,
    retired: AtomicBool,
    active_leases: AtomicUsize,
}

impl AnchorInner {
    fn mark_dead(&self) {
        *self.tracker.lock() = None;
        if self.alive.swap(false, Ordering::AcqRel) {
            crate::phone::hub::invalidate_android_routes_if_epoch(self.adb_epoch);
        }
    }

    fn check_tracker_alive(&self) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        let dead = {
            let mut guard = self.tracker.lock();
            match guard.as_mut() {
                None => true,
                Some(stream) => !drain_nonblocking(stream),
            }
        };
        if dead {
            self.mark_dead();
            return false;
        }
        true
    }

    fn is_valid_for_epoch(&self, expected_epoch: u64) -> bool {
        if self.adb_epoch != expected_epoch
            || crate::phone::hub::adb_daemon_epoch() != expected_epoch
        {
            return false;
        }
        if adb_peer::process_identity(self.daemon_pid.pid) != Some(self.daemon_pid) {
            self.mark_dead();
            return false;
        }
        self.check_tracker_alive() && crate::phone::hub::adb_daemon_epoch() == expected_epoch
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        *self.tracker.lock() = None;
        self.alive.store(false, Ordering::Release);
        if self.active_leases.load(Ordering::Acquire) == 0 {
            wake_listener(self.proxy_port);
        }
    }
}

/// Active lease keeping a verified daemon's loopback proxy bound while an
/// `adb` subprocess runs against it.
pub(crate) struct AdbDaemonLease {
    anchor: Arc<AnchorInner>,
}

impl AdbDaemonLease {
    fn new(anchor: Arc<AnchorInner>) -> Self {
        anchor.active_leases.fetch_add(1, Ordering::AcqRel);
        Self { anchor }
    }

    pub(crate) fn adb_epoch(&self) -> u64 {
        self.anchor.adb_epoch
    }

    pub(crate) fn proxy_port(&self) -> u16 {
        self.anchor.proxy_port
    }

    pub(crate) fn env_vars(&self) -> [(String, String); 3] {
        let port = self.proxy_port();
        let socket = format!("tcp:127.0.0.1:{port}");
        [
            ("ADB_SERVER_SOCKET".to_owned(), socket.clone()),
            ("ANDROID_ADB_SERVER_PORT".to_owned(), port.to_string()),
            ("ANDROID_ADB_SERVER_SOCKET".to_owned(), socket),
        ]
    }

    pub(crate) fn is_valid(&self) -> bool {
        self.anchor.is_valid_for_epoch(self.anchor.adb_epoch)
    }
}

impl Drop for AdbDaemonLease {
    fn drop(&mut self) {
        let prev = self.anchor.active_leases.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 && self.anchor.retired.load(Ordering::Acquire) {
            wake_listener(self.anchor.proxy_port);
        }
    }
}

fn anchor_slot() -> &'static Mutex<Option<Arc<AnchorInner>>> {
    static ANCHOR: OnceLock<Mutex<Option<Arc<AnchorInner>>>> = OnceLock::new();
    ANCHOR.get_or_init(|| Mutex::new(None))
}

/// Serializes ADB daemon restarts (`kill-server`/`start-server`) against
/// fresh anchor attachment and publication so neither can clobber the other.
pub(super) fn lock_daemon_lifecycle() -> parking_lot::MutexGuard<'static, ()> {
    static LIFECYCLE: OnceLock<Mutex<()>> = OnceLock::new();
    LIFECYCLE.get_or_init(|| Mutex::new(())).lock()
}

/// Retire any current daemon anchor so in-flight proxy requests fail closed
/// immediately and the next discovery attaches to the new daemon.
pub(super) fn retire_anchor() {
    let old = anchor_slot().lock().take();
    if let Some(old) = old {
        old.retire();
    }
}

fn clear_anchor_if_same(target: &Arc<AnchorInner>) {
    let mut guard = anchor_slot().lock();
    if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, target)) {
        *guard = None;
    }
}

fn retire_anchor_if_same(target: &Arc<AnchorInner>) {
    let old = {
        let mut guard = anchor_slot().lock();
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, target)) {
            guard.take()
        } else {
            None
        }
    };
    if let Some(old) = old {
        old.retire();
    }
}

/// Synchronously poll the active daemon tracker (if attached) so external
/// daemon exits invalidate `adb_daemon_epoch` immediately without waiting for
/// the background watcher tick.
pub(crate) fn poll_anchor_liveness() {
    let active = anchor_slot().lock().clone();
    if let Some(anchor) = active {
        anchor.check_tracker_alive();
    }
}

/// Whether `expected_epoch` still belongs to the active, live ADB daemon.
pub(crate) fn is_epoch_live(expected_epoch: u64) -> bool {
    let candidate = {
        let guard = anchor_slot().lock();
        guard
            .as_ref()
            .filter(|a| a.adb_epoch == expected_epoch)
            .cloned()
    };
    candidate.is_some_and(|a| a.is_valid_for_epoch(expected_epoch))
}

/// Acquire a proxy lease pinned to `expected_epoch`, failing closed if the
/// daemon restarted or no live anchor exists for that epoch.
pub(crate) fn lease_for_epoch(expected_epoch: u64) -> Result<AdbDaemonLease, String> {
    let lease = {
        let guard = anchor_slot().lock();
        let Some(anchor) = guard.as_ref().filter(|a| a.adb_epoch == expected_epoch) else {
            return Err(DAEMON_RESTARTED_MSG.to_owned());
        };
        AdbDaemonLease::new(Arc::clone(anchor))
    };
    if !lease.is_valid() {
        return Err(DAEMON_RESTARTED_MSG.to_owned());
    }
    Ok(lease)
}

/// Reuse the currently active live ADB daemon anchor without acquiring the
/// daemon lifecycle lock, or return `None` if a fresh attach is needed.
pub(super) fn try_reuse_live() -> Result<Option<AdbDaemonLease>, String> {
    let addrs = resolve_adb_server_addrs()?;
    Ok(try_reuse_live_for_addrs(&addrs))
}

fn try_reuse_live_for_addrs(addrs: &[SocketAddr]) -> Option<AdbDaemonLease> {
    let existing = {
        let guard = anchor_slot().lock();
        guard.as_ref().map(|a| AdbDaemonLease::new(Arc::clone(a)))
    };
    if let Some(lease) = existing {
        if lease.is_valid() && addrs.contains(&lease.anchor.upstream_addr) {
            return Some(lease);
        }
        let stale = Arc::clone(&lease.anchor);
        drop(lease);
        retire_anchor_if_same(&stale);
    }
    None
}

/// Reuse the live ADB daemon anchor or attach a fresh one while the caller
/// holds [`lock_daemon_lifecycle`].
pub(super) fn acquire_or_attach_locked(
    _lifecycle: &parking_lot::MutexGuard<'static, ()>,
) -> Result<AdbDaemonLease, String> {
    let addrs = resolve_adb_server_addrs()?;
    attach_to_addrs_locked(&addrs)
}

#[cfg(test)]
fn attach_to_addrs(addrs: &[SocketAddr]) -> Result<AdbDaemonLease, String> {
    if let Some(lease) = try_reuse_live_for_addrs(addrs) {
        return Ok(lease);
    }
    let _lifecycle = lock_daemon_lifecycle();
    attach_to_addrs_locked(addrs)
}

fn attach_to_addrs_locked(addrs: &[SocketAddr]) -> Result<AdbDaemonLease, String> {
    if let Some(lease) = try_reuse_live_for_addrs(addrs) {
        return Ok(lease);
    }

    let (tracker, upstream_addr, daemon_pid) = connect_tracker(addrs)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("could not bind ADB daemon proxy: {e}"))?;
    let proxy_port = listener
        .local_addr()
        .map_err(|e| format!("could not read ADB daemon proxy port: {e}"))?
        .port();

    let mut guard = anchor_slot().lock();
    if let Some(existing) = guard.as_ref()
        && existing.is_valid_for_epoch(existing.adb_epoch)
        && addrs.contains(&existing.upstream_addr)
    {
        return Ok(AdbDaemonLease::new(Arc::clone(existing)));
    }
    if let Some(old) = guard.take() {
        old.retire();
    }
    crate::phone::hub::invalidate_all_android_routes();
    let adb_epoch = crate::phone::hub::adb_daemon_epoch();
    let anchor = Arc::new(AnchorInner {
        adb_epoch,
        upstream_addr,
        daemon_pid,
        proxy_port,
        tracker: Mutex::new(Some(tracker)),
        alive: AtomicBool::new(true),
        retired: AtomicBool::new(false),
        active_leases: AtomicUsize::new(0),
    });
    if let Err(err) = spawn_anchor_threads(listener, Arc::clone(&anchor)) {
        drop(guard);
        anchor.retire();
        return Err(err);
    }
    let lease = AdbDaemonLease::new(Arc::clone(&anchor));
    *guard = Some(anchor);
    Ok(lease)
}

fn spawn_anchor_threads(listener: TcpListener, anchor: Arc<AnchorInner>) -> Result<(), String> {
    let proxy_anchor = Arc::clone(&anchor);
    std::thread::Builder::new()
        .name(format!("adb-proxy-{}", anchor.adb_epoch))
        .spawn(move || run_proxy_listener(&listener, &proxy_anchor))
        .map_err(|e| format!("could not start ADB daemon proxy thread: {e}"))?;

    std::thread::Builder::new()
        .name(format!("adb-watch-{}", anchor.adb_epoch))
        .spawn(move || {
            while !anchor.retired.load(Ordering::Acquire) && anchor.alive.load(Ordering::Acquire) {
                std::thread::sleep(WATCH_INTERVAL);
                if !anchor.is_valid_for_epoch(anchor.adb_epoch) {
                    break;
                }
            }
        })
        .map_err(|e| format!("could not start ADB daemon watcher thread: {e}"))?;

    Ok(())
}

fn resolve_adb_server_addrs() -> Result<Vec<SocketAddr>, String> {
    let adb_socket_env = std::env::var("ADB_SERVER_SOCKET").ok();
    let legacy_socket_env = std::env::var("ANDROID_ADB_SERVER_SOCKET").ok();
    let port_env = std::env::var("ANDROID_ADB_SERVER_PORT").ok();
    parse_adb_server_addrs(
        adb_socket_env.as_deref(),
        legacy_socket_env.as_deref(),
        port_env.as_deref(),
    )
}

fn parse_socket_spec(var_name: &str, raw: &str) -> Result<Vec<SocketAddr>, String> {
    let Some(rest) = raw.strip_prefix("tcp:") else {
        return Err(format!("unsupported {var_name}: {raw}"));
    };
    if let Ok(port) = rest.parse::<u16>() {
        if port == 0 {
            return Err(format!("{var_name} port cannot be 0"));
        }
        return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
    }
    let addrs: Vec<SocketAddr> = rest
        .to_socket_addrs()
        .map_err(|e| format!("invalid {var_name} {raw:?}: {e}"))?
        .filter(|addr| addr.port() > 0)
        .collect();
    if addrs.is_empty() {
        return Err(format!("{var_name} {raw:?} resolved no addresses"));
    }
    if !addrs.iter().all(|addr| addr.ip().is_loopback()) {
        return Err(format!(
            "{var_name} {raw:?} must target a loopback ADB daemon"
        ));
    }
    Ok(addrs)
}

fn parse_adb_server_addrs(
    adb_socket_env: Option<&str>,
    legacy_socket_env: Option<&str>,
    port_env: Option<&str>,
) -> Result<Vec<SocketAddr>, String> {
    if let Some(raw) = adb_socket_env.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_socket_spec("ADB_SERVER_SOCKET", raw);
    }
    if let Some(raw) = legacy_socket_env.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_socket_spec("ANDROID_ADB_SERVER_SOCKET", raw);
    }
    if let Some(raw) = port_env.map(str::trim).filter(|s| !s.is_empty()) {
        let port = raw
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("invalid ANDROID_ADB_SERVER_PORT: {raw:?}"))?;
        return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
    }
    Ok(vec![SocketAddr::from(([127, 0, 0, 1], 5037))])
}

fn connect_tracker(
    addrs: &[SocketAddr],
) -> Result<(TcpStream, SocketAddr, DaemonProcessId), String> {
    let mut last_err = "no ADB server address available".to_owned();
    for &addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
                stream.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
                stream.set_nodelay(true).ok();
                if let Err(err) = stream.write_all(b"0012host:track-devices") {
                    last_err = format!("ADB tracker handshake write failed: {err}");
                    continue;
                }
                let mut status = [0u8; 4];
                if let Err(err) = stream.read_exact(&mut status) {
                    last_err = format!("ADB tracker handshake read failed: {err}");
                    continue;
                }
                if &status != b"OKAY" {
                    last_err = format!(
                        "ADB tracker rejected handshake: {:?}",
                        String::from_utf8_lossy(&status)
                    );
                    continue;
                }
                stream.set_read_timeout(None).ok();
                stream.set_write_timeout(None).ok();
                if let Err(err) = stream.set_nonblocking(true) {
                    last_err = format!("ADB tracker set_nonblocking failed: {err}");
                    continue;
                }
                let peer = stream.peer_addr().unwrap_or(addr);
                let daemon_pid = match adb_peer::identify_stream_peer(&stream, CONNECT_TIMEOUT) {
                    Ok(pid) => pid,
                    Err(err) => {
                        last_err = err;
                        continue;
                    }
                };
                return Ok((stream, peer, daemon_pid));
            }
            Err(err) => {
                last_err = format!("could not connect to ADB daemon at {addr}: {err}");
            }
        }
    }
    Err(last_err)
}

fn drain_nonblocking(stream: &mut TcpStream) -> bool {
    let mut buf = [0u8; 512];
    for _ in 0..64 {
        match stream.read(&mut buf) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => return true,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

fn wake_listener(port: u16) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(100)).ok();
}

/// Invalidates the anchor and clears it from the global slot before the
/// listener drops and closes `proxy_port`.
struct ListenerExitGuard<'a>(&'a Arc<AnchorInner>);

impl Drop for ListenerExitGuard<'_> {
    fn drop(&mut self) {
        self.0.mark_dead();
        clear_anchor_if_same(self.0);
    }
}

fn run_proxy_listener(listener: &TcpListener, anchor: &Arc<AnchorInner>) {
    let _exit_guard = ListenerExitGuard(anchor);
    loop {
        if anchor.retired.load(Ordering::Acquire)
            && anchor.active_leases.load(Ordering::Acquire) == 0
        {
            break;
        }
        match listener.accept() {
            Ok((client, _)) => {
                if anchor.retired.load(Ordering::Acquire)
                    && anchor.active_leases.load(Ordering::Acquire) == 0
                {
                    break;
                }
                let anchor = Arc::clone(anchor);
                if let Err(err) = std::thread::Builder::new()
                    .name("adb-proxy-conn".into())
                    .spawn(move || handle_proxy_client(client, &anchor))
                {
                    tracing::warn!("adb-proxy: failed to spawn connection handler: {err}");
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                ) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                tracing::warn!("adb-proxy: listener accept failed; invalidating anchor: {err}");
                anchor.mark_dead();
                clear_anchor_if_same(anchor);
                // Keep `listener` bound so `proxy_port` stays reserved and no
                // replacement listener or ADB auto-start can claim it while
                // any leased subprocess is still running.
                while anchor.active_leases.load(Ordering::Acquire) > 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                break;
            }
        }
    }
}

fn read_first_smartsocket_frame(client: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    client.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
    let mut len_hex = [0u8; 4];
    client.read_exact(&mut len_hex).ok()?;
    let len_str = std::str::from_utf8(&len_hex).ok()?;
    let len = usize::from_str_radix(len_str, 16).ok()?;
    if len > MAX_SMARTSOCKET_REQ {
        return None;
    }
    let mut payload = vec![0u8; len];
    client.read_exact(&mut payload).ok()?;
    client.set_read_timeout(None).ok();
    let mut raw = Vec::with_capacity(4 + len);
    raw.extend_from_slice(&len_hex);
    raw.extend_from_slice(&payload);
    Some((raw, payload))
}

fn send_fail(client: &mut TcpStream, msg: &str) {
    let bytes = msg.as_bytes();
    let frame = format!("FAIL{:04x}", bytes.len().min(0xffff));
    client.write_all(frame.as_bytes()).ok();
    client.write_all(&bytes[..bytes.len().min(0xffff)]).ok();
    client.flush().ok();
    client.shutdown(Shutdown::Both).ok();
}

fn handle_proxy_client(mut client: TcpStream, anchor: &AnchorInner) {
    client.set_nodelay(true).ok();
    let Some((raw_frame, payload)) = read_first_smartsocket_frame(&mut client) else {
        return;
    };
    if payload == b"host:kill" || payload == b"host:kill-server" {
        send_fail(&mut client, "host:kill is rejected on a verified transport");
        return;
    }
    if !anchor.is_valid_for_epoch(anchor.adb_epoch) {
        send_fail(&mut client, DAEMON_RESTARTED_MSG);
        return;
    }
    let Ok(mut upstream) = TcpStream::connect_timeout(&anchor.upstream_addr, CONNECT_TIMEOUT)
    else {
        anchor.mark_dead();
        send_fail(&mut client, DAEMON_RESTARTED_MSG);
        return;
    };
    upstream.set_nodelay(true).ok();
    // Prove the newly accepted upstream socket is owned by the exact verified
    // daemon process (and that the tracker & epoch remain valid) BEFORE
    // forwarding any bytes, failing closed even if a replacement listener
    // binds the port while the old tracker stays open.
    if !adb_peer::verify_stream_peer(&upstream, anchor.daemon_pid, CONNECT_TIMEOUT, || {
        anchor.is_valid_for_epoch(anchor.adb_epoch)
    }) {
        anchor.mark_dead();
        upstream.shutdown(Shutdown::Both).ok();
        send_fail(&mut client, DAEMON_RESTARTED_MSG);
        return;
    }
    if upstream.write_all(&raw_frame).is_err() {
        anchor.mark_dead();
        send_fail(&mut client, DAEMON_RESTARTED_MSG);
        return;
    }
    relay_bidirectional(client, upstream);
}

fn relay_bidirectional(mut client: TcpStream, mut upstream: TcpStream) {
    let Ok(mut client_r) = client.try_clone() else {
        return;
    };
    let Ok(mut upstream_w) = upstream.try_clone() else {
        return;
    };
    let upload = std::thread::Builder::new()
        .name("adb-proxy-up".into())
        .spawn(move || {
            io::copy(&mut client_r, &mut upstream_w).ok();
            upstream_w.shutdown(Shutdown::Write).ok();
        });
    io::copy(&mut upstream, &mut client).ok();
    client.shutdown(Shutdown::Write).ok();
    if let Ok(handle) = upload {
        handle.join().ok();
    }
}

#[cfg(test)]
#[path = "adb_daemon_tests.rs"]
mod tests;
