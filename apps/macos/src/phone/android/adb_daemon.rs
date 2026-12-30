//! Pinning ADB transport execution to a single verified ADB daemon connection.
//!
//! ADB allocates `transport_id` from a process-local counter starting at 1, so
//! an external `adb kill-server && adb start-server` can reassign a previously
//! verified `transport_id` to a different phone. Holding a persistent
//! `host:track-devices` TCP stream to the verified daemon and routing verified
//! `adb` commands through a per-epoch loopback proxy lets us detect daemon
//! replacement before forwarding any command and fail closed with an ADB
//! smartsocket `FAIL` response (without allowing `adb` to auto-start a daemon).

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
        self.adb_epoch == expected_epoch
            && crate::phone::hub::adb_daemon_epoch() == expected_epoch
            && self.check_tracker_alive()
            && crate::phone::hub::adb_daemon_epoch() == expected_epoch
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

    pub(crate) fn env_vars(&self) -> [(String, String); 2] {
        let port = self.proxy_port();
        [
            ("ANDROID_ADB_SERVER_PORT".to_owned(), port.to_string()),
            (
                "ANDROID_ADB_SERVER_SOCKET".to_owned(),
                format!("tcp:127.0.0.1:{port}"),
            ),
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

/// Retire any current daemon anchor so in-flight proxy requests fail closed
/// immediately and the next discovery attaches to the new daemon.
pub(super) fn retire_anchor() {
    let old = anchor_slot().lock().take();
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

/// Reuse the live ADB daemon anchor or attach a fresh one to the configured
/// ADB server address.
pub(super) fn acquire_or_attach() -> Result<AdbDaemonLease, String> {
    let addrs = resolve_adb_server_addrs()?;
    attach_to_addrs(&addrs)
}

fn attach_to_addrs(addrs: &[SocketAddr]) -> Result<AdbDaemonLease, String> {
    let existing = {
        let guard = anchor_slot().lock();
        guard.as_ref().map(|a| AdbDaemonLease::new(Arc::clone(a)))
    };
    if let Some(lease) = existing {
        if lease.is_valid() && addrs.contains(&lease.anchor.upstream_addr) {
            return Ok(lease);
        }
        drop(lease);
        retire_anchor();
    }

    let (tracker, upstream_addr) = connect_tracker(addrs)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("could not bind ADB daemon proxy: {e}"))?;
    let proxy_port = listener
        .local_addr()
        .map_err(|e| format!("could not read ADB daemon proxy port: {e}"))?
        .port();

    let (lease, anchor) = {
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
            proxy_port,
            tracker: Mutex::new(Some(tracker)),
            alive: AtomicBool::new(true),
            retired: AtomicBool::new(false),
            active_leases: AtomicUsize::new(0),
        });
        let lease = AdbDaemonLease::new(Arc::clone(&anchor));
        *guard = Some(Arc::clone(&anchor));
        (lease, anchor)
    };

    if let Err(err) = spawn_anchor_threads(listener, Arc::clone(&anchor)) {
        retire_anchor();
        return Err(err);
    }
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
                if !anchor.check_tracker_alive() {
                    break;
                }
            }
        })
        .map_err(|e| format!("could not start ADB daemon watcher thread: {e}"))?;

    Ok(())
}

fn resolve_adb_server_addrs() -> Result<Vec<SocketAddr>, String> {
    let socket_env = std::env::var("ANDROID_ADB_SERVER_SOCKET").ok();
    let port_env = std::env::var("ANDROID_ADB_SERVER_PORT").ok();
    parse_adb_server_addrs(socket_env.as_deref(), port_env.as_deref())
}

