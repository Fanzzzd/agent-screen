//! Parsing the address a user types to add a remote phone.

#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_phone::DEFAULT_ADB_PORT;
use crate::remote_phone::RemoteEndpoint;
use crate::remote_phone::classify_host_network;
use crate::remote_phone::host::split_host_port;

/// Parse a user-entered remote phone address such as:
/// - `100.83.124.117:5555` (Tailscale Android ADB)
/// - `pixel.mesh` / `pixel.ts.net:5555`
/// - `adb://127.0.0.1:15555`
pub fn parse_remote_input(raw: &str) -> Result<RemoteEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a host or host:port (for example 100.x.y.z:5555).".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("Remote address cannot contain control characters.".into());
    }

    let without_uri_frag = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("adb") && !scheme.eq_ignore_ascii_case("android") {
            return Err(format!("Unsupported remote scheme: {scheme}://"));
        }
        rest.split('#').next().unwrap_or("")
    } else {
        trimmed
    };
    let addr_part = without_uri_frag
        .split(['?', '/'])
        .next()
        .unwrap_or("")
        .trim();
    let (host, parsed_port) =
        split_host_port(addr_part).ok_or_else(|| format!("Invalid remote address: {trimmed}"))?;
    if parsed_port == Some(0) {
        return Err("Port must be between 1 and 65535.".into());
    }

    let port = parsed_port.unwrap_or(DEFAULT_ADB_PORT);
    let network = classify_host_network(&host);

    Ok(RemoteEndpoint {
        host,
        port,
        name: None,
        network,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_phone::MeshNetwork;
    use crate::remote_phone::format_host_port;
    use serde_json::json;

    #[test]
    fn parses_friendly_remote_inputs() {
        let android = parse_remote_input("100.83.124.117:5555").unwrap();
        assert_eq!(android.network, MeshNetwork::Tailscale);
        assert_eq!(android.serial(), "100.83.124.117:5555");
        assert_eq!(android.phone_id(), "android:100.83.124.117:5555");

        let mesh_name = parse_remote_input("pixel.mesh").unwrap();
        assert_eq!(mesh_name.port, DEFAULT_ADB_PORT);
        assert_eq!(mesh_name.network, MeshNetwork::EraMesh);

        let ipv6 = parse_remote_input("[fd7a:115c:a1e0::1]:5555").unwrap();
        assert_eq!(ipv6.network, MeshNetwork::Tailscale);
        assert_eq!(ipv6.addr_string(), "[fd7a:115c:a1e0::1]:5555");

        assert!(parse_remote_input("").is_err());
        assert!(parse_remote_input("10.223.1.1:0").is_err());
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
            "[fe80::1%en0]:5555",
            "[not-ipv6]:5555",
            "a..b.mesh",
            "ftp://10.223.1.1:5555",
            long_label.as_str(),
        ] {
            assert!(
                parse_remote_input(bad).is_err(),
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

        let adb_upper = parse_remote_input("ADB://Pixel.Mesh.:5555").unwrap();
        assert_eq!(adb_upper.host, "pixel.mesh");
        assert_eq!(adb_upper.network, MeshNetwork::EraMesh);

        assert!(parse_remote_input("ios://phone.mesh").is_err());
        let with_frag = parse_remote_input("ADB://[FD65:7261:6D65::1]:5555#top").unwrap();
        assert_eq!(with_frag.host, "fd65:7261:6d65::1");

        assert_eq!(format_host_port("fd7a::1", 5555), "[fd7a::1]:5555");
        assert_eq!(format_host_port("10.223.1.1", 5555), "10.223.1.1:5555");
    }
}
