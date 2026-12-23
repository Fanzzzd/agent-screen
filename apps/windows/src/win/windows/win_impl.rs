//! Win32 window queries, placement and message delivery.

use super::{
    KeyChord, MouseButton, Placement, WindowError, WindowInfo, is_extended_vk, key_lparam,
    pack_point_lparam,
};
use crate::win::ccd::ScreenRect;
use crate::win::delivery::{Began, deliver};
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    SMTO_ABORTIFHUNG, SW_HIDE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SendMessageTimeoutW, SetWindowPlacement,
    SetWindowPos, WINDOWPLACEMENT, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

const MAPVK_VK_TO_VSC_EX: u32 = 4;
const RESPONSE_TIMEOUT_MS: u32 = 500;
const MOVE_TIMEOUT: Duration = Duration::from_secs(1);
const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_MBUTTON: usize = 0x0010;

fn decode_hwnd(raw: u64) -> Result<HWND, WindowError> {
    let ptr = usize::try_from(raw).map_err(|_| WindowError::InvalidHandle(raw))? as HWND;
    if ptr.is_null() {
        return Err(WindowError::InvalidHandle(raw));
    }
    // SAFETY: `IsWindow` validates whether `ptr` is a live window handle.
    if unsafe { IsWindow(ptr) } == 0 {
        return Err(WindowError::InvalidHandle(raw));
    }
    Ok(ptr)
}

fn read_title(hwnd: HWND) -> String {
    // SAFETY: `hwnd` is a live window handle from `EnumWindows`.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len.cast_unsigned() as usize + 1];
    // SAFETY: `buf` has capacity `len + 1` UTF-16 code units.
    let written = unsafe {
        GetWindowTextW(
            hwnd,
            buf.as_mut_ptr(),
            i32::try_from(buf.len()).unwrap_or(0),
        )
    };
    if written <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..written.cast_unsigned() as usize])
}

