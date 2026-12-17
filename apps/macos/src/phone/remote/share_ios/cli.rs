//! The `share-ios` arguments and the hint for a bind address EraMesh cannot serve.

use agent_screen_model::remote_phone::{
    DEFAULT_MJPEG_PORT, DEFAULT_WDA_PORT, MeshNetwork, classify_host_network,
};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ShareBindTarget {
    EraMesh,
    Tailscale,
    Ip(IpAddr),
}

#[derive(Clone, Debug, PartialEq, Eq, clap::Args)]
pub(crate) struct ShareIosConfig {
    /// Select one connected USB iPhone
    #[arg(long, value_parser = parse_udid)]
    pub(super) udid: Option<String>,
    /// Listen on a local IP address, eramesh or tailscale
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_bind)]
    pub(super) bind: ShareBindTarget,
    /// Local HTTP port
    #[arg(long = "port", default_value_t = DEFAULT_WDA_PORT, value_parser = clap::value_parser!(u16).range(1..))]
    pub(super) http_port: u16,
    /// Local MJPEG port
    #[arg(long, default_value_t = DEFAULT_MJPEG_PORT, value_parser = clap::value_parser!(u16).range(1..))]
    pub(super) mjpeg_port: u16,
    /// Start the installed WebDriverAgent runner
    #[arg(long)]
    pub(super) start_wda: bool,
}

fn parse_udid(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Err("missing value for --udid".into());
    }
    Ok(raw.to_owned())
}

fn parse_bind(raw: &str) -> Result<ShareBindTarget, String> {
    let value = raw.trim();
    match value.to_ascii_lowercase().as_str() {
        "eramesh" | "mesh" => Ok(ShareBindTarget::EraMesh),
        "tailscale" | "ts" => Ok(ShareBindTarget::Tailscale),
        _ => value
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(value)
            .parse()
            .map(ShareBindTarget::Ip)
            .map_err(|_| format!("invalid --bind IP '{raw}'")),
    }
}

pub(super) fn format_bind_error(
    addr: SocketAddr,
    err: &std::io::Error,
    bind: &ShareBindTarget,
) -> String {
    let mut msg = format!("failed to bind {addr}: {err}");
    if err.kind() == std::io::ErrorKind::AddrNotAvailable
        && (*bind == ShareBindTarget::EraMesh
            || classify_host_network(&addr.ip().to_string()) == MeshNetwork::EraMesh)
    {
        msg.push_str(
            "\nhint: EraMesh in proxy mode has no local 10.223.x.y TUN interface. \
             Start EraMesh with `--tun` (Mesh LAN accept mode), or keep `--bind 127.0.0.1` \
             and run `eramesh export set wda=127.0.0.1:8100 mjpeg=127.0.0.1:9100`.",
        );
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_mesh_names_and_ipv6_addresses() {
        for (raw, expected) in [
            ("fd7a::1", ShareBindTarget::Ip("fd7a::1".parse().unwrap())),
            ("[::1]", ShareBindTarget::Ip("::1".parse().unwrap())),
            ("eramesh", ShareBindTarget::EraMesh),
            ("ts", ShareBindTarget::Tailscale),
        ] {
            assert_eq!(parse_bind(raw).unwrap(), expected);
        }
        assert!(parse_bind("invalid").is_err());
    }

    #[test]
    fn proxy_mode_explains_how_to_export() {
        let bind_err = format_bind_error(
            "10.223.1.5:8100".parse().unwrap(),
            &std::io::Error::from(std::io::ErrorKind::AddrNotAvailable),
            &ShareBindTarget::EraMesh,
        );
        assert!(bind_err.contains("--tun"));
        assert!(bind_err.contains("eramesh export set"));
    }
}
