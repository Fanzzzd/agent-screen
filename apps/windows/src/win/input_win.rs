use super::{
    LoanPermit, UserHandsSnapshot, drag_waypoints, encode_unicode_units, virtual_desktop_abs,
    wheel_delta_units,
};
use crate::win::ccd::ScreenRect;
use crate::win::delivery::{Began, deliver};
use crate::win::windows::{KeyChord, MouseButton, WindowError, is_extended_vk, pack_point_lparam};
use agent_screen_model::user_activity::Hands;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VK_LBUTTON, VK_MBUTTON,
    VK_RBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, IsWindow, PostMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos,
    SetForegroundWindow, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

const MK_LBUTTON: WPARAM = 0x0001;
const MK_RBUTTON: WPARAM = 0x0002;
const MK_MBUTTON: WPARAM = 0x0010;

struct LoanRestoreGuard {
    prev_fg: HWND,
    prev_cursor: Option<POINT>,
}

impl LoanRestoreGuard {
    fn capture_and_focus(target: HWND, hwnd_id: u64) -> Result<Self, WindowError> {
        // SAFETY: querying current foreground window and cursor coordinates.
        let prev_fg = unsafe { GetForegroundWindow() };
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: `GetCursorPos` writes into the stack `POINT` buffer.
        let prev_cursor = if unsafe { GetCursorPos(&raw mut pt) } != 0 {
            Some(pt)
        } else {
            None
        };
        let guard = Self {
            prev_fg,
            prev_cursor,
        };
        if target.is_null() {
            return Err(WindowError::InvalidHandle(hwnd_id));
        }
        if target != prev_fg {
            // SAFETY: authorized foreground loan switches focus for the duration of the loan.
            let ok = unsafe { SetForegroundWindow(target) };
            // SAFETY: verify the target actually owns foreground before any global `SendInput`.
            let current_fg = unsafe { GetForegroundWindow() };
            if ok == 0 || current_fg != target {
                return Err(WindowError::ForegroundDenied(hwnd_id));
            }
        }
        Ok(guard)
    }
}

impl Drop for LoanRestoreGuard {
    fn drop(&mut self) {
        if let Some(pt) = self.prev_cursor {
            // SAFETY: restoring user's cursor coordinate after loan completion.
            unsafe {
                SetCursorPos(pt.x, pt.y);
            }
        }
        // SAFETY: `IsWindow` safely validates whether the saved HWND still exists.
        let fg_alive = !self.prev_fg.is_null() && unsafe { IsWindow(self.prev_fg) } != 0;
        if fg_alive {
            // SAFETY: restoring user's original foreground window after loan completion.
            unsafe {
                SetForegroundWindow(self.prev_fg);
            }
        }
    }
}

fn require_window(hwnd: u64) -> Result<HWND, WindowError> {
    let raw = usize::try_from(hwnd).map_err(|_| WindowError::InvalidHandle(hwnd))? as HWND;
    // SAFETY: `IsWindow` validates an arbitrary HWND.
    if raw.is_null() || unsafe { IsWindow(raw) } == 0 {
        return Err(WindowError::InvalidHandle(hwnd));
    }
    Ok(raw)
}

fn screen_to_client(hwnd: HWND, screen_x: i32, screen_y: i32) -> Result<(i32, i32), WindowError> {
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    // SAFETY: `hwnd` is validated and `pt` is valid writable memory.
    if unsafe { ScreenToClient(hwnd, &raw mut pt) } == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok((pt.x, pt.y))
}

