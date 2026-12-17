//! Remote phone endpoints: which network carries a host, the saved endpoint
//! list, and the `remote://` serial that names a remote iPhone.

use crate::phone::PhoneId;
use crate::phone::android_id;
use crate::phone::ios_usb_id;
#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_phone::DEFAULT_MJPEG_PORT;
use crate::remote_phone::DEFAULT_WDA_PORT;
use crate::remote_phone::RemoteKind;
use crate::remote_phone::format_host_port;
use crate::remote_phone::host::sanitize_host;
use crate::remote_phone::host::split_host_port;
use core::net::IpAddr;
use serde_json::Value;
use serde_json::json;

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
    #[expect(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "`h` is a lowercased host name, not a file path"
    )]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_phone::parse_remote_input;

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
}
