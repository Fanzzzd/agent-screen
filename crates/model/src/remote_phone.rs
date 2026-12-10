//! Pure domain rules for controlling remote Android and iOS devices over
//! EraMesh (Mesh LAN / member service forwards) and Tailscale.
//! Nothing here touches the OS or network.

use crate::phone::{PhoneId, android_id, ios_usb_id};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::IpAddr;

pub const DEFAULT_ADB_PORT: u16 = 5555;
pub const DEFAULT_WDA_PORT: u16 = 8100;
pub const DEFAULT_MJPEG_PORT: u16 = 9100;

/// Protocol used to drive a remote phone endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RemoteKind {
    /// Android device reachable via `adb connect <host>:<port>` + `scrcpy`.
    Android,
    /// iPhone/iPad reachable via WebDriverAgent HTTP + MJPEG over TCP.
    IosWda,
}

impl RemoteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::IosWda => "ios_wda",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "android" | "adb" => Some(Self::Android),
            "ios" | "ios_wda" | "ios-wda" | "wda" | "iphone" | "ipad" => Some(Self::IosWda),
            _ => None,
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Android => DEFAULT_ADB_PORT,
            Self::IosWda => DEFAULT_WDA_PORT,
        }
    }
}

/// Which mesh/overlay carries a remote endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MeshNetwork {
    EraMesh,
    Tailscale,
    Direct,
}

impl MeshNetwork {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EraMesh => "eramesh",
            Self::Tailscale => "tailscale",
            Self::Direct => "direct",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "eramesh" | "mesh" => Some(Self::EraMesh),
            "tailscale" | "ts" => Some(Self::Tailscale),
            "direct" | "lan" | "tcp" => Some(Self::Direct),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::EraMesh => "EraMesh",
            Self::Tailscale => "Tailscale",
            Self::Direct => "Remote",
        }
    }
}

/// Infer which mesh network owns `host` from its IP range or DNS suffix.
pub fn classify_host_network(host: &str) -> MeshNetwork {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.ends_with(".mesh") {
        return MeshNetwork::EraMesh;
    }
    if h.ends_with(".ts.net") {
        return MeshNetwork::Tailscale;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                let [a, b, ..] = v4.octets();
                // EraMesh Mesh LAN default range: 10.223.0.0/16.
                if a == 10 && b == 223 {
                    return MeshNetwork::EraMesh;
                }
                // Tailscale CGNAT range: 100.64.0.0/10.
                if a == 100 && (64..=127).contains(&b) {
                    return MeshNetwork::Tailscale;
                }
            }
            IpAddr::V6(v6) => {
                let segs = v6.segments();
                // EraMesh Mesh LAN IPv6 prefix: fd65:7261:6d65::/48 ("erame").
                if segs[0] == 0xfd65 && segs[1] == 0x7261 && segs[2] == 0x6d65 {
                    return MeshNetwork::EraMesh;
                }
                // Tailscale ULA prefix: fd7a:115c:a1e0::/48.
                if segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0 {
                    return MeshNetwork::Tailscale;
                }
            }
        }
    }
    MeshNetwork::Direct
}

/// One configured remote phone endpoint (persisted in `crates/store`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEndpoint {
    pub kind: RemoteKind,
    pub host: String,
    pub port: u16,
    /// Optional MJPEG port for `RemoteKind::IosWda` (defaults to 9100).
    pub mjpeg_port: Option<u16>,
    /// Friendly label shown in Peek/Viewer (e.g. EraMesh/Tailscale peer name).
    pub name: Option<String>,
    pub network: MeshNetwork,
}

impl RemoteEndpoint {
    /// Formatted `host:port` (bracketed for bare IPv6 literals).
    pub fn addr_string(&self) -> String {
        format_host_port(&self.host, self.port)
    }

    /// Canonical `PhoneInfo.serial` used by the Android or iOS WDA backend.
    pub fn serial(&self) -> String {
        match self.kind {
            RemoteKind::Android => self.addr_string(),
            RemoteKind::IosWda => encode_remote_ios_serial(&self.host, self.port, self.mjpeg_port),
        }
    }

    /// Canonical `PhoneId` matching what discovery produces once connected.
    pub fn phone_id(&self) -> PhoneId {
        match self.kind {
            RemoteKind::Android => android_id(&self.serial()),
            RemoteKind::IosWda => ios_usb_id(&self.serial()),
        }
    }

