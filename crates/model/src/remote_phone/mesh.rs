//! `EraMesh` and Tailscale: peers and forwards parsed from their status JSON,
//! and SOCKS5 routing through the `EraMesh` proxy.

#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_phone::DEFAULT_ADB_PORT;
use crate::remote_phone::DEFAULT_MJPEG_PORT;
use crate::remote_phone::DEFAULT_WDA_PORT;
use crate::remote_phone::MeshNetwork;
use crate::remote_phone::RemoteEndpoint;
use crate::remote_phone::RemoteKind;
use crate::remote_phone::classify_host_network;
use crate::remote_phone::host::sanitize_host;
use crate::remote_phone::host::split_host_port;
use alloc::collections::BTreeMap;
use core::net::IpAddr;
use serde_json::Value;

/// One discovered peer from `EraMesh` or Tailscale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshPeer {
    pub network: MeshNetwork,
    pub name: String,
    pub host: String,
    pub dns_name: Option<String>,
    pub os: Option<String>,
    pub online: bool,
    pub suggested_kind: Option<RemoteKind>,
}

impl MeshPeer {
    pub fn to_endpoint(&self, kind: RemoteKind) -> RemoteEndpoint {
        RemoteEndpoint {
            kind,
            host: self.host.clone(),
            port: kind.default_port(),
            mjpeg_port: (kind == RemoteKind::IosWda).then_some(DEFAULT_MJPEG_PORT),
            name: Some(self.name.clone()),
            network: self.network,
        }
    }
}

/// An active `EraMesh` local forward pointing to a phone service (`adb*` / `wda*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshForward {
    pub listen: String,
    pub target: String,
    pub peer: String,
    pub endpoint: RemoteEndpoint,
}

/// Read-only mesh inventory from local `EraMesh` and Tailscale daemons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeshSnapshot {
    pub eramesh_running: bool,
    pub eramesh_self: Option<String>,
    pub eramesh_ip: Option<String>,
    /// Local `EraMesh` SOCKS5/HTTP proxy address (for example `127.0.0.1:1080`)
    /// when `EraMesh` Desktop runs in System Proxy mode without a TUN route.
    pub eramesh_proxy_addr: Option<String>,
    /// Whether `EraMesh` has an active kernel tunnel (`utun`) routing `10.223.0.0/16`.
    pub eramesh_tunnel_active: bool,
    pub tailscale_running: bool,
    pub tailscale_self: Option<String>,
    pub tailscale_ip: Option<String>,
    pub forwards: Vec<MeshForward>,
    pub peers: Vec<MeshPeer>,
}

/// Return the `EraMesh` SOCKS5 proxy address to dial `host` through when `EraMesh`
/// is running in System Proxy mode (no active kernel TUN route) and `host` is
/// an `EraMesh` Mesh LAN address (`10.223.x.y`, `fd65:7261:6d65::/64`, `*.mesh`).
pub fn eramesh_socks5_proxy_for<'a>(host: &str, mesh: &'a MeshSnapshot) -> Option<&'a str> {
    if !mesh.eramesh_running || mesh.eramesh_tunnel_active {
        return None;
    }
    if classify_host_network(host) != MeshNetwork::EraMesh {
        return None;
    }
    mesh.eramesh_proxy_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Encode an RFC 1928 SOCKS5 `CONNECT` request for `(host, port)` (IPv4, IPv6,
/// or domain name such as `iphone.mesh`).
pub fn encode_socks5_connect_request(host: &str, port: u16) -> Result<Vec<u8>, String> {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean.is_empty() {
        return Err("SOCKS5 target host is empty".into());
    }
    let mut req = Vec::with_capacity(7 + clean.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]); // VER=5, CMD=CONNECT, RSV=0
    if let Ok(ip) = clean.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let bytes = clean.as_bytes();
        let Ok(len) = u8::try_from(bytes.len()) else {
            return Err(format!("SOCKS5 target host too long: {clean}"));
        };
        req.push(0x03);
        req.push(len);
        req.extend_from_slice(bytes);
    }
    req.extend_from_slice(&port.to_be_bytes());
    Ok(req)
}

