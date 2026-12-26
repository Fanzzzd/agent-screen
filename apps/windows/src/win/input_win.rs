use super::{
    DragPath, HoldEnd, Loan, UserHandsSnapshot, drag_waypoints, encode_unicode_units, lend,
    virtual_desktop_abs, wheel_delta_units,
};
use crate::win::background::{FrontLoan, HeldInFront, bounds_of, display_of, process_of};
use crate::win::ccd::ScreenRect;
use crate::win::delivery::{Began, deliver};
use crate::win::windows::{
    KeyChord, MouseButton, WindowError, is_desktop, is_extended_vk, window_belongs_to_display,
};
use agent_screen_model::user_activity::Hands;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, HWND, POINT};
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
    GA_ROOT, GUITHREADINFO, GetAncestor, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetSystemMetrics, IsWindow, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SetCursorPos, SetForegroundWindow, WindowFromPoint,
};

/// How long an app gets to bring the window forward that Windows activated.
const ACTIVATION: Duration = Duration::from_millis(300);

struct LoanRestoreGuard {
    front: FrontLoan,
}

/// Puts the pointer back where the user had it.
struct PointerReturn(Option<POINT>);

impl PointerReturn {
    fn here() -> Self {
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: `GetCursorPos` writes into the stack `POINT` buffer.
        Self((unsafe { GetCursorPos(&raw mut pt) } != 0).then_some(pt))
    }
}

impl Drop for PointerReturn {
    fn drop(&mut self) {
        if let Some(pt) = self.0 {
            // SAFETY: restoring user's cursor coordinate after loan completion.
            unsafe {
                SetCursorPos(pt.x, pt.y);
            }
        }
    }
}

impl LoanRestoreGuard {
    fn take(
        front: FrontLoan,
        target: HWND,
        hwnd_id: u64,
        points: &[((i32, i32), HWND)],
    ) -> Result<Self, WindowError> {
        let mut guard = Self { front };
        guard.front.activates();
        // SAFETY: argument-free query.
        let owns = || unsafe { GetForegroundWindow() } == target;
        // SAFETY: authorized foreground loan switches focus for the duration of the loan.
        let mut owned = owns() || unsafe { SetForegroundWindow(target) } != 0 && owns();
        // The target has to own the front before any global `SendInput`. Another window of
        // its app may have it for a moment first.
        let deadline = Instant::now() + ACTIVATION;
        while !owned && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            owned = owns();
        }
        if !owned {
            return Err(WindowError::ForegroundDenied(hwnd_id));
        }
        guard.front.apps.extend(takers(target, points));
        Ok(guard)
    }
}

/// The apps whose controls take the input: another app may show one inside the window, and
/// then open a window of its own. An app that covers a point meanwhile is none of them.
fn takers(target: HWND, points: &[((i32, i32), HWND)]) -> Vec<u32> {
    let under = points.iter().map(|(at, window)| (control_at(*at), *window));
    under
        .chain([(focused(), target)])
        .filter(|(control, window)| root_of(*control) == *window)
        .map(|(control, _)| process_of(control))
        .collect()
}

fn root_of(control: HWND) -> HWND {
    // SAFETY: reads the relation of a window handle.
    unsafe { GetAncestor(control, GA_ROOT) }
}

fn control_at((x, y): (i32, i32)) -> HWND {
    // SAFETY: takes any point.
    unsafe { WindowFromPoint(POINT { x, y }) }
}

/// The control that keys go to.
fn focused() -> HWND {
    // SAFETY: the struct is plain data, sized as the API requires. Thread 0 is the one with
    // the front.
    unsafe {
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = u32::try_from(size_of::<GUITHREADINFO>()).unwrap_or(0);
        GetGUIThreadInfo(0, &raw mut info);
        info.hwndFocus
    }
}

/// The window that input at a screen point goes to.
fn window_at(at: (i32, i32)) -> HWND {
    root_of(control_at(at))
}

/// Whether the loan's window, and the one a drag drops `onto`, are on the allowed display.
fn still_there(loan: Loan<'_>, raw: HWND, onto: Option<(HWND, u32)>) -> Result<(), WindowError> {
    let moved = |window: HWND| WindowError::MovedAway(window as u64);
    let (pid, display) = loan.permit.target().ok_or_else(|| moved(raw))?;
    for (window, pid) in [(raw, pid)].into_iter().chain(onto) {
        let there = process_of(window) == pid
            && display_of(window)? == display
            && window_belongs_to_display(bounds_of(window)?, display);
        if !there {
            return Err(moved(window));
        }
    }
    Ok(())
}

