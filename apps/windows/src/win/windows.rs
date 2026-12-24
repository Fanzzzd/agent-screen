//! Win32 window enumeration, non-activating placement, and key names.
//!
//! Core Agent Screen invariant: outside explicit user-approved Input Queue / Takeover,
//! nothing in this module calls `SetCursorPos`, `SendInput`, or `SetForegroundWindow`.
//! Placement uses `SetWindowPos(..., SWP_NOACTIVATE | SWP_NOZORDER)`.

use crate::win::ccd::ScreenRect;
use agent_screen_model::keychord::{self, Keymap, navigates_on};
use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;

/// Top-level Windows window snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// Raw `HWND` encoded as `u64` for wire portability.
    pub hwnd: u64,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub bounds: ScreenRect,
    pub visible: bool,
    pub minimized: bool,
    pub cloaked: bool,
}

/// Mouse button for background window messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Parsed keyboard chord (modifier virtual keys + primary virtual key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub modifiers: Vec<u16>,
    pub key: u16,
}

impl KeyChord {
    /// Whether it may show another view in the app it goes to. A key the
    /// model has no name for may.
    pub fn navigates(&self) -> bool {
        let held = |keys: &[u16]| self.modifiers.iter().any(|vk| keys.contains(vk));
        model_key(self.key).is_none_or(|key| {
            let modifiers = keychord::Modifiers {
                control: held(&[VK_CONTROL, VK_RCONTROL]),
                shift: held(&[VK_SHIFT, VK_RSHIFT]),
                alt: held(&[VK_MENU, VK_RMENU]),
                command: held(&[VK_LWIN, VK_RWIN]),
                function: false,
            };
            navigates_on(keychord::KeyChord { modifiers, ..key }, Keymap::Pc)
        })
    }
}

/// The key `vk` presses, as the model has it.
fn model_key(vk: u16) -> Option<keychord::KeyChord> {
    let name = match vk {
        VK_BACK => "backspace",
        VK_TAB => "tab",
        VK_RETURN => "return",
        VK_SHIFT | VK_RSHIFT => "shift",
        VK_CONTROL | VK_RCONTROL => "ctrl",
        VK_MENU | VK_RMENU => "alt",
        VK_ESCAPE => "escape",
        VK_SPACE => "space",
        VK_PRIOR => "page_up",
        VK_NEXT => "page_down",
        VK_END => "end",
        VK_HOME => "home",
        VK_LEFT => "left",
        VK_UP => "up",
        VK_RIGHT => "right",
        VK_DOWN => "down",
        VK_INSERT => "insert",
        VK_DELETE => "delete",
        0xBD => "minus",
        0xBB => "equal",
        0xDB => "bracketleft",
        0xDD => "bracketright",
        0xDC => "backslash",
        0xBA => "semicolon",
        0xDE => "apostrophe",
        0xBC => "comma",
        0xBE => "period",
        0xBF => "slash",
        0xC0 => "grave",
        _ => {
            // The code of a digit or letter key is its character, in upper case.
            let key = u8::try_from(vk).ok().map(char::from)?;
            let named = key.is_ascii_digit() || key.is_ascii_uppercase();
            let name = named.then(|| key.to_ascii_lowercase().to_string())?;
            return keychord::KeyChord::parse(&name).ok();
        }
    };
    keychord::KeyChord::parse(name).ok()
}

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
pub(crate) const VK_SHIFT: u16 = 0x10;
pub(crate) const VK_CONTROL: u16 = 0x11;
pub(crate) const VK_MENU: u16 = 0x12;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
pub(crate) const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_APPS: u16 = 0x5D;
const VK_DIVIDE: u16 = 0x6F;
const VK_F1: u16 = 0x70;
const VK_RSHIFT: u16 = 0xA1;
const VK_RCONTROL: u16 = 0xA3;
const VK_RMENU: u16 = 0xA5;

/// True for Win32 virtual keys whose `WM_KEYDOWN`/`WM_KEYUP` `LPARAM` must set
/// bit 24 (the extended-key flag).
pub const fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        VK_PRIOR
            | VK_NEXT
            | VK_END
            | VK_HOME
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_INSERT
            | VK_DELETE
            | VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_DIVIDE
            | VK_RCONTROL
            | VK_RMENU
    )
}