fn post_msg(
    began: &Began,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Result<(), WindowError> {
    // SAFETY: `hwnd` was validated with `IsWindow`.
    if unsafe { PostMessageW(hwnd, msg, wparam, lparam) } == 0 {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    began.set();
    Ok(())
}

pub(super) fn post_move_screen(hwnd: u64, screen_x: i32, screen_y: i32) -> Result<(), WindowError> {
    deliver(|began| {
        let raw = require_window(hwnd)?;
        let (cx, cy) = screen_to_client(raw, screen_x, screen_y)?;
        post_msg(began, raw, WM_MOUSEMOVE, 0, pack_point_lparam(cx, cy))
    })
}

pub(super) fn post_mouse_button_screen(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    down: bool,
) -> Result<(), WindowError> {
    deliver(|began| {
        let raw = require_window(hwnd)?;
        let (cx, cy) = screen_to_client(raw, screen_x, screen_y)?;
        let lparam = pack_point_lparam(cx, cy);
        let (msg, wparam) = match (button, down) {
            (MouseButton::Left, true) => (WM_LBUTTONDOWN, MK_LBUTTON),
            (MouseButton::Left, false) => (WM_LBUTTONUP, 0),
            (MouseButton::Right, true) => (WM_RBUTTONDOWN, MK_RBUTTON),
            (MouseButton::Right, false) => (WM_RBUTTONUP, 0),
            (MouseButton::Middle, true) => (WM_MBUTTONDOWN, MK_MBUTTON),
            (MouseButton::Middle, false) => (WM_MBUTTONUP, 0),
        };
        post_msg(began, raw, msg, wparam, lparam)
    })
}

pub(super) fn post_scroll_screen(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    delta_x: f64,
    delta_y: f64,
) -> Result<(), WindowError> {
    deliver(|began| {
        let raw = require_window(hwnd)?;
        // Per Win32 spec, `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` carry SCREEN coordinates in `lParam`.
        let lparam = pack_point_lparam(screen_x, screen_y);
        let dy = wheel_delta_units(delta_y);
        if dy != 0 {
            let wparam = (usize::from(dy.cast_unsigned())) << 16;
            post_msg(began, raw, WM_MOUSEWHEEL, wparam, lparam)?;
        }
        let dx = wheel_delta_units(delta_x);
        if dx != 0 {
            let wparam = (usize::from(dx.cast_unsigned())) << 16;
            post_msg(began, raw, WM_MOUSEHWHEEL, wparam, lparam)?;
        }
        Ok(())
    })
}

pub(super) fn post_drag_screen(
    hwnd: u64,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
) -> Result<(), WindowError> {
    deliver(|began| {
        let raw = require_window(hwnd)?;
        let (fx, fy) = screen_to_client(raw, from_x, from_y)?;
        post_msg(
            began,
            raw,
            WM_LBUTTONDOWN,
            MK_LBUTTON,
            pack_point_lparam(fx, fy),
        )?;
        for (sx, sy) in drag_waypoints(from_x, from_y, to_x, to_y, 8) {
            let (cx, cy) = screen_to_client(raw, sx, sy)?;
            post_msg(
                began,
                raw,
                WM_MOUSEMOVE,
                MK_LBUTTON,
                pack_point_lparam(cx, cy),
            )?;
        }
        let (tx, ty) = screen_to_client(raw, to_x, to_y)?;
        post_msg(began, raw, WM_LBUTTONUP, 0, pack_point_lparam(tx, ty))
    })
}

fn virtual_desktop_rect() -> ScreenRect {
    // SAFETY: `GetSystemMetrics` has no preconditions.
    unsafe {
        let width = u32::try_from(GetSystemMetrics(SM_CXVIRTUALSCREEN)).unwrap_or(0);
        let height = u32::try_from(GetSystemMetrics(SM_CYVIRTUALSCREEN)).unwrap_or(0);
        ScreenRect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            width,
            height,
        )
    }
}

fn mouse_input(dx: i32, dy: i32, data: u32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn dispatch_inputs(began: &Began, inputs: &[INPUT]) -> Result<(), WindowError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(inputs.len()).map_err(|_| {
        WindowError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many inputs",
        ))
    })?;
    let cb_size = i32::try_from(size_of::<INPUT>()).unwrap_or(0);
    // SAFETY: `inputs` is a valid contiguous slice of `INPUT` structs.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), cb_size) };
    if sent > 0 {
        began.set();
    }
    if sent != count {
        return Err(WindowError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

fn abs_move_input(screen_x: i32, screen_y: i32) -> Result<INPUT, WindowError> {
    let desktop = virtual_desktop_rect();
    let (ax, ay) = virtual_desktop_abs(screen_x, screen_y, desktop)
        .ok_or_else(|| WindowError::Io(io::Error::other("virtual screen has zero dimensions")))?;
    Ok(mouse_input(
        ax,
        ay,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    ))
}

fn button_flags(button: MouseButton) -> (u32, u32) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

fn ensure_permit_active(permit: &LoanPermit) -> Result<(), WindowError> {
    if permit.is_cancelled() {
        return Err(WindowError::Io(io::Error::new(
            io::ErrorKind::Interrupted,
            "input loan interrupted by user takeover or stop",
        )));
    }
    Ok(())
}

pub(super) fn send_input_click(
    permit: &LoanPermit,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    count: u8,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;
        let (down_flag, up_flag) = button_flags(button);
        let move_in = abs_move_input(screen_x, screen_y)?;

        let mut releases = Vec::with_capacity(1 + modifier_vks.len());
        releases.push(mouse_input(0, 0, 0, up_flag));
        for &vk in modifier_vks.iter().rev() {
            releases.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        let mut cleanup = InputReleaseGuard::armed(began, releases);

        let mut seq = Vec::with_capacity(1 + modifier_vks.len() * 2 + usize::from(count) * 2);
        seq.push(move_in);
        for &vk in modifier_vks {
            seq.push(key_input(vk, 0, 0));
        }
        for _ in 0..count.max(1) {
            seq.push(mouse_input(0, 0, 0, down_flag));
            seq.push(mouse_input(0, 0, 0, up_flag));
        }
        for &vk in modifier_vks.iter().rev() {
            seq.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(began, &seq)?;
        cleanup.disarm();
        Ok(())
    })
}

pub(super) fn send_input_drag(
    permit: &LoanPermit,
    hwnd: u64,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;

        let mut releases = Vec::with_capacity(1 + modifier_vks.len());
        releases.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP));
        for &vk in modifier_vks.iter().rev() {
            releases.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        let mut cleanup = InputReleaseGuard::armed(began, releases);

        let mut seq = Vec::new();
        for &vk in modifier_vks {
            seq.push(key_input(vk, 0, 0));
        }
        seq.push(abs_move_input(from_x, from_y)?);
        seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN));
        for (sx, sy) in drag_waypoints(from_x, from_y, to_x, to_y, 8) {
            seq.push(abs_move_input(sx, sy)?);
        }
        seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP));
        for &vk in modifier_vks.iter().rev() {
            seq.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(began, &seq)?;
        cleanup.disarm();
        Ok(())
    })
}

