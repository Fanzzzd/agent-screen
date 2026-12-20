//! Extended Win32 `PostMessageW` gestures, guarded `SendInput` foreground loans,
//! UIPI integrity-level inspection, and Windows protected-process detection.
//!
//! Foreground `SendInput` operations require a [`LoanPermit`] token minted by the
//! core authorization layer after `InputQueue` and `Autonomy Mode` checks pass.
//! Every loan restores the original foreground window and cursor position via an
//! RAII guard even when an operation fails.

use crate::win::ccd::ScreenRect;
use crate::win::windows::{KeyChord, MouseButton, WindowError};
use agent_screen_model::user_activity::Hands;
use parking_lot::{Condvar, Mutex};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Built-in Windows protected executables that agents may never act on without
/// explicit user approval (unless `unrestricted` is enabled).
pub const WINDOWS_PROTECTED_EXECUTABLES: &[&str] = &[
    "consent.exe",
    "credentialuibroker.exe",
    "lockapp.exe",
    "logonui.exe",
    "systemsettings.exe",
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
    "enpass.exe",
    "lastpass.exe",
    "dashlane.exe",
    "protonpass.exe",
    "keeperpasswordmanager.exe",
];

/// Broadcast cancellation signal used to interrupt in-flight foreground loans
/// (such as long `hold_key` durations) immediately upon user Takeover,
/// physical input, Stop Autonomy, or display teardown.
#[derive(Clone, Default)]
pub struct LoanCancel {
    state: Arc<(Mutex<u64>, Condvar)>,
}

impl std::fmt::Debug for LoanCancel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoanCancel")
            .field("generation", &self.snapshot())
            .finish()
    }
}

impl LoanCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> u64 {
        *self.state.0.lock()
    }

    pub fn trigger(&self) {
        let (lock, cvar) = &*self.state;
        let mut epoch = lock.lock();
        *epoch = epoch.wrapping_add(1);
        cvar.notify_all();
    }

    pub fn is_triggered_since(&self, since: u64) -> bool {
        *self.state.0.lock() != since
    }

    /// Wait up to `duration` unless `trigger()` advances the generation beyond `since`.
    /// Returns `true` if interrupted by cancellation, `false` if the full duration elapsed.
    pub fn wait_or_cancel(&self, since: u64, duration: Duration) -> bool {
        let (lock, cvar) = &*self.state;
        let deadline = Instant::now() + duration;
        let mut epoch = lock.lock();
        while *epoch == since {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let _ = cvar.wait_until(&mut epoch, deadline);
        }
        true
    }
}

/// Capability token proving the core Input Queue and Autonomy Mode authorized
/// a foreground `SendInput` loan.
#[derive(Debug)]
pub struct LoanPermit {
    request_id: u64,
    cancel: Option<(LoanCancel, u64)>,
}

impl LoanPermit {
    /// Mint a loan permit after authorization checks pass in `core`.
    pub fn new_authorized(request_id: u64) -> Self {
        Self {
            request_id,
            cancel: None,
        }
    }

    /// Mint a loan permit bound to `cancel` so Takeover or Stop Autonomy can
    /// interrupt in-flight foreground holds immediately.
    pub fn new_authorized_with_cancel(request_id: u64, cancel: LoanCancel) -> Self {
        let since = cancel.snapshot();
        Self {
            request_id,
            cancel: Some((cancel, since)),
        }
    }

    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|(cancel, since)| cancel.is_triggered_since(*since))
    }

    /// Sleep up to `duration`, waking immediately if the loan is cancelled.
    /// Returns `true` if cancelled before `duration` elapsed.
    pub fn wait_or_cancel(&self, duration: Duration) -> bool {
        if let Some((cancel, since)) = &self.cancel {
            cancel.wait_or_cancel(*since, duration)
        } else {
            if !duration.is_zero() {
                std::thread::sleep(duration);
            }
            false
        }
    }
}

/// Whether `image_name` (full path or executable name) matches a built-in or
/// user-configured protected Windows executable (case-insensitive).
pub fn is_protected_process_name(image_name: &str, extra_protected: &BTreeSet<String>) -> bool {
    let trimmed = image_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let file_name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    if WINDOWS_PROTECTED_EXECUTABLES.contains(&file_name.as_str()) {
        return true;
    }
    let stem = file_name.strip_suffix(".exe").unwrap_or(&file_name);
    extra_protected.iter().any(|entry| {
        let lower = entry.trim().to_ascii_lowercase();
        let entry_file = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
        let entry_stem = entry_file.strip_suffix(".exe").unwrap_or(entry_file);
        entry_file == file_name || (!stem.is_empty() && entry_stem == stem)
    })
}