/// Send input to `hwnd` with the front lent to it. Pointer input goes to `points`, each with
/// the window that may take it there. `onto` is another window that takes some of it, and its
/// process.
pub(in crate::win) fn with_front(
    loan: Loan<'_>,
    hwnd: u64,
    points: &[((i32, i32), HWND)],
    onto: Option<(HWND, u32)>,
    send: impl FnOnce(&dyn Fn() -> Result<(), WindowError>) -> Result<(), WindowError>,
) -> Result<(), WindowError> {
    let raw = require_window(hwnd)?;
    // An earlier release or the loan may wait, and the window may move away or get covered
    // meanwhile. It never comes to the front on another display than the allowed one.
    let still_there = || still_there(loan, raw, onto);
    still_there()?;
    lend(
        loan.permit,
        || last_input().map(|(_, stamp)| stamp),
        || FrontLoan::begin(hwnd),
        |front| {
            still_there()?;
            LoanRestoreGuard::take(front, raw, hwnd, points)
        },
        |holds| {
            still_there()?;
            if points.iter().any(|(at, window)| window_at(*at) != *window) {
                return Err(WindowError::Covered(hwnd));
            }
            let may_send = || {
                holds()?;
                still_there()?;
                // SAFETY: argument-free query.
                if unsafe { GetForegroundWindow() } != raw {
                    return Err(WindowError::ForegroundDenied(hwnd));
                }
                Ok(())
            };
            may_send()?;
            // Keys leave the pointer to the user, who may not take it to an Agent Display.
            let _open = (!points.is_empty()).then(|| loan.fence.pause());
            let _pointer = (!points.is_empty()).then(PointerReturn::here);
            send(&may_send)
        },
    )
}

