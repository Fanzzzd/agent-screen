//! `AgentScreen share-ios`: bridge a USB iPhone's WebDriverAgent ports onto TCP.

mod cli;
mod forward;
mod provider;
#[cfg(test)]
mod test_support;

use super::refresh_mesh;
use crate::phone::{ios_usb, runtime};
use agent_screen_model::remote_phone::{DEFAULT_MJPEG_PORT, DEFAULT_WDA_PORT, format_host_port};
use agent_screen_model::wda::normalize_udid;
use cli::{
    ShareBindTarget, ShareIosArgOutcome, ShareIosConfig, format_bind_error, parse_share_ios_args,
};
use forward::forward_loop;
use idevice::provider::IdeviceProvider;
use idevice::services::dvt::xctest::WdaRunHandle;
use idevice::usbmuxd::{Connection, UsbmuxdAddr};
use provider::{ReconnectingUsbProvider, resolve_usb_provider_by_udid};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

/// Print one line of the command's output on `out`. A closed pipe has no
/// reader left to tell, so the failure only goes to the log.
fn emit(out: &mut dyn Write, args: std::fmt::Arguments<'_>) {
    if let Err(err) = writeln!(out, "{args}") {
        log::debug!("share-ios: could not write to the terminal: {err}");
    }
}

macro_rules! say {
    ($($arg:tt)*) => {
        emit(&mut std::io::stdout(), format_args!($($arg)*))
    };
}

macro_rules! complain {
    ($($arg:tt)*) => {
        emit(&mut std::io::stderr(), format_args!($($arg)*))
    };
}

const SHARE_MAX_CONNS: usize = 64;
const SHARE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// CLI entrypoint: `AgentScreen share-ios [--udid UDID] [--bind 127.0.0.1|eramesh|tailscale|IP] [--port 8100] [--mjpeg-port 9100] [--start-wda]`
///
/// Bridges a local USB iPhone's WebDriverAgent HTTP (8100) and MJPEG (9100)
/// ports onto TCP so another Mac running Agent Screen over EraMesh or Tailscale
/// can control the iPhone remotely.
pub(crate) fn share_ios_cli(args: &[String]) -> i32 {
    let cfg = match parse_share_ios_args(args) {
        Ok(ShareIosArgOutcome::Help) => {
            say!(
                "usage: AgentScreen share-ios [--udid UDID] [--bind 127.0.0.1|eramesh|tailscale|IP] [--port 8100] [--mjpeg-port 9100] [--start-wda]\n\n\
                 Bridges a USB-connected iPhone's WebDriverAgent HTTP and MJPEG ports onto TCP\n\
                 so another Mac running Agent Screen can control it over EraMesh or Tailscale.\n\
                 Defaults to 127.0.0.1 (safe for `eramesh export set`)."
            );
            return 0;
        }
        Ok(ShareIosArgOutcome::Run(cfg)) => cfg,
        Err(err) => {
            complain!("share-ios: {err}");
            return 2;
        }
    };
    let res = bind_address(&cfg.bind)
        .and_then(|(bind_ip, mesh_self)| runtime::rt().block_on(share(cfg, bind_ip, mesh_self)));
    match res {
        Ok(()) => 0,
        Err(err) => {
            complain!("share-ios: {err}");
            1
        }
    }
}

/// The address `--bind` names, and this Mac's EraMesh peer name for the
/// export hint.
fn bind_address(bind: &ShareBindTarget) -> Result<(IpAddr, Option<String>), String> {
    match bind {
        ShareBindTarget::EraMesh => {
            let mesh = refresh_mesh(true);
            let Some(raw) = mesh.eramesh_ip.as_deref() else {
                return Err("EraMesh is not running or has no Mesh LAN IP address.".into());
            };
            let ip = raw
                .parse()
                .map_err(|err| format!("invalid EraMesh IP {raw:?}: {err}"))?;
            Ok((ip, mesh.eramesh_self))
        }
        ShareBindTarget::Tailscale => {
            let mesh = refresh_mesh(true);
            let Some(raw) = mesh.tailscale_ip.as_deref() else {
                return Err("Tailscale is not running or has no IP address.".into());
            };
            let ip = raw
                .parse()
                .map_err(|err| format!("invalid Tailscale IP {raw:?}: {err}"))?;
            Ok((ip, None))
        }
        ShareBindTarget::Ip(ip) => Ok((*ip, None)),
    }
}