    /// Human-readable display label combining custom name / host and mesh badge.
    pub fn display_name(&self) -> String {
        let base = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.host);
        format!("{base} ({})", self.network.label())
    }

    /// Effective MJPEG port for remote iOS WDA.
    pub fn effective_mjpeg_port(&self) -> u16 {
        self.mjpeg_port.unwrap_or(DEFAULT_MJPEG_PORT)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "host": self.host,
            "port": self.port,
            "mjpegPort": self.mjpeg_port,
            "name": self.name,
            "network": self.network.as_str(),
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let kind = v
            .get("kind")
            .and_then(Value::as_str)
            .and_then(RemoteKind::parse)?;
        let host = sanitize_host(v.get("host").and_then(Value::as_str)?)?;
        let port = v
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)?;
        let mjpeg_port = v
            .get("mjpegPort")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0);
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let network = v
            .get("network")
            .and_then(Value::as_str)
            .and_then(MeshNetwork::parse)
            .unwrap_or_else(|| classify_host_network(&host));
        Some(Self {
            kind,
            host,
            port,
            mjpeg_port,
            name,
            network,
        })
    }
}

/// Persisted list of user-configured remote phones (stored under `remote-phones`
/// in `crates/store`, ADR 0035).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemotePhones {
    pub endpoints: Vec<RemoteEndpoint>,
}

impl RemotePhones {
    pub fn upsert(&mut self, mut endpoint: RemoteEndpoint) -> bool {
        let Some(host) = sanitize_host(&endpoint.host) else {
            return false;
        };
        endpoint.host = host;
        let target_id = endpoint.phone_id();
        if let Some(existing) = self
            .endpoints
            .iter_mut()
            .find(|e| e.phone_id() == target_id)
        {
            if *existing == endpoint {
                return false;
            }
            *existing = endpoint;
            return true;
        }
        self.endpoints.push(endpoint);
        true
    }

    pub fn take_by_id(&mut self, phone_id: &str) -> Option<RemoteEndpoint> {
        let idx = self
            .endpoints
            .iter()
            .position(|e| e.phone_id() == phone_id)?;
        let taken = self.endpoints.remove(idx);
        self.endpoints.retain(|e| e.phone_id() != phone_id);
        Some(taken)
    }

    pub fn remove_by_id(&mut self, phone_id: &str) -> bool {
        self.take_by_id(phone_id).is_some()
    }

    pub fn find_by_serial(&self, serial: &str) -> Option<&RemoteEndpoint> {
        self.endpoints.iter().find(|e| e.serial() == serial)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "version": 1,
            "endpoints": self.endpoints.iter().map(RemoteEndpoint::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(arr) = v.get("endpoints").and_then(Value::as_array) {
            for item in arr {
                if let Some(ep) = RemoteEndpoint::from_json(item) {
                    out.upsert(ep);
                }
            }
        }
        out
    }
}

/// Decoded remote iOS WDA serial (`remote://<host>:<http_port>[?mjpeg=<port>]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteIosTarget {
    pub host: String,
    pub http_port: u16,
    pub mjpeg_port: u16,
}

const REMOTE_IOS_PREFIX: &str = "remote://";

pub fn encode_remote_ios_serial(host: &str, http_port: u16, mjpeg_port: Option<u16>) -> String {
    let canon = sanitize_host(host);
    let addr = format_host_port(canon.as_deref().unwrap_or(host), http_port);
    match mjpeg_port {
        Some(mp) if mp != DEFAULT_MJPEG_PORT => format!("{REMOTE_IOS_PREFIX}{addr}?mjpeg={mp}"),
        _ => format!("{REMOTE_IOS_PREFIX}{addr}"),
    }
}

pub fn is_remote_ios_serial(serial: &str) -> bool {
    serial.starts_with(REMOTE_IOS_PREFIX)
}

pub fn parse_remote_ios_serial(serial: &str) -> Option<RemoteIosTarget> {
    let rest = serial.strip_prefix(REMOTE_IOS_PREFIX)?;
    let (addr_part, query_part) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (host, http_port) = split_host_port(addr_part)?;
    let http_port = http_port.unwrap_or(DEFAULT_WDA_PORT);
    if http_port == 0 {
        return None;
    }
    let mjpeg_port = query_part
        .and_then(|q| {
            q.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                (k == "mjpeg")
                    .then(|| v.parse::<u16>().ok())
                    .flatten()
                    .filter(|&p| p != 0)
            })
        })
        .unwrap_or(DEFAULT_MJPEG_PORT);
    Some(RemoteIosTarget {
        host,
        http_port,
        mjpeg_port,
    })
}

