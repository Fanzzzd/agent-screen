//! Physical iPhone/iPad control via WebDriverAgent (WDA / `XCUITest`), for USB
//! iPhones on iOS 17-26 (`IosWda`) and remote mesh endpoints
//! (`IosWdaEndpoint`), powered by the pure-Rust `idevice` library.
//!
//! - `route` picks how to reach a phone's WDA server: usbmuxd, remote TCP, or
//!   the `AGENTSCREEN_WDA_URL` localhost override.
//! - `http` is the keep-alive HTTP/1.1 JSON client; `session`, `commands`,
//!   `probe`, `driver` and `mjpeg` speak WDA's endpoints over it.
//! - `state` keeps one `WdaConn` per phone (session, settings, metrics,
//!   pooled sockets, discovery probe), so teardown is one remove.
//! - `runner` starts `WebDriverAgentRunner`: an installed runner directly over
//!   `idevice` `XCTest`, otherwise built and launched through Xcode.
//!
//! USB discovery itself lives in `phone::ios_usb`, shared with `CoreDevice`.

mod commands;
mod driver;
mod http;
mod mjpeg;
mod probe;
mod route;
mod runner;
mod session;
mod state;
#[cfg(test)]
mod test_support;

use crate::phone::ios_usb;
use agent_screen_model::phone::{PhoneInfo, PhoneRoute, is_leftover_tunnel, parse_tunnel_ledger};
use agent_screen_model::remote_phone::{RemoteEndpoint, RemoteKind, parse_remote_ios_serial};
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(crate) use driver::{IosWdaDriver, capture_on_route};
pub(crate) use mjpeg::{ensure_mjpeg_tuned_async, mjpeg_route_is_valid, open_mjpeg_socket};
pub(crate) use probe::probe_route;
pub(crate) use probe::{probe_now_async, probe_remote_endpoint_detailed, usb_status};
pub(crate) use route::WdaRoute;
pub(crate) use route::resolve_wda_route;
pub(crate) use runner::{
    IdeviceWdaStart, cached_environment, phase, probe_environment, shutdown_all,
    start_installed_wda_async,
};
pub(crate) use state::{invalidate_probe, observe_usb_topology};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const UI_TREE_TIMEOUT: Duration = Duration::from_secs(25);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Type-level proof that an iPhone is on a WebDriverAgent route (`IosWda` or
/// `IosWdaEndpoint`), preventing iOS 27+ `IosCoreDevice` or `IosUsbPending`
/// phones from ever reaching WDA probing, routing, or managed startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WdaTarget {
    serial: String,
    remote: bool,
}

impl WdaTarget {
    /// Construct a [`WdaTarget`] ONLY from `PhoneRoute::IosWda` or
    /// `PhoneRoute::IosWdaEndpoint`. Returns `None` for `IosCoreDevice`,
    /// `IosUsbPending`, and every non-WDA route.
    pub(crate) fn from_info(info: &PhoneInfo) -> Option<Self> {
        match info.route {
            PhoneRoute::IosWda => Some(Self {
                serial: info.serial.clone(),
                remote: false,
            }),
            PhoneRoute::IosWdaEndpoint => Some(Self {
                serial: info.serial.clone(),
                remote: true,
            }),
            PhoneRoute::Adb
            | PhoneRoute::AdbEndpoint
            | PhoneRoute::IosCoreDevice
            | PhoneRoute::IosUsbPending
            | PhoneRoute::IphoneMirroring
            | PhoneRoute::IosSimulator
            | PhoneRoute::Synthetic => None,
        }
    }

    pub(crate) fn from_remote_endpoint(endpoint: &RemoteEndpoint) -> Option<Self> {
        (endpoint.kind == RemoteKind::IosWda).then(|| Self {
            serial: endpoint.serial(),
            remote: true,
        })
    }

    pub(crate) fn usb_wda(udid: impl Into<String>) -> Self {
        Self {
            serial: udid.into(),
            remote: false,
        }
    }

    pub(crate) fn remote_wda(serial: impl Into<String>) -> Self {
        Self {
            serial: serial.into(),
            remote: true,
        }
    }

    fn from_wda_serial(serial: &str) -> Self {
        if parse_remote_ios_serial(serial).is_some() {
            Self::remote_wda(serial)
        } else {
            Self::usb_wda(serial)
        }
    }

    pub(crate) fn serial(&self) -> &str {
        &self.serial
    }

    pub(crate) fn is_remote(&self) -> bool {
        self.remote
    }
}

/// Clear cached WDA state for `serial` when no agent uses and no UI shows it.
pub(crate) fn stop_tunnels(serial: &str) {
    state::forget(serial);
    ios_usb::forget(serial);
}

/// Clear cached WDA state on shutdown.
pub(crate) fn shutdown_tunnels() {
    state::forget_all();
    ios_usb::forget_all();
}

/// One-time migration cleanup for orphaned `iproxy` processes from older releases.
pub(crate) fn reap_leftover_tunnels() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("iproxy-{instance}.pids"),
        None => "iproxy.pids".to_string(),
    };
    let path = PathBuf::from(home)
        .join("Library/Application Support/Agent Screen")
        .join(name);
    let text = match fs_err::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            tracing::warn!(
                "ios_usb: failed to read legacy tunnel ledger {}: {err}",
                path.display()
            );
            return;
        }
    };
    for record in parse_tunnel_ledger(&text) {
        let out = match Command::new("/bin/ps")
            .args(["-o", "ppid=,args=", "-p", &record.pid.to_string()])
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(
                    "ios_usb: failed to invoke /bin/ps while checking legacy pid {}: {err}",
                    record.pid
                );
                continue;
            }
        };
        if !out.status.success()
            || !is_leftover_tunnel(&record, &String::from_utf8_lossy(&out.stdout))
        {
            continue;
        }
        // SAFETY: kill(2) on a pid > 1 verified to be a leftover iproxy from this instance.
        unsafe { libc::kill(record.pid, libc::SIGKILL) };
    }
    if let Err(err) = fs_err::remove_file(&path)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            "ios_usb: failed to remove legacy tunnel ledger {}: {err}",
            path.display()
        );
    }
}
