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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShareIosConfig {
    pub(super) udid: Option<String>,
    pub(super) bind: ShareBindTarget,
    pub(super) http_port: u16,
    pub(super) mjpeg_port: u16,
    pub(super) start_wda: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ShareIosArgOutcome {
    Help,
    Run(ShareIosConfig),
}

pub(super) fn parse_share_ios_args(args: &[String]) -> Result<ShareIosArgOutcome, String> {
    let mut udid: Option<String> = None;
    let mut bind = ShareBindTarget::Ip(IpAddr::from([127, 0, 0, 1]));
    let mut http_port: u16 = DEFAULT_WDA_PORT;
    let mut mjpeg_port: u16 = DEFAULT_MJPEG_PORT;
    let mut start_wda = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(ShareIosArgOutcome::Help),
            "--udid" => {
                let Some(val) = args.get(i + 1).filter(|s| !s.trim().is_empty()) else {
                    return Err("missing value for --udid".into());
                };
                udid = Some(val.clone());
                i += 2;
            }
            "--bind" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --bind".into());
                };
                bind = match val.to_ascii_lowercase().as_str() {
                    "eramesh" | "mesh" => ShareBindTarget::EraMesh,
                    "tailscale" | "ts" => ShareBindTarget::Tailscale,
                    _ => {
                        let stripped = val
                            .trim()
                            .strip_prefix('[')
                            .and_then(|s| s.strip_suffix(']'))
                            .unwrap_or(val.trim());
                        let ip = stripped
                            .parse::<IpAddr>()
                            .map_err(|_| format!("invalid --bind IP '{val}'"))?;
                        ShareBindTarget::Ip(ip)
                    }
                };
                i += 2;
            }
            "--port" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --port".into());
                };
                match val.parse::<u16>() {
                    Ok(p) if p != 0 => {
                        http_port = p;
                        i += 2;
                    }
                    _ => return Err(format!("invalid --port '{val}'")),
                }
            }
            "--mjpeg-port" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --mjpeg-port".into());
                };
                match val.parse::<u16>() {
                    Ok(p) if p != 0 => {
                        mjpeg_port = p;
                        i += 2;
                    }
                    _ => return Err(format!("invalid --mjpeg-port '{val}'")),
                }
            }
            "--start-wda" => {
                start_wda = true;
                i += 1;
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
    }

    if http_port == mjpeg_port {
        return Err(format!(
            "--port and --mjpeg-port cannot both be {http_port}"
        ));
    }

    Ok(ShareIosArgOutcome::Run(ShareIosConfig {
        udid,
        bind,
        http_port,
        mjpeg_port,
        start_wda,
    }))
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
    fn parse_share_ios_args_validates_flags_ports_and_ipv6_bind() {
        let s = |v: &[&str]| v.iter().copied().map(str::to_string).collect::<Vec<_>>();

        assert_eq!(
            parse_share_ios_args(&s(&["--help"])).unwrap(),
            ShareIosArgOutcome::Help
        );

        let def = parse_share_ios_args(&s(&[])).unwrap();
        assert_eq!(
            def,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip(IpAddr::from([127, 0, 0, 1])),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );

        // Missing values must report a missing-value error, not unknown argument.
        for flag in ["--udid", "--bind", "--port", "--mjpeg-port"] {
            let err = parse_share_ios_args(&s(&[flag])).unwrap_err();
            assert!(
                err.contains("missing value"),
                "expected missing-value error for {flag}, got: {err}"
            );
        }

        // Colliding ports rejected before bind.
        assert!(parse_share_ios_args(&s(&["--port", "8100", "--mjpeg-port", "8100"])).is_err());
        assert!(parse_share_ios_args(&s(&["--port", "9100"])).is_err());
        assert!(parse_share_ios_args(&s(&["--port", "0"])).is_err());

        // IPv6 bind literals (bare and bracketed) and mesh selectors.
        let v6_bare = parse_share_ios_args(&s(&["--bind", "fd7a::1"])).unwrap();
        assert_eq!(
            v6_bare,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip("fd7a::1".parse().unwrap()),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );
        let v6_bracketed = parse_share_ios_args(&s(&["--bind", "[::1]", "--start-wda"])).unwrap();
        assert_eq!(
            v6_bracketed,
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::Ip("::1".parse().unwrap()),
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: true,
            })
        );
        assert_eq!(
            parse_share_ios_args(&s(&["--bind", "eramesh"])).unwrap(),
            ShareIosArgOutcome::Run(ShareIosConfig {
                udid: None,
                bind: ShareBindTarget::EraMesh,
                http_port: DEFAULT_WDA_PORT,
                mjpeg_port: DEFAULT_MJPEG_PORT,
                start_wda: false,
            })
        );

        let bind_err = format_bind_error(
            "10.223.1.5:8100".parse().unwrap(),
            &std::io::Error::from(std::io::ErrorKind::AddrNotAvailable),
            &ShareBindTarget::EraMesh,
        );
        assert!(bind_err.contains("--tun"));
        assert!(bind_err.contains("eramesh export set"));
    }
}
