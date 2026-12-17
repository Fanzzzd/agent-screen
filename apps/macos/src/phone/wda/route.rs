//! How Agent Screen reaches one phone's WDA server: usbmuxd to a USB iPhone,
//! TCP to a remote mesh endpoint, or a localhost `AGENTSCREEN_WDA_URL`
//! override that only holds while one USB iPhone is connected.

use super::WdaTarget;
use super::state::{ensure_route_valid, with_state};
use crate::phone::ios_usb;
use agent_screen_model::remote_phone::{
    DEFAULT_MJPEG_PORT, DEFAULT_WDA_PORT, RemoteIosTarget, parse_remote_ios_serial,
};
use idevice::provider::IdeviceProvider;
use idevice::services::wda::WdaPorts;
use idevice::{Idevice, IdeviceError, pairing_file::PairingFile};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Endpoint addressing a specific iOS device's WDA server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WdaRoute {
    /// Direct `/var/run/usbmuxd` connection bound to this exact UDID.
    Usbmux { device_port: u16 },
    /// Remote TCP WDA endpoint over `EraMesh`, Tailscale, or LAN.
    RemoteTcp { http_port: u16, mjpeg_port: u16 },
    /// Localhost TCP override (`AGENTSCREEN_WDA_URL` / `AGENTSCREEN_WDA_MJPEG_URL`),
    /// guarded by the topology epoch so plugging in a second iPhone invalidates it.
    SharedTcp { port: u16, epoch: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RouteKind {
    Usbmux,
    RemoteTcp,
    SharedTcp,
}

impl WdaRoute {
    pub(super) fn cache_key(self) -> (RouteKind, u16) {
        match self {
            Self::Usbmux { device_port } => (RouteKind::Usbmux, device_port),
            Self::RemoteTcp { http_port, .. } => (RouteKind::RemoteTcp, http_port),
            Self::SharedTcp { port, .. } => (RouteKind::SharedTcp, port),
        }
    }
}

/// TCP `IdeviceProvider` for remote EraMesh/Tailscale WDA endpoints and local
/// `AGENTSCREEN_WDA_URL` overrides.
#[derive(Clone, Debug)]
pub(super) struct TcpWdaProvider {
    host: String,
    connect_timeout: Duration,
    label: String,
}

impl TcpWdaProvider {
    pub(super) fn new(host: impl Into<String>, connect_timeout: Duration, label: String) -> Self {
        Self {
            host: host.into(),
            connect_timeout,
            label,
        }
    }
}

impl IdeviceProvider for TcpWdaProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let host = self.host.clone();
        let label = self.label.clone();
        let connect_timeout = self.connect_timeout;
        Box::pin(async move {
            let stream =
                crate::phone::remote::connect_tcp_maybe_proxy(&host, port, connect_timeout)
                    .await
                    .map_err(|msg| IdeviceError::Socket(io::Error::other(msg)))?;
            Ok(Idevice::new(Box::new(stream), label))
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::NoEstablishedConnection) })
    }
}

fn parse_local_port(url: &str) -> Option<u16> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or_else(|| url.trim());
    let host_port = stripped.split('/').next()?;
    let (_, port_str) = host_port.rsplit_once(':')?;
    port_str.parse().ok()
}

/// The localhost port and topology epoch of env override `var` for USB
/// `serial`, when it is set and only one USB iPhone is connected. Logs (at
/// most every 30 s) when it is set but ignored; `usbmux` is the route used
/// instead.
pub(super) fn shared_port_override(
    serial: &str,
    var: &str,
    usbmux: WdaRoute,
    default_port: u16,
) -> Option<(u16, u64)> {
    let url = std::env::var(var)
        .ok()
        .filter(|url| !url.trim().is_empty())?;
    let Some(port) = parse_local_port(&url) else {
        if with_state(|st| st.should_warn_env(serial, usbmux, Instant::now())) {
            tracing::warn!(
                "ios_usb {serial}: ignoring malformed {var}={url:?}; falling back to usbmuxd port {default_port}"
            );
        }
        return None;
    };
    let shared = with_state(|st| {
        st.allows_shared_port_for(serial)
            .then(|| (port, st.epoch()))
    });
    if shared.is_none() && with_state(|st| st.should_warn_env(serial, usbmux, Instant::now())) {
        tracing::warn!(
            "ios_usb {serial}: ignoring {var}={url} because multiple USB iPhones are connected; using per-device usbmuxd"
        );
    }
    shared
}

pub(crate) fn resolve_wda_route(target: &WdaTarget) -> WdaRoute {
    let serial = target.serial();
    if let Some(RemoteIosTarget {
        http_port,
        mjpeg_port,
        ..
    }) = parse_remote_ios_serial(serial)
    {
        return WdaRoute::RemoteTcp {
            http_port,
            mjpeg_port,
        };
    }
    let usbmux = WdaRoute::Usbmux {
        device_port: DEFAULT_WDA_PORT,
    };
    match shared_port_override(serial, "AGENTSCREEN_WDA_URL", usbmux, DEFAULT_WDA_PORT) {
        Some((port, epoch)) => WdaRoute::SharedTcp { port, epoch },
        None => usbmux,
    }
}

pub(super) async fn resolve_provider(
    serial: &str,
    route: WdaRoute,
    timeout: Duration,
) -> Result<(Arc<dyn IdeviceProvider>, WdaPorts), String> {
    ensure_route_valid(serial, route)?;
    match route {
        WdaRoute::RemoteTcp {
            http_port,
            mjpeg_port,
        } => {
            let target = parse_remote_ios_serial(serial)
                .ok_or_else(|| format!("invalid remote iOS serial: {serial}"))?;
            let ports = WdaPorts {
                http: http_port,
                mjpeg: mjpeg_port,
            };
            let provider =
                TcpWdaProvider::new(target.host, timeout, format!("remote-wda:{serial}"));
            Ok((Arc::new(provider), ports))
        }
        WdaRoute::SharedTcp { port, .. } => {
            let ports = WdaPorts {
                http: port,
                mjpeg: DEFAULT_MJPEG_PORT,
            };
            let provider = TcpWdaProvider::new("127.0.0.1", timeout, format!("shared-wda:{port}"));
            Ok((Arc::new(provider), ports))
        }
        WdaRoute::Usbmux { device_port } => {
            let provider = ios_usb::reconnecting_usb_provider(serial, timeout).await?;
            Ok((
                provider,
                WdaPorts {
                    http: device_port,
                    mjpeg: DEFAULT_MJPEG_PORT,
                },
            ))
        }
    }
}
