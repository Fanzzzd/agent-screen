//! The saved remote endpoints (`crates/store`, plus
//! `AGENTSCREEN_REMOTE_PHONES`), the mesh snapshot cache, and remote iPhone
//! discovery.

use super::adb_bridge::{adb_backoff, disconnect_wireless_logged, stop_android_proxy_bridge};
use super::mesh_probe::{query_eramesh_status, query_tailscale_status};
use super::{
    REMOTE_PROBE_WORKERS, android_last_errors, run_parallel_bounded, state, warn_throttle,
};
use crate::phone::ios_usb;
use agent_screen_model::phone::{PhoneInfo, PhonePlatform};
use agent_screen_model::remote_phone::{
    MeshSnapshot, RemoteEndpoint, RemoteKind, RemotePhones, parse_eramesh_status,
    parse_remote_input, parse_tailscale_status,
};
use std::sync::PoisonError;
use std::time::{Duration, Instant};

const MESH_CACHE_TTL: Duration = Duration::from_secs(10);

/// Load persisted remote phones from `crates/store` (ADR 0035). Safe to call
/// multiple times; only hits SQLite once.
pub(crate) fn load_from_store() {
    let mut g = state().lock().unwrap_or_else(PoisonError::into_inner);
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
pub(crate) fn endpoints() -> Vec<RemoteEndpoint> {
    load_from_store();
    let mut list = state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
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
pub(crate) fn endpoint_for_phone_id(phone_id: &str) -> Option<RemoteEndpoint> {
    endpoints().into_iter().find(|e| e.phone_id() == phone_id)
}

/// Save a remote endpoint to the store and clear any negative retry cooldown.
pub(crate) fn add_endpoint(endpoint: RemoteEndpoint) -> RemoteEndpoint {
    load_from_store();
    let raw_addr = endpoint.addr_string();
    let raw_serial = endpoint.serial();
    let mut normalized = RemotePhones::default();
    normalized.upsert(endpoint.clone());
    let saved_ep = normalized.endpoints.pop().unwrap_or(endpoint);
    let mut g = state().lock().unwrap_or_else(PoisonError::into_inner);
    g.saved.upsert(saved_ep.clone());
    let snapshot = g.saved.clone();
    drop(g);
    {
        let mut b = adb_backoff().lock().unwrap_or_else(PoisonError::into_inner);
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
pub(crate) fn remove_endpoint_returning(phone_id: &str) -> Option<RemoteEndpoint> {
    load_from_store();
    let mut g = state().lock().unwrap_or_else(PoisonError::into_inner);
    let ep = g.saved.take_by_id(phone_id)?;
    let snapshot = g.saved.clone();
    drop(g);
    adb_backoff()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&ep.addr_string());
    save_to_store(&snapshot);
    Some(ep)
}

/// Synchronously tear down transport state for a removed remote endpoint
/// (`adb disconnect` for Android, `stop_tunnels` + probe invalidation for iOS
/// WDA). Blocking for Android: call off the main thread.
pub(crate) fn disconnect_remote(ep: &RemoteEndpoint) {
    match ep.kind {
        RemoteKind::Android => {
            let pid = ep.phone_id();
            android_last_errors()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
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
pub(crate) fn retry_endpoint(phone_id: &str) {
    if let Some(ep) = endpoint_for_phone_id(phone_id) {
        match ep.kind {
            RemoteKind::Android => {
                adb_backoff()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .reset(&ep.addr_string());
            }
            RemoteKind::IosWda => {
                ios_usb::invalidate_probe(&ep.serial());
            }
        }
    }
}

/// Return the last cached EraMesh/Tailscale snapshot without blocking UI threads.
pub(crate) fn cached_mesh() -> MeshSnapshot {
    state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .mesh_cache
        .as_ref()
        .map(|(_, s)| s.clone())
        .unwrap_or_default()
}

/// The cached mesh snapshot, probing EraMesh and Tailscale once when there
/// is none yet (for example during background discovery before Add Device
/// has been opened).
pub(super) fn current_mesh() -> MeshSnapshot {
    let has_cache = state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .mesh_cache
        .is_some();
    if has_cache {
        cached_mesh()
    } else {
        refresh_mesh(false)
    }
}

/// Probe EraMesh and Tailscale status off the main thread, caching for 10 s.
pub(crate) fn refresh_mesh(force: bool) -> MeshSnapshot {
    if !force {
        let g = state().lock().unwrap_or_else(PoisonError::into_inner);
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

    state()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .mesh_cache = Some((Instant::now(), snap.clone()));
    snap
}

/// Probe all configured remote iOS WDA endpoints concurrently in a bounded
/// worker pool so offline peers never stall local USB discovery.
pub(crate) fn discover_remote_ios() -> Vec<PhoneInfo> {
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