/// Build the Win32 `WM_KEYDOWN` / `WM_KEYUP` `LPARAM` preserving scan code,
/// extended-key bit (bit 24), and transition bits (bits 30 and 31 on key-up).
pub fn key_lparam(scan: u8, extended: bool, is_up: bool) -> isize {
    let mut bits = 1usize | (usize::from(scan) << 16);
    if extended {
        bits |= 1usize << 24;
    }
    if is_up {
        bits |= (1usize << 30) | (1usize << 31);
    }
    bits.cast_signed()
}

/// Parse an MCP key specification such as `"Return"`, `"ctrl+c"`, `"shift+Tab"`,
/// or `"F5"` into Win32 virtual key codes.
pub fn parse_key_chord(spec: &str) -> Result<KeyChord, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("key specification cannot be empty".into());
    }
    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(format!("invalid key specification: {spec:?}"));
    }
    let (mod_parts, key_part) = parts.split_at(parts.len() - 1);
    let mut modifiers = Vec::with_capacity(mod_parts.len());
    for m in mod_parts {
        let vk = parse_modifier_vk(m).ok_or_else(|| format!("unknown modifier key {m:?}"))?;
        if !modifiers.contains(&vk) {
            modifiers.push(vk);
        }
    }
    let key = parse_key_vk(key_part[0]).ok_or_else(|| format!("unknown key {:?}", key_part[0]))?;
    Ok(KeyChord { modifiers, key })
}

/// The key code of a modifier as agents name it.
pub fn parse_modifier_vk(token: &str) -> Option<u16> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "lctrl" => Some(VK_CONTROL),
        "rctrl" | "rcontrol" => Some(VK_RCONTROL),
        "alt" | "option" | "lalt" => Some(VK_MENU),
        "ralt" | "altgr" => Some(VK_RMENU),
        "shift" | "lshift" => Some(VK_SHIFT),
        "rshift" => Some(VK_RSHIFT),
        "super" | "meta" | "win" | "windows" | "cmd" | "command" | "lwin" => Some(VK_LWIN),
        "rwin" => Some(VK_RWIN),
        _ => None,
    }
}

fn parse_key_vk(token: &str) -> Option<u16> {
    if let Some(m) = parse_modifier_vk(token) {
        return Some(m);
    }
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "return" | "enter" => return Some(VK_RETURN),
        "escape" | "esc" => return Some(VK_ESCAPE),
        "tab" => return Some(VK_TAB),
        "backspace" | "back" => return Some(VK_BACK),
        "delete" | "del" => return Some(VK_DELETE),
        "insert" | "ins" => return Some(VK_INSERT),
        "space" => return Some(VK_SPACE),
        "home" => return Some(VK_HOME),
        "end" => return Some(VK_END),
        "page_up" | "pageup" | "prior" => return Some(VK_PRIOR),
        "page_down" | "pagedown" | "next" => return Some(VK_NEXT),
        "left" | "arrowleft" => return Some(VK_LEFT),
        "right" | "arrowright" => return Some(VK_RIGHT),
        "up" | "arrowup" => return Some(VK_UP),
        "down" | "arrowdown" => return Some(VK_DOWN),
        _ => {}
    }
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(n) = rest.parse::<u16>()
        && (1..=24).contains(&n)
    {
        return Some(VK_F1 + (n - 1));
    }
    let mut chars = token.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        let upper = ch.to_ascii_uppercase();
        if upper.is_ascii_uppercase() || upper.is_ascii_digit() {
            return Some(u16::from(upper as u8));
        }
        return match ch {
            ' ' => Some(VK_SPACE),
            '-' => Some(0xBD),
            '=' => Some(0xBB),
            '[' => Some(0xDB),
            ']' => Some(0xDD),
            '\\' => Some(0xDC),
            ';' => Some(0xBA),
            '\'' => Some(0xDE),
            ',' => Some(0xBC),
            '.' => Some(0xBE),
            '/' => Some(0xBF),
            '`' => Some(0xC0),
            _ => None,
        };
    }
    None
}

