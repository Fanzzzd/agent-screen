//! Pure domain rules for controlling remote Android and iOS devices over
//! `EraMesh` (Mesh LAN / member service forwards) and Tailscale.
//! Nothing here touches the OS or network.

mod endpoint;
mod host;
mod input;
mod mesh;

pub use self::endpoint::{
    MeshNetwork, RemoteEndpoint, RemoteIosTarget, RemotePhones, classify_host_network,
    encode_remote_ios_serial, is_remote_ios_serial, parse_remote_ios_serial,
};
pub use self::host::format_host_port;
pub use self::input::parse_remote_input;
pub use self::mesh::{
    MeshForward, MeshPeer, MeshSnapshot, classify_socks5_reply, encode_socks5_connect_request,
    eramesh_socks5_proxy_for, is_mesh_daemon_stopped_stderr, parse_eramesh_status,
    parse_tailscale_status,
};

pub const DEFAULT_ADB_PORT: u16 = 5555;
pub const DEFAULT_WDA_PORT: u16 = 8100;
pub const DEFAULT_MJPEG_PORT: u16 = 9100;

/// Protocol used to drive a remote phone endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RemoteKind {
    /// Android device reachable via `adb connect <host>:<port>` + `scrcpy`.
    Android,
    /// iPhone/iPad reachable via `WebDriverAgent` HTTP + MJPEG over TCP.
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