fn parse_adb_server_addrs(
    socket_env: Option<&str>,
    port_env: Option<&str>,
) -> Result<Vec<SocketAddr>, String> {
    if let Some(raw) = socket_env.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(rest) = raw.strip_prefix("tcp:") else {
            return Err(format!("unsupported ANDROID_ADB_SERVER_SOCKET: {raw}"));
        };
        if let Ok(port) = rest.parse::<u16>() {
            if port == 0 {
                return Err("ANDROID_ADB_SERVER_SOCKET port cannot be 0".to_owned());
            }
            return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
        }
        let addrs: Vec<SocketAddr> = rest
            .to_socket_addrs()
            .map_err(|e| format!("invalid ANDROID_ADB_SERVER_SOCKET {raw:?}: {e}"))?
            .filter(|addr| addr.port() > 0)
            .collect();
        if addrs.is_empty() {
            return Err(format!(
                "ANDROID_ADB_SERVER_SOCKET {raw:?} resolved no addresses"
            ));
        }
        return Ok(addrs);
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

fn connect_tracker(addrs: &[SocketAddr]) -> Result<(TcpStream, SocketAddr), String> {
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
                return Ok((stream, peer));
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

fn run_proxy_listener(listener: &TcpListener, anchor: &Arc<AnchorInner>) {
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
            Err(_) => break,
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
    // Re-verify the tracker AFTER connecting upstream and BEFORE forwarding
    // any bytes so a daemon replacement between checks fails closed.
    if !anchor.is_valid_for_epoch(anchor.adb_epoch) {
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
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn send_smartsocket(port: u16, req: &str) -> Vec<u8> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let frame = format!("{:04x}{req}", req.len());
        s.write_all(frame.as_bytes()).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn parse_adb_server_addrs_handles_env_variants() {
        assert_eq!(
            parse_adb_server_addrs(None, None).unwrap(),
            vec![SocketAddr::from(([127, 0, 0, 1], 5037))]
        );
        assert_eq!(
            parse_adb_server_addrs(None, Some("5038")).unwrap(),
            vec![SocketAddr::from(([127, 0, 0, 1], 5038))]
        );
        assert_eq!(
            parse_adb_server_addrs(Some("tcp:127.0.0.1:5039"), Some("5038")).unwrap(),
            vec![SocketAddr::from(([127, 0, 0, 1], 5039))]
        );
        assert_eq!(
            parse_adb_server_addrs(Some("tcp:5040"), None).unwrap(),
            vec![SocketAddr::from(([127, 0, 0, 1], 5040))]
        );
        assert!(parse_adb_server_addrs(Some("localfilesystem:/tmp/adb"), None).is_err());
        assert!(parse_adb_server_addrs(None, Some("0")).is_err());
        assert!(parse_adb_server_addrs(None, Some("not-a-port")).is_err());
    }

    #[test]
    fn live_daemon_anchor_relays_and_rejects_host_kill() {
        let _epoch_guard = crate::phone::hub::adb_epoch_test_lock().write();
        retire_anchor();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handled = Arc::new(AtomicUsize::new(0));
        let handled_bg = Arc::clone(&handled);
        let server = std::thread::spawn(move || {
            let mut trackers = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let Some((_, payload)) = read_first_smartsocket_frame(&mut conn) else {
                    continue;
                };
                if payload == b"host:track-devices" {
                    conn.write_all(b"OKAY").unwrap();
                    trackers.push(conn);
                } else if payload == b"host:version" {
                    handled_bg.fetch_add(1, Ordering::SeqCst);
                    conn.write_all(b"OKAY00040029").unwrap();
                }
            }
        });

        let lease = attach_to_addrs(&[addr]).unwrap();
        assert!(lease.is_valid());
        assert_eq!(
            send_smartsocket(lease.proxy_port(), "host:version"),
            b"OKAY00040029"
        );
        assert_eq!(handled.load(Ordering::SeqCst), 1);

        let kill_reply = send_smartsocket(lease.proxy_port(), "host:kill");
        assert!(kill_reply.starts_with(b"FAIL"));
        assert_eq!(handled.load(Ordering::SeqCst), 1);

        drop(lease);
        retire_anchor();
        stop.store(true, Ordering::Release);
        wake_listener(addr.port());
        server.join().unwrap();
    }

    #[test]
    fn external_daemon_restart_fails_closed_without_forwarding_to_replacement() {
        let _epoch_guard = crate::phone::hub::adb_epoch_test_lock().write();
        retire_anchor();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let drop_tracker = Arc::new(AtomicBool::new(false));
        let drop_tracker_bg = Arc::clone(&drop_tracker);
        let replacement_hits = Arc::new(AtomicUsize::new(0));
        let replacement_hits_bg = Arc::clone(&replacement_hits);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();

        let server = std::thread::spawn(move || {
            let mut tracker_conn: Option<TcpStream> = None;
            while !stop_bg.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                if drop_tracker_bg.load(Ordering::Acquire) {
                    if tracker_conn.take().is_some() {
                        dropped_tx.send(()).ok();
                    }
                    replacement_hits_bg.fetch_add(1, Ordering::SeqCst);
                    conn.write_all(b"OKAY").ok();
                    continue;
                }
                let Some((_, payload)) = read_first_smartsocket_frame(&mut conn) else {
                    continue;
                };
                if payload == b"host:track-devices" {
                    conn.write_all(b"OKAY").unwrap();
                    tracker_conn = Some(conn);
                }
            }
            drop(tracker_conn);
        });

        let lease = attach_to_addrs(&[addr]).unwrap();
        let epoch_before = lease.adb_epoch();
        let proxy_port = lease.proxy_port();
        let phone = "android:EXTERNAL_RESTART_TEST";
        let gen0 = crate::phone::hub::route_generation(phone);
        crate::phone::hub::set_verified_transport(phone, "1".to_owned(), epoch_before);
        assert_eq!(
            crate::phone::hub::verified_transport_at_generation(phone, gen0),
            Ok(("1".to_owned(), epoch_before))
        );

        // Simulate an external daemon restart: the old daemon closes its
        // tracker socket and a replacement daemon answers on the same address.
        drop_tracker.store(true, Ordering::Release);
        wake_listener(addr.port());
        dropped_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let reply = send_smartsocket(proxy_port, "host:transport-id:1");
        let reply_str = String::from_utf8_lossy(&reply);
        assert!(
            reply_str.starts_with("FAIL") && reply_str.contains(DAEMON_RESTARTED_MSG),
            "expected FAIL response, got {reply_str:?}"
        );
        assert!(
            !lease.is_valid(),
            "lease must report invalid once tracker closes"
        );
        assert_ne!(crate::phone::hub::adb_daemon_epoch(), epoch_before);
        assert!(crate::phone::hub::verified_transport_at_generation(phone, gen0).is_err());
        // Only our own wake_listener hit the replacement path; the proxy never
        // forwarded the client's transport command to the replacement daemon.
        assert_eq!(replacement_hits.load(Ordering::SeqCst), 1);

        drop(lease);
        retire_anchor();
        stop.store(true, Ordering::Release);
        wake_listener(addr.port());
        server.join().unwrap();
    }
}
