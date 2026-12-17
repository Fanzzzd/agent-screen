//! One read-only usbmuxd pass: list USB iPhones and read their lockdown
//! metadata (class, name, iOS version, pairing state). Never pairs, mounts
//! a DDI or starts anything on the phone.

use super::topology::{self, LockdownWarn};
use super::{CONNECT_TIMEOUT, provider::usbmuxd_addr};
use crate::phone::runtime::rt;
use agent_screen_model::wda::normalize_udid;
use idevice::provider::{IdeviceProvider, UsbmuxdProvider};
use idevice::services::lockdown::LockdownClient;
use idevice::usbmuxd::{Connection, UsbmuxdDevice};
use idevice::{IdeviceError, IdeviceService};
use std::collections::HashMap;
use std::sync::Arc;

/// A USB iPhone one discovery pass found, before its route is chosen.
pub(super) struct DiscoveredIos {
    pub(super) udid: String,
    pub(super) name: String,
    pub(super) os_version: Option<String>,
    pub(super) raw_version: Option<String>,
    pub(super) has_pair_record: bool,
    pub(super) locked: bool,
    pub(super) pairing_note: Option<String>,
    pub(super) provider: Option<Arc<UsbmuxdProvider>>,
}

struct LockdownMeta {
    class: Option<String>,
    name: Option<String>,
    version: Option<String>,
    has_pair_record: bool,
    locked: bool,
    pairing_note: Option<String>,
}

pub(super) fn dedup_usb_devices_max_id(devices: Vec<UsbmuxdDevice>) -> Vec<UsbmuxdDevice> {
    let mut by_udid: HashMap<String, UsbmuxdDevice> = HashMap::new();
    for dev in devices {
        if dev.connection_type != Connection::Usb {
            continue;
        }
        let key = normalize_udid(&dev.udid);
        match by_udid.get(&key) {
            Some(existing) if existing.device_id >= dev.device_id => {}
            _ => {
                by_udid.insert(key, dev);
            }
        }
    }
    let mut out: Vec<UsbmuxdDevice> = by_udid.into_values().collect();
    out.sort_by_key(|a| normalize_udid(&a.udid));
    out
}

pub(super) fn select_usb_device_for_udid(
    devices: Vec<UsbmuxdDevice>,
    udid: &str,
) -> Option<UsbmuxdDevice> {
    let want = normalize_udid(udid);
    devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb && normalize_udid(&d.udid) == want)
        .max_by_key(|d| d.device_id)
}