/// Parse a user-entered remote phone address such as:
/// - `10.223.179.181:8100` (EraMesh iPhone WDA)
/// - `100.83.124.117:5555` (Tailscale Android ADB)
/// - `iphone.mesh` / `pixel.ts.net:5555`
/// - `wda://10.223.179.181:8100?mjpeg=9100`
/// - `adb://127.0.0.1:15555`
pub fn parse_remote_input(
    raw: &str,
    default_kind: Option<RemoteKind>,
) -> Result<RemoteEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "Enter a host or host:port (for example 100.x.y.z:5555 or 100.x.y.z:8100).".into(),
        );
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("Remote address cannot contain control characters.".into());
    }

    let (scheme_kind, without_scheme) = if let Some((scheme, rest)) = trimmed.split_once("://") {
        let kind = match scheme.to_ascii_lowercase().as_str() {
            "adb" | "android" => RemoteKind::Android,
            "wda" | "ios" | "http" | "remote" => RemoteKind::IosWda,
            _ => return Err(format!("Unsupported remote scheme: {scheme}://")),
        };
        (Some(kind), rest)
    } else {
        (None, trimmed)
    };

    // Strip URI `#fragment` when a scheme is present or inside a query string;
    // bare `host#frag` without a scheme stays intact so `sanitize_host` rejects it.
    let without_uri_frag = if scheme_kind.is_some() {
        without_scheme.split('#').next().unwrap_or("")
    } else {
        without_scheme
    };
    let (addr_and_path, query) = match without_uri_frag.split_once('?') {
        Some((a, q)) => (a, Some(q.split('#').next().unwrap_or(""))),
        None => (without_uri_frag, None),
    };
    let addr_part = addr_and_path.split('/').next().unwrap_or("").trim();
    let (host, parsed_port) =
        split_host_port(addr_part).ok_or_else(|| format!("Invalid remote address: {trimmed}"))?;
    if parsed_port == Some(0) {
        return Err("Port must be between 1 and 65535.".into());
    }

    let mjpeg_port = query.and_then(|q| {
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            k.eq_ignore_ascii_case("mjpeg")
                .then(|| v.parse::<u16>().ok())
                .flatten()
                .filter(|&p| p != 0)
        })
    });

    let kind = scheme_kind
        .or(default_kind)
        .unwrap_or_else(|| infer_kind(&host, parsed_port));
    let port = parsed_port.unwrap_or_else(|| kind.default_port());
    let network = classify_host_network(&host);

    Ok(RemoteEndpoint {
        kind,
        host,
        port,
        mjpeg_port: if kind == RemoteKind::IosWda {
            mjpeg_port
        } else {
            None
        },
        name: None,
        network,
    })
}

fn infer_kind(host: &str, port: Option<u16>) -> RemoteKind {
    if let Some(p) = port {
        if p == DEFAULT_WDA_PORT || (8100..=8199).contains(&p) {
            return RemoteKind::IosWda;
        }
        if p == DEFAULT_ADB_PORT || (5555..=5599).contains(&p) {
            return RemoteKind::Android;
        }
    }
    let lower = host.to_ascii_lowercase();
    if lower.contains("iphone") || lower.contains("ipad") || lower.contains("ios") {
        RemoteKind::IosWda
    } else {
        RemoteKind::Android
    }
}

/// One discovered peer from EraMesh or Tailscale.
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

/// An active EraMesh local forward pointing to a phone service (`adb*` / `wda*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshForward {
    pub listen: String,
    pub target: String,
    pub peer: String,
    pub endpoint: RemoteEndpoint,
}

/// Read-only mesh inventory from local EraMesh and Tailscale daemons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeshSnapshot {
    pub eramesh_running: bool,
    pub eramesh_self: Option<String>,
    pub eramesh_ip: Option<String>,
    /// Local EraMesh SOCKS5/HTTP proxy address (for example `127.0.0.1:1080`)
    /// when EraMesh Desktop runs in System Proxy mode without a TUN route.
    pub eramesh_proxy_addr: Option<String>,
    /// Whether EraMesh has an active kernel tunnel (`utun`) routing `10.223.0.0/16`.
    pub eramesh_tunnel_active: bool,
    pub tailscale_running: bool,
    pub tailscale_self: Option<String>,
    pub tailscale_ip: Option<String>,
    pub forwards: Vec<MeshForward>,
    pub peers: Vec<MeshPeer>,
}

