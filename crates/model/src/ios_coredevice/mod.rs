//! Pure domain rules for iOS 27+ `CoreDevice` control: DDI pin table and version
//! ordering, DDI acquisition decision tree, remount loop guard, session stage
//! machine, HID coordinate transforms, and macOS `scutil --proxy` parsing.
//! Nothing here touches the OS.

mod ddi;
mod hid;
mod net_parse;
mod stage;

pub use self::ddi::{
    BuildVersion, CryptexVersion, DDI_27B52_FILES, DDI_BUILD, DDI_COMMIT, DDI_CRYPTEX_IDENTIFIER,
    DDI_CRYPTEX_VERSION, DDI_REMOTE_DIR, DDI_REPO, DDI_TOTAL_BYTES, DdiAvailability, DdiSource,
    DdiStep, InstalledDdi, LEASE_IDLE_TIMEOUT, MIN_DDI_BUILD, MIN_DDI_CRYPTEX_VERSION,
    PinnedDdiFile, REMOUNT_GUARD_MAX_REPLACEMENTS, REMOUNT_GUARD_WINDOW, REQUIRED_RSD_SERVICES,
    choose_ddi_source, ddi_download_urls, decide_ddi, is_ddi_version_acceptable,
    is_ios_27_or_later, missing_required_services,
};
pub use self::hid::{ScreenOrientation, UsbChange, ascii_hid_usage, hid_point, usb_change};
pub use self::net_parse::{ProxyKind, SystemProxy, parse_scutil_proxy, parse_tss_rejection};
pub use self::stage::{
    CdFacts, CdFailure, CdStage, DdiProgress, RemountGuard, RemountVerdict, next_stage,
};
