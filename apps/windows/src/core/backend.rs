//! Platform backend trait abstracting `SudoVDA`, CCD, WGC, and Win32 window calls
//! so `WindowsCore` lifecycle logic (parking, rollback, watchdog heartbeats,
//! authorization, and MCP wire translation) can be exercised end-to-end in tests.

use crate::win::capture::{
    CaptureCapabilities, CaptureError, CapturedFrame, capture_display_rect, probe_capabilities,
};
use crate::win::ccd::{
    ActiveDisplay, CcdError, ScreenRect, query_active_displays, set_display_position,
};
use crate::win::sudovda::{
    AdapterLuid, ProtocolVersion, SudoVdaError, VirtualDisplayAddOut, VirtualDisplayAddParams,
    VirtualDisplayWatchdog, WinGuid, probe_driver,
};
use crate::win::windows::{
    KeyChord, MouseButton, WindowError, WindowInfo, list_windows, place_window_no_activate,
    post_click_screen, post_key_chord, post_text,
};
#[cfg(windows)]
use parking_lot::Mutex;
use std::time::Duration;

/// Host OS operations needed by `WindowsCore`.
pub trait HostBackend: Send + Sync {
    fn probe_driver(&self) -> Result<ProtocolVersion, SudoVdaError>;
    fn add_display(
        &self,
        params: &VirtualDisplayAddParams,
    ) -> Result<VirtualDisplayAddOut, SudoVdaError>;
    fn remove_display(&self, monitor_guid: WinGuid) -> Result<(), SudoVdaError>;
    fn ping_driver(&self) -> Result<(), SudoVdaError>;
    fn watchdog_config(&self) -> Result<VirtualDisplayWatchdog, SudoVdaError>;
    fn query_active_displays(&self) -> Result<Vec<ActiveDisplay>, CcdError>;
    fn set_display_position(
        &self,
        adapter_luid: AdapterLuid,
        target_id: u32,
        x: i32,
        y: i32,
    ) -> Result<(), CcdError>;
    fn list_windows(&self) -> Result<Vec<WindowInfo>, WindowError>;
    fn place_window_no_activate(&self, hwnd: u64, target: ScreenRect) -> Result<(), WindowError>;
    fn post_click_screen(
        &self,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        count: u8,
    ) -> Result<(), WindowError>;
    fn post_text(&self, hwnd: u64, text: &str) -> Result<(), WindowError>;
    fn post_key_chord(&self, hwnd: u64, chord: &KeyChord) -> Result<(), WindowError>;
    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError>;
    fn capture_capabilities(&self) -> CaptureCapabilities;

    /// Delay between CCD discovery polls after `add_display`.
    fn ccd_poll_interval(&self) -> Duration {
        Duration::from_millis(100)
    }

    /// Maximum number of CCD discovery polls after `add_display`.
    fn ccd_poll_attempts(&self) -> usize {
        20
    }

    /// Delay between consecutive frame polls while settling after an action.
    fn settle_poll_interval(&self) -> Duration {
        Duration::from_millis(60)
    }

    /// Maximum number of frame polls while waiting for the display to stop changing.
    fn settle_max_polls(&self) -> usize {
        6
    }
}

/// Live Windows OS backend backed by `SudoVDA`, CCD, WGC, and Win32 APIs.
///
/// Keeps a single open `SudoVdaDevice` handle while displays are live so the
/// watchdog heartbeat and display add/remove IOCTLs share the same driver handle.
pub struct LiveWindowsBackend {
    #[cfg(windows)]
    driver: Mutex<Option<crate::win::sudovda::SudoVdaDevice>>,
}

impl Default for LiveWindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveWindowsBackend {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            driver: Mutex::new(None),
        }
    }

    #[cfg(windows)]
    fn with_driver<T>(
        &self,
        op: impl FnOnce(&crate::win::sudovda::SudoVdaDevice) -> Result<T, SudoVdaError>,
    ) -> Result<T, SudoVdaError> {
        let mut slot = self.driver.lock();
        if slot.is_none() {
            *slot = Some(crate::win::sudovda::SudoVdaDevice::open()?);
        }
        let res = match slot.as_ref() {
            Some(dev) => op(dev),
            None => Err(SudoVdaError::DriverUnavailable),
        };
        if res.is_err() {
            // Reset broken handle so a subsequent retry re-opens the interface cleanly.
            *slot = None;
        }
        res
    }
}

impl HostBackend for LiveWindowsBackend {
    fn probe_driver(&self) -> Result<ProtocolVersion, SudoVdaError> {
        probe_driver()
    }

    fn add_display(
        &self,
        params: &VirtualDisplayAddParams,
    ) -> Result<VirtualDisplayAddOut, SudoVdaError> {
        #[cfg(windows)]
        {
            self.with_driver(|dev| dev.add_display(params))
        }
        #[cfg(not(windows))]
        {
            let _ = params;
            Err(SudoVdaError::UnsupportedPlatform)
        }
    }

    fn remove_display(&self, monitor_guid: WinGuid) -> Result<(), SudoVdaError> {
        #[cfg(windows)]
        {
            self.with_driver(|dev| dev.remove_display(monitor_guid))
        }
        #[cfg(not(windows))]
        {
            let _ = monitor_guid;
            Err(SudoVdaError::UnsupportedPlatform)
        }
    }

    fn ping_driver(&self) -> Result<(), SudoVdaError> {
        #[cfg(windows)]
        {
            self.with_driver(crate::win::sudovda::SudoVdaDevice::ping)
        }
        #[cfg(not(windows))]
        {
            Err(SudoVdaError::UnsupportedPlatform)
        }
    }

    fn watchdog_config(&self) -> Result<VirtualDisplayWatchdog, SudoVdaError> {
        #[cfg(windows)]
        {
            self.with_driver(crate::win::sudovda::SudoVdaDevice::watchdog)
        }
        #[cfg(not(windows))]
        {
            Err(SudoVdaError::UnsupportedPlatform)
        }
    }

    fn query_active_displays(&self) -> Result<Vec<ActiveDisplay>, CcdError> {
        query_active_displays()
    }

    fn set_display_position(
        &self,
        adapter_luid: AdapterLuid,
        target_id: u32,
        x: i32,
        y: i32,
    ) -> Result<(), CcdError> {
        set_display_position(adapter_luid, target_id, x, y)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, WindowError> {
        list_windows()
    }

    fn place_window_no_activate(&self, hwnd: u64, target: ScreenRect) -> Result<(), WindowError> {
        place_window_no_activate(hwnd, target)
    }

    fn post_click_screen(
        &self,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        count: u8,
    ) -> Result<(), WindowError> {
        post_click_screen(hwnd, screen_x, screen_y, button, count)
    }

    fn post_text(&self, hwnd: u64, text: &str) -> Result<(), WindowError> {
        post_text(hwnd, text)
    }

    fn post_key_chord(&self, hwnd: u64, chord: &KeyChord) -> Result<(), WindowError> {
        post_key_chord(hwnd, chord)
    }

    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError> {
        capture_display_rect(bounds, Duration::from_secs(3))
    }

    fn capture_capabilities(&self) -> CaptureCapabilities {
        probe_capabilities()
    }
}
