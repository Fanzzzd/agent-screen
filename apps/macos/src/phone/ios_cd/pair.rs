//! USB iPhone trust through macOS and Developer Mode checks through AMFI.
//!
//! Never calls `AmfiClient::enable_developer_mode`: that triggers an unattended
//! device restart and fails on passcode-protected phones (Fable §1a).

use agent_screen_model::ios_coredevice::CdStage;
use idevice::provider::UsbmuxdProvider;
use idevice::services::amfi::AmfiClient;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice};
use idevice::{IdeviceError, IdeviceService};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

const AMFI_TIMEOUT: Duration = Duration::from_secs(10);
const CLIENT_LABEL: &str = "agent-screen";

/// Result of attempting to pair a USB iPhone through macOS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PairOutcome {
    /// Pair record created and persisted in usbmuxd.
    Paired,
    /// Trust dialog is still waiting on the iPhone screen.
    Pending,
    /// User tapped "Don't Trust" (`UserDeniedPairing`); show `ios-trust` with Ask Again.
    Denied,
    /// iPhone is passcode-locked (`PasswordProtected` / `DeviceLocked`); show `ios-locked`.
    Locked,
    /// Device is no longer present on usbmuxd (`ios-usb-lost`).
    NotConnected(String),
    /// Unexpected pairing or usbmuxd failure.
    Failed(String),
}

/// Result of querying AMFI Developer Mode status on a paired USB iPhone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DevModeStatus {
    Enabled,
    Disabled,
    Locked,
    NotConnected(String),
    Failed(String),
}

/// Connect to stock macOS `/var/run/usbmuxd` (or `USBMUXD_SOCKET_ADDRESS` if set).
pub(crate) async fn connect_usbmuxd() -> Result<UsbmuxdConnection, IdeviceError> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    addr.connect(0).await
}

/// Look up a USB-attached device by `udid` (preferring USB over network if both appear).
pub(crate) async fn find_usb_device(udid: &str) -> Result<UsbmuxdDevice, IdeviceError> {
    let mut mux = connect_usbmuxd().await?;
    let devices = mux.get_devices().await?;
    let mut fallback = None;
    for dev in devices {
        if dev.udid == udid {
            if dev.connection_type == Connection::Usb {
                return Ok(dev);
            }
            fallback = Some(dev);
        }
    }
    fallback.ok_or(IdeviceError::DeviceNotFound)
}

/// List all USB-attached device UDIDs currently visible to usbmuxd.
pub(crate) async fn list_usb_udids() -> Result<Vec<String>, IdeviceError> {
    let mut mux = connect_usbmuxd().await?;
    let devices = mux.get_devices().await?;
    Ok(devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb)
        .map(|d| d.udid)
        .collect())
}

/// Build an [`UsbmuxdProvider`] for a specific USB iPhone `udid`.
pub(crate) async fn provider_for_udid(udid: &str) -> Result<UsbmuxdProvider, IdeviceError> {
    let dev = find_usb_device(udid).await?;
    Ok(UsbmuxdProvider {
        addr: UsbmuxdAddr::from_env_var().unwrap_or_default(),
        tag: dev.device_id,
        udid: dev.udid,
        device_id: dev.device_id,
        label: CLIENT_LABEL.to_string(),
    })
}

// MARK: - Per-UDID pending pairing state

#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one phone, each set and cleared on its own"
)]
struct PairState {
    /// Discovery saw the phone passcode-locked (vs. waiting for Trust).
    locked: bool,
    /// The user tapped "Don't Trust"; cleared by `SetupAction::AskTrust`.
    denied: bool,
    /// A background pairing loop is running for this UDID.
    pairing: bool,
    /// A background Developer Mode poll is running for this UDID.
    devmode_poll: bool,
    /// The screen's portrait size in pixels, from lockdown's
    /// `com.apple.mobile.iTunes` `ScreenWidth` and `ScreenHeight`.
    screen: Option<(u32, u32)>,
}

fn pair_states() -> &'static Mutex<HashMap<String, PairState>> {
    static MAP: OnceLock<Mutex<HashMap<String, PairState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn with_state<R>(udid: &str, f: impl FnOnce(&mut PairState) -> R) -> R {
    let mut guard = pair_states().lock();
    f(guard.entry(udid.to_string()).or_default())
}