/// Translate an RFC 1928 SOCKS5 reply code from `EraMesh`'s proxy into an
/// actionable human/agent diagnostic message.
pub fn classify_socks5_reply(code: u8, host: &str, port: u16) -> String {
    match code {
        0x04 => format!(
            "EraMesh peer {host} is unreachable (peer may be offline or running an older EraMesh build without Mesh LAN)."
        ),
        0x05 => format!(
            "Reached {host} over EraMesh, but port {port} refused (start WebDriverAgent, wireless ADB, or AgentScreen share-ios on the remote side)."
        ),
        0x03 => format!("EraMesh network unreachable for {host}:{port}."),
        0x02 => format!("EraMesh proxy denied connection to {host}:{port} by rule."),
        0x06 => format!("Connection to {host}:{port} over EraMesh timed out."),
        _ => format!("EraMesh proxy rejected {host}:{port} (SOCKS5 code {code:#04x})."),
    }
}

/// Parse `eramesh status --json` into mesh metadata, phone-related forwards,
/// and reachable peers.
#[expect(
    clippy::too_many_lines,
    reason = "one pass reads each section of the status JSON in order"
)]
pub fn parse_eramesh_status(json: &Value, out: &mut MeshSnapshot) {
    let ok = json.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let running = json.get("running").and_then(Value::as_bool).unwrap_or(true);
    if !ok || !running {
        return;
    }
    out.eramesh_running = true;
    out.eramesh_self = json
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    out.eramesh_proxy_addr = json
        .get("proxy_addr")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    out.eramesh_tunnel_active = json
        .get("tunnel")
        .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
        || json
            .get("tunnel_addresses")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());

    // First collect any `mjpeg*` forwards keyed by `(exit, pair_key)` so
    // multiple iPhones shared by the same peer (`wda_1`+`mjpeg_1`,
    // `wda_2`+`mjpeg_2`) or unpinned `host:8100`+`host:9100` forwards pair
    // accurately without cross-wiring.
    let mut mjpeg_by_key: BTreeMap<(String, String), u16> = BTreeMap::new();
    if let Some(forwards) = json.get("forwards").and_then(Value::as_array) {
        for fwd in forwards {
            let target_raw = fwd.get("target").and_then(Value::as_str).unwrap_or("");
            let exit_opt = fwd
                .get("exit")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let listen = fwd.get("listen").and_then(Value::as_str).unwrap_or("");
            if let Some((EraMeshTargetKind::Mjpeg { pair_key }, target_host)) =
                classify_eramesh_forward_target(target_raw)
                && (exit_opt.is_some() || target_host.is_some())
                && let Some((_, Some(port))) = split_host_port(listen)
                && port != 0
            {
                let exit_key = exit_opt.unwrap_or("").to_string();
                mjpeg_by_key.entry((exit_key, pair_key)).or_insert(port);
            }
        }
        for fwd in forwards {
            let target_raw = fwd.get("target").and_then(Value::as_str).unwrap_or("");
            let exit_opt = fwd
                .get("exit")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let listen = fwd.get("listen").and_then(Value::as_str).unwrap_or("");
            let Some((host, Some(port))) = split_host_port(listen) else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let Some((target_kind, target_host)) = classify_eramesh_forward_target(target_raw)
            else {
                continue;
            };
            let Some(peer) = exit_opt.map(ToOwned::to_owned).or(target_host) else {
                continue;
            };
            let exit_key = exit_opt.unwrap_or("").to_string();
            let (kind, mjpeg_port) = match target_kind {
                EraMeshTargetKind::Android => (RemoteKind::Android, None),
                EraMeshTargetKind::IosWda { pair_key } => (
                    RemoteKind::IosWda,
                    mjpeg_by_key.get(&(exit_key, pair_key)).copied(),
                ),
                EraMeshTargetKind::Mjpeg { .. } => continue,
            };
            out.forwards.push(MeshForward {
                listen: listen.to_string(),
                target: target_raw.to_string(),
                peer: peer.clone(),
                endpoint: RemoteEndpoint {
                    kind,
                    host,
                    port,
                    mjpeg_port,
                    name: Some(peer),
                    network: MeshNetwork::EraMesh,
                },
            });
        }
    }

    if let Some(members) = json.get("members").and_then(Value::as_array) {
        for m in members {
            let me = m.get("me").and_then(Value::as_bool).unwrap_or(false);
            let expired = m.get("expired").and_then(Value::as_bool).unwrap_or(false);
            let mesh_ipv4 = m
                .get("mesh_ipv4")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "-")
                .and_then(sanitize_host);
            let mesh_ipv6 = m
                .get("mesh_ipv6")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "-")
                .and_then(sanitize_host);
            let mesh_ip = mesh_ipv4.or(mesh_ipv6);
            if me {
                out.eramesh_ip = mesh_ip;
                continue;
            }
            if expired {
                continue;
            }
            let Some(host) = mesh_ip else {
                continue;
            };
            let name = m
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&host)
                .to_string();
            let dns_name = m
                .get("mesh_dns")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "-")
                .map(ToOwned::to_owned);
            let online = m.get("connected").and_then(Value::as_bool).unwrap_or(false);
            let suggested_kind = guess_peer_kind(&name, None);
            out.peers.push(MeshPeer {
                network: MeshNetwork::EraMesh,
                name,
                host,
                dns_name,
                os: None,
                online,
                suggested_kind,
            });
        }
    }
    sort_peers(&mut out.peers);
}

