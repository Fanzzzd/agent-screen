//! Parsing the address a user types to add a remote phone.

#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_phone::DEFAULT_ADB_PORT;
use crate::remote_phone::DEFAULT_WDA_PORT;
use crate::remote_phone::RemoteEndpoint;
use crate::remote_phone::RemoteKind;
use crate::remote_phone::classify_host_network;
use crate::remote_phone::host::split_host_port;

/// Parse a user-entered remote phone address such as:
/// - `10.223.179.181:8100` (`EraMesh` iPhone WDA)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_phone::MeshNetwork;
    use crate::remote_phone::RemoteIosTarget;
    use crate::remote_phone::format_host_port;
    use crate::remote_phone::parse_remote_ios_serial;
    use serde_json::json;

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
}