/// Listen on both ports and relay to the iPhone until a signal arrives or
/// the WebDriverAgent this command started exits.
async fn share(
    cfg: ShareIosConfig,
    bind_ip: IpAddr,
    mesh_self: Option<String>,
) -> Result<(), String> {
    let http_addr = SocketAddr::new(bind_ip, cfg.http_port);
    let mjpeg_addr = SocketAddr::new(bind_ip, cfg.mjpeg_port);
    let http_listener = TcpListener::bind(http_addr)
        .await
        .map_err(|e| format_bind_error(http_addr, &e, &cfg.bind))?;
    let mjpeg_listener = TcpListener::bind(mjpeg_addr)
        .await
        .map_err(|e| format_bind_error(mjpeg_addr, &e, &cfg.bind))?;
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| format!("failed to install SIGTERM handler: {e}"))?;

    let (norm_udid, provider) = usb_provider(cfg.udid.as_deref()).await?;
    let wda_handle = if cfg.start_wda {
        start_wda(&norm_udid).await?
    } else {
        None
    };

    say!("Sharing USB iPhone {norm_udid}:");
    say!("  WDA HTTP : {http_addr} -> device:{DEFAULT_WDA_PORT}");
    say!("  MJPEG    : {mjpeg_addr} -> device:{DEFAULT_MJPEG_PORT}");
    if bind_ip.is_loopback() {
        say!("\nExport over EraMesh:");
        say!("  eramesh export set wda={http_addr} mjpeg={mjpeg_addr}");
        let peer = mesh_self.as_deref().unwrap_or("<this-mac>");
        say!("Forward on another Mac:");
        say!("  --forward 127.0.0.1:18100=wda@{peer} --forward 127.0.0.1:19100=mjpeg@{peer}");
    } else {
        let host_port = format_host_port(&bind_ip.to_string(), cfg.http_port);
        say!("\nConnect from Agent Screen on another Mac (Add Device -> Remote):");
        say!("  wda://{host_port}?mjpeg={}", cfg.mjpeg_port);
    }
    say!("\nPress Ctrl-C to stop.");

    let permits = Arc::new(Semaphore::new(SHARE_MAX_CONNS));
    let t_http = tokio::spawn(forward_loop(
        http_listener,
        provider.clone(),
        DEFAULT_WDA_PORT,
        permits.clone(),
        SHARE_CONNECT_TIMEOUT,
    ));
    let t_mjpeg = tokio::spawn(forward_loop(
        mjpeg_listener,
        provider,
        DEFAULT_MJPEG_PORT,
        permits,
        SHARE_CONNECT_TIMEOUT,
    ));

    let wda_wait = async move {
        match wda_handle {
            Some(handle) => handle.wait().await,
            None => std::future::pending().await,
        }
    };

    let exit_res = tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            complain!("\nshare-ios: received SIGINT, shutting down.");
            Ok(())
        }
        _ = sigterm.recv() => {
            complain!("\nshare-ios: received SIGTERM, shutting down.");
            Ok(())
        }
        res = wda_wait => match res {
            Ok(()) => Err("WebDriverAgent exited unexpectedly.".to_string()),
            Err(err) => Err(format!("WebDriverAgent exited with error: {err}")),
        },
    };

    t_http.abort();
    t_mjpeg.abort();
    exit_res
}

/// The USB iPhone to share (`udid`, or the newest one connected), as a
/// provider that finds it again after a replug, with its normalized UDID.
async fn usb_provider(udid: Option<&str>) -> Result<(String, Arc<dyn IdeviceProvider>), String> {
    let addr = match UsbmuxdAddr::from_env_var() {
        Ok(addr) => addr,
        Err(err) => {
            if std::env::var_os("USBMUXD_SOCKET_ADDRESS").is_some() {
                log::warn!(
                    "share-ios: USBMUXD_SOCKET_ADDRESS is invalid ({err}); falling back to default usbmuxd socket"
                );
            }
            UsbmuxdAddr::default()
        }
    };
    let mut mux = tokio::time::timeout(SHARE_CONNECT_TIMEOUT, addr.connect(0))
        .await
        .map_err(|_| "usbmuxd connect timed out".to_string())?
        .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
    let devices = tokio::time::timeout(SHARE_CONNECT_TIMEOUT, mux.get_devices())
        .await
        .map_err(|_| "usbmuxd get_devices timed out".to_string())?
        .map_err(|e| format!("usbmuxd get_devices failed: {e}"))?;
    let usb_devices = devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb);
    let dev = match udid {
        Some(want) => {
            let want_norm = normalize_udid(want);
            usb_devices
                .filter(|d| normalize_udid(&d.udid) == want_norm)
                .max_by_key(|d| d.device_id)
                .ok_or_else(|| format!("USB iPhone '{want}' not found"))?
        }
        None => usb_devices
            .max_by_key(|d| d.device_id)
            .ok_or_else(|| "no USB iPhone connected".to_string())?,
    };
    let norm_udid = normalize_udid(&dev.udid);
    let initial_provider: Arc<dyn IdeviceProvider> =
        Arc::new(dev.to_provider(addr.clone(), "agent-screen-share"));
    let resolve_udid = norm_udid.clone();
    let provider: Arc<dyn IdeviceProvider> = Arc::new(ReconnectingUsbProvider::new(
        format!("agent-screen-share:{norm_udid}"),
        initial_provider,
        SHARE_CONNECT_TIMEOUT,
        Arc::new(move || {
            let a = addr.clone();
            let u = resolve_udid.clone();
            Box::pin(resolve_usb_provider_by_udid(a, u))
        }),
    ));
    Ok((norm_udid, provider))
}

/// Start the installed WebDriverAgent on the iPhone unless it already
/// answers; the handle ends the share when WebDriverAgent exits.
async fn start_wda(norm_udid: &str) -> Result<Option<WdaRunHandle>, String> {
    let usb_target = ios_usb::WdaTarget::usb_wda(norm_udid);
    if ios_usb::probe_now_async(&usb_target).await {
        return Ok(None);
    }
    complain!("Starting WebDriverAgent on {norm_udid} via idevice XCTest...");
    match ios_usb::start_installed_wda_async(norm_udid, Duration::from_secs(30)).await {
        ios_usb::IdeviceWdaStart::Started(h) => {
            complain!("WebDriverAgent is ready on {norm_udid}.");
            Ok(Some(h))
        }
        ios_usb::IdeviceWdaStart::NotInstalled => Err("WebDriverAgentRunner is not installed on this iPhone yet. Start USB Control once in Agent Screen to install it.".into()),
        ios_usb::IdeviceWdaStart::Failed(err) => Err(format!("could not start WDA: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_ios_async_preflight_runs_inside_rt_block_on_without_panic() {
        runtime::rt().block_on(async {
            // Bind and immediately release an ephemeral port so connection is
            // refused quickly while exercising `probe_now_async` inside the
            // shared Tokio runtime.
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            let serial = format!("remote://127.0.0.1:{port}");
            let target = ios_usb::WdaTarget::remote_wda(&serial);
            assert!(!ios_usb::probe_now_async(&target).await);
        });
    }
}