/// Normalize a virtual-screen pixel coordinate `(x, y)` into `[0, 65535]` for
/// `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`).
pub fn virtual_desktop_abs(x: i32, y: i32, desktop: ScreenRect) -> Option<(i32, i32)> {
    if desktop.width == 0 || desktop.height == 0 {
        return None;
    }
    let map_axis = |coord: i32, origin: i32, span: u32| -> i32 {
        if span <= 1 {
            return 0;
        }
        let max_coord = i64::from(origin) + i64::from(span) - 1;
        let clamped = i64::from(coord).clamp(i64::from(origin), max_coord);
        let rel = clamped - i64::from(origin);
        let denom = i64::from(span) - 1;
        let scaled = (rel * 65_535 + denom / 2) / denom;
        i32::try_from(scaled.clamp(0, 65_535)).unwrap_or(0)
    };
    Some((
        map_axis(x, desktop.x, desktop.width),
        map_axis(y, desktop.y, desktop.height),
    ))
}

/// Convert a scroll delta (lines/ticks) into Win32 `WHEEL_DELTA` (120) units,
/// clamped cleanly to `i16`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped finite wheel delta fits in i16"
)]
pub fn wheel_delta_units(delta: f64) -> i16 {
    if !delta.is_finite() || delta == 0.0 {
        return 0;
    }
    let raw = (delta * 120.0).round();
    let clamped = raw.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
    if clamped == 0 {
        if delta.is_sign_positive() { 1 } else { -1 }
    } else {
        clamped
    }
}

/// Interpolate `(x, y)` steps for a drag path from `(from_x, from_y)` to `(to_x, to_y)`.
pub fn drag_waypoints(
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    steps: u32,
) -> Vec<(i32, i32)> {
    let steps = steps.max(1);
    let mut out = Vec::with_capacity(usize::try_from(steps).unwrap_or(1));
    let fx = i64::from(from_x);
    let fy = i64::from(from_y);
    let dx = i64::from(to_x) - fx;
    let dy = i64::from(to_y) - fy;
    let total = i64::from(steps);
    for step in 1..=total {
        let x = i32::try_from(fx + (dx * step + total / 2) / total).unwrap_or(to_x);
        let y = i32::try_from(fy + (dy * step + total / 2) / total).unwrap_or(to_y);
        out.push((x, y));
    }
    out
}

/// Convert UTF-8 text into UTF-16 code units for `SendInput(KEYEVENTF_UNICODE)`.
pub fn encode_unicode_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Map a modifier name (e.g. `"ctrl"`, `"shift"`, `"alt"`, `"win"`) to its Win32 virtual key.
pub fn parse_modifier_vk(name: &str) -> Option<u16> {
    match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(0x11),
        "shift" => Some(0x10),
        "alt" | "option" => Some(0x12),
        "win" | "super" | "meta" | "cmd" | "command" => Some(0x5B),
        _ => None,
    }
}

/// Post a background `WM_MOUSEMOVE` to `hwnd` at screen coordinates `(screen_x, screen_y)`.
pub fn post_move_screen(hwnd: u64, screen_x: i32, screen_y: i32) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::post_move_screen(hwnd, screen_x, screen_y)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, screen_x, screen_y);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Post a background mouse button press or release (`WM_*BUTTONDOWN` / `WM_*BUTTONUP`)
/// to `hwnd` at screen coordinates `(screen_x, screen_y)`.
pub fn post_mouse_button_screen(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    down: bool,
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::post_mouse_button_screen(hwnd, screen_x, screen_y, button, down)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, screen_x, screen_y, button, down);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Post background scroll events (`WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL`) to `hwnd`.
pub fn post_scroll_screen(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    delta_x: f64,
    delta_y: f64,
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::post_scroll_screen(hwnd, screen_x, screen_y, delta_x, delta_y)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, screen_x, screen_y, delta_x, delta_y);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Post a background drag (`WM_LBUTTONDOWN` -> interpolated `WM_MOUSEMOVE` -> `WM_LBUTTONUP`).
pub fn post_drag_screen(
    hwnd: u64,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::post_drag_screen(hwnd, from_x, from_y, to_x, to_y)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, from_x, from_y, to_x, to_y);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Execute a guarded foreground `SendInput` click (requires an authorized [`LoanPermit`]).
pub fn send_input_click(
    permit: &LoanPermit,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    count: u8,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_click(
            permit,
            hwnd,
            screen_x,
            screen_y,
            button,
            count,
            modifier_vks,
        )
    }
    #[cfg(not(windows))]
    {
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
}

