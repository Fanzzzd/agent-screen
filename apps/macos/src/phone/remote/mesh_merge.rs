//! Connecting remote Android endpoints over `adb connect` and folding them
//! into discovery, matched through mesh aliases.

use super::adb_bridge::{
    AdbBackoffTracker, AdbRoute, adb_backoff, adb_route, disconnect_wireless_logged,
};
use super::endpoints::current_mesh;
use super::{REMOTE_PROBE_WORKERS, android_last_errors, endpoints, run_parallel_bounded};
use crate::phone::android;
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhonePlatform, PhoneRoute, android_id};
use agent_screen_model::remote_phone::{
    MeshNetwork, MeshSnapshot, RemoteEndpoint, format_host_port,
};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::time::Instant;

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
    R: FnOnce(Vec<PhoneId>) -> Vec<PhoneInfo>,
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

    let pending = due_connects(all, android_endpoints, &alias_map, backoff);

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
        backoff
            .lock()
            .finish(&job.addr, job.token, res.is_ok(), finished_at);
        (job.phone_id, job.addr, res)
    });

    let mut connected_new_android = false;
    for (phone_id, addr, res) in results {
        match res {
            Ok(stdout) => {
                connected_new_android = true;
                android_last_errors().lock().remove(&phone_id);
                if let Some(connected_addr) = parse_connected_addr_from_adb_output(&stdout) {
                    let entry = alias_map.entry(phone_id).or_default();
                    if !entry.contains(&connected_addr) {
                        entry.push(connected_addr);
                    }
                }
            }
            Err(err) => {
                tracing::warn!("remote: adb connect {addr} failed: {err}");
                android_last_errors().lock().insert(
                    phone_id,
                    format!("Remote Android at {addr} failed to connect: {err}"),
                );
            }
        }
    }

    if connected_new_android {
        let addresses = android_endpoints
            .iter()
            .map(RemoteEndpoint::phone_id)
            .chain(alias_map.values().flatten().map(|addr| android_id(addr)))
            .collect();
        let refreshed = rediscover(addresses);
        for fresh in refreshed {
            if let Some(existing) = all.iter_mut().find(|p| p.id == fresh.id) {
                *existing = fresh;
            } else {
                all.push(fresh);
            }
        }
    }

    label_endpoints(all, android_endpoints, &alias_map);
}

/// An `adb connect` the merge runs this round, after disconnecting any
/// zombie transport for the same phone.
struct PendingConnect {
    phone_id: String,
    addr: String,
    token: u64,
    disconnect_addrs: Vec<String>,
}

/// The endpoints to `adb connect` now: missing or offline ones outside their
/// retry backoff. An endpoint already online clears its backoff.
fn due_connects(
    all: &[PhoneInfo],
    android_endpoints: &[RemoteEndpoint],
    alias_map: &HashMap<String, Vec<String>>,
    backoff: &Mutex<AdbBackoffTracker>,
) -> Vec<PendingConnect> {
    let mut pending = Vec::new();
    let now = Instant::now();
    for ep in android_endpoints {
        let id = ep.phone_id();
        let addr = ep.addr_string();
        let aliases = alias_map.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(idx) = find_matching_android_index(all, ep, aliases) {
            if all[idx].available {
                backoff.lock().reset(&addr);
                continue;
            }
            // Existing entry is offline/unavailable (zombie wireless ADB
            // transport): disconnect before connecting so `adb connect` does
            // not return "already connected" while staying offline.
            let mut disconnect_addrs = vec![addr.clone()];
            if all[idx].serial != addr {
                disconnect_addrs.push(all[idx].serial.clone());
            }
            if let Some(token) = backoff.lock().begin(&addr, now) {
                pending.push(PendingConnect {
                    phone_id: id,
                    addr,
                    token,
                    disconnect_addrs,
                });
            }
        } else if let Some(token) = backoff.lock().begin(&addr, now) {
            pending.push(PendingConnect {
                phone_id: id,
                addr,
                token,
                disconnect_addrs: Vec::new(),
            });
        }
    }
    pending
}

/// Mark each endpoint's phone as reached over the network, or add an offline
/// card with the last connect error. A phone saved under several addresses
/// keeps the first one's ID.
fn label_endpoints(
    all: &mut Vec<PhoneInfo>,
    android_endpoints: &[RemoteEndpoint],
    alias_map: &HashMap<String, Vec<String>>,
) {
    let mut labeled = Vec::new();
    for ep in android_endpoints {
        let id = ep.phone_id();
        let aliases = alias_map.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        let addr = ep.addr_string();
        let matching = find_matching_android_index(all, ep, aliases).or_else(|| {
            labeled
                .iter()
                .copied()
                .find(|&i: &usize| all[i].serial == addr)
        });
        if let Some(idx) = matching {
            android_last_errors().lock().remove(&id);
            if labeled.contains(&idx) {
                continue;
            }
            labeled.push(idx);
            let existing = &mut all[idx];
            existing.id = id;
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
            let err_detail = android_last_errors().lock().get(&id).cloned();
            let note = err_detail.unwrap_or_else(|| {
                format!(
                    "Remote Android at {} is unreachable over {}. Check your mesh connection and ensure wireless ADB is listening on port {}.",
                    ep.addr_string(),
                    ep.network.label(),
                    ep.port,
                )
            });
            all.push(offline_android_card(id, ep, note));
        }
    }
}