impl Drop for LoanRestoreGuard {
    fn drop(&mut self) {
        let front = self.front.settle();
        let users = self.front.users;
        // The user may have gone to another window meanwhile.
        let lent = front.is_null() || self.front.apps.contains(&process_of(front));
        // SAFETY: `IsWindow` accepts any value, and the front returns to the window that had
        // it before the loan.
        unsafe {
            if lent && !self.front.user_arrives() && front != users && IsWindow(users) != 0 {
                SetForegroundWindow(users);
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

pub(super) fn send_input_click(
    loan: Loan<'_>,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    count: u8,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        let points = [((screen_x, screen_y), require_window(hwnd)?)];
        with_front(loan, hwnd, &points, None, |_| {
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
    })
}

pub(super) fn send_input_drag(
    loan: Loan<'_>,
    hwnd: u64,
    path: DragPath,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        let onto = path
            .onto
            .map(|(window, pid)| Ok::<_, WindowError>((require_window(window)?, pid)))
            .transpose()?;
        let under = match onto {
            Some((window, _)) => window,
            // A window may have appeared since the drop was allowed.
            None => Some(window_at(path.to))
                .filter(|under| is_desktop(*under))
                .ok_or(WindowError::Covered(hwnd))?,
        };
        let points = [(path.from, require_window(hwnd)?), (path.to, under)];
        let ((from_x, from_y), (to_x, to_y)) = (path.from, path.to);
        with_front(loan, hwnd, &points, onto, |_| {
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
    })
}

pub(super) fn send_input_scroll(
    loan: Loan<'_>,
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    delta_x: f64,
    delta_y: f64,
    modifier_vks: &[u16],
) -> Result<(), WindowError> {
    deliver(|began| {
        let points = [((screen_x, screen_y), require_window(hwnd)?)];
        with_front(loan, hwnd, &points, None, |_| {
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
    })
}

pub(super) fn send_input_text(loan: Loan<'_>, hwnd: u64, text: &str) -> Result<(), WindowError> {
    deliver(|began| {
        with_front(loan, hwnd, &[], None, |_| {
            let units = encode_unicode_units(text);
            let mut seq = Vec::with_capacity(units.len() * 2);
            for unit in units {
                seq.push(key_input(0, unit, KEYEVENTF_UNICODE));
                seq.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            dispatch_inputs(began, &seq)
        })
    })
}

pub(super) fn send_input_key_chord(
    loan: Loan<'_>,
    hwnd: u64,
    chord: &KeyChord,
) -> Result<(), WindowError> {
    deliver(|began| {
        with_front(loan, hwnd, &[], None, |_| {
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
    loan: Loan<'_>,
    hwnd: u64,
    chord: &KeyChord,
    duration: Duration,
) -> Result<(), WindowError> {
    deliver(|began| {
        let raw = require_window(hwnd)?;
        let on_display = || still_there(loan, raw, None);
        with_front(loan, hwnd, &[], None, |may_send| {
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

            let keys = [&chord.modifiers[..], &[chord.key]].concat();
            let mut held = HeldInFront::new(hwnd, takers(raw, &[]), keys);
            // Reading the keys took a moment. A hold that is refused here lets nothing go.
            may_send()?;
            // Arm the RAII release guard BEFORE injecting any key-down so partial `SendInput`
            // failures or Takeover interruptions cannot leave physical modifiers or keys stuck down.
            let guard = InputReleaseGuard::armed(began, ups);
            dispatch_inputs(began, &downs)?;
            let ended = loan
                .permit
                .hold(duration, || held.look() && on_display().is_ok());
            // A Takeover ends the hold in between two looks.
            held.look();
            guard.release_now()?;
            if ended == HoldEnd::Left {
                on_display()?;
                return Err(WindowError::Refused(
                    "another window came to the front, so the keys were let go early".into(),
                ));
            }
            if ended == HoldEnd::Cancelled {
                return Err(WindowError::Io(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "input loan interrupted by user takeover or stop",
                )));
            }
            Ok(())
        })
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

/// How long ago the user last used the keyboard or pointer, and when that was.
fn last_input() -> Option<(u64, u64)> {
    let mut lii = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).unwrap_or(8),
        dwTime: 0,
    };
    // SAFETY: `GetLastInputInfo` populates `dwTime` for the current session, on the same
    // 32-bit tick clock as `GetTickCount`.
    let now = unsafe { (GetLastInputInfo(&raw mut lii) != 0).then(|| GetTickCount()) }?;
    Some((
        u64::from(now.wrapping_sub(lii.dwTime)),
        u64::from(lii.dwTime),
    ))
}

pub(super) fn probe_user_hands(unrestricted: bool) -> UserHandsSnapshot {
    let last = last_input();
    let (idle_ms, last_input_stamp) = (last.map_or(0, |(idle, _)| idle), last.map(|(_, at)| at));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::background::{front_window, own_window};
    use crate::win::cursor_guard::WindowsCursorGuard;
    use crate::win::input::{LoanCancel, LoanPermit};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, MoveWindow, SW_SHOWNOACTIVATE, ShowWindow,
    };

    #[test]
    fn a_window_on_another_display_than_allowed_gets_no_input() {
        let hwnd = own_window();
        let (pid, display) = (process_of(hwnd), display_of(hwnd).unwrap());
        let elsewhere = ScreenRect::new(display.x - 1280, display.y, 1280, 720);
        let fence = WindowsCursorGuard::new();
        // Mostly off the display, which stays the nearest one.
        let outside = front_window();
        // SAFETY: the window belongs to this thread.
        unsafe { MoveWindow(outside, display.x - 40, display.y, 50, 50, 0) };
        assert_eq!(display_of(outside).unwrap(), display);
        for (hwnd, onto, pid, display) in [
            (hwnd, None, pid, elsewhere),
            (hwnd, None, pid + 1, display),
            (outside, None, pid, display),
            // The window a drag drops on.
            (hwnd, Some((outside, pid)), pid, display),
            (hwnd, Some((hwnd, pid + 1)), pid, display),
        ] {
            let permit = LoanPermit::new_authorized_with_cancel(1, LoanCancel::default())
                .for_target(pid, display);
            let loan = Loan {
                permit: &permit,
                fence: &fence,
            };
            let mut sent = false;
            let refused = with_front(loan, hwnd as usize as u64, &[], onto, |_| {
                sent = true;
                Ok(())
            });
            assert!(matches!(refused, Err(WindowError::MovedAway(_))));
            assert!(!sent);
        }
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(outside) };
    }

    #[test]
    fn an_app_that_covers_a_point_does_not_take_the_input() {
        let (target, other) = (front_window(), own_window());
        // SAFETY: moves a window of this thread and shows it without focus.
        unsafe {
            // Away from the windows of other tests.
            MoveWindow(target, 600, 400, 50, 50, 0);
            ShowWindow(target, SW_SHOWNOACTIVATE);
        }
        let at = (610, 410);
        let there = window_at(at);
        assert!(!there.is_null());
        assert_eq!(takers(other, &[(at, there)]), [process_of(control_at(at))]);
        assert!(takers(other, &[(at, other)]).is_empty());
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(target) };
    }
}