/// Execute a guarded foreground `SendInput` drag (requires an authorized [`LoanPermit`]).
pub fn send_input_drag(
    permit: &LoanPermit,
    hwnd: u64,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_drag(permit, hwnd, from_x, from_y, to_x, to_y, modifier_vks)
    }
    #[cfg(not(windows))]
    {
        let _ = (permit, hwnd, from_x, from_y, to_x, to_y, modifier_vks);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Execute a guarded foreground `SendInput` scroll.
pub fn send_input_scroll(
    permit: &LoanPermit,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    delta_x: f64,
    delta_y: f64,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_scroll(
            permit,
            hwnd,
            screen_x,
            screen_y,
            delta_x,
            delta_y,
            modifier_vks,
        )
    }
    #[cfg(not(windows))]
    {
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
}

/// Execute a guarded foreground `SendInput` Unicode text burst.
pub fn send_input_text(permit: &LoanPermit, hwnd: u64, text: &str) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_text(permit, hwnd, text)
    }
    #[cfg(not(windows))]
    {
        let _ = (permit, hwnd, text);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Execute a guarded foreground `SendInput` key chord.
pub fn send_input_key_chord(
    permit: &LoanPermit,
    hwnd: u64,
    chord: &KeyChord,
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_key_chord(permit, hwnd, chord)
    }
    #[cfg(not(windows))]
    {
        let _ = (permit, hwnd, chord);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Hold a key chord down for `duration` via guarded foreground `SendInput`,
/// releasing the held keys via RAII even if an error or unwind occurs.
pub fn send_input_hold_key(
    permit: &LoanPermit,
    hwnd: u64,
    chord: &KeyChord,
    duration: Duration,
) -> Result<(), WindowError> {
    #[cfg(windows)]
    {
        win_impl::send_input_hold_key(permit, hwnd, chord, duration)
    }
    #[cfg(not(windows))]
    {
        let _ = (permit, hwnd, chord, duration);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Return whether `pid` runs at a strictly higher Windows integrity level than the
/// current process (UIPI prevents non-elevated input/UIA from reaching elevated apps).
pub fn is_process_elevated(pid: u32) -> Result<bool, WindowError> {
    #[cfg(windows)]
    {
        win_impl::is_process_elevated(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Ok(false)
    }
}

/// Look up the executable image path/name of `pid` (used for Windows protected-app checks).
pub fn process_image_name(pid: u32) -> Option<String> {
    #[cfg(windows)]
    {
        win_impl::process_image_name(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// Snapshot of current physical user activity plus the monotonic OS last-input
/// timestamp (when available) so new input is detected even if idle time grows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserHandsSnapshot {
    pub hands: Hands,
    pub last_input_stamp: Option<u64>,
}

/// Snapshot current physical user activity (`idle_ms`, mouse buttons, keys, and
/// `LASTINPUTINFO.dwTime` stamp) for Autonomy Mode (`Auto` / `YOLO`) checks.
pub fn probe_user_hands(unrestricted: bool) -> UserHandsSnapshot {
    #[cfg(windows)]
    {
        win_impl::probe_user_hands(unrestricted)
    }
    #[cfg(not(windows))]
    {
        UserHandsSnapshot {
            hands: Hands {
                unrestricted,
                ..Hands::default()
            },
            last_input_stamp: None,
        }
    }
}

#[cfg(windows)]
#[path = "input_win.rs"]
mod win_impl;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_desktop_abs_maps_negative_multi_monitor_bounds() {
        let desktop = ScreenRect::new(-1920, -1080, 4480, 2520);
        assert_eq!(virtual_desktop_abs(-1920, -1080, desktop), Some((0, 0)));
        assert_eq!(
            virtual_desktop_abs(-1920 + 4479, -1080 + 2519, desktop),
            Some((65_535, 65_535))
        );
        // Clamps out-of-bounds points safely.
        assert_eq!(virtual_desktop_abs(-5000, 9999, desktop), Some((0, 65_535)));
        // Rejects empty desktops.
        assert_eq!(
            virtual_desktop_abs(0, 0, ScreenRect::new(0, 0, 0, 1080)),
            None
        );
    }

    #[test]
    fn protected_process_detection_is_case_insensitive_and_honors_user_list() {
        let mut extra = BTreeSet::new();
        extra.insert("MyVault.exe".to_string());

        assert!(is_protected_process_name(
            r"C:\Windows\System32\Consent.exe",
            &extra
        ));
        assert!(is_protected_process_name("1Password.exe", &extra));
        assert!(is_protected_process_name(
            r"C:\Program Files\Vault\myvault.exe",
            &extra
        ));
        assert!(!is_protected_process_name(
            r"C:\Windows\System32\notepad.exe",
            &extra
        ));
    }

    #[test]
    fn wheel_delta_and_drag_waypoints_and_utf16_encoding() {
        assert_eq!(wheel_delta_units(0.0), 0);
        assert_eq!(wheel_delta_units(1.0), 120);
        assert_eq!(wheel_delta_units(-3.0), -360);
        assert_eq!(wheel_delta_units(0.001), 1);
        assert_eq!(wheel_delta_units(-0.001), -1);

        let pts = drag_waypoints(10, 20, 90, 100, 4);
        assert_eq!(pts, vec![(30, 40), (50, 60), (70, 80), (90, 100)]);

        // Emoji requires a UTF-16 surrogate pair.
        assert_eq!(encode_unicode_units("A😀").len(), 3);
        assert_eq!(parse_modifier_vk("ctrl"), Some(0x11));
        assert_eq!(parse_modifier_vk("unknown"), None);
    }
}