/// Parse `tailscale status --json` into mesh metadata and peers.
pub fn parse_tailscale_status(json: &Value, out: &mut MeshSnapshot) {
    let state = json
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("");
    if state != "Running" {
        return;
    }
    out.tailscale_running = true;
    if let Some(self_node) = json.get("Self") {
        let dns_label = self_node
            .get("DNSName")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('.'))
            .and_then(|s| s.split('.').next())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let host_name = self_node
            .get("HostName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        out.tailscale_self = dns_label.or(host_name).map(ToOwned::to_owned);
        out.tailscale_ip = first_ipv4(self_node.get("TailscaleIPs"));
    }
    if let Some(peers) = json.get("Peer").and_then(Value::as_object) {
        for peer in peers.values() {
            if peer
                .get("ShareeNode")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || peer
                    .get("Expired")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                continue;
            }
            let dns_name = peer
                .get("DNSName")
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_end_matches('.'))
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if dns_name.as_deref().is_some_and(|d| {
                let lower = d.to_ascii_lowercase();
                lower == "mullvad.ts.net" || lower.ends_with(".mullvad.ts.net")
            }) {
                continue;
            }
            let Some(host) = first_ipv4(peer.get("TailscaleIPs")) else {
                continue;
            };
            let dns_label = dns_name
                .as_deref()
                .and_then(|d| d.split('.').next())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let host_name = peer
                .get("HostName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let name = dns_label.or(host_name).unwrap_or(&host).to_string();
            let os = peer
                .get("OS")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let online = peer.get("Online").and_then(Value::as_bool).unwrap_or(false);
            let suggested_kind = guess_peer_kind(&name, os.as_deref())
                .or_else(|| host_name.and_then(|h| guess_peer_kind(h, None)));
            out.peers.push(MeshPeer {
                network: MeshNetwork::Tailscale,
                name,
                host,
                dns_name,
                os,
                online,
                suggested_kind,
            });
        }
    }
    sort_peers(&mut out.peers);
}