pub(super) fn send_input_scroll(
    permit: &LoanPermit,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    delta_x: f64,
    delta_y: f64,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;

        let releases: Vec<INPUT> = modifier_vks
            .iter()
            .rev()
            .map(|&vk| key_input(vk, 0, KEYEVENTF_KEYUP))
            .collect();
        let mut cleanup = InputReleaseGuard::armed(began, releases);

        let mut seq = Vec::with_capacity(modifier_vks.len() * 2 + 3);
        seq.push(abs_move_input(screen_x, screen_y)?);
        for &vk in modifier_vks {
            seq.push(key_input(vk, 0, 0));
        }
        let dy = wheel_delta_units(delta_y);
        if dy != 0 {
            seq.push(mouse_input(
                0,
                0,
                i32::from(dy).cast_unsigned(),
                MOUSEEVENTF_WHEEL,
            ));
        }
        let dx = wheel_delta_units(delta_x);
        if dx != 0 {
            seq.push(mouse_input(
                0,
                0,
                i32::from(dx).cast_unsigned(),
                MOUSEEVENTF_HWHEEL,
            ));
        }
        for &vk in modifier_vks.iter().rev() {
            seq.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(began, &seq)?;
        cleanup.disarm();
        Ok(())
    })
}

pub(super) fn send_input_text(
    permit: &LoanPermit,
    hwnd: u64,
    text: &str,
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;
        let units = encode_unicode_units(text);
        let mut seq = Vec::with_capacity(units.len() * 2);
        for unit in units {
            seq.push(key_input(0, unit, KEYEVENTF_UNICODE));
            seq.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        dispatch_inputs(began, &seq)
    })
}