/// Record the screen size lockdown reported for `udid`.
pub(crate) fn note_screen_size(udid: &str, size: (u32, u32)) {
    if size.0 > 0 && size.1 > 0 {
        with_state(udid, |s| s.screen = Some(size));
    }
}

/// The screen size lockdown reported for `udid`, once read.
pub(crate) fn screen_size(udid: &str) -> Option<(u32, u32)> {
    with_state(udid, |s| s.screen)
}

/// Record what read-only discovery saw for a USB iPhone with no usable pair record.
pub(crate) fn note_discovered(udid: &str, locked: bool) {
    with_state(udid, |s| s.locked = locked);
}

/// The setup stage an `IosUsbPending` phone shows: `ios-locked` or `ios-trust`.
pub(crate) fn pending_stage(udid: &str) -> CdStage {
    with_state(udid, |s| {
        if s.locked {
            CdStage::Locked
        } else {
            CdStage::TrustNeeded { denied: s.denied }
        }
    })
}

/// Apply a pairing outcome to the per-UDID state; returns `true` when the
/// visible stage changed.
pub(crate) fn apply_outcome(udid: &str, outcome: &PairOutcome) -> bool {
    with_state(udid, |s| {
        let before = (s.locked, s.denied);
        match outcome {
            PairOutcome::Locked => s.locked = true,
            PairOutcome::Denied => {
                s.locked = false;
                s.denied = true;
            }
            PairOutcome::Pending | PairOutcome::Paired => {
                s.locked = false;
                s.denied = false;
            }
            PairOutcome::NotConnected(_) | PairOutcome::Failed(_) => {}
        }
        before != (s.locked, s.denied)
    })
}

/// Clear a prior "Don't Trust" so the next pairing request shows the dialog again.
pub(crate) fn clear_denied(udid: &str) {
    with_state(udid, |s| s.denied = false);
}

/// Claim the single pairing loop slot for `udid`; `false` if one already runs.
pub(crate) fn try_begin_pairing(udid: &str) -> bool {
    with_state(udid, |s| {
        !s.denied && !std::mem::replace(&mut s.pairing, true)
    })
}

pub(crate) fn end_pairing(udid: &str) {
    with_state(udid, |s| s.pairing = false);
}

/// Claim the single Developer Mode poll slot for `udid`; `false` if one already runs.
pub(crate) fn try_begin_devmode_poll(udid: &str) -> bool {
    with_state(udid, |s| !std::mem::replace(&mut s.devmode_poll, true))
}

pub(crate) fn end_devmode_poll(udid: &str) {
    with_state(udid, |s| s.devmode_poll = false);
}

/// Forget every pairing note for `udid` (the phone was unplugged).
pub(crate) fn clear(udid: &str) {
    pair_states().lock().remove(udid);
}

fn trust_status(status: u32) -> PairOutcome {
    match status {
        0 => PairOutcome::Paired,
        0xe800_0096 => PairOutcome::Pending,
        0xe800_0095 => PairOutcome::Denied,
        0xe800_001a | 0xe800_0081 => PairOutcome::Locked,
        0xe800_0084 => PairOutcome::NotConnected("USB iPhone disconnected".into()),
        _ => PairOutcome::Failed(format!("MobileDevice pairing failed ({status:#x})")),
    }
}

fn pair_usb_device(udid: &str) -> PairOutcome {
    unsafe extern "C" {
        fn ASPairUSBDevice(udid: *const std::ffi::c_char) -> u32;
    }
    let Ok(identifier) = std::ffi::CString::new(udid) else {
        return PairOutcome::Failed("Invalid USB device identifier".into());
    };
    // SAFETY: the NUL-terminated identifier lives through this synchronous call.
    trust_status(unsafe { ASPairUSBDevice(identifier.as_ptr()) })
}

pub(crate) async fn request_pairing(udid: &str) -> PairOutcome {
    let udid = udid.to_owned();
    tokio::task::spawn_blocking(move || pair_usb_device(&udid))
        .await
        .unwrap_or_else(|err| PairOutcome::Failed(format!("USB pairing task failed: {err}")))
}

/// Check Developer Mode status via `AmfiClient::get_developer_mode_status`.
pub(crate) async fn check_developer_mode(udid: &str) -> DevModeStatus {
    let provider = match provider_for_udid(udid).await {
        Ok(p) => p,
        Err(IdeviceError::DeviceNotFound) => {
            return DevModeStatus::NotConnected(format!("USB iPhone {udid} not found in usbmuxd"));
        }
        Err(e) => return DevModeStatus::Failed(format!("usbmuxd lookup failed: {e}")),
    };
    check_developer_mode_with_provider(&provider).await
}

