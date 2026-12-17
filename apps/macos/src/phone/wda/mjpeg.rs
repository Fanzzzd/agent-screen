//! WDA's MJPEG live video: tune the session for 60 FPS before streaming and
//! open the raw MJPEG socket over the phone's route.

use super::http::raw_wda_json_pooled;
use super::route::{WdaRoute, resolve_provider, resolve_wda_route, shared_port_override};
use super::session::{apply_session_settings_if_needed, force_new_session_id_with_pool};
use super::state::{ensure_route_valid, http_conn_slot, with_state};
use super::{PROBE_TIMEOUT, WdaTarget};
use agent_screen_model::remote_phone::{DEFAULT_MJPEG_PORT, parse_remote_ios_serial};
use idevice::ReadWrite;
use serde_json::Value;
use std::time::Duration;

/// Ensure an active WDA session exists for `serial` and has our low-latency /
/// 60 FPS MJPEG settings applied before port 9100 streaming begins.
/// Reuses any existing `sessionId` reported by `GET /status` without killing it;
/// only calls `POST /session` if `/status` reports no `sessionId`.
pub(crate) async fn ensure_mjpeg_tuned_async(serial: &str) {
    let target = WdaTarget::from_wda_serial(serial);
    let route = resolve_wda_route(&target);
    let (provider, ports) = match resolve_provider(serial, route, PROBE_TIMEOUT).await {
        Ok(resolved) => resolved,
        Err(err) => {
            tracing::warn!(
                "ios_usb {serial}: skipping WDA MJPEG tuning because resolve_provider failed: {err}"
            );
            return;
        }
    };
    let pool = http_conn_slot(serial, route, ports.http);
    let cached_sid = with_state(|st| st.session(serial, route));
    let sid = if let Some(sid) = cached_sid {
        sid
    } else {
        let status_sid = match raw_wda_json_pooled(
            &*provider,
            pool.as_ref(),
            ports.http,
            "GET",
            "/status",
            None,
            PROBE_TIMEOUT,
        )
        .await
        {
            Ok(status) => status
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            Err(err) => {
                tracing::warn!(
                    "ios_usb {serial}: GET /status failed before MJPEG tuning ({err}); creating fresh WDA session"
                );
                None
            }
        };
        if let Some(sid) = status_sid {
            with_state(|st| st.record_session(serial, route, sid.clone()));
            sid
        } else {
            match force_new_session_id_with_pool(
                serial,
                route,
                &*provider,
                pool.as_ref(),
                ports.http,
            )
            .await
            {
                Ok(sid) => sid,
                Err(err) => {
                    tracing::warn!(
                        "ios_usb {serial}: failed to create WDA session for MJPEG tuning: {err}"
                    );
                    return;
                }
            }
        }
    };
    if let Err(err) = apply_session_settings_if_needed(
        serial,
        route,
        &*provider,
        pool.as_ref(),
        ports.http,
        &sid,
        PROBE_TIMEOUT,
    )
    .await
    {
        tracing::warn!(
            "ios_usb {serial}: failed to apply WDA session settings for {sid} before MJPEG stream: {err}"
        );
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Resolve the MJPEG route, target port, and HTTP `Host` header for `serial`.
fn resolve_mjpeg_route(serial: &str) -> (WdaRoute, u16, String) {
    if let Some(target) = parse_remote_ios_serial(serial) {
        return (
            WdaRoute::RemoteTcp {
                http_port: target.http_port,
                mjpeg_port: target.mjpeg_port,
            },
            target.mjpeg_port,
            format_host_port(&target.host, target.mjpeg_port),
        );
    }
    let usbmux = WdaRoute::Usbmux {
        device_port: DEFAULT_MJPEG_PORT,
    };
    if let Some((port, epoch)) = shared_port_override(
        serial,
        "AGENTSCREEN_WDA_MJPEG_URL",
        usbmux,
        DEFAULT_MJPEG_PORT,
    ) {
        return (
            WdaRoute::SharedTcp { port, epoch },
            port,
            format!("127.0.0.1:{port}"),
        );
    }
    (
        usbmux,
        DEFAULT_MJPEG_PORT,
        format!("127.0.0.1:{DEFAULT_MJPEG_PORT}"),
    )
}

/// Open an async raw MJPEG socket to WDA's MJPEG server (device port 9100 over
/// usbmuxd, remote Tailscale/EraMesh TCP, or `AGENTSCREEN_WDA_MJPEG_URL`) so
/// the stream tiers can read directly on `runtime::rt()` without per-chunk `block_on`.
pub(crate) async fn open_mjpeg_socket(
    serial: &str,
    timeout: Duration,
) -> Result<(Box<dyn ReadWrite>, WdaRoute, String), String> {
    let (route, target_port, host) = resolve_mjpeg_route(serial);
    ensure_route_valid(serial, route)?;
    let (provider, _) = resolve_provider(serial, route, timeout).await?;
    let idev = tokio::time::timeout(timeout, provider.connect(target_port))
        .await
        .map_err(|_| "WDA MJPEG connect timed out".to_string())?
        .map_err(|e| format!("WDA MJPEG connect failed: {e}"))?;
    let socket = idev
        .get_socket()
        .ok_or_else(|| "WDA MJPEG socket unavailable".to_string())?;
    ensure_route_valid(serial, route)?;
    Ok((socket, route, host))
}

/// Whether `route` is still a valid MJPEG endpoint for `serial`.
pub(crate) fn mjpeg_route_is_valid(serial: &str, route: WdaRoute) -> bool {
    if matches!(route, WdaRoute::Usbmux { .. } | WdaRoute::RemoteTcp { .. }) {
        return true;
    }
    with_state(|st| st.route_is_valid(serial, route))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_host_port_brackets_bare_ipv6() {
        assert_eq!(format_host_port("10.223.1.5", 9100), "10.223.1.5:9100");
        assert_eq!(format_host_port("mac.mesh", 9100), "mac.mesh:9100");
        assert_eq!(
            format_host_port("fd65:7261:6d65::1", 9100),
            "[fd65:7261:6d65::1]:9100"
        );
        assert_eq!(format_host_port("[::1]", 9100), "[::1]:9100");
    }

    #[test]
    fn mjpeg_route_is_valid_fast_paths_usbmux_and_remote_tcp() {
        assert!(mjpeg_route_is_valid(
            "any-udid",
            WdaRoute::Usbmux { device_port: 9100 }
        ));
        assert!(mjpeg_route_is_valid(
            "remote://100.64.0.1:8100",
            WdaRoute::RemoteTcp {
                http_port: 8100,
                mjpeg_port: 9100,
            }
        ));
    }
}