fn read_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` has length 256 UTF-16 code units.
    let written = unsafe {
        GetClassNameW(
            hwnd,
            buf.as_mut_ptr(),
            i32::try_from(buf.len()).unwrap_or(0),
        )
    };
    if written <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..written.cast_unsigned() as usize])
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `DWMWA_CLOAKED` writes a `u32` attribute into `cloaked`.
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED.cast_unsigned(),
            std::ptr::from_mut(&mut cloaked).cast(),
            u32::try_from(size_of::<u32>()).unwrap_or(0),
        )
    };
    hr == 0 && cloaked != 0
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect::new(
        rect.left,
        rect.top,
        rect.right.saturating_sub(rect.left).max(0).cast_unsigned(),
        rect.bottom.saturating_sub(rect.top).max(0).cast_unsigned(),
    )
}

fn describe(hwnd: HWND) -> Option<WindowInfo> {
    let mut rect = RECT::default();
    // SAFETY: `GetWindowRect` writes into `rect`.
    if unsafe { GetWindowRect(hwnd, &raw mut rect) } == 0 {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: Writes owning PID into `pid`.
    unsafe {
        GetWindowThreadProcessId(hwnd, &raw mut pid);
    }
    Some(WindowInfo {
        hwnd: hwnd as usize as u64,
        pid,
        title: read_title(hwnd),
        class_name: read_class_name(hwnd),
        bounds: screen_rect(rect),
        // SAFETY: Standard read-only visibility check.
        visible: unsafe { IsWindowVisible(hwnd) } != 0,
        // SAFETY: Standard read-only iconic check.
        minimized: unsafe { IsIconic(hwnd) } != 0,
        cloaked: is_cloaked(hwnd),
    })
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: `lparam` is a pointer to our `Vec<WindowInfo>` owned by `list_windows`.
    let out = unsafe { &mut *(lparam as *mut Vec<WindowInfo>) };
    // SAFETY: Querying standard read-only Win32 window attributes for `hwnd`.
    if unsafe { IsWindowVisible(hwnd) } != 0
        && let Some(window) = describe(hwnd)
        && !window.cloaked
        && window.bounds.width > 0
        && window.bounds.height > 0
        && !super::is_shell_chrome_class(&window.class_name)
    {
        out.push(window);
    }
    1
}

pub(super) fn list_windows() -> Result<Vec<WindowInfo>, WindowError> {
    let mut out: Vec<WindowInfo> = Vec::new();
    let lparam = std::ptr::from_mut(&mut out) as LPARAM;
    // SAFETY: `enum_proc` only borrows `out` synchronously during `EnumWindows`.
    let ok = unsafe { EnumWindows(Some(enum_proc), lparam) };
    if ok == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(out)
}

/// Offset between screen coordinates and the workspace coordinates that
/// `WINDOWPLACEMENT` uses: a taskbar at the left or top edge shifts them.
fn workspace_offset(rect: &RECT) -> (i32, i32) {
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(0),
        ..MONITORINFO::default()
    };
    // SAFETY: `rect` is readable and `info` is writable with `cbSize` set.
    let ok = unsafe {
        GetMonitorInfoW(
            MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST),
            &raw mut info,
        )
    };
    if ok == 0 {
        return (0, 0);
    }
    (
        info.rcWork.left - info.rcMonitor.left,
        info.rcWork.top - info.rcMonitor.top,
    )
}

fn shifted(rect: RECT, (dx, dy): (i32, i32)) -> RECT {
    RECT {
        left: rect.left.saturating_add(dx),
        top: rect.top.saturating_add(dy),
        right: rect.right.saturating_add(dx),
        bottom: rect.bottom.saturating_add(dy),
    }
}

fn window_placement(hwnd: HWND) -> Result<WINDOWPLACEMENT, WindowError> {
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
        ..WINDOWPLACEMENT::default()
    };
    // SAFETY: `placement` is writable with `length` set.
    if unsafe { GetWindowPlacement(hwnd, &raw mut placement) } == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(placement)
}

pub(super) fn inspect_window(raw_hwnd: u64) -> Option<WindowInfo> {
    let hwnd = decode_hwnd(raw_hwnd).ok()?;
    let mut window = describe(hwnd)?;
    if window.minimized {
        let normal = window_placement(hwnd).ok()?.rcNormalPosition;
        window.bounds = screen_rect(shifted(normal, workspace_offset(&normal)));
    }
    Some(window)
}

fn responds(hwnd: HWND) -> bool {
    // SAFETY: `WM_NULL` has no effect on the window and the call is time-limited.
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG,
            RESPONSE_TIMEOUT_MS,
            null_mut(),
        ) != 0
    }
}

fn to_rect(bounds: ScreenRect) -> RECT {
    RECT {
        left: bounds.x,
        top: bounds.y,
        right: bounds.right(),
        bottom: bounds.bottom(),
    }
}

type Move = Box<dyn FnOnce() + Send>;

/// The moves each window still has to make, oldest first. A window is here until the
/// thread that runs its moves is done.
static MOVES: Mutex<BTreeMap<u64, VecDeque<Move>>> = Mutex::new(BTreeMap::new());

pub(super) fn is_moving(raw_hwnd: u64) -> bool {
    MOVES.lock().contains_key(&raw_hwnd)
}

/// Run `step` after the window's earlier moves, and wait up to `patience` for it. A move
/// runs the app's handlers, which may never return, so it gets a thread. `SetWindowPlacement`
/// has no usable alternative: a minimized window ignores `WPF_ASYNCWINDOWPLACEMENT`.
fn move_in_order(
    raw_hwnd: u64,
    patience: Duration,
    step: impl FnOnce() -> Result<(), WindowError> + Send + 'static,
) -> Result<Placement, WindowError> {
    let (done, result) = mpsc::channel();
    let step: Move = Box::new(move || {
        done.send(step()).ok();
    });
    {
        let mut moves = MOVES.lock();
        if let Some(waiting) = moves.get_mut(&raw_hwnd) {
            waiting.push_back(step);
        } else {
            moves.insert(raw_hwnd, VecDeque::from([step]));
            std::thread::spawn(move || run_moves(raw_hwnd));
        }
    }
    match result.recv_timeout(patience) {
        Ok(moved) => moved.map(|()| Placement::Done),
        Err(_) => Ok(Placement::Queued),
    }
}

fn run_moves(raw_hwnd: u64) {
    loop {
        let step = {
            let mut moves = MOVES.lock();
            let Some(step) = moves.get_mut(&raw_hwnd).and_then(VecDeque::pop_front) else {
                moves.remove(&raw_hwnd);
                return;
            };
            step
        };
        step();
    }
}

fn set_bounds(raw_hwnd: u64, target: ScreenRect, extra_flags: u32) -> Result<(), WindowError> {
    let hwnd = decode_hwnd(raw_hwnd)?;
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | extra_flags;
    // SAFETY: `hwnd` was validated by `IsWindow`; `SWP_NOACTIVATE` prevents focus steal.
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            target.x,
            target.y,
            target.width.cast_signed(),
            target.height.cast_signed(),
            flags,
        )
    };
    if ok == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn place_window_no_activate(
    raw_hwnd: u64,
    target: ScreenRect,
) -> Result<Placement, WindowError> {
    let hwnd = decode_hwnd(raw_hwnd)?;
    if is_moving(raw_hwnd) || !responds(hwnd) {
        return Err(WindowError::Unresponsive(raw_hwnd));
    }
    move_in_order(raw_hwnd, MOVE_TIMEOUT, move || {
        set_bounds(raw_hwnd, target, 0)
    })
}

fn apply_placement(
    hwnd: HWND,
    placement: &mut WINDOWPLACEMENT,
    show: i32,
) -> Result<(), WindowError> {
    placement.showCmd = show.cast_unsigned();
    // SAFETY: `placement` came from `GetWindowPlacement` for the same window.
    if unsafe { SetWindowPlacement(hwnd, placement) } == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn return_window(raw_hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
    let hwnd = decode_hwnd(raw_hwnd)?;
    let ready = responds(hwnd);
    // SAFETY: Standard read-only iconic check.
    if !ready && !is_moving(raw_hwnd) && unsafe { IsIconic(hwnd) } == 0 {
        // Windows keeps this request even if Agent Screen quits before the app answers.
        set_bounds(raw_hwnd, target, SWP_ASYNCWINDOWPOS)?;
        return Ok(Placement::Queued);
    }
    let patience = if ready { MOVE_TIMEOUT } else { Duration::ZERO };
    move_in_order(raw_hwnd, patience, move || move_home(raw_hwnd, target))
}

fn move_home(raw_hwnd: u64, target: ScreenRect) -> Result<(), WindowError> {
    let hwnd = decode_hwnd(raw_hwnd)?;
    // SAFETY: Standard read-only iconic check.
    if unsafe { IsIconic(hwnd) } == 0 {
        return set_bounds(raw_hwnd, target, 0);
    }
    let mut placement = window_placement(hwnd)?;
    let normal = to_rect(target);
    let (dx, dy) = workspace_offset(&normal);
    placement.rcNormalPosition = shifted(normal, (-dx, -dy));
    // SAFETY: Standard read-only visibility check.
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return apply_placement(hwnd, &mut placement, SW_HIDE);
    }
    // Windows ties a minimized window to the monitor it was last shown on. When that
    // monitor goes away, Windows restores the window at its old position there, unless
    // the window was shown elsewhere first.
    apply_placement(hwnd, &mut placement, SW_SHOWNOACTIVATE)?;
    apply_placement(hwnd, &mut placement, SW_SHOWMINNOACTIVE)
}

pub(super) fn post_click_screen(
    raw_hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    count: u8,
) -> Result<(), WindowError> {
    deliver(|began| {
        let hwnd = decode_hwnd(raw_hwnd)?;
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // SAFETY: `hwnd` was validated by `IsWindow`; `ScreenToClient` maps desktop pixels
        // to the window's client coordinate origin (excluding titlebar and borders).
        if unsafe { ScreenToClient(hwnd, &raw mut pt) } == 0 {
            return Err(WindowError::Io(io::Error::last_os_error()));
        }
        let clicks = count.max(1);
        for _ in 0..clicks {
            click_at(began, raw_hwnd, pt.x, pt.y, button)?;
        }
        Ok(())
    })
}

pub(super) fn post_click(
    raw_hwnd: u64,
    x: i32,
    y: i32,
    button: MouseButton,
) -> Result<(), WindowError> {
    deliver(|began| click_at(began, raw_hwnd, x, y, button))
}

fn click_at(
    began: &Began,
    raw_hwnd: u64,
    x: i32,
    y: i32,
    button: MouseButton,
) -> Result<(), WindowError> {
    let hwnd = decode_hwnd(raw_hwnd)?;
    let lparam = pack_point_lparam(x, y);
    let (down_msg, up_msg, wparam) = match button {
        MouseButton::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON),
        MouseButton::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON),
        MouseButton::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON),
    };
    for (msg, wp) in [(WM_MOUSEMOVE, 0usize), (down_msg, wparam), (up_msg, 0usize)] {
        // SAFETY: `hwnd` is a validated window handle; `PostMessageW` posts asynchronously
        // without warping the cursor or activating the target window.
        let ok = unsafe { PostMessageW(hwnd, msg, wp, lparam) };
        if ok == 0 {
            return Err(WindowError::Io(io::Error::last_os_error()));
        }
        began.set();
    }
    Ok(())
}

pub(super) fn post_text(raw_hwnd: u64, text: &str) -> Result<(), WindowError> {
    deliver(|began| {
        let hwnd = decode_hwnd(raw_hwnd)?;
        for code_unit in text.encode_utf16() {
            // SAFETY: `hwnd` is a validated window handle; `WM_CHAR` delivers UTF-16 units directly.
            let ok = unsafe { PostMessageW(hwnd, WM_CHAR, usize::from(code_unit), 1) };
            if ok == 0 {
                return Err(WindowError::Io(io::Error::last_os_error()));
            }
            began.set();
        }
        Ok(())
    })
}

fn post_vk_event(began: &Began, hwnd: HWND, vk: u16, is_up: bool) -> Result<(), WindowError> {
    // SAFETY: `MapVirtualKeyW(MAPVK_VK_TO_VSC_EX)` returns scan code in low byte
    // and 0xE0/0xE1 prefix in high byte for extended keys.
    let raw_scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
    let scan = u8::try_from(raw_scan & 0xFF).unwrap_or(0);
    let extended = is_extended_vk(vk) || matches!((raw_scan >> 8) & 0xFF, 0xE0 | 0xE1);
    let lparam = key_lparam(scan, extended, is_up);
    let msg = if is_up { WM_KEYUP } else { WM_KEYDOWN };
    // SAFETY: Validated `hwnd`; asynchronous `WM_KEYDOWN`/`WM_KEYUP` does not steal focus.
    let ok = unsafe { PostMessageW(hwnd, msg, usize::from(vk), lparam) };
    if ok == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    began.set();
    Ok(())
}

pub(super) fn post_virtual_key(raw_hwnd: u64, vk: u16) -> Result<(), WindowError> {
    deliver(|began| {
        let hwnd = decode_hwnd(raw_hwnd)?;
        post_vk_event(began, hwnd, vk, false)?;
        post_vk_event(began, hwnd, vk, true)
    })
}

pub(super) fn post_key_chord(raw_hwnd: u64, chord: &KeyChord) -> Result<(), WindowError> {
    deliver(|began| {
        let hwnd = decode_hwnd(raw_hwnd)?;
        for &m in &chord.modifiers {
            post_vk_event(began, hwnd, m, false)?;
        }
        post_vk_event(began, hwnd, chord.key, false)?;
        post_vk_event(began, hwnd, chord.key, true)?;
        for &m in chord.modifiers.iter().rev() {
            post_vk_event(began, hwnd, m, true)?;
        }
        Ok(())
    })
}
