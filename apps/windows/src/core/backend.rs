//! Platform backend trait abstracting `SudoVDA`, CCD, WGC, Win32 input, UIA,
//! and the `WH_MOUSE_LL` cursor guard so `WindowsCore` lifecycle, routing,
//! accessibility, and queue logic can be exercised end-to-end in tests.

use crate::win::background::{
    Began, Gate, PostedInput, Press, cancel_press, held_in, post_input, stop_moves,
};
use crate::win::capture::{
    CaptureCapabilities, CaptureError, CapturedFrame, capture_display_rect, probe_capabilities,
};
use crate::win::ccd::{
    ActiveDisplay, CcdError, ScreenRect, query_active_displays, set_display_position,
};
use crate::win::cursor_guard::WindowsCursorGuard;
use crate::win::input::{
    DragPath, Loan, LoanPermit, UserHandsSnapshot, is_process_elevated, probe_user_hands,
    process_image_name, send_input_click, send_input_drag, send_input_hold_key,
    send_input_key_chord, send_input_scroll, send_input_text,
};
use crate::win::sudovda::{
    AdapterLuid, ProtocolVersion, SudoVdaError, VirtualDisplayAddOut, VirtualDisplayAddParams,
    VirtualDisplayWatchdog, WinGuid, probe_driver,
};
use crate::win::uia::{
    Start, UiaAction, UiaActionOutcome, UiaError, UiaTreeRead, perform_uia_action,
    read_window_uia_tree,
};
use crate::win::windows::{
    KeyChord, MouseButton, Placement, WindowError, WindowInfo, inspect_window, is_moving,
    list_windows, place_window_no_activate, return_window,
};
use agent_screen_model::cursor_guard::GuardLayout;
use agent_screen_model::user_activity::Hands;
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
    /// Whether a `Queued` move of `hwnd` has yet to finish.
    fn is_moving(&self, hwnd: u64) -> bool;
    /// A window that doesn't respond stays where it is.
    fn place_window_no_activate(
        &self,
        hwnd: u64,
        target: ScreenRect,
    ) -> Result<Placement, WindowError>;
    /// Read one window in any state, including hidden, cloaked and minimized
    /// ones that `list_windows` leaves out. A minimized window reports the
    /// bounds it restores to.
    fn inspect_window(&self, hwnd: u64) -> Option<WindowInfo>;
    /// Set the bounds `hwnd` shows or restores to, and keep it hidden or minimized.
    /// A window that doesn't respond moves once it does.
    fn return_window(&self, hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError>;
    /// Post `input` to `hwnd` once `gate` lets it through.
    fn post_input(
        &self,
        hwnd: u64,
        input: &PostedInput<'_>,
        gate: Gate<'_>,
    ) -> Result<(), WindowError>;
    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError>;
    fn capture_capabilities(&self) -> CaptureCapabilities;

    /// The window that now has the control a button pressed on `hwnd` is held on. An app may
    /// move the control to another window meanwhile, as when a panel leaves its dock.
    fn held_in(&self, hwnd: u64, press: Press) -> Option<u64> {
        let _ = (hwnd, press);
        None
    }

    /// Let go of a button held on `hwnd` without a click.
    fn cancel_press(&self, hwnd: u64, press: Press) {
        let _ = (hwnd, press);
    }

    /// Stop the window moves that input to `hwnd` was allowed to make but has yet to start. Once
    /// this returns, a move either counts as begun or never happens.
    fn stop_moves(&self, hwnd: u64) {
        let _ = hwnd;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors Win32 SendInput click parameters plus authorization permit"
    )]
    fn send_input_click(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        count: u8,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        let _ = (
            permit,
            hwnd,
            screen_x,
            screen_y,
            button,
            count,
            modifier_vks,
        );
        Err(WindowError::UnsupportedPlatform)
    }

    fn send_input_drag(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        path: DragPath,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        let _ = (permit, hwnd, path, modifier_vks);
        Err(WindowError::UnsupportedPlatform)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors Win32 SendInput scroll parameters plus authorization permit"
    )]
    fn send_input_scroll(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        delta_x: f64,
        delta_y: f64,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        let _ = (
            permit,
            hwnd,
            screen_x,
            screen_y,
            delta_x,
            delta_y,
            modifier_vks,
        );
        Err(WindowError::UnsupportedPlatform)
    }

    fn send_input_text(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        text: &str,
    ) -> Result<(), WindowError> {
        let _ = (permit, hwnd, text);
        Err(WindowError::UnsupportedPlatform)
    }

    fn send_input_key_chord(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
    ) -> Result<(), WindowError> {
        let _ = (permit, hwnd, chord);
        Err(WindowError::UnsupportedPlatform)
    }

    fn send_input_hold_key(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
        duration: Duration,
    ) -> Result<(), WindowError> {
        let _ = (permit, hwnd, chord, duration);
        Err(WindowError::UnsupportedPlatform)
    }

    fn read_window_uia_tree(&self, hwnd: u64) -> Result<UiaTreeRead, UiaError> {
        let _ = hwnd;
        Err(UiaError::UnsupportedPlatform)
    }

    /// `start` is asked before each step; once it refuses, nothing more happens. It only allows a
    /// press to go out: `began` tells whether it did.
    fn perform_uia_action(
        &self,
        hwnd: u64,
        runtime_id: &[i32],
        action: &UiaAction,
        unrestricted: bool,
        start: Start<'_>,
        began: &Began,
    ) -> Result<UiaActionOutcome, UiaError> {
        let _ = (hwnd, runtime_id, action, unrestricted, start, began);
        Err(UiaError::UnsupportedPlatform)
    }

    fn is_process_elevated(&self, pid: u32) -> Result<bool, WindowError> {
        let _ = pid;
        Ok(false)
    }

    fn process_image_name(&self, pid: u32) -> Option<String> {
        let _ = pid;
        None
    }

    fn probe_user_hands(&self, unrestricted: bool) -> UserHandsSnapshot {
        UserHandsSnapshot {
            hands: Hands {
                unrestricted,
                ..Hands::default()
            },
            last_input_stamp: None,
        }
    }

    fn update_cursor_guard(&self, _layout: GuardLayout) {}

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