/// True when `window` reliably belongs to `display`: its center lies inside
/// `display` and at least half of its area overlaps `display`.
///
/// This prevents a user window extending a few pixels onto a virtual display
/// from qualifying for agent enumeration, placement, or input.
pub fn window_belongs_to_display(window: ScreenRect, display: ScreenRect) -> bool {
    if window.width == 0 || window.height == 0 || display.width == 0 || display.height == 0 {
        return false;
    }
    let left = i64::from(window.x).max(i64::from(display.x));
    let right = i64::from(window.right()).min(i64::from(display.right()));
    let top = i64::from(window.y).max(i64::from(display.y));
    let bottom = i64::from(window.bottom()).min(i64::from(display.bottom()));
    if right <= left || bottom <= top {
        return false;
    }
    let center_x = i64::from(window.x) + i64::from(window.width) / 2;
    let center_y = i64::from(window.y) + i64::from(window.height) / 2;
    let center_inside = center_x >= i64::from(display.x)
        && center_x < i64::from(display.right())
        && center_y >= i64::from(display.y)
        && center_y < i64::from(display.bottom());
    if !center_inside {
        return false;
    }
    let overlap_w = u128::try_from(right - left).unwrap_or(0);
    let overlap_h = u128::try_from(bottom - top).unwrap_or(0);
    let overlap_area = overlap_w * overlap_h;
    let window_area = u128::from(window.width) * u128::from(window.height);
    overlap_area.saturating_mul(2) >= window_area
}

/// Pack client-relative `(x, y)` coordinates into a Win32 `LPARAM` (`MAKELPARAM`).
pub fn pack_point_lparam(x: i32, y: i32) -> isize {
    let lx = u16::from_ne_bytes(clamp_i16(x).to_ne_bytes());
    let ly = u16::from_ne_bytes(clamp_i16(y).to_ne_bytes());
    let packed = u32::from(lx) | (u32::from(ly) << 16);
    packed.cast_signed() as isize
}

fn clamp_i16(v: i32) -> i16 {
    i16::try_from(v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
}

#[derive(Debug, Error)]
pub enum WindowError {
    #[error("Win32 window operation failed: {0}")]
    Io(#[from] io::Error),
    #[error("invalid window handle {0}")]
    InvalidHandle(u64),
    #[error("target window {0} could not take foreground focus; SendInput aborted")]
    ForegroundDenied(u64),
    #[error("window {0} is not responding")]
    Unresponsive(u64),
    /// An input action failed before its first event went out.
    #[error("{0}")]
    NotSent(Box<Self>),
    #[error("window {0} waits for a dialog that is not on this display")]
    BlockedByDialog(u64),
    #[error("window {0} is still handling the request; read it again to see the result")]
    StillActing(u64),
    #[error("a dialog blocks window {0}; answer the dialog first")]
    BehindDialog(u64),
    #[error("something else in window {0} covers that control")]
    Covered(u64),
    #[error("that control in window {0} is disabled")]
    Disabled(u64),
    #[error("another app draws that control in window {0}; click its coordinates instead")]
    ForeignControl(u64),
    #[error("the control moved out of window {0} before the input reached it")]
    MovedAway(u64),
    #[error(
        "the keyboard focus in window {0} moved before all keys reached it; read the window, then send the rest"
    )]
    FocusMoved(u64),
    #[error(
        "window {0} does not fit on its display, and moving it would put it on another one; make it smaller first"
    )]
    TooLarge(u64),
    #[error("window {0} did not give that control the focus")]
    FocusRefused(u64),
    #[error("Windows did not let the shortcut's modifier keys reach window {0}")]
    ModifiersRefused(u64),
    #[error(
        "the shortcut reached window {0}, but Windows did not let its modifier keys come up there; read the window before you send it again"
    )]
    ModifiersStuck(u64),
    #[error(
        "the user is working in this app, and input to window {0} would mix with theirs; try again when they leave that app"
    )]
    AppInFront(u64),
    #[error(
        "real input for another window has the user's front right now, and input to window {0} could take it; try again in a few seconds"
    )]
    FrontLent(u64),
    #[error(
        "this part of the window follows the real pointer; use act_on_element, or click or drag with real_input"
    )]
    NeedsRealInput,
    #[error(
        "a mouse button is held in another window of the app of window {0}, and these windows share the mouse; try again once it is released"
    )]
    ButtonHeld(u64),
    #[error(
        "the button was released in window {0}, but Windows still shows it to the app as held; look at the window before you click there again"
    )]
    ButtonStuck(u64),
    #[error("Win32 window APIs are only available on Windows")]
    UnsupportedPlatform,
    #[error("{0}")]
    Refused(String),
}

