use super::*;
use serde_json::json;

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
fn eramesh_parser_handles_unpinned_forwards_underscores_pairing_ipv6_running_false_and_sorting() {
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