/// Live Windows OS backend backed by `SudoVDA`, CCD, WGC, Win32, UIA, and
/// the `WH_MOUSE_LL` cursor guard.
pub struct LiveWindowsBackend {
    #[cfg(windows)]
    driver: Mutex<Option<crate::win::sudovda::SudoVdaDevice>>,
    cursor_guard: WindowsCursorGuard,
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
            cursor_guard: WindowsCursorGuard::new(),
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

impl LiveWindowsBackend {
    fn loan<'a>(&'a self, permit: &'a LoanPermit) -> Loan<'a> {
        Loan {
            permit,
            fence: &self.cursor_guard,
        }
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

    fn place_window_no_activate(
        &self,
        hwnd: u64,
        target: ScreenRect,
    ) -> Result<Placement, WindowError> {
        place_window_no_activate(hwnd, target)
    }

    fn is_moving(&self, hwnd: u64) -> bool {
        is_moving(hwnd)
    }

    fn inspect_window(&self, hwnd: u64) -> Option<WindowInfo> {
        inspect_window(hwnd)
    }

    fn return_window(&self, hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
        return_window(hwnd, target)
    }

    fn post_input(
        &self,
        hwnd: u64,
        input: &PostedInput<'_>,
        gate: Gate<'_>,
    ) -> Result<(), WindowError> {
        post_input(hwnd, input, gate)
    }

    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError> {
        capture_display_rect(bounds, Duration::from_secs(3))
    }

    fn capture_capabilities(&self) -> CaptureCapabilities {
        probe_capabilities()
    }

    fn held_in(&self, hwnd: u64, press: Press) -> Option<u64> {
        held_in(hwnd, press)
    }

    fn cancel_press(&self, hwnd: u64, press: Press) {
        cancel_press(hwnd, press);
    }

    fn stop_moves(&self, hwnd: u64) {
        stop_moves(hwnd);
    }

    fn send_input_click(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        count: u8,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        send_input_click(
            self.loan(permit),
            hwnd,
            screen_x,
            screen_y,
            button,
            count,
            modifier_vks,
        )
    }

    fn send_input_drag(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        path: DragPath,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        send_input_drag(self.loan(permit), hwnd, path, modifier_vks)
    }

    fn send_input_scroll(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        delta_x: f64,
        delta_y: f64,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        send_input_scroll(
            self.loan(permit),
            hwnd,
            screen_x,
            screen_y,
            delta_x,
            delta_y,
            modifier_vks,
        )
    }

    fn send_input_text(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        text: &str,
    ) -> Result<(), WindowError> {
        send_input_text(self.loan(permit), hwnd, text)
    }

    fn send_input_key_chord(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
    ) -> Result<(), WindowError> {
        send_input_key_chord(self.loan(permit), hwnd, chord)
    }

    fn send_input_hold_key(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
        duration: Duration,
    ) -> Result<(), WindowError> {
        send_input_hold_key(self.loan(permit), hwnd, chord, duration)
    }

    fn read_window_uia_tree(&self, hwnd: u64) -> Result<UiaTreeRead, UiaError> {
        read_window_uia_tree(hwnd)
    }

    fn perform_uia_action(
        &self,
        hwnd: u64,
        runtime_id: &[i32],
        action: &UiaAction,
        unrestricted: bool,
        start: Start<'_>,
        began: &Began,
    ) -> Result<UiaActionOutcome, UiaError> {
        perform_uia_action(hwnd, runtime_id, action, unrestricted, start, began)
    }

    fn is_process_elevated(&self, pid: u32) -> Result<bool, WindowError> {
        is_process_elevated(pid)
    }

    fn process_image_name(&self, pid: u32) -> Option<String> {
        process_image_name(pid)
    }

    fn probe_user_hands(&self, unrestricted: bool) -> UserHandsSnapshot {
        probe_user_hands(unrestricted)
    }

    fn update_cursor_guard(&self, layout: GuardLayout) {
        self.cursor_guard.update_layout(layout);
    }
}