pub(super) fn send_input_key_chord(
    permit: &LoanPermit,
    hwnd: u64,
    chord: &KeyChord,
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;
        let ext = if is_extended_vk(chord.key) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        let mut releases = Vec::with_capacity(chord.modifiers.len() + 1);
        releases.push(key_input(chord.key, 0, ext | KEYEVENTF_KEYUP));
        for &vk in chord.modifiers.iter().rev() {
            releases.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        let mut cleanup = InputReleaseGuard::armed(began, releases);

        let mut seq = Vec::with_capacity(chord.modifiers.len() * 2 + 2);
        for &vk in &chord.modifiers {
            seq.push(key_input(vk, 0, 0));
        }
        seq.push(key_input(chord.key, 0, ext));
        seq.push(key_input(chord.key, 0, ext | KEYEVENTF_KEYUP));
        for &vk in chord.modifiers.iter().rev() {
            seq.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(began, &seq)?;
        cleanup.disarm();
        Ok(())
    })
}

struct InputReleaseGuard<'a> {
    began: &'a Began,
    releases: Vec<INPUT>,
    disarmed: bool,
}

impl<'a> InputReleaseGuard<'a> {
    fn armed(began: &'a Began, releases: Vec<INPUT>) -> Self {
        Self {
            began,
            releases,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }

    fn release_now(mut self) -> Result<(), WindowError> {
        let res = dispatch_inputs(self.began, &self.releases);
        if res.is_ok() {
            self.disarmed = true;
        }
        res
    }
}

impl Drop for InputReleaseGuard<'_> {
    fn drop(&mut self) {
        // With nothing pressed, a release would be a stray event of its own.
        if !self.disarmed && self.began.get() {
            // Best-effort per-event release retry so a partial batch failure cannot
            // strand held modifiers or keys globally.
            for input in &self.releases {
                drop(dispatch_inputs(self.began, std::slice::from_ref(input)));
            }
            self.disarmed = true;
        }
    }
}

pub(super) fn send_input_hold_key(
    permit: &LoanPermit,
    hwnd: u64,
    chord: &KeyChord,
    duration: std::time::Duration,
) -> Result<(), WindowError> {
    deliver(|began| {
        ensure_permit_active(permit)?;
        let raw = require_window(hwnd)?;
        let _restore = LoanRestoreGuard::capture_and_focus(raw, hwnd)?;
        let ext = if is_extended_vk(chord.key) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        let mut downs = Vec::with_capacity(chord.modifiers.len() + 1);
        for &vk in &chord.modifiers {
            downs.push(key_input(vk, 0, 0));
        }
        downs.push(key_input(chord.key, 0, ext));

        let mut ups = Vec::with_capacity(chord.modifiers.len() + 1);
        ups.push(key_input(chord.key, 0, ext | KEYEVENTF_KEYUP));
        for &vk in chord.modifiers.iter().rev() {
            ups.push(key_input(vk, 0, KEYEVENTF_KEYUP));
        }

        // Arm the RAII release guard BEFORE injecting any key-down so partial `SendInput`
        // failures or Takeover interruptions cannot leave physical modifiers or keys stuck down.
        let guard = InputReleaseGuard::armed(began, ups);
        dispatch_inputs(began, &downs)?;
        let interrupted = !duration.is_zero() && permit.wait_or_cancel(duration);
        guard.release_now()?;
        if interrupted {
            return Err(WindowError::Io(io::Error::new(
                io::ErrorKind::Interrupted,
                "input loan interrupted by user takeover or stop",
            )));
        }
        Ok(())
    })
}

