//! Quick-connect rows from the local `EraMesh` / Tailscale mesh.

use crate::i18n::t;
use crate::phone::endpoints;
use agent_screen_model::phone::PhoneId;
use agent_screen_model::remote_phone::{MeshNetwork, MeshSnapshot, RemoteEndpoint, RemoteKind};

/// Quick-connect remote suggestion surfaced from local `EraMesh` / Tailscale.
#[derive(Clone, Debug)]
pub(super) struct MeshSuggestion {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) badge: &'static str,
    pub(super) online: bool,
    pub(super) endpoint: RemoteEndpoint,
}

pub(super) fn collect_mesh_suggestions(
    mesh: &MeshSnapshot,
    saved: &[RemoteEndpoint],
) -> Vec<MeshSuggestion> {
    let mut seen: std::collections::HashSet<PhoneId> =
        saved.iter().map(RemoteEndpoint::phone_id).collect();
    let mut out = Vec::new();
    for fwd in &mesh.forwards {
        if !seen.insert(fwd.endpoint.phone_id()) {
            continue;
        }
        let tag = kind_tag(fwd.endpoint.kind);
        out.push(MeshSuggestion {
            id: format!("mesh-fwd-{}", fwd.endpoint.phone_id()),
            title: fwd.peer.clone(),
            detail: format!("{} · {}", fwd.listen, tag),
            badge: "EraMesh",
            online: true,
            endpoint: fwd.endpoint.clone(),
        });
    }
    let mut peer_suggestions = Vec::new();
    for peer in &mesh.peers {
        let Some(kind) = peer.suggested_kind else {
            continue;
        };
        let ep = peer.to_endpoint(kind);
        if !seen.insert(ep.phone_id()) {
            continue;
        }
        let tag = kind_tag(kind);
        peer_suggestions.push((
            peer.network,
            MeshSuggestion {
                id: format!("mesh-peer-{}", ep.phone_id()),
                title: peer.name.clone(),
                detail: format!("{} · {}", ep.host, tag),
                badge: peer.network.label(),
                online: peer.online,
                endpoint: ep,
            },
        ));
    }
    // Keep online peers ahead of offline peers, and prioritize Tailscale ahead
    // of EraMesh within equal online status.
    peer_suggestions.sort_by_key(|(net, item)| {
        let offline_rank = u8::from(!item.online);
        let net_rank = match net {
            MeshNetwork::Tailscale => 0u8,
            MeshNetwork::EraMesh => 1u8,
            MeshNetwork::Direct => 2u8,
        };
        (offline_rank, net_rank)
    });
    out.extend(peer_suggestions.into_iter().map(|(_, item)| item));
    out
}

fn kind_tag(kind: RemoteKind) -> &'static str {
    match kind {
        RemoteKind::Android => "ADB",
        RemoteKind::IosWda => "iOS",
    }
}

/// The remote section's header, naming the mesh networks running here.
pub(super) fn mesh_header(mesh: &MeshSnapshot) -> &'static str {
    let eramesh_proxy =
        mesh.eramesh_running && !mesh.eramesh_tunnel_active && mesh.eramesh_proxy_addr.is_some();
    match (mesh.eramesh_running, mesh.tailscale_running, eramesh_proxy) {
        (true, true, true) => t(
            "Remote (Tailscale · EraMesh Proxy)",
            "远程设备（Tailscale · EraMesh 代理）",
        ),
        (true, true, false) => t(
            "Remote (Tailscale · EraMesh)",
            "远程设备（Tailscale · EraMesh）",
        ),
        (false, true, _) => t("Remote (Tailscale)", "远程设备（Tailscale）"),
        (true, false, true) => t("Remote (EraMesh Proxy)", "远程设备（EraMesh 代理）"),
        (true, false, false) => t("Remote (EraMesh)", "远程设备（EraMesh）"),
        (false, false, _) => t(
            "Remote (Tailscale / EraMesh)",
            "远程设备（Tailscale / EraMesh）",
        ),
    }
}

/// Number of quick-connect EraMesh/Tailscale rows currently shown in the card.
pub(crate) fn mesh_suggestion_count() -> usize {
    let mesh = endpoints::cached_mesh();
    let saved = endpoints::endpoints();
    collect_mesh_suggestions(&mesh, &saved).len()
}

#[cfg(test)]
mod tests;
