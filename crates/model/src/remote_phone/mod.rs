//! Pure domain rules for controlling remote Android devices over
//! `EraMesh` (Mesh LAN / member service forwards) and Tailscale.
//! Nothing here touches the OS or network.

mod endpoint;
mod host;
mod input;
mod mesh;

pub use self::endpoint::{MeshNetwork, RemoteEndpoint, RemotePhones, classify_host_network};
pub use self::host::format_host_port;
pub use self::input::parse_remote_input;
pub use self::mesh::{
    MeshForward, MeshPeer, MeshSnapshot, classify_socks5_reply, encode_socks5_connect_request,
    eramesh_socks5_proxy_for, is_mesh_daemon_stopped_stderr, parse_eramesh_status,
    parse_tailscale_status,
};

pub const DEFAULT_ADB_PORT: u16 = 5555;
