//! USB iPhone discovery shared by every iOS USB route (ADR 0037).
//!
//! One read-only pass over macOS `/var/run/usbmuxd` and `LockdownClient`
//! lists the plugged-in iPhones and iPads and pins each one's route:
//! `IosUsbPending` until it trusts this Mac, `IosCoreDevice` on iOS 27+, or
//! `IosWda` on iOS 17-26. The WebDriverAgent adapter (`phone::wda`) and the
//! `CoreDevice` adapter (`phone::ios_cd`) consume the result; neither owns it.

mod provider;
mod scan;
mod topology;

use super::runtime::rt;
use super::{ios_cd, wda};
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, PhoneRoute, ios_usb_id};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) use provider::{reconnecting_usb_provider, usb_provider_for};
pub(crate) use scan::lockdown_pairing_note;
pub(crate) use topology::{TopologyChange, clear_route, connected_usb_count, forget, forget_all};

// Temporary re-exports: `remote.rs` and `stream/tiers.rs` still name these
// WebDriverAgent items by their old `ios_usb` path.
pub(crate) use super::wda::{
    IdeviceWdaStart, WdaTarget, ensure_mjpeg_tuned_async, invalidate_probe, mjpeg_route_is_valid,
    open_mjpeg_socket, probe_now_async, probe_remote_endpoint_detailed, start_installed_wda_async,
    stop_tunnels,
};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Discover physical iPhones/iPads connected over USB, fixing each
/// plugged-in phone's route and asking that route's adapter whether the phone
/// is ready.
///
/// Discovery is strictly read-only: never pairs, mounts DDI, starts WDA,
/// shells out to `xcrun devicectl`, or initializes `CoreMediaIO` (ADR 0037).
pub(crate) fn discover() -> Vec<PhoneInfo> {
    static DISCOVER_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = DISCOVER_SEQ.fetch_add(1, Ordering::Relaxed) + 1;

    let devices = match scan::discover_via_usbmux() {
        Ok((devices, attached)) => {
            // Before reading readiness below: a session on a replugged or
            // unplugged phone stops calling itself ready in this same pass.
            ios_cd::session::observe_usb(&attached);
            devices
        }
        Err(err) => {
            log::warn!("ios_usb: usbmuxd discovery failed: {err}");
            return Vec::new();
        }
    };
    if let Some(change) = topology::publish(seq, &devices) {
        wda::observe_usb_topology(&change);
    }

    rt().block_on(futures::future::join_all(
        devices.into_iter().map(phone_info),
    ))
}

async fn phone_info(dev: scan::DiscoveredIos) -> PhoneInfo {
    let route = topology::route_for(&dev);
    // Leave unknown dimensions as `(0, 0)` when unavailable so
    // `Phones::sync` preserves any previously known resolution.
    let (available, status_note, screen_size) = match route {
        PhoneRoute::IosUsbPending => {
            ios_cd::pair::note_discovered(&dev.udid, dev.locked);
            let note = dev.pairing_note.or_else(|| {
                Some(if dev.locked {
                    "Unlock your iPhone to connect over USB.".to_string()
                } else {
                    "Unlock your iPhone and tap Trust This Computer to connect.".to_string()
                })
            });
            (false, note, (0, 0))
        }
        PhoneRoute::IosCoreDevice => {
            // Strictly bypass WDA on iOS 27+: never construct WdaTarget or probe port 8100.
            let ready = ios_cd::is_ready(&dev.udid);
            // Lockdown's size before the session is ready, so a
            // Viewer opened now takes the phone's shape.
            let dims = ios_cd::current_dims(&dev.udid)
                .or_else(|| ios_cd::pair::screen_size(&dev.udid))
                .unwrap_or((0, 0));
            let note = if ready {
                None
            } else {
                ios_cd::status_note(&dev.udid)
                    .or_else(|| Some("Open this iPhone to prepare USB control.".into()))
            };
            (ready, note, dims)
        }
        _ => match dev.pairing_note {
            Some(lock_note) => (false, Some(lock_note), (0, 0)),
            None => wda::usb_status(&dev.udid).await,
        },
    };
    PhoneInfo {
        id: ios_usb_id(&dev.udid),
        platform: PhonePlatform::IosUsb,
        route,
        name: dev.name,
        serial: dev.udid,
        os_version: dev.os_version,
        screen_size,
        available,
        status_note,
        is_physical: true,
    }
}
