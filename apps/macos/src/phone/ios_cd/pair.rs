//! USB iPhone pairing (`LockdownClient::pair` + `UsbmuxdConnection::save_pair_record`)
//! and AMFI Developer Mode check/reveal (`AmfiClient::reveal_developer_mode_option_in_ui`).
//!
//! Never calls `AmfiClient::enable_developer_mode`: that triggers an unattended
//! device restart and fails on passcode-protected phones (Fable §1a).

use idevice::provider::UsbmuxdProvider;
use idevice::services::amfi::AmfiClient;
use idevice::services::lockdown::LockdownClient;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice};
use idevice::{IdeviceError, IdeviceService};
use std::time::Duration;

const PAIRING_TIMEOUT: Duration = Duration::from_secs(90);
const AMFI_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_NAME: &str = "Agent Screen";
const CLIENT_LABEL: &str = "agent-screen";

/// Result of attempting to pair a USB iPhone via `LockdownClient::pair`.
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

/// Read-only check for whether usbmuxd already stores a valid pair record for `udid`.
#[allow(dead_code)] // Wired by Phase 3a IosCoreDeviceDriver.
pub(crate) async fn has_pair_record(udid: &str) -> Result<bool, String> {
    let mut mux = connect_usbmuxd()
        .await
        .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
    match mux.get_pair_record(udid).await {
        Ok(_) => Ok(true),
        Err(IdeviceError::UnexpectedResponse(_)) | Err(IdeviceError::NotFound) => Ok(false),
        Err(err) => {
            log::debug!("ios_cd {udid}: get_pair_record returned {err}");
            Ok(false)
        }
    }
}

/// Initiate USB Trust pairing via `LockdownClient::pair` and persist the resulting
/// pair record into usbmuxd via `UsbmuxdConnection::save_pair_record`.
#[allow(dead_code)] // Wired by Phase 3a IosCoreDeviceDriver.
pub(crate) async fn request_pairing(udid: &str) -> PairOutcome {
    let provider = match provider_for_udid(udid).await {
        Ok(p) => p,
        Err(IdeviceError::DeviceNotFound) => {
            return PairOutcome::NotConnected(format!("USB iPhone {udid} not found in usbmuxd"));
        }
        Err(e) => {
            log::warn!("ios_cd {udid}: usbmuxd lookup before pairing failed: {e}");
            return PairOutcome::Failed(format!("usbmuxd lookup failed: {e}"));
        }
    };

    let system_buid = match connect_usbmuxd().await {
        Ok(mut mux) => match mux.get_buid().await {
            Ok(buid) => buid,
            Err(e) => {
                log::warn!("ios_cd {udid}: usbmuxd get_buid failed: {e}");
                return PairOutcome::Failed(format!("usbmuxd ReadBUID failed: {e}"));
            }
        },
        Err(e) => {
            log::warn!("ios_cd {udid}: usbmuxd connect for ReadBUID failed: {e}");
            return PairOutcome::Failed(format!("usbmuxd connect failed: {e}"));
        }
    };

    let mut lockdown = match LockdownClient::connect(&provider).await {
        Ok(c) => c,
        Err(IdeviceError::DeviceNotFound) => {
            return PairOutcome::NotConnected(format!("USB iPhone {udid} disconnected"));
        }
        Err(IdeviceError::PasswordProtected | IdeviceError::DeviceLocked) => {
            return PairOutcome::Locked;
        }
        Err(e) => {
            log::warn!("ios_cd {udid}: LockdownClient::connect for pairing failed: {e}");
            return PairOutcome::Failed(format!("lockdown connect failed: {e}"));
        }
    };

    let host_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    log::info!("ios_cd {udid}: requesting Trust pairing via LockdownClient::pair");
    let pair_res = tokio::time::timeout(
        PAIRING_TIMEOUT,
        lockdown.pair(host_id, system_buid, Some(HOST_NAME)),
    )
    .await;

    let pairing_file = match pair_res {
        Ok(Ok(pf)) => pf,
        Ok(Err(IdeviceError::UserDeniedPairing)) => {
            log::info!("ios_cd {udid}: user denied pairing trust");
            return PairOutcome::Denied;
        }
        Ok(Err(IdeviceError::PasswordProtected | IdeviceError::DeviceLocked)) => {
            log::info!("ios_cd {udid}: device locked during pairing");
            return PairOutcome::Locked;
        }
        Ok(Err(IdeviceError::PairingDialogResponsePending)) | Err(_) => {
            log::info!("ios_cd {udid}: pairing trust dialog still pending");
            return PairOutcome::Pending;
        }
        Ok(Err(IdeviceError::DeviceNotFound)) => {
            return PairOutcome::NotConnected(format!("USB iPhone {udid} disconnected"));
        }
        Ok(Err(e)) => {
            log::warn!("ios_cd {udid}: LockdownClient::pair failed: {e}");
            return PairOutcome::Failed(format!("pairing failed: {e}"));
        }
    };

    let raw_bytes = match pairing_file.serialize() {
        Ok(b) => b,
        Err(e) => {
            log::warn!("ios_cd {udid}: failed to serialize pairing record: {e}");
            return PairOutcome::Failed(format!("serialize pair record failed: {e}"));
        }
    };

    match connect_usbmuxd().await {
        Ok(mut mux) => match mux.save_pair_record(udid, raw_bytes).await {
            Ok(()) => {
                log::info!("ios_cd {udid}: saved pair record in usbmuxd");
                PairOutcome::Paired
            }
            Err(e) => {
                log::warn!("ios_cd {udid}: usbmuxd save_pair_record failed: {e}");
                PairOutcome::Failed(format!("save_pair_record failed: {e}"))
            }
        },
        Err(e) => {
            log::warn!("ios_cd {udid}: usbmuxd connect for save_pair_record failed: {e}");
            PairOutcome::Failed(format!("usbmuxd connect failed: {e}"))
        }
    }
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
        Ok(Err(IdeviceError::PasswordProtected | IdeviceError::DeviceLocked)) => {
            DevModeStatus::Locked
        }
        Ok(Err(IdeviceError::DeviceNotFound)) => {
            DevModeStatus::NotConnected(format!("USB iPhone {} disconnected", provider.udid))
        }
        Ok(Err(e)) => {
            log::warn!(
                "ios_cd {}: AMFI get_developer_mode_status failed: {e}",
                provider.udid
            );
            DevModeStatus::Failed(format!("AMFI status check failed: {e}"))
        }
        Err(_) => {
            log::warn!(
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
#[allow(dead_code)] // Wired by Phase 3a IosCoreDeviceDriver.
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
            log::info!("ios_cd {udid}: revealed Developer Mode switch in iOS Settings");
            Ok(())
        }
        Ok(Err(IdeviceError::PasswordProtected | IdeviceError::DeviceLocked)) => {
            Err(PairOutcome::Locked)
        }
        Ok(Err(IdeviceError::DeviceNotFound)) => Err(PairOutcome::NotConnected(format!(
            "USB iPhone {udid} disconnected"
        ))),
        Ok(Err(e)) => {
            log::warn!("ios_cd {udid}: AMFI reveal_developer_mode_option_in_ui failed: {e}");
            Err(PairOutcome::Failed(format!(
                "reveal Developer Mode failed: {e}"
            )))
        }
        Err(_) => {
            log::warn!("ios_cd {udid}: AMFI reveal_developer_mode_option_in_ui timed out");
            Err(PairOutcome::Failed(
                "reveal Developer Mode timed out".into(),
            ))
        }
    }
}
