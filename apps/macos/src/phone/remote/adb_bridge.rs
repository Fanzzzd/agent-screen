//! `adb connect` through EraMesh's SOCKS5 proxy (a loopback bridge per
//! phone) and the retry backoff for remote Android endpoints.

use super::net::connect_via_socks5;
use super::{android_last_errors, warn_throttle};
use crate::phone::{android, runtime};
use agent_screen_model::phone::is_adb_not_connected_error;
use agent_screen_model::remote_phone::{
    MeshNetwork, MeshSnapshot, RemoteEndpoint, RemoteKind,
    eramesh_socks5_proxy_for as select_eramesh_socks5_proxy, parse_remote_input,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::copy_bidirectional;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

const ADB_RETRY_BASE: Duration = Duration::from_secs(12);
const ADB_RETRY_MAX: Duration = Duration::from_secs(60);

pub(super) fn adb_backoff() -> &'static Mutex<AdbBackoffTracker> {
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

pub(super) fn disconnect_wireless_logged(addr: &str) {
    if let Err(err) = android::disconnect_wireless(addr) {
        if is_adb_not_connected_error(&err) {
            log::debug!("remote: adb disconnect {addr}: {err}");
        } else {
            log::warn!("remote: adb disconnect {addr} failed: {err}");
        }
    }
}

fn ensure_android_proxy_bridge(ep: &RemoteEndpoint, proxy_addr: &str) -> Result<String, String> {
    let phone_id = ep.phone_id();
    {
        let g = adb_proxy_bridges()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
        .unwrap_or_else(PoisonError::into_inner);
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

pub(super) fn stop_android_proxy_bridge(phone_id: &str) -> Option<String> {
    let old = adb_proxy_bridges()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(phone_id)?;
    old.abort.abort();
    Some(old.local_addr)
}

/// How `adb` reaches a remote Android endpoint.
pub(super) enum AdbRoute {
    /// Straight to the endpoint's own address.
    Direct,
    /// Through a loopback bridge into EraMesh's SOCKS5 proxy: `adb connect`
    /// this endpoint instead.
    Bridged(RemoteEndpoint),
    /// EraMesh's proxy is the only way there, and it failed for this reason.
    Failed(String),
}

/// When EraMesh runs in System Proxy mode without a kernel TUN route, bridge
/// an EraMesh Android target over a local loopback forwarder into EraMesh's
/// SOCKS5 proxy so `adb connect` works without requiring root TUN. Records
/// a failure in `android_last_errors` for the phone's card.
pub(super) fn adb_route(ep: &RemoteEndpoint, mesh: &MeshSnapshot) -> AdbRoute {
    let Some(proxy_addr) = select_eramesh_socks5_proxy(&ep.host, mesh) else {
        return AdbRoute::Direct;
    };
    let pid = ep.phone_id();
    let warn_key = format!("eramesh-adb-proxy:{pid}");
    let record = |msg: &str| {
        android_last_errors()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid.clone(), msg.to_string());
    };
    let preflight = runtime::rt().block_on(connect_via_socks5(
        proxy_addr,
        &ep.host,
        ep.port,
        Duration::from_secs(2),
    ));
    if let Err(reason) = preflight {
        warn_throttle().warn(
            &warn_key,
            &format!(
                "remote: EraMesh SOCKS5 preflight for {} via {proxy_addr} failed: {reason}",
                ep.addr_string()
            ),
        );
        record(&reason);
        if let Some(old_addr) = stop_android_proxy_bridge(&pid) {
            disconnect_wireless_logged(&old_addr);
        }
        // No kernel TUN route exists in proxy mode; skip a doomed direct
        // `adb connect` and surface the real SOCKS5 error.
        return AdbRoute::Failed(reason);
    }
    warn_throttle().clear(&warn_key);
    android_last_errors()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&pid);
    let local_addr = match ensure_android_proxy_bridge(ep, proxy_addr) {
        Ok(local_addr) => local_addr,
        Err(bridge_err) => {
            warn_throttle().warn(
                &warn_key,
                &format!(
                    "remote: failed to start EraMesh ADB proxy bridge for {}: {bridge_err}",
                    ep.addr_string()
                ),
            );
            record(&bridge_err);
            return AdbRoute::Failed(bridge_err);
        }
    };
    match parse_remote_input(&local_addr, Some(RemoteKind::Android)) {
        Ok(mut bridged) => {
            bridged.name.clone_from(&ep.name);
            bridged.network = MeshNetwork::EraMesh;
            AdbRoute::Bridged(bridged)
        }
        Err(parse_err) => {
            let msg = format!(
                "EraMesh ADB bridge produced invalid local address {local_addr:?}: {parse_err}"
            );
            warn_throttle().warn(&warn_key, &format!("remote: {msg}"));
            record(&msg);
            AdbRoute::Failed(msg)
        }
    }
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
pub(super) struct AdbBackoffTracker {
    entries: HashMap<String, AdbAttemptState>,
}

impl AdbBackoffTracker {
    /// If `addr` is eligible at `now`, marks it in-flight and returns its
    /// generation token; returns `None` while already in-flight or inside its
    /// post-completion backoff window.
    pub(super) fn begin(&mut self, addr: &str, now: Instant) -> Option<u64> {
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
    pub(super) fn finish(&mut self, addr: &str, token: u64, succeeded: bool, finished_at: Instant) {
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
    pub(super) fn reset(&mut self, addr: &str) {
        let entry = self.entries.entry(addr.to_string()).or_default();
        entry.failures = 0;
        entry.last_finished = None;
        entry.in_flight = false;
        entry.generation = entry.generation.wrapping_add(1);
    }

    pub(super) fn remove(&mut self, addr: &str) {
        self.entries.remove(addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