fn sort_peers(peers: &mut [MeshPeer]) {
    // Order peers: phone-like & online first, then online, then alphabetical.
    peers.sort_by(|a, b| {
        b.suggested_kind
            .is_some()
            .cmp(&a.suggested_kind.is_some())
            .then_with(|| b.online.cmp(&a.online))
            .then_with(|| a.network.cmp(&b.network))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
    });
}

fn service_suffix<'a>(target_lower: &'a str, prefix: &str) -> Option<&'a str> {
    if target_lower == prefix {
        return Some("");
    }
    let rest = target_lower.strip_prefix(prefix)?;
    let suffix = rest.strip_prefix('-').or_else(|| rest.strip_prefix('_'))?;
    (!suffix.is_empty()).then_some(suffix)
}

enum EraMeshTargetKind {
    Android,
    IosWda { pair_key: String },
    Mjpeg { pair_key: String },
}

fn classify_eramesh_forward_target(
    target_raw: &str,
) -> Option<(EraMeshTargetKind, Option<String>)> {
    let lower = target_raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if service_suffix(&lower, "adb").is_some() {
        return Some((EraMeshTargetKind::Android, None));
    }
    if let Some(suffix) = service_suffix(&lower, "wda") {
        return Some((
            EraMeshTargetKind::IosWda {
                pair_key: format!("svc:{suffix}"),
            },
            None,
        ));
    }
    if let Some(suffix) = service_suffix(&lower, "mjpeg") {
        return Some((
            EraMeshTargetKind::Mjpeg {
                pair_key: format!("svc:{suffix}"),
            },
            None,
        ));
    }
    if let Some((target_host, Some(port))) = split_host_port(&lower) {
        if port == DEFAULT_ADB_PORT {
            return Some((EraMeshTargetKind::Android, Some(target_host)));
        }
        if port == DEFAULT_WDA_PORT {
            return Some((
                EraMeshTargetKind::IosWda {
                    pair_key: format!("host:{target_host}"),
                },
                Some(target_host),
            ));
        }
        if port == DEFAULT_MJPEG_PORT {
            return Some((
                EraMeshTargetKind::Mjpeg {
                    pair_key: format!("host:{target_host}"),
                },
                Some(target_host),
            ));
        }
    }
    None
}

fn first_ipv4(ips: Option<&Value>) -> Option<String> {
    let arr = ips?.as_array()?;
    for item in arr {
        if let Some(s) = item.as_str()
            && let Ok(IpAddr::V4(v4)) = s.trim().parse::<IpAddr>()
        {
            return Some(v4.to_string());
        }
    }
    arr.iter().filter_map(Value::as_str).find_map(sanitize_host)
}

fn guess_peer_kind(name: &str, os: Option<&str>) -> Option<RemoteKind> {
    if let Some(os) = os {
        let o = os.to_ascii_lowercase();
        if o == "android" {
            return Some(RemoteKind::Android);
        }
        if o == "ios" || o == "ipados" {
            return Some(RemoteKind::IosWda);
        }
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("iphone") || lower.contains("ipad") {
        return Some(RemoteKind::IosWda);
    }
    if lower.contains("android")
        || lower.contains("pixel")
        || lower.contains("galaxy")
        || lower.contains("xiaomi")
        || lower.contains("redmi")
        || lower.contains("oneplus")
        || lower.contains("oppo")
        || lower.contains("vivo")
        || lower.contains("huawei")
    {
        return Some(RemoteKind::Android);
    }
    None
}

/// Whether CLI stderr/stdout from `tailscale status --json` or
/// `eramesh status --json` merely indicates the optional local daemon is
/// stopped or logged out (so background mesh polls stay quiet instead of
/// spamming warnings).
pub fn is_mesh_daemon_stopped_stderr(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("tailscale is stopped")
        || lower.contains("logged out")
        || lower.contains("failed to connect to local tailscaled")
        || lower.contains("daemon is not running")
        || lower.contains("daemon stopped")
        || lower.contains("not running")
        || lower.contains("connection refused")
        || lower.contains("no such file or directory")
}

#[cfg(test)]
mod tests;
