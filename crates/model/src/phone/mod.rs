//! Connected phone screens: discovery metadata, session ownership, access
//! approval under Autonomy Mode, Takeover, coordinate mapping, and key/gesture
//! rules. Nothing here touches the OS.
//!
//! This file holds phone identity: ids, platforms, routes and discovery
//! info. Each other concept lives in its own submodule, re-exported here so
//! callers keep using `phone::...` paths.

use alloc::string::String;
mod access;
mod adb;
mod attachment;
mod keys;
mod registry;
mod session;
mod simulator;
#[cfg(test)]
mod test_support;
mod viewer_geom;

pub use self::access::{AccessDecision, PhoneAccessRequest, PhoneCard, decide_access};
pub use self::adb::{
    AdbSource, AndroidLaunch, AndroidSetupKind, adb_ascii_chunks, adb_escape_ascii,
    adb_resolution_warning, adb_server_version_mismatch_line, android_launch_target,
    classify_android_setup, is_adb_not_connected_error, is_adb_transport_error,
    is_app_bundle_exe_path, select_adb_candidate, sh_single_quote,
};
pub use self::attachment::{AttachAttempt, UsbAttachError};
pub use self::keys::PhoneKey;
pub use self::registry::Phones;
pub use self::registry::owner_matches;
pub use self::session::{PhonePointer, PhoneSession, choose, hidden_duplicates, mirrored_usb};
pub use self::simulator::{
    BootedSimulator, SimulatorWindowLookup, lookup_simulator_window,
    lookup_simulator_window_for_device, select_simulator_window, simulator_runtime_matches,
    simulator_title_matches, simulator_title_matches_os,
};
pub use self::viewer_geom::{
    MAX_FRAME_PADDING, PointerAction, ScrollDirection, UNKNOWN_SCREEN, ViewerGesture,
    ViewerPointer, classify_gesture, map_viewer_point, viewer_wda_swipe_duration_ms, visible_frame,
    wda_point_scale,
};
pub use crate::wda::{
    MJPEG_PEEK_DIM, MJPEG_VIEWER_DIM, MjpegAction, TunnelRecord, allow_shared_wda_port,
    is_leftover_tunnel, mjpeg_action, mjpeg_max_dim, parse_tunnel_ledger, wda_type_timeout,
};

/// Canonical identifier for a connected phone or mobile simulator.
pub type PhoneId = String;

/// First display handle a phone gets. Agents address a phone
/// by a `display_id` like any display; CoreGraphics display ids are small
/// counters or vendor hashes, and a real display with the same id still
/// wins at the control seam.
pub const PHONE_HANDLE_BASE: u32 = 0x7E00_0000;
pub(crate) const PHONE_HANDLE_SPAN: u32 = 0x0100_0000;

/// Whether `handle` lies in the range phone handles are drawn from.
pub fn is_phone_handle(handle: u32) -> bool {
    (PHONE_HANDLE_BASE..PHONE_HANDLE_BASE + PHONE_HANDLE_SPAN).contains(&handle)
}

/// The four supported phone connection backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhonePlatform {
    /// Android physical device (USB/wireless) or Android Emulator via ADB.
    Android,
    /// Physical iPhone/iPad connected over USB via `WebDriverAgent` / `XCUITest`.
    IosUsb,
    /// iPhone controlled through macOS iPhone Mirroring (`com.apple.ScreenContinuity`).
    IphoneMirroring,
    /// Xcode iOS Simulator via `xcrun simctl` + `Simulator.app`.
    IosSimulator,
}

impl PhonePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::IosUsb => "ios_usb",
            Self::IphoneMirroring => "iphone_mirroring",
            Self::IosSimulator => "ios_simulator",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "android" | "adb" => Some(Self::Android),
            "ios_usb" | "ios-usb" | "wda" | "iphone_usb" | "iphone-usb" => Some(Self::IosUsb),
            "iphone_mirroring" | "iphone-mirroring" | "mirroring" | "mirror" => {
                Some(Self::IphoneMirroring)
            }
            "ios_simulator" | "ios-simulator" | "simulator" | "sim" | "simctl" => {
                Some(Self::IosSimulator)
            }
            _ => None,
        }
    }

    pub fn display_name_en(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::IosUsb => "iPhone (USB)",
            Self::IphoneMirroring => "iPhone Mirroring",
            Self::IosSimulator => "iOS Simulator",
        }
    }

    pub fn display_name_zh(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::IosUsb => "iPhone (USB)",
            Self::IphoneMirroring => "iPhone 镜像",
            Self::IosSimulator => "iOS 模拟器",
        }
    }

    pub fn is_ios(self) -> bool {
        matches!(
            self,
            Self::IosUsb | Self::IphoneMirroring | Self::IosSimulator
        )
    }
}

pub fn android_id(serial: &str) -> PhoneId {
    format!("android:{serial}")
}

pub fn ios_usb_id(udid: &str) -> PhoneId {
    format!("ios-usb:{udid}")
}

pub fn iphone_mirroring_id(key: &str) -> PhoneId {
    format!("ios-mirror:{key}")
}

pub fn ios_sim_id(udid: &str) -> PhoneId {
    format!("ios-sim:{udid}")
}

