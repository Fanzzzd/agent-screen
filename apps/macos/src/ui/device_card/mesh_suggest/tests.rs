use super::*;
#[test]
fn collect_mesh_suggestions_retains_more_than_three_peers_and_skips_saved() {
    use agent_screen_model::remote_phone::{MeshForward, MeshNetwork, MeshPeer};

    let fwd_ep = RemoteEndpoint {
        host: "127.0.0.1".into(),
        port: 15555,
        name: Some("Pixel Lab".into()),
        network: MeshNetwork::EraMesh,
    };
    let saved_ep = RemoteEndpoint {
        host: "10.223.1.2".into(),
        port: 5555,
        name: Some("pixel-2".into()),
        network: MeshNetwork::EraMesh,
    };
    let mesh = MeshSnapshot {
        eramesh_running: true,
        forwards: vec![MeshForward {
            listen: "127.0.0.1:15555".into(),
            target: "adb".into(),
            peer: "Pixel Lab".into(),
            endpoint: fwd_ep,
        }],
        peers: (1..=5)
            .map(|i| MeshPeer {
                network: MeshNetwork::EraMesh,
                name: format!("pixel-{i}"),
                host: format!("10.223.1.{i}"),
                dns_name: None,
                os: Some("android".into()),
                online: true,
                suggests_adb: true,
            })
            .collect(),
        ..MeshSnapshot::default()
    };

    let suggestions = collect_mesh_suggestions(&mesh, &[saved_ep]);
    // 1 forward + 4 unsaved peers = 5 suggestions (no 3-peer truncation).
    assert_eq!(suggestions.len(), 5);
    assert_eq!(suggestions[0].title, "Pixel Lab");
    assert!(suggestions.iter().all(|s| s.title != "pixel-2"));
    assert!(suggestions.iter().any(|s| s.title == "pixel-5"));
}

#[test]
fn collect_mesh_suggestions_prioritizes_online_and_tailscale_ahead_of_eramesh() {
    use agent_screen_model::remote_phone::{MeshNetwork, MeshPeer};

    let mesh = MeshSnapshot {
        eramesh_running: true,
        tailscale_running: true,
        peers: vec![
            MeshPeer {
                network: MeshNetwork::EraMesh,
                name: "eramesh-online".into(),
                host: "10.223.1.10".into(),
                dns_name: None,
                os: Some("android".into()),
                online: true,
                suggests_adb: true,
            },
            MeshPeer {
                network: MeshNetwork::Tailscale,
                name: "ts-offline".into(),
                host: "100.64.0.20".into(),
                dns_name: None,
                os: Some("android".into()),
                online: false,
                suggests_adb: true,
            },
            MeshPeer {
                network: MeshNetwork::EraMesh,
                name: "eramesh-offline".into(),
                host: "10.223.1.11".into(),
                dns_name: None,
                os: Some("android".into()),
                online: false,
                suggests_adb: true,
            },
            MeshPeer {
                network: MeshNetwork::Tailscale,
                name: "ts-online".into(),
                host: "100.64.0.10".into(),
                dns_name: None,
                os: Some("android".into()),
                online: true,
                suggests_adb: true,
            },
        ],
        ..MeshSnapshot::default()
    };

    let suggestions = collect_mesh_suggestions(&mesh, &[]);
    let titles: Vec<&str> = suggestions.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "ts-online",
            "eramesh-online",
            "ts-offline",
            "eramesh-offline"
        ]
    );
}