fn token_integrity_rid(process: HANDLE) -> Result<u32, io::Error> {
    let mut token: HANDLE = null_mut();
    // SAFETY: `OpenProcessToken` initializes `token` on success.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `OpenProcessToken` gave this function `token` to close.
    let _token_guard = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut needed: u32 = 0;
    // SAFETY: sizing query with null buffer returns required byte length.
    unsafe {
        GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &raw mut needed);
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let words = usize::try_from(needed)
        .unwrap_or(0)
        .div_ceil(size_of::<u64>());
    let mut buf = vec![0u64; words.max(1)];
    // SAFETY: `buf` is 8-byte aligned and sized >= `needed` for `TOKEN_MANDATORY_LABEL`.
    if unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `buf` is 8-byte aligned and populated with a valid `TOKEN_MANDATORY_LABEL`.
    let label = unsafe { &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
    let sid = label.Label.Sid;
    // SAFETY: `sid` is owned inside `buf` and valid for `GetSidSubAuthority*`.
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    if count == 0 {
        return Err(io::Error::other("integrity SID has zero sub-authorities"));
    }
    // SAFETY: `count - 1` is in bounds for `GetSidSubAuthority`.
    let rid = unsafe { *GetSidSubAuthority(sid, u32::from(count - 1)) };
    Ok(rid)
}

pub(super) fn is_process_elevated(pid: u32) -> Result<bool, WindowError> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle.
    let self_rid = token_integrity_rid(unsafe { GetCurrentProcess() }).map_err(WindowError::Io)?;
    // SAFETY: opening target process with limited query rights only.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed()) {
            // Access denied on PROCESS_QUERY_LIMITED_INFORMATION typically indicates a
            // protected or higher-privilege process; fail closed as elevated.
            return Ok(true);
        }
        return Err(WindowError::Io(err));
    }
    // SAFETY: `OpenProcess` gave this function `proc_handle` to close.
    let _proc_guard = unsafe { OwnedHandle::from_raw_handle(proc_handle) };
    let target_rid = match token_integrity_rid(proc_handle) {
        Ok(rid) => rid,
        Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed()) => {
            return Ok(true);
        }
        Err(err) => return Err(WindowError::Io(err)),
    };
    Ok(target_rid > self_rid)
}

pub(super) fn process_image_name(pid: u32) -> Option<String> {
    // SAFETY: querying full process image name with limited permissions.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return None;
    }
    // SAFETY: `OpenProcess` gave this function `proc_handle` to close.
    let _guard = unsafe { OwnedHandle::from_raw_handle(proc_handle) };
    let mut buf = vec![0u16; 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(1024);
    // SAFETY: `buf` is writable UTF-16 buffer of length `len`.
    let ok = unsafe { QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &raw mut len) };
    if ok == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(
        &buf[..usize::try_from(len).unwrap_or(0)],
    ))
}

pub(super) fn probe_user_hands(unrestricted: bool) -> UserHandsSnapshot {
    let mut lii = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).unwrap_or(8),
        dwTime: 0,
    };
    // SAFETY: `GetLastInputInfo` populates `dwTime` for the current session.
    let (idle_ms, last_input_stamp) = if unsafe { GetLastInputInfo(&raw mut lii) } != 0 {
        // SAFETY: `GetTickCount` uses the same 32-bit tick clock as `LASTINPUTINFO.dwTime`.
        let now = unsafe { GetTickCount() };
        (
            u64::from(now.wrapping_sub(lii.dwTime)),
            Some(u64::from(lii.dwTime)),
        )
    } else {
        (0, None)
    };
    // SAFETY: `GetAsyncKeyState` returns an `i16` whose sign bit (bit 15) is set when
    // the virtual key or mouse button is physically pressed.
    let button_down = unsafe {
        GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0
            || GetAsyncKeyState(i32::from(VK_RBUTTON)) < 0
            || GetAsyncKeyState(i32::from(VK_MBUTTON)) < 0
    };
    let key_down = (0x08..=0xFE).any(|vk| {
        // SAFETY: querying asynchronous physical key state for standard Win32 virtual keys.
        unsafe { GetAsyncKeyState(vk) < 0 }
    });
    UserHandsSnapshot {
        hands: Hands {
            idle_ms,
            button_down,
            key_down,
            unrestricted,
            ..Hands::default()
        },
        last_input_stamp,
    }
}