fn offline_android_card(id: String, ep: &RemoteEndpoint, note: String) -> PhoneInfo {
    PhoneInfo {
        id,
        platform: PhonePlatform::Android,
        route: PhoneRoute::AdbEndpoint,
        name: ep.display_name(),
        serial: ep.serial(),
        os_version: None,
        screen_size: (1080, 2400),
        available: false,
        status_note: Some(note),
        is_physical: true,
    }
}

/// Connect due remote Android endpoints in parallel and merge them into `all`.
pub(crate) fn merge_remote_android(
    all: &mut Vec<PhoneInfo>,
    scan: &crate::phone::hub::Scan,
    identities: &mut BTreeMap<String, String>,
    transports: &mut BTreeMap<String, (String, u64)>,
) {
    let mut android_endpoints: Vec<_> = endpoints()
        .into_iter()
        .filter(|e| scan.network || scan.selected.contains(&e.phone_id()))
        .collect();
    android_endpoints.sort_by_key(|e| !scan.selected.contains(&e.phone_id()));
    if android_endpoints.is_empty() {
        return;
    }
    let mesh = current_mesh();
    let mut effective_endpoints: Vec<RemoteEndpoint> = Vec::with_capacity(android_endpoints.len());
    let mut bridged_ids: HashMap<String, (String, RemoteEndpoint)> = HashMap::new();
    let mut proxy_failed_endpoints: Vec<(RemoteEndpoint, String)> = Vec::new();
    for ep in &android_endpoints {
        match adb_route(ep, &mesh) {
            AdbRoute::Direct => effective_endpoints.push(ep.clone()),
            AdbRoute::Bridged(bridged) => {
                bridged_ids.insert(bridged.phone_id(), (ep.phone_id(), ep.clone()));
                effective_endpoints.push(bridged);
            }
            AdbRoute::Failed(reason) => proxy_failed_endpoints.push((ep.clone(), reason)),
        }
    }
    merge_remote_android_with(
        all,
        &effective_endpoints,
        &mesh,
        adb_backoff(),
        AndroidMergeOps {
            disconnect: disconnect_wireless_logged,
            connect: android::connect_wireless,
            rediscover: |addresses| {
                // Only what the scan covers and the endpoints it connected.
                let scan = crate::phone::hub::Scan {
                    selected: scan.selected.iter().cloned().chain(addresses).collect(),
                    local: scan.local,
                    network: scan.network,
                };
                android::discover(&scan, identities, transports)
            },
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
            all.push(offline_android_card(id, &ep, reason));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::remote_phone::parse_remote_input;
    use std::collections::BTreeSet;

    #[test]
    fn a_phone_saved_under_two_addresses_keeps_the_first() {
        let ip = parse_remote_input("10.223.1.9:5555").unwrap();
        let host = parse_remote_input("pixel.mesh:5555").unwrap();
        let aliases = HashMap::from([(host.phone_id(), vec!["10.223.1.9:5555".to_owned()])]);
        for order in [[&ip, &host], [&host, &ip]] {
            let mut phone =
                offline_android_card("android:10.223.1.9:5555".into(), &ip, String::new());
            phone.available = true;
            let mut all = vec![phone];
            label_endpoints(&mut all, &order.map(Clone::clone), &aliases);
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].id, order[0].phone_id());
        }
    }

    #[test]
    fn merge_remote_android_disconnects_offline_zombie_and_dedups_hostname_ip() {
        let ep_offline = parse_remote_input("10.223.1.5:5555").unwrap();
        let ep_dns = parse_remote_input("pixel.mesh:5555").unwrap();
        let mesh = MeshSnapshot {
            eramesh_running: true,
            peers: vec![agent_screen_model::remote_phone::MeshPeer {
                network: MeshNetwork::EraMesh,
                name: "pixel".into(),
                host: "10.223.1.9".into(),
                dns_name: Some("pixel.mesh".into()),
                online: true,
                suggests_adb: true,
            }],
            ..MeshSnapshot::default()
        };

        let mut all = vec![
            PhoneInfo {
                id: ep_offline.phone_id(),
                platform: PhonePlatform::Android,
                route: PhoneRoute::AdbEndpoint,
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
                route: PhoneRoute::Adb,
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
            &[ep_offline.clone(), ep_dns.clone()],
            &mesh,
            &backoff,
            AndroidMergeOps {
                disconnect: |addr: &str| {
                    log_events.lock().push(format!("disconnect:{addr}"));
                },
                connect: |addr: &str| {
                    log_events.lock().push(format!("connect:{addr}"));
                    Ok(format!("connected to {addr}"))
                },
                rediscover: |addresses: Vec<PhoneId>| {
                    let looked: BTreeSet<_> = addresses.into_iter().collect();
                    let saved = [
                        ep_offline.phone_id(),
                        ep_dns.phone_id(),
                        android_id("10.223.1.9:5555"),
                    ];
                    assert_eq!(looked, saved.into());
                    vec![PhoneInfo {
                        id: ep_offline.phone_id(),
                        platform: PhonePlatform::Android,
                        route: PhoneRoute::AdbEndpoint,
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

        let events = log_events.into_inner();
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
    fn merge_remote_android_surfaces_connect_error_detail() {
        let ep = parse_remote_input("100.88.1.50:5555").unwrap();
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
                rediscover: |_| Vec::new(),
            },
        );
        assert_eq!(all.len(), 1);
        assert!(!all[0].available);
        let note = all[0].status_note.as_deref().unwrap_or("");
        assert!(
            note.contains("Connection refused"),
            "expected real adb connect failure in status_note, got: {note}"
        );
        android_last_errors().lock().remove(&ep.phone_id());
    }
}