/// The note discovery shows when lockdown refuses because the phone is
/// locked or does not trust this Mac.
pub(crate) fn lockdown_pairing_note(err: &IdeviceError) -> Option<String> {
    match err {
        IdeviceError::InvalidHostID => {
            Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string())
        }
        IdeviceError::DeviceLocked => Some("Unlock your iPhone to connect over USB.".to_string()),
        IdeviceError::UnknownErrorType(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("passwordprotected")
                || lower.contains("devicelocked")
                || lower.contains("device locked")
            {
                Some("Unlock your iPhone to connect over USB.".to_string())
            } else if lower.contains("invalidhostid")
                || lower.contains("userdeniedpairing")
                || lower.contains("pairing")
                || lower.contains("trust")
            {
                Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The USB iPhones discovery lists, and every USB attachment usbmuxd reports
/// (normalized UDID to `DeviceID`), listed or not.
pub(super) type UsbmuxScan = (Vec<DiscoveredIos>, HashMap<String, u32>);

pub(super) fn discover_via_usbmux() -> Result<UsbmuxScan, String> {
    rt().block_on(async {
        let addr = usbmuxd_addr();
        let mut mux = tokio::time::timeout(CONNECT_TIMEOUT, addr.connect(0))
            .await
            .map_err(|_| "usbmuxd connect timed out".to_string())?
            .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
        let devices = tokio::time::timeout(CONNECT_TIMEOUT, mux.get_devices())
            .await
            .map_err(|_| "usbmuxd get_devices timed out".to_string())?
            .map_err(|e| format!("usbmuxd get_devices failed: {e}"))?;

        let usb_devices = dedup_usb_devices_max_id(devices);
        let attached: HashMap<String, u32> = usb_devices
            .iter()
            .map(|d| (normalize_udid(&d.udid), d.device_id))
            .collect();
        if usb_devices.is_empty() {
            return Ok((Vec::new(), attached));
        }

        let lookups = usb_devices.into_iter().map(|dev| {
            let addr = addr.clone();
            async move {
                let normalized_udid = normalize_udid(&dev.udid);
                let provider = Arc::new(dev.to_provider(addr, "agent-screen"));
                let meta = match tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    read_lockdown_metadata(&provider, &normalized_udid),
                )
                .await
                {
                    Ok(res) => res,
                    Err(_) => Err("lockdown metadata timed out".to_string()),
                };
                (normalized_udid, provider, meta)
            }
        });
        let results = futures::future::join_all(lookups).await;

        let mut out = Vec::new();
        for (normalized_udid, provider, meta) in results {
            let meta = match meta {
                Ok(m) => {
                    topology::clear_warn(&normalized_udid, LockdownWarn::Error);
                    m
                }
                Err(err) => {
                    let lower = err.to_ascii_lowercase();
                    let is_locked = lower.contains("passwordprotected")
                        || lower.contains("devicelocked")
                        || lower.contains("device locked");
                    let is_trust = lower.contains("invalidhostid")
                        || lower.contains("userdeniedpairing")
                        || lower.contains("pairing")
                        || lower.contains("trust");
                    if is_locked || is_trust {
                        LockdownMeta {
                            class: Some("iPhone".to_string()),
                            name: None,
                            version: None,
                            has_pair_record: false,
                            locked: is_locked,
                            pairing_note: Some(if is_locked {
                                "Unlock your iPhone to connect over USB.".to_string()
                            } else {
                                "Unlock your iPhone and tap Trust This Computer to connect."
                                    .to_string()
                            }),
                        }
                    } else {
                        if topology::should_warn(&normalized_udid, LockdownWarn::Error) {
                            tracing::warn!(
                                "ios_usb {normalized_udid}: skipping USB device because lockdown metadata failed: {err}"
                            );
                        }
                        continue;
                    }
                }
            };
            if let Some(cls) = meta.class.as_deref()
                && !matches!(cls, "iPhone" | "iPad")
            {
                continue;
            }
            if meta.class.is_none() && meta.has_pair_record && !meta.locked {
                continue;
            }
            let short: String = normalized_udid.chars().take(8).collect();
            let display_name = meta.name.unwrap_or_else(|| format!("iPhone ({short})"));
            let raw_version = meta.version.clone();
            let os_version = match (meta.class.as_deref(), meta.version) {
                (Some("iPad"), Some(v)) => Some(format!("iPadOS {v}")),
                (Some("iPad"), None) => Some("iPadOS".to_string()),
                (_, Some(v)) => Some(format!("iOS {v}")),
                _ => None,
            };
            out.push(DiscoveredIos {
                udid: normalized_udid,
                name: display_name,
                os_version,
                raw_version,
                has_pair_record: meta.has_pair_record,
                locked: meta.locked,
                pairing_note: meta.pairing_note,
                provider: Some(provider),
            });
        }
        Ok((out, attached))
    })
}

async fn read_lockdown_string(
    lockdown: &mut LockdownClient,
    key: &str,
) -> Result<Option<String>, IdeviceError> {
    let val = lockdown.get_value(Some(key), None).await?;
    Ok(val.as_string().map(ToOwned::to_owned))
}

/// The screen's portrait size in pixels. The `CoreDevice` video stream pads
/// it to whole coding blocks and says nothing of the padding, so this is
/// where the Viewer learns which part of a frame is the screen.
async fn read_lockdown_screen_size(
    lockdown: &mut LockdownClient,
) -> Result<Option<(u32, u32)>, IdeviceError> {
    const DOMAIN: &str = "com.apple.mobile.iTunes";
    let w = lockdown
        .get_value(Some("ScreenWidth"), Some(DOMAIN))
        .await?;
    let h = lockdown
        .get_value(Some("ScreenHeight"), Some(DOMAIN))
        .await?;
    let px = |v: &plist::Value| v.as_unsigned_integer().and_then(|n| u32::try_from(n).ok());
    Ok(px(&w).zip(px(&h)).filter(|&(w, h)| w > 0 && h > 0))
}

/// A lockdown value and the error from the last attempt to read it.
struct Field {
    value: Option<String>,
    err: Option<IdeviceError>,
}

impl Field {
    async fn read(lockdown: &mut LockdownClient, key: &str) -> Self {
        match read_lockdown_string(lockdown, key).await {
            Ok(value) => Self { value, err: None },
            Err(err) => Self {
                value: None,
                err: Some(err),
            },
        }
    }

    /// Read again, inside a session, when the first read gave nothing.
    async fn retry_if_missing(&mut self, lockdown: &mut LockdownClient, key: &str) {
        if self.value.is_none() {
            *self = Self::read(lockdown, key).await;
        }
    }
}

/// Inside a paired session: fill in the name and version lockdown hid
/// before it, and note the screen size for the `CoreDevice` Viewer.
async fn read_in_session(
    lockdown: &mut LockdownClient,
    udid: &str,
    name: &mut Field,
    version: &mut Field,
) {
    name.retry_if_missing(lockdown, "DeviceName").await;
    version.retry_if_missing(lockdown, "ProductVersion").await;
    if crate::phone::ios_cd::pair::screen_size(udid).is_none() {
        match read_lockdown_screen_size(lockdown).await {
            Ok(Some(size)) => crate::phone::ios_cd::pair::note_screen_size(udid, size),
            Ok(None) => {}
            Err(err) => tracing::warn!("ios_usb {udid}: lockdown screen size read failed: {err}"),
        }
    }
    if (name.err.is_some() || version.err.is_some())
        && topology::should_warn(udid, LockdownWarn::Error)
    {
        tracing::warn!(
            "ios_usb {udid}: lockdown metadata read errors after session start (DeviceName: {:?}, ProductVersion: {:?})",
            name.err.as_ref().map(ToString::to_string),
            version.err.as_ref().map(ToString::to_string),
        );
    }
    if let Err(err) = lockdown.stop_session().await {
        tracing::warn!("ios_usb {udid}: lockdown stop_session failed: {err}");
    }
}

/// `(has_pair_record, locked, pairing_note)` when lockdown refuses a
/// session with the pair record this Mac holds.
fn session_refused(udid: &str, err: &IdeviceError) -> (bool, bool, Option<String>) {
    let note = lockdown_pairing_note(err);
    let is_locked = matches!(
        err,
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected
    ) || note
        .as_deref()
        .is_some_and(|n| n.contains("Unlock your iPhone to connect"));
    let is_invalid_host = matches!(err, IdeviceError::InvalidHostID);
    if note.is_none() && topology::should_warn(udid, LockdownWarn::Error) {
        tracing::warn!("ios_usb {udid}: lockdown start_session failed: {err}");
    }
    (!is_invalid_host, is_locked, note)
}

async fn read_lockdown_metadata(
    provider: &UsbmuxdProvider,
    udid: &str,
) -> Result<LockdownMeta, String> {
    let mut lockdown = LockdownClient::connect(provider)
        .await
        .map_err(|e| format!("lockdown connect failed: {e}"))?;
    let class = match read_lockdown_string(&mut lockdown, "DeviceClass").await {
        Ok(v) => v,
        Err(err) => {
            if topology::should_warn(udid, LockdownWarn::Error) {
                tracing::warn!("ios_usb {udid}: lockdown DeviceClass query failed: {err}");
            }
            None
        }
    };
    let mut name = Field::read(&mut lockdown, "DeviceName").await;
    let mut version = Field::read(&mut lockdown, "ProductVersion").await;
    let (has_pair_record, locked, pairing_note) = match provider.get_pairing_file().await {
        Ok(pair) => {
            topology::clear_warn(udid, LockdownWarn::Pairing);
            match lockdown.start_session(&pair).await {
                Ok(_) => {
                    read_in_session(&mut lockdown, udid, &mut name, &mut version).await;
                    (true, false, None)
                }
                Err(err) => session_refused(udid, &err),
            }
        }
        Err(err) => {
            if topology::should_warn(udid, LockdownWarn::Pairing) {
                tracing::warn!(
                    "ios_usb {udid}: could not read pairing record ({err}); marking device as needing trust"
                );
            }
            (
                false,
                false,
                Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string()),
            )
        }
    };
    Ok(LockdownMeta {
        class,
        name: name.value,
        version: version.value,
        has_pair_record,
        locked,
        pairing_note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn select_usb_device_and_dedup_pick_max_device_id_and_map_lockdown_errors() {
        let devices = vec![
            UsbmuxdDevice {
                connection_type: Connection::Usb,
                udid: "0000813000125586187A8D3A".into(),
                device_id: 4,
            },
            UsbmuxdDevice {
                connection_type: Connection::Usb,
                udid: "00008130-00125586187A8D3A".into(),
                device_id: 19,
            },
            UsbmuxdDevice {
                connection_type: Connection::Network(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))),
                udid: "00008130-00125586187A8D3A".into(),
                device_id: 99,
            },
        ];
        let picked = select_usb_device_for_udid(devices.clone(), "00008130-00125586187A8D3A")
            .expect("should find USB device");
        assert_eq!(picked.device_id, 19);

        let deduped = dedup_usb_devices_max_id(devices);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].device_id, 19);

        assert!(
            lockdown_pairing_note(&IdeviceError::InvalidHostID)
                .unwrap()
                .contains("Trust This Computer")
        );
        assert!(
            lockdown_pairing_note(&IdeviceError::DeviceLocked)
                .unwrap()
                .contains("Unlock")
        );
        assert!(
            lockdown_pairing_note(&IdeviceError::UnknownErrorType("PasswordProtected".into()))
                .unwrap()
                .contains("Unlock")
        );
    }
}