/// Return the EraMesh SOCKS5 proxy address to dial `host` through when EraMesh
/// is running in System Proxy mode (no active kernel TUN route) and `host` is
/// an EraMesh Mesh LAN address (`10.223.x.y`, `fd65:7261:6d65::/64`, `*.mesh`).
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
        if bytes.len() > u8::MAX as usize {
            return Err(format!("SOCKS5 target host too long: {clean}"));
        }
        req.push(0x03);
        req.push(bytes.len() as u8);
        req.extend_from_slice(bytes);
    }
    req.extend_from_slice(&port.to_be_bytes());
    Ok(req)
}

/// Translate an RFC 1928 SOCKS5 reply code from EraMesh's proxy into an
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

/// Format `host` and `port` as `host:port`, bracketing bare IPv6 literals
/// as `[host]:port`.
pub fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn sanitize_host(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let v6 = inner.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(v6.to_string());
    }
    if trimmed.contains('[') || trimmed.contains(']') {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let host = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return None;
        }
    }
    Some(host.to_ascii_lowercase())
}

fn split_host_port(raw: &str) -> Option<(String, Option<u16>)> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host_raw, after) = rest.split_once(']')?;
        let v6 = host_raw.trim().parse::<std::net::Ipv6Addr>().ok()?;
        let host = v6.to_string();
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    // Bare IPv6 address without port.
    if trimmed.matches(':').count() >= 2
        && let Ok(IpAddr::V6(v6)) = trimmed.parse::<IpAddr>()
    {
        return Some((v6.to_string(), None));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let host = sanitize_host(host)?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    let host = sanitize_host(trimmed)?;
    Some((host, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_eramesh_tailscale_and_direct_hosts() {
        assert_eq!(
            classify_host_network("10.223.179.181"),
            MeshNetwork::EraMesh
        );
        assert_eq!(classify_host_network("iphone.mesh"), MeshNetwork::EraMesh);
        assert_eq!(
            classify_host_network("fd65:7261:6d65:0:a22c::1"),
            MeshNetwork::EraMesh
        );
        assert_eq!(
            classify_host_network("100.95.236.62"),
            MeshNetwork::Tailscale
        );
        assert_eq!(
            classify_host_network("pixel.taile2935c.ts.net."),
            MeshNetwork::Tailscale
        );
        assert_eq!(
            classify_host_network("fd7a:115c:a1e0::4633:ec3f"),
            MeshNetwork::Tailscale
        );
        assert_eq!(classify_host_network("192.168.1.50"), MeshNetwork::Direct);
        assert_eq!(classify_host_network("127.0.0.1"), MeshNetwork::Direct);
    }

    #[test]
    fn parses_friendly_remote_inputs() {
        let ios = parse_remote_input("10.223.179.181:8100", None).unwrap();
        assert_eq!(ios.kind, RemoteKind::IosWda);
        assert_eq!(ios.host, "10.223.179.181");
        assert_eq!(ios.port, 8100);
        assert_eq!(ios.network, MeshNetwork::EraMesh);
        assert_eq!(ios.serial(), "remote://10.223.179.181:8100");
        assert_eq!(ios.phone_id(), "ios-usb:remote://10.223.179.181:8100");

        let android = parse_remote_input("100.83.124.117:5555", None).unwrap();
        assert_eq!(android.kind, RemoteKind::Android);
        assert_eq!(android.network, MeshNetwork::Tailscale);
        assert_eq!(android.serial(), "100.83.124.117:5555");
        assert_eq!(android.phone_id(), "android:100.83.124.117:5555");

        let custom_mjpeg = parse_remote_input("wda://127.0.0.1:18100?mjpeg=19100", None).unwrap();
        assert_eq!(custom_mjpeg.kind, RemoteKind::IosWda);
        assert_eq!(custom_mjpeg.port, 18100);
        assert_eq!(custom_mjpeg.mjpeg_port, Some(19100));
        assert_eq!(
            parse_remote_ios_serial(&custom_mjpeg.serial()),
            Some(RemoteIosTarget {
                host: "127.0.0.1".into(),
                http_port: 18100,
                mjpeg_port: 19100,
            })
        );

        let mesh_name = parse_remote_input("iphone.mesh", None).unwrap();
        assert_eq!(mesh_name.kind, RemoteKind::IosWda);
        assert_eq!(mesh_name.port, 8100);
        assert_eq!(mesh_name.network, MeshNetwork::EraMesh);

        let ipv6 = parse_remote_input("[fd7a:115c:a1e0::1]:5555", None).unwrap();
        assert_eq!(ipv6.kind, RemoteKind::Android);
        assert_eq!(ipv6.network, MeshNetwork::Tailscale);
        assert_eq!(ipv6.addr_string(), "[fd7a:115c:a1e0::1]:5555");

        assert!(parse_remote_input("", None).is_err());
        assert!(parse_remote_input("10.223.1.1:0", None).is_err());
    }

    #[test]
    fn round_trips_remote_phones_store_json() {
        let mut list = RemotePhones::default();
        assert!(list.upsert(parse_remote_input("10.223.179.181:8100", None).unwrap()));
        assert!(!list.upsert(parse_remote_input("10.223.179.181:8100", None).unwrap()));
        assert!(list.upsert(parse_remote_input("100.83.124.117:5555", None).unwrap()));
        let decoded = RemotePhones::from_json(&list.to_json());
        assert_eq!(decoded, list);
        assert!(list.remove_by_id("android:100.83.124.117:5555"));
        assert_eq!(list.endpoints.len(), 1);
    }

    #[test]
    fn parses_eramesh_and_tailscale_status_json() {
        let eramesh = json!({
            "ok": true,
            "name": "mac",
            "forwards": [
                {"listen": "127.0.0.1:15555", "target": "adb", "exit": "pixel"},
                {"listen": "127.0.0.1:18100", "target": "wda", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:19100", "target": "mjpeg", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:2226", "target": "ssh", "exit": "lailaidemac"}
            ],
            "members": [
                {"name": "mac", "me": true, "mesh_ipv4": "10.223.29.139", "mesh_dns": "mac.mesh", "connected": false, "expired": false},
                {"name": "iphone", "me": false, "mesh_ipv4": "10.223.179.181", "mesh_dns": "iphone.mesh", "connected": true, "expired": false},
                {"name": "guest-phone", "me": false, "mesh_ipv4": "-", "mesh_dns": "-", "connected": false, "expired": false}
            ]
        });
        let tailscale = json!({
            "BackendState": "Running",
            "Self": {"HostName": "macbook", "TailscaleIPs": ["100.95.236.62", "fd7a:115c:a1e0::1"]},
            "Peer": {
                "k1": {"HostName": "pixel-8", "DNSName": "pixel-8.ts.net.", "OS": "android", "Online": true, "TailscaleIPs": ["100.88.1.2"]},
                "k2": {"HostName": "dev-linux", "DNSName": "dev-linux.ts.net.", "OS": "linux", "Online": true, "TailscaleIPs": ["100.88.1.3"]}
            }
        });
        let mut snap = MeshSnapshot::default();
        parse_eramesh_status(&eramesh, &mut snap);
        parse_tailscale_status(&tailscale, &mut snap);

        assert!(snap.eramesh_running);
        assert_eq!(snap.eramesh_ip.as_deref(), Some("10.223.29.139"));
        assert!(snap.tailscale_running);
        assert_eq!(snap.tailscale_ip.as_deref(), Some("100.95.236.62"));
        assert_eq!(snap.forwards.len(), 2);
        assert_eq!(snap.forwards[0].endpoint.kind, RemoteKind::Android);
        assert_eq!(snap.forwards[0].endpoint.port, 15555);
        assert_eq!(snap.forwards[1].endpoint.kind, RemoteKind::IosWda);
        assert_eq!(snap.forwards[1].endpoint.port, 18100);
        assert_eq!(snap.forwards[1].endpoint.mjpeg_port, Some(19100));
        // Phone-like peers sorted first (iphone on EraMesh + pixel-8 on Tailscale).
        assert_eq!(snap.peers.len(), 3);
        assert_eq!(snap.peers[0].name, "iphone");
        assert_eq!(snap.peers[0].suggested_kind, Some(RemoteKind::IosWda));
        assert_eq!(snap.peers[1].name, "pixel-8");
        assert_eq!(snap.peers[1].suggested_kind, Some(RemoteKind::Android));
    }

    #[test]
    fn rejects_malicious_and_malformed_hosts_and_accepts_canonical_schemes() {
        let long_label = format!("{}.mesh", "a".repeat(64));
        for bad in [
            "-a:5555",
            "--help",
            "-leading.mesh:5555",
            "trailing-.mesh:5555",
            "host\0x:5555",
            "host\r\nX-Inject: 1",
            "a:b:5555",
            "a.mesh#frag",
            "fe80::1%en0",
            "[fe80::1%en0]:8100",
            "[not-ipv6]:8100",
            "a..b.mesh",
            "ftp://10.223.1.1:8100",
            long_label.as_str(),
        ] {
            assert!(
                parse_remote_input(bad, None).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        // JSON store loader must also reject unsafe host strings.
        for bad_host in [
            "-a",
            "--help",
            "host\0x",
            "a.mesh#frag",
            "a:b",
            "fe80::1%en0",
        ] {
            let v = json!({"kind": "android", "host": bad_host, "port": 5555});
            assert!(
                RemoteEndpoint::from_json(&v).is_none(),
                "from_json should reject {bad_host:?}"
            );
        }

        // Case-insensitive schemes, canonical IPv6 compression, `remote://`, and URI `#fragment`.
        let wda_v6 = parse_remote_input("WDA://[fd7a:0::1]:8100", None).unwrap();
        assert_eq!(wda_v6.kind, RemoteKind::IosWda);
        assert_eq!(wda_v6.host, "fd7a::1");
        assert_eq!(wda_v6.port, 8100);
        assert_eq!(wda_v6.addr_string(), "[fd7a::1]:8100");
        assert_eq!(wda_v6.serial(), "remote://[fd7a::1]:8100");

        let adb_upper = parse_remote_input("ADB://Pixel.Mesh.:5555", None).unwrap();
        assert_eq!(adb_upper.kind, RemoteKind::Android);
        assert_eq!(adb_upper.host, "pixel.mesh");
        assert_eq!(adb_upper.network, MeshNetwork::EraMesh);

        let canonical_remote = parse_remote_input("remote://10.223.1.1:8100", None).unwrap();
        assert_eq!(canonical_remote.kind, RemoteKind::IosWda);
        assert_eq!(canonical_remote.host, "10.223.1.1");
        assert_eq!(canonical_remote.port, 8100);
        assert_eq!(canonical_remote.network, MeshNetwork::EraMesh);

        let with_frag =
            parse_remote_input("REMOTE://[FD65:7261:6D65::1]:18100?mjpeg=19100#top", None).unwrap();
        assert_eq!(with_frag.kind, RemoteKind::IosWda);
        assert_eq!(with_frag.host, "fd65:7261:6d65::1");
        assert_eq!(with_frag.port, 18100);
        assert_eq!(with_frag.mjpeg_port, Some(19100));
        assert_eq!(with_frag.network, MeshNetwork::EraMesh);

        assert_eq!(format_host_port("fd7a::1", 9100), "[fd7a::1]:9100");
        assert_eq!(format_host_port("10.223.1.1", 8100), "10.223.1.1:8100");
    }

    #[test]
    fn upsert_deduplicates_canonical_ipv6_and_hostname_case() {
        let mut list = RemotePhones::default();
        let ep1 = RemoteEndpoint {
            kind: RemoteKind::Android,
            host: "FD7A:0000::1".into(),
            port: 5555,
            mjpeg_port: None,
            name: None,
            network: MeshNetwork::Tailscale,
        };
        let ep2 = RemoteEndpoint {
            kind: RemoteKind::Android,
            host: "fd7a::1".into(),
            port: 5555,
            mjpeg_port: None,
            name: None,
            network: MeshNetwork::Tailscale,
        };
        assert!(list.upsert(ep1));
        assert!(!list.upsert(ep2));
        assert_eq!(list.endpoints.len(), 1);
        assert_eq!(list.endpoints[0].host, "fd7a::1");
        assert_eq!(list.endpoints[0].phone_id(), "android:[fd7a::1]:5555");

        let host_upper = RemoteEndpoint {
            kind: RemoteKind::Android,
            host: "Pixel.Mesh.".into(),
            port: 5555,
            mjpeg_port: None,
            name: None,
            network: MeshNetwork::EraMesh,
        };
        let host_lower = RemoteEndpoint {
            kind: RemoteKind::Android,
            host: "pixel.mesh".into(),
            port: 5555,
            mjpeg_port: None,
            name: None,
            network: MeshNetwork::EraMesh,
        };
        assert!(list.upsert(host_upper));
        assert!(!list.upsert(host_lower));
        assert_eq!(list.endpoints.len(), 2);

        let taken = list.take_by_id("android:pixel.mesh:5555").unwrap();
        assert_eq!(taken.host, "pixel.mesh");
        assert_eq!(list.endpoints.len(), 1);
    }

    #[test]
    fn eramesh_parser_handles_unpinned_forwards_underscores_pairing_ipv6_running_false_and_sorting()
    {
        // Held-tunnel stopped response must NOT mark EraMesh running.
        let mut stopped = MeshSnapshot::default();
        parse_eramesh_status(
            &json!({"running": false, "error": "daemon stopped", "tunnel_held": true}),
            &mut stopped,
        );
        assert!(!stopped.eramesh_running);
        assert!(stopped.peers.is_empty());

        let eramesh = json!({
            "ok": true,
            "name": "mac",
            "forwards": [
                {"listen": "127.0.0.1:15555", "target": "10.223.1.5:5555", "exit": null},
                {"listen": "127.0.0.1:15556", "target": "adb_1", "exit": "pixel-host"},
                {"listen": "127.0.0.1:15557", "target": "adblock", "exit": "pixel-host"},
                {"listen": "127.0.0.1:18101", "target": "wda_1", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:19101", "target": "mjpeg_1", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:18102", "target": "wda_2", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:19102", "target": "mjpeg_2", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:18103", "target": "wda_3", "exit": "klaus-mac"},
                {"listen": "127.0.0.1:18104", "target": "10.223.1.6:8100", "exit": null},
                {"listen": "127.0.0.1:19104", "target": "10.223.1.6:9100", "exit": null}
            ],
            "members": [
                {"name": "mac", "me": true, "mesh_ipv4": "-", "mesh_ipv6": "FD65:7261:6D65::1", "connected": true, "expired": false},
                {"name": "z-server", "me": false, "mesh_ipv4": "10.223.0.10", "connected": true, "expired": false},
                {"name": "a-server", "me": false, "mesh_ipv4": "10.223.0.11", "connected": false, "expired": false},
                {"name": "pixel-v6", "me": false, "mesh_ipv4": "-", "mesh_ipv6": "FD65:7261:6D65::42", "connected": true, "expired": false}
            ]
        });

        let mut snap = MeshSnapshot::default();
        parse_eramesh_status(&eramesh, &mut snap);
        assert!(snap.eramesh_running);
        assert_eq!(snap.eramesh_ip.as_deref(), Some("fd65:7261:6d65::1"));

        // 6 phone forwards: unpinned adb, adb_1, wda_1, wda_2, wda_3, unpinned wda (`adblock` skipped).
        assert_eq!(snap.forwards.len(), 6);
        assert_eq!(snap.forwards[0].peer, "10.223.1.5");
        assert_eq!(snap.forwards[0].endpoint.kind, RemoteKind::Android);
        assert_eq!(snap.forwards[1].target, "adb_1");
        assert_eq!(snap.forwards[1].endpoint.kind, RemoteKind::Android);
        assert_eq!(snap.forwards[2].target, "wda_1");
        assert_eq!(snap.forwards[2].endpoint.mjpeg_port, Some(19101));
        assert_eq!(snap.forwards[3].target, "wda_2");
        assert_eq!(snap.forwards[3].endpoint.mjpeg_port, Some(19102));
        assert_eq!(snap.forwards[4].target, "wda_3");
        assert_eq!(snap.forwards[4].endpoint.mjpeg_port, None);
        assert_eq!(snap.forwards[5].peer, "10.223.1.6");
        assert_eq!(snap.forwards[5].endpoint.mjpeg_port, Some(19104));

        // EraMesh-only snapshot must already be sorted: phone-like online first, then online, then offline.
        assert_eq!(snap.peers.len(), 3);
        assert_eq!(snap.peers[0].name, "pixel-v6");
        assert_eq!(snap.peers[0].host, "fd65:7261:6d65::42");
        assert_eq!(snap.peers[1].name, "z-server");
        assert_eq!(snap.peers[2].name, "a-server");
    }

    #[test]
    fn tailscale_parser_filters_sharee_expired_mullvad_and_prefers_dns_label() {
        let ts = json!({
            "BackendState": "Running",
            "Self": {
                "HostName": "MacBook-Pro",
                "DNSName": "klaus-mac.tail123.ts.net.",
                "TailscaleIPs": ["100.95.236.62"]
            },
            "Peer": {
                "k_iphone": {
                    "HostName": "iPhone",
                    "DNSName": "klaus-iphone.tail123.ts.net.",
                    "OS": "iOS",
                    "Online": true,
                    "TailscaleIPs": ["100.88.1.10"]
                },
                "k_sharee": {
                    "HostName": "shared-pixel",
                    "DNSName": "shared-pixel.tail999.ts.net.",
                    "OS": "android",
                    "Online": true,
                    "ShareeNode": true,
                    "TailscaleIPs": ["100.88.1.11"]
                },
                "k_expired": {
                    "HostName": "old-pixel",
                    "DNSName": "old-pixel.tail123.ts.net.",
                    "OS": "android",
                    "Online": false,
                    "Expired": true,
                    "TailscaleIPs": ["100.88.1.12"]
                },
                "k_mullvad": {
                    "HostName": "se-got-wg-001",
                    "DNSName": "se-got-wg-001.mullvad.ts.net.",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.88.1.13"]
                }
            }
        });
        let mut snap = MeshSnapshot::default();
        parse_tailscale_status(&ts, &mut snap);
        assert!(snap.tailscale_running);
        assert_eq!(snap.tailscale_self.as_deref(), Some("klaus-mac"));
        assert_eq!(snap.peers.len(), 1);
        assert_eq!(snap.peers[0].name, "klaus-iphone");
        assert_eq!(snap.peers[0].suggested_kind, Some(RemoteKind::IosWda));
    }

    #[test]
    fn eramesh_parser_extracts_proxy_mode_and_socks5_routing_decision() {
        let proxy_only = json!({
            "ok": true,
            "name": "mac",
            "proxy_addr": "127.0.0.1:1080",
            "tunnel": null,
            "tunnel_addresses": [],
            "members": [
                {"name": "mac", "me": true, "mesh_ipv4": "10.223.29.139"},
                {"name": "iphone", "me": false, "connected": true, "mesh_ipv4": "10.223.179.181", "mesh_dns": "iphone.mesh"}
            ]
        });
        let mut snap = MeshSnapshot::default();
        parse_eramesh_status(&proxy_only, &mut snap);
        assert!(snap.eramesh_running);
        assert!(!snap.eramesh_tunnel_active);
        assert_eq!(snap.eramesh_proxy_addr.as_deref(), Some("127.0.0.1:1080"));
        assert_eq!(
            eramesh_socks5_proxy_for("10.223.179.181", &snap),
            Some("127.0.0.1:1080")
        );
        assert_eq!(
            eramesh_socks5_proxy_for("iphone.mesh", &snap),
            Some("127.0.0.1:1080")
        );
        assert_eq!(eramesh_socks5_proxy_for("100.88.1.10", &snap), None);
        assert_eq!(eramesh_socks5_proxy_for("127.0.0.1", &snap), None);

        // When kernel tunnel is active, direct TCP works without SOCKS5.
        let with_tun = json!({
            "ok": true,
            "name": "mac",
            "proxy_addr": "127.0.0.1:1080",
            "tunnel": {"name": "utun7"},
            "tunnel_addresses": ["10.223.29.139/16"]
        });
        let mut tun_snap = MeshSnapshot::default();
        parse_eramesh_status(&with_tun, &mut tun_snap);
        assert!(tun_snap.eramesh_tunnel_active);
        assert_eq!(eramesh_socks5_proxy_for("10.223.179.181", &tun_snap), None);
    }

    #[test]
    fn socks5_connect_request_encodes_ipv4_ipv6_and_mesh_domain() {
        let v4 = encode_socks5_connect_request("10.223.179.181", 8100).unwrap();
        assert_eq!(v4, vec![5, 1, 0, 1, 10, 223, 179, 181, 0x1f, 0xa4]);

        let dom = encode_socks5_connect_request("iphone.mesh", 8100).unwrap();
        assert_eq!(&dom[..5], &[5, 1, 0, 3, 11]);
        assert_eq!(&dom[5..16], b"iphone.mesh");
        assert_eq!(&dom[16..], &[0x1f, 0xa4]);

        let v6 = encode_socks5_connect_request("[fd65:7261:6d65::42]", 5555).unwrap();
        assert_eq!(&v6[..4], &[5, 1, 0, 4]);
        assert_eq!(v6.len(), 4 + 16 + 2);
        assert_eq!(&v6[20..], &5555u16.to_be_bytes());

        assert!(classify_socks5_reply(0x04, "10.223.179.181", 8100).contains("Mesh LAN"));
        assert!(classify_socks5_reply(0x05, "10.223.136.171", 8100).contains("port 8100 refused"));
    }

    #[test]
    fn mesh_daemon_stopped_classifier_separates_stopped_from_real_errors() {
        for stopped in [
            "Tailscale is stopped.",
            "Logged out.",
            "failed to connect to local tailscaled; it doesn't appear to be running",
            "error: daemon is not running",
            "connect: connection refused",
        ] {
            assert!(
                is_mesh_daemon_stopped_stderr(stopped),
                "expected stopped classification: {stopped}"
            );
        }
        for real_err in [
            "permission denied reading state",
            "unexpected flag --json",
            "panic: runtime error",
            "invalid json output",
        ] {
            assert!(
                !is_mesh_daemon_stopped_stderr(real_err),
                "unexpected stopped classification: {real_err}"
            );
        }
    }
}