impl WindowError {
    /// Whether it is certain that none of an action's input went out.
    pub(crate) fn is_not_sent(&self) -> bool {
        matches!(self, Self::NotSent(_))
    }
}

/// Windows Explorer shell chrome classes (desktop background and primary or
/// secondary taskbars) that should never be exposed as application windows.
#[cfg(any(windows, test))]
pub(crate) fn is_shell_chrome_class(class_name: &str) -> bool {
    matches!(class_name, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") || is_desktop_class(class_name)
}

#[cfg(any(windows, test))]
pub(crate) fn is_desktop_class(class_name: &str) -> bool {
    matches!(class_name, "Progman" | "WorkerW")
}

/// Enumerate visible, non-cloaked top-level windows.
pub fn list_windows() -> Result<Vec<WindowInfo>, WindowError> {
    #[cfg(windows)]
    {
        win_impl::list_windows()
    }
    #[cfg(not(windows))]
    {
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Read one top-level window in any state. A minimized window reports the
/// bounds it restores to.
pub fn inspect_window(hwnd: u64) -> Option<WindowInfo> {
    #[cfg(windows)]
    {
        win_impl::inspect_window(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

/// Whether a window took its new bounds or takes them once it responds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Done,
    Queued,
}

/// Set the bounds `hwnd` shows or restores to, and keep it hidden or minimized.
/// A window that doesn't respond moves once it does.
pub fn return_window(hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
    #[cfg(windows)]
    {
        win_impl::return_window(hwnd, target)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, target);
        Err(WindowError::UnsupportedPlatform)
    }
}

/// Whether a move `hwnd` was asked for is still running or waiting to run.
pub fn is_moving(hwnd: u64) -> bool {
    #[cfg(windows)]
    {
        moves::is_moving(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

/// Move and resize `hwnd` to `target` without activating or stealing keyboard focus.
/// A window that doesn't respond stays where it is. One that stops responding during the
/// move is `Queued`.
pub fn place_window_no_activate(hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
    #[cfg(windows)]
    {
        win_impl::place_window_no_activate(hwnd, target)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, target);
        Err(WindowError::UnsupportedPlatform)
    }
}

#[cfg(any(windows, test))]
mod moves;
#[cfg(all(windows, test))]
pub(super) use moves::move_in_order;
#[cfg(windows)]
pub(crate) use moves::stop_moves;
#[cfg(all(windows, test))]
pub(super) use moves::tests::pause_next;
#[cfg(windows)]
pub(super) use moves::{Begin, move_if_allowed};
#[cfg(windows)]
mod win_impl;
#[cfg(windows)]
pub(super) use win_impl::{is_cloaked, is_desktop, read_class_name};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_point_lparam_handles_positive_and_negative_coordinates() {
        assert_eq!(pack_point_lparam(10, 20), (0x0014 << 16) | 0x000A);
        let neg = pack_point_lparam(-5, -10);
        let x = i16::from_ne_bytes(u16::try_from(neg & 0xFFFF).unwrap().to_ne_bytes());
        let y = i16::from_ne_bytes(u16::try_from((neg >> 16) & 0xFFFF).unwrap().to_ne_bytes());
        assert_eq!((x, y), (-5, -10));
    }

    #[test]
    fn parse_key_chord_and_extended_lparam_bits() {
        let chord = parse_key_chord("ctrl+shift+Delete").unwrap();
        assert_eq!(chord.modifiers, vec![VK_CONTROL, VK_SHIFT]);
        assert_eq!(chord.key, VK_DELETE);
        let right = parse_key_chord("rctrl+ralt+rshift+a").unwrap();
        assert_eq!(right.modifiers, vec![VK_RCONTROL, VK_RMENU, VK_RSHIFT]);
        assert!(is_extended_vk(VK_DELETE));
        assert!(is_extended_vk(VK_RIGHT));
        assert!(is_extended_vk(VK_RCONTROL));
        assert!(!is_extended_vk(VK_RETURN));

        let down_ext = key_lparam(0x53, true, false).cast_unsigned();
        assert_eq!(down_ext & (1 << 24), 1 << 24);
        assert_eq!(down_ext & (1 << 31), 0);

        let up_ext = key_lparam(0x53, true, true).cast_unsigned();
        assert_eq!(up_ext & (1 << 24), 1 << 24);
        assert_eq!(up_ext & (1 << 30), 1 << 30);
        assert_eq!(up_ext & (1 << 31), 1 << 31);

        assert_eq!(parse_key_chord("F12").unwrap().key, 0x7B);
        assert!(parse_key_chord("").is_err());
        assert!(parse_key_chord("bogus_key").is_err());
    }

    #[test]
    fn every_name_of_a_key_navigates_alike() {
        for keys in [
            "ctrl+ins",
            "shift+ins",
            "ctrl+del",
            "ctrl+back",
            "ctrl+arrowleft",
            "ctrl+arrowright",
            "rctrl+c",
            "lctrl+V",
            "rshift+arrowleft",
            "Home",
            "a",
            "7",
            "-",
            "`",
            "shift",
        ] {
            assert!(!parse_key_chord(keys).unwrap().navigates(), "{keys}");
        }
        for keys in [
            "alt+arrowleft",
            "alt+arrowright",
            "ralt+ins",
            "altgr+v",
            "rwin+v",
            "win",
            "arrowup",
            "arrowdown",
            "esc",
            "enter",
            "prior",
            "F1",
            "F11",
            "F24",
            "ctrl+w",
            "ctrl+=",
        ] {
            assert!(parse_key_chord(keys).unwrap().navigates(), "{keys}");
        }
    }

    #[test]
    fn window_belongs_to_display_requires_center_and_majority_area() {
        let disp = ScreenRect::new(2560, -900, 1440, 900);
        // Contained inside display.
        assert!(window_belongs_to_display(
            ScreenRect::new(2600, -850, 800, 600),
            disp
        ));
        // Majority (75%) inside display with center inside display.
        assert!(window_belongs_to_display(
            ScreenRect::new(2460, -800, 400, 400),
            disp
        ));
        // Disjoint user window on primary monitor.
        assert!(!window_belongs_to_display(
            ScreenRect::new(0, 0, 1920, 1080),
            disp
        ));
        // Corner-touching only.
        assert!(!window_belongs_to_display(
            ScreenRect::new(0, 0, 2560, 1440),
            disp
        ));
        // User window extending 1px onto the virtual display must NOT qualify.
        assert!(!window_belongs_to_display(
            ScreenRect::new(1561, -800, 1000, 600),
            disp
        ));
        // Minority (25%) overlap must NOT qualify.
        assert!(!window_belongs_to_display(
            ScreenRect::new(2260, -800, 400, 400),
            disp
        ));
    }

    #[test]
    fn shell_chrome_classes_are_filtered_from_window_enumeration() {
        assert!(is_shell_chrome_class("Shell_TrayWnd"));
        assert!(is_shell_chrome_class("Shell_SecondaryTrayWnd"));
        assert!(is_shell_chrome_class("Progman"));
        assert!(is_shell_chrome_class("WorkerW"));
        assert!(is_desktop_class("WorkerW"));
        assert!(!is_desktop_class("Shell_SecondaryTrayWnd"));
        assert!(!is_shell_chrome_class("Notepad"));
        assert!(!is_shell_chrome_class("Chrome_WidgetWin_1"));
    }

    #[cfg(windows)]
    #[test]
    fn list_windows_succeeds_on_windows_runner() {
        let windows = list_windows().expect("EnumWindows");
        for w in &windows {
            assert_ne!(w.hwnd, 0);
            assert!(w.bounds.width > 0 && w.bounds.height > 0);
            assert!(!is_shell_chrome_class(&w.class_name));
        }
    }
}
