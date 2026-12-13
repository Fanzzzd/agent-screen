//! SHA-384-verified `27B52` Cryptex1 DDI acquisition, legacy `mobile_image_mounter`
//! unmount, Apple TSS signing, and `cryptexd::install` mount (Fable §2c + Phase 1).

mod cache_detect;
mod cryptexd;
mod download;
mod mount;

pub(crate) use cache_detect::{ddi_cache_dir, detect_local_xcode_ddi, detect_system_proxy};
pub(crate) use cryptexd::inspect_installed_ddi;
pub(crate) use mount::{clear_remount_guard, ensure_ddi_mounted};

use agent_screen_model::ios_coredevice::{CdFailure, DdiSource, InstalledDdi, parse_tss_rejection};
use idevice::IdeviceError;
use idevice::services::cryptexd::CryptexdError;
use std::path::PathBuf;

/// Error returned by DDI inspection / mounting operations, preserving recoverable
/// device states (`Locked`, `DeveloperModeOff`) separately from terminal `CdFailure`s.
#[derive(Clone, Debug)]
pub(crate) enum DdiOpError {
    Locked,
    DeveloperModeOff,
    Failure(CdFailure),
}

impl DdiOpError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Locked => "iPhone is locked; unlock it and try again".into(),
            Self::DeveloperModeOff => "Developer Mode is turned off on this iPhone".into(),
            Self::Failure(f) => f.summary_en(),
        }
    }
}

/// Summary of a completed `ensure_ddi_mounted` run.
#[derive(Clone, Debug)]
pub(crate) struct MountReport {
    pub before: InstalledDdi,
    pub installed_version: String,
    pub source: Option<DdiSource>,
    pub ddi_dir: Option<PathBuf>,
    pub replaced_old: bool,
    /// True whenever a new DDI was installed during this call (caller MUST open a fresh tunnel!).
    pub installed_fresh: bool,
    pub install_ms: u128,
}

fn map_device_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => DdiOpError::Locked,
        IdeviceError::DeveloperModeNotEnabled => DdiOpError::DeveloperModeOff,
        IdeviceError::Cryptexd(CryptexdError::RoutineFailed { routine, detail }) => {
            DdiOpError::Failure(CdFailure::DdiInstall { routine, detail })
        }
        IdeviceError::Socket(e) => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("device socket I/O failed: {e}"),
        }),
        IdeviceError::DeviceNotFound => DdiOpError::Failure(CdFailure::UsbLost {
            detail: "USB iPhone disconnected".into(),
        }),
        IdeviceError::Usbmuxd(e) => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("usbmuxd error: {e}"),
        }),
        other => DdiOpError::Failure(CdFailure::DdiInstall {
            routine: "cryptexd".into(),
            detail: other.to_string(),
        }),
    }
}

fn map_tss_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::Http(msg) => DdiOpError::Failure(CdFailure::TssOffline { detail: msg }),
        IdeviceError::Socket(e) => DdiOpError::Failure(CdFailure::TssOffline {
            detail: format!("network error contacting gs.apple.com: {e}"),
        }),
        IdeviceError::Timeout => DdiOpError::Failure(CdFailure::TssOffline {
            detail: "timed out contacting gs.apple.com".into(),
        }),
        IdeviceError::UnexpectedResponse(msg) => {
            if let Some((status, message)) = parse_tss_rejection(&msg) {
                DdiOpError::Failure(CdFailure::TssRejected { status, message })
            } else {
                DdiOpError::Failure(CdFailure::TssRejected {
                    status: "unknown".into(),
                    message: msg,
                })
            }
        }
        other => DdiOpError::Failure(CdFailure::TssOffline {
            detail: other.to_string(),
        }),
    }
}