/// Specific transport/backend route selected for a discovered phone.
///
/// Unlike [`PhonePlatform`], which names the user-facing device family and
/// identity prefix (`android:`, `ios-usb:`, `ios-mirror:`, `ios-sim:`),
/// `PhoneRoute` names the exact backend adapter that owns discovery, streaming,
/// capabilities, setup, and input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhoneRoute {
    /// USB, emulator, or wireless ADB discovered directly from ADB.
    Adb,
    /// Saved remote Android endpoint managed by Agent Screen (`host:port`).
    AdbEndpoint,
    /// Physical USB iPhone/iPad running iOS/iPadOS 27+ via `CoreDevice` (`displayservice` + `dtuhidd`).
    IosCoreDevice,
    /// Physical USB iPhone/iPad running iOS 17–26 via `WebDriverAgent` over usbmuxd.
    IosWda,
    /// Saved remote WDA endpoint (`remote://host:port`).
    IosWdaEndpoint,
    /// Physical USB iPhone/iPad not yet paired or unlocked (route not decided yet).
    IosUsbPending,
    /// macOS iPhone Mirroring (`com.apple.ScreenContinuity`).
    IphoneMirroring,
    /// Xcode iOS Simulator (`simctl` + `Simulator.app`).
    IosSimulator,
    /// Synthetic test phone registered via `debugRegisterPhone`.
    Synthetic,
}

impl PhoneRoute {
    pub const ALL: [Self; 9] = [
        Self::Adb,
        Self::AdbEndpoint,
        Self::IosCoreDevice,
        Self::IosWda,
        Self::IosWdaEndpoint,
        Self::IosUsbPending,
        Self::IphoneMirroring,
        Self::IosSimulator,
        Self::Synthetic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adb => "adb",
            Self::AdbEndpoint => "adb_endpoint",
            Self::IosCoreDevice => "ios_coredevice",
            Self::IosWda => "ios_wda",
            Self::IosWdaEndpoint => "ios_wda_endpoint",
            Self::IosUsbPending => "ios_usb_pending",
            Self::IphoneMirroring => "iphone_mirroring",
            Self::IosSimulator => "ios_simulator",
            Self::Synthetic => "synthetic",
        }
    }

    pub fn is_remote(self) -> bool {
        matches!(self, Self::AdbEndpoint | Self::IosWdaEndpoint)
    }

    pub fn platform(self) -> Option<PhonePlatform> {
        match self {
            Self::Adb | Self::AdbEndpoint => Some(PhonePlatform::Android),
            Self::IosCoreDevice | Self::IosWda | Self::IosWdaEndpoint | Self::IosUsbPending => {
                Some(PhonePlatform::IosUsb)
            }
            Self::IphoneMirroring => Some(PhonePlatform::IphoneMirroring),
            Self::IosSimulator => Some(PhonePlatform::IosSimulator),
            Self::Synthetic => None,
        }
    }

    /// Default route for a `(platform, serial)` pair when no explicit `CoreDevice`
    /// or synthetic route is specified.
    pub fn default_for(platform: PhonePlatform, serial: &str) -> Self {
        match platform {
            PhonePlatform::Android => Self::Adb,
            PhonePlatform::IosUsb => {
                if crate::remote_phone::is_remote_ios_serial(serial) {
                    Self::IosWdaEndpoint
                } else {
                    Self::IosWda
                }
            }
            PhonePlatform::IphoneMirroring => Self::IphoneMirroring,
            PhonePlatform::IosSimulator => Self::IosSimulator,
        }
    }
}

/// Static + probed metadata of a discovered phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneInfo {
    pub id: PhoneId,
    pub platform: PhonePlatform,
    pub route: PhoneRoute,
    pub name: String,
    pub serial: String,
    pub os_version: Option<String>,
    /// Screen dimensions in screenshot pixels `(width, height)`.
    pub screen_size: (u32, u32),
    /// Whether the phone is currently ready to accept screenshots and input.
    pub available: bool,
    /// Human/agent explanation when `available` is false or setup is needed.
    pub status_note: Option<String>,
    /// True for real physical devices; false for Android emulators / iOS simulators.
    pub is_physical: bool,
}

impl PhoneInfo {
    /// The screen's size for layout. Before the phone reports one, a
    /// portrait phone's shape, so a Viewer opened that early is not a
    /// square window as wide as it is tall.
    pub fn logical_size(&self) -> (f64, f64) {
        match self.screen_size {
            (w, h) if w > 0 && h > 0 => (f64::from(w), f64::from(h)),
            _ => UNKNOWN_SCREEN,
        }
    }

    pub fn platform_label_en(&self) -> &'static str {
        if self.platform == PhonePlatform::IosUsb && self.route.is_remote() {
            "iPhone (Remote)"
        } else {
            self.platform.display_name_en()
        }
    }

    pub fn platform_label_zh(&self) -> &'static str {
        if self.platform == PhonePlatform::IosUsb && self.route.is_remote() {
            "iPhone（远程）"
        } else {
            self.platform.display_name_zh()
        }
    }
}

#[cfg(test)]
mod tests {
    mod attachment;
    use super::*;

    #[test]
    fn a_phone_of_unknown_size_lays_out_as_a_portrait_phone() {
        let mut info = PhoneInfo {
            id: ios_usb_id("u"),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosCoreDevice,
            name: "iPhone".into(),
            serial: "u".into(),
            os_version: None,
            screen_size: (0, 0),
            available: false,
            status_note: None,
            is_physical: true,
        };
        assert_eq!(info.logical_size(), UNKNOWN_SCREEN);
        info.screen_size = (1290, 0);
        assert_eq!(info.logical_size(), UNKNOWN_SCREEN);
        info.screen_size = (1290, 2796);
        assert_eq!(info.logical_size(), (1290., 2796.));
    }
}