/// Check Developer Mode status using an already-resolved [`UsbmuxdProvider`].
pub(crate) async fn check_developer_mode_with_provider(
    provider: &UsbmuxdProvider,
) -> DevModeStatus {
    let fut = async {
        let mut amfi = AmfiClient::connect(provider).await?;
        amfi.get_developer_mode_status().await
    };
    match tokio::time::timeout(AMFI_TIMEOUT, fut).await {
        Ok(Ok(true)) => DevModeStatus::Enabled,
        Ok(Ok(false)) => DevModeStatus::Disabled,
        Ok(Err(err)) if crate::phone::ios_usb::is_locked(&err) => DevModeStatus::Locked,
        Ok(Err(IdeviceError::DeviceNotFound)) => {
            DevModeStatus::NotConnected(format!("USB iPhone {} disconnected", provider.udid))
        }
        Ok(Err(e)) => {
            tracing::warn!(
                "ios_cd {}: AMFI get_developer_mode_status failed: {e}",
                provider.udid
            );
            DevModeStatus::Failed(format!("AMFI status check failed: {e}"))
        }
        Err(_) => {
            tracing::warn!(
                "ios_cd {}: AMFI get_developer_mode_status timed out",
                provider.udid
            );
            DevModeStatus::Failed("AMFI status check timed out".into())
        }
    }
}

/// Reveal the Developer Mode switch in iOS Settings (`Settings > Privacy & Security > Developer Mode`)
/// via `AmfiClient::reveal_developer_mode_option_in_ui`.
///
/// Strictly NEVER calls `enable_developer_mode`.
pub(crate) async fn reveal_developer_mode(udid: &str) -> Result<(), PairOutcome> {
    let provider = provider_for_udid(udid).await.map_err(|e| match e {
        IdeviceError::DeviceNotFound => {
            PairOutcome::NotConnected(format!("USB iPhone {udid} not found in usbmuxd"))
        }
        other => PairOutcome::Failed(format!("usbmuxd lookup failed: {other}")),
    })?;
    let fut = async {
        let mut amfi = AmfiClient::connect(&provider).await?;
        amfi.reveal_developer_mode_option_in_ui().await
    };
    match tokio::time::timeout(AMFI_TIMEOUT, fut).await {
        Ok(Ok(())) => {
            tracing::info!("ios_cd {udid}: revealed Developer Mode switch in iOS Settings");
            Ok(())
        }
        Ok(Err(err)) if crate::phone::ios_usb::is_locked(&err) => Err(PairOutcome::Locked),
        Ok(Err(IdeviceError::DeviceNotFound)) => Err(PairOutcome::NotConnected(format!(
            "USB iPhone {udid} disconnected"
        ))),
        Ok(Err(e)) => {
            tracing::warn!("ios_cd {udid}: AMFI reveal_developer_mode_option_in_ui failed: {e}");
            Err(PairOutcome::Failed(format!(
                "reveal Developer Mode failed: {e}"
            )))
        }
        Err(_) => {
            tracing::warn!("ios_cd {udid}: AMFI reveal_developer_mode_option_in_ui timed out");
            Err(PairOutcome::Failed(
                "reveal Developer Mode timed out".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_usb_device_never_pairs_another_phone() {
        assert!(matches!(
            pair_usb_device("e2e-no-such-udid"),
            PairOutcome::NotConnected(_)
        ));
    }

    #[test]
    fn denied_trust_waits_for_an_explicit_retry() {
        let id = "e2e-denied-trust";
        assert!(try_begin_pairing(id));
        assert_eq!(trust_status(0xe800_0096), PairOutcome::Pending);
        assert_eq!(trust_status(0xe800_001a), PairOutcome::Locked);
        assert!(apply_outcome(id, &trust_status(0xe800_0095)));
        end_pairing(id);
        assert!(!try_begin_pairing(id));
        clear_denied(id);
        assert!(try_begin_pairing(id));
        assert_eq!(trust_status(0), PairOutcome::Paired);
        assert!(matches!(trust_status(u32::MAX), PairOutcome::Failed(_)));
        clear(id);
    }
}
