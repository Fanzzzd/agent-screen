//! Read-only discovery for USB iPhones and iPads.
mod scan;
mod topology;

use super::ios_cd;
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, PhoneRoute, ios_usb_id};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(super) use scan::is_locked;
pub(crate) use topology::clear_route;

pub(super) fn unsupported_note(os_version: Option<&str>) -> &'static str {
    if os_version.is_some_and(|v| v.starts_with("iPadOS")) {
        "USB control requires iPadOS 27 or later."
    } else {
        "USB control requires iOS 27 or later. On compatible iPhones, use iPhone Mirroring."
    }
}

fn normalize_udid(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 24 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("{}-{}", &trimmed[..8], &trimmed[8..])
    } else {
        trimmed.to_string()
    }
}

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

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
            tracing::warn!("ios_usb: usbmuxd discovery failed: {err}");
            return Vec::new();
        }
    };
    topology::publish(seq, &devices);
    devices.into_iter().map(phone_info).collect()
}

fn phone_info(dev: scan::DiscoveredIos) -> PhoneInfo {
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
        PhoneRoute::IosUsbUnsupported => (
            false,
            Some(unsupported_note(dev.os_version.as_deref()).into()),
            (0, 0),
        ),
        _ => unreachable!("USB discovery only selects USB routes"),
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
