//! Windows non-activating popup window styling (`WS_EX_NOACTIVATE` +
//! `WM_MOUSEACTIVATE -> MA_NOACTIVATE`) and Win32 system tray icon bridge
//! (`Shell_NotifyIconW`).
//!
//! Layer rule: `win/` never reaches up into `core/`, `control/`, `ui/`, or `cli`.

use std::sync::mpsc::Receiver;
use thiserror::Error;

/// Events emitted by the Windows notification area (system tray) icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Present,
    TogglePanel,
    OpenSetup,
    StopAutonomy,
    Quit,
}

/// Localized labels passed to the native tray icon and context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayLabels {
    pub tooltip: String,
    pub show_panel: String,
    pub setup_diagnostics: String,
    pub stop_autonomy: String,
    pub quit: String,
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            tooltip: "Agent Screen".into(),
            show_panel: "Show Agent Screen".into(),
            setup_diagnostics: "Setup & Diagnostics".into(),
            stop_autonomy: "Stop Autonomy".into(),
            quit: "Quit".into(),
        }
    }
}

/// Errors returned when configuring Win32 non-activating styles or the system tray.
#[derive(Debug, Error)]
pub enum PopupStyleError {
    #[error("invalid window handle")]
    InvalidHandle,
    #[error("Win32 style or tray operation failed: {0}")]
    Platform(String),
}

/// Extended window style bits needed so floating Peek and Approval cards stay
/// above normal windows without stealing foreground focus or appearing in the taskbar.
pub const NO_ACTIVATE_EX_STYLE_BITS: isize = 0x0800_0000 | 0x0000_0080 | 0x0000_0008;

/// Combine an existing `GWL_EXSTYLE` bitmask with the non-activating floating popup bits
/// (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`).
pub const fn with_no_activate_ex_style(current: isize) -> isize {
    current | NO_ACTIVATE_EX_STYLE_BITS
}

/// Encode a UTF-16 NUL-terminated tray tooltip fitting Win32 `NOTIFYICONDATAW.szTip` (128 code units).
pub fn encode_tray_tooltip(text: &str) -> [u16; 128] {
    let mut out = [0u16; 128];
    let mut idx = 0usize;
    for unit in text.encode_utf16() {
        if idx + 1 >= out.len() {
            break;
        }
        out[idx] = unit;
        idx += 1;
    }
    out[idx] = 0;
    out
}

/// Menu command IDs used by the Win32 tray context menu.
pub const MENU_ID_TOGGLE: usize = 1001;
pub const MENU_ID_SETUP: usize = 1002;
pub const MENU_ID_STOP_AUTONOMY: usize = 1003;
pub const MENU_ID_QUIT: usize = 1004;

/// Map a Win32 `TrackPopupMenuEx` command ID back into a [`TrayEvent`].
pub const fn tray_event_from_command(cmd_id: usize) -> Option<TrayEvent> {
    match cmd_id {
        MENU_ID_TOGGLE => Some(TrayEvent::TogglePanel),
        MENU_ID_SETUP => Some(TrayEvent::OpenSetup),
        MENU_ID_STOP_AUTONOMY => Some(TrayEvent::StopAutonomy),
        MENU_ID_QUIT => Some(TrayEvent::Quit),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) use win_impl::present_existing;

/// Release only a private console created for a GUI launch. An invoking terminal stays attached.
#[cfg(windows)]
pub(crate) fn detach_private_console() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut pid = 0;
    // SAFETY: The one-entry buffer receives at most one PID. Windows returns the total count.
    unsafe {
        if GetConsoleProcessList(&raw mut pid, 1) == 1 && pid == std::process::id() {
            FreeConsole();
        }
    }
}

/// Windows 11 lets apps with custom title bars opt into native rounded corners.
#[cfg(windows)]
pub(crate) fn request_panel_corners(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let pref = DWMWCP_ROUND;
    // SAFETY: The caller supplies the live GPUI panel handle. DWM reads one preference during the call.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd as windows_sys::Win32::Foundation::HWND,
            DWMWA_WINDOW_CORNER_PREFERENCE.cast_unsigned(),
            (&raw const pref).cast(),
            u32::try_from(size_of_val(&pref)).unwrap_or(4),
        );
    }
}

pub use super::window_placement::{
    WindowRect, WorkArea, compute_main_window_rect, compute_popup_rect, primary_work_area,
};

/// Apply `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST` and intercept
/// `WM_MOUSEACTIVATE` to return `MA_NOACTIVATE` so clicking a floating approval
/// or peek surface never steals foreground focus from the user's app.
#[cfg(windows)]
pub fn apply_no_activate_style(hwnd: isize) -> Result<(), PopupStyleError> {
    win_impl::apply_no_activate_style(hwnd)
}

#[cfg(not(windows))]
pub fn apply_no_activate_style(hwnd: isize) -> Result<(), PopupStyleError> {
    if hwnd == 0 {
        return Err(PopupStyleError::InvalidHandle);
    }
    Ok(())
}

/// Owns the Windows system tray icon and its lightweight message-only thread.
pub struct SystemTrayHandle {
    rx: Receiver<TrayEvent>,
    #[cfg(windows)]
    inner: Option<win_impl::TrayThread>,
}

impl SystemTrayHandle {
    /// Start the system tray icon with localized labels.
    pub fn start(labels: &TrayLabels) -> Result<Self, PopupStyleError> {
        #[cfg(windows)]
        {
            let (rx, inner) = win_impl::start_tray(labels.clone())?;
            Ok(Self {
                rx,
                inner: Some(inner),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = labels;
            let (_tx, rx) = std::sync::mpsc::channel();
            Ok(Self { rx })
        }
    }

    /// Drain all pending tray events without blocking the UI thread.
    pub fn drain_events(&self) -> Vec<TrayEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            events.push(ev);
        }
        events
    }
}

#[cfg(windows)]
impl Drop for SystemTrayHandle {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            inner.stop();
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{
        MENU_ID_QUIT, MENU_ID_SETUP, MENU_ID_STOP_AUTONOMY, MENU_ID_TOGGLE, PopupStyleError,
        Receiver, TrayEvent, TrayLabels, encode_tray_tooltip, tray_event_from_command,
        with_no_activate_ex_style,
    };
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::collections::hash_map::Entry;
    use std::ffi::c_void;
    use std::io;
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Sender};
    use std::thread::{self, JoinHandle};
    use windows_sys::Win32::Foundation::{
        GetLastError, HWND, LPARAM, LRESULT, POINT, SetLastError, WPARAM,
    };
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallWindowProcW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowExW, GWL_EXSTYLE, GWLP_USERDATA,
        GWLP_WNDPROC, GetCursorPos, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, HWND_TOPMOST,
        LoadIconW, MA_NOACTIVATE, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
        RegisterClassExW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenuEx, TranslateMessage, WM_APP, WM_CLOSE,
        WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_NULL,
        WM_RBUTTONUP, WNDCLASSEXW, WNDPROC,
    };

    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const WM_PRESENT: u32 = WM_APP + 2;
    const TRAY_CLASS: &str = "AgentScreenWinTrayMessageWindow";

    fn tray_title() -> Vec<u16> {
        let instance = agent_screen_mcp::endpoint::instance().unwrap_or_default();
        utf16_nul(&format!("{TRAY_CLASS}:{instance}"))
    }

    pub(crate) fn present_existing() -> bool {
        let class = utf16_nul(TRAY_CLASS);
        let title = tray_title();
        // SAFETY: Both UTF-16 buffers are NUL-terminated. WM_PRESENT carries no pointers.
        unsafe {
            let hwnd = FindWindowExW(
                HWND_MESSAGE,
                std::ptr::null_mut(),
                class.as_ptr(),
                title.as_ptr(),
            );
            !hwnd.is_null() && PostMessageW(hwnd, WM_PRESENT, 0, 0) != 0
        }
    }

    const TRAY_ICON_UID: u32 = 1;

    static ORIGINAL_WNDPROCS: OnceLock<Mutex<HashMap<isize, WNDPROC>>> = OnceLock::new();

    fn wndproc_map() -> &'static Mutex<HashMap<isize, WNDPROC>> {
        ORIGINAL_WNDPROCS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn apply_no_activate_style(hwnd_raw: isize) -> Result<(), PopupStyleError> {
        if hwnd_raw == 0 {
            return Err(PopupStyleError::InvalidHandle);
        }
        let hwnd = hwnd_raw as HWND;
        // SAFETY: `hwnd` is checked non-null and owned by this process's GPUI window.
        let current = unsafe {
            SetLastError(0);
            let value = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if value == 0 && GetLastError() != 0 {
                return Err(PopupStyleError::Platform(format!(
                    "GetWindowLongPtrW(GWL_EXSTYLE) failed: {}",
                    io::Error::last_os_error()
                )));
            }
            value
        };
        let desired = with_no_activate_ex_style(current);
        if desired != current {
            // SAFETY: applying standard Win32 extended styles (`WS_EX_NOACTIVATE`,
            // `WS_EX_TOOLWINDOW`, `WS_EX_TOPMOST`) to a live window handle.
            unsafe {
                SetLastError(0);
                let prev = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
                if prev == 0 && GetLastError() != 0 {
                    return Err(PopupStyleError::Platform(format!(
                        "SetWindowLongPtrW(GWL_EXSTYLE) failed: {}",
                        io::Error::last_os_error()
                    )));
                }
                if SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                ) == 0
                {
                    return Err(PopupStyleError::Platform(format!(
                        "SetWindowPos(HWND_TOPMOST) failed: {}",
                        io::Error::last_os_error()
                    )));
                }
            }
        }

        let mut map = wndproc_map().lock();
        if let Entry::Vacant(slot) = map.entry(hwnd_raw) {
            let new_proc = (no_activate_wndproc as *const () as usize).cast_signed();
            // SAFETY: replacing the window procedure for a live window in this process
            // while preserving the previous procedure in `ORIGINAL_WNDPROCS`.
            let prev = unsafe {
                SetLastError(0);
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, new_proc)
            };
            if prev == 0 {
                return Err(PopupStyleError::Platform(format!(
                    "SetWindowLongPtrW(GWLP_WNDPROC) failed: {}",
                    io::Error::last_os_error()
                )));
            }
            // SAFETY: Win32 `SetWindowLongPtrW(GWLP_WNDPROC)` returns a valid
            // `WNDPROC` pointer for the previous procedure when non-zero.
            let prev_fn: WNDPROC = unsafe { std::mem::transmute(prev) };
            slot.insert(prev_fn);
        }
        // Best-effort Windows 11 rounded corners + native DWM shadow for floating cards.
        let corner_pref = DWMWCP_ROUND;
        // SAFETY: `hwnd` is a live window handle and `corner_pref` lives for the call.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE.cast_unsigned(),
                (&raw const corner_pref).cast::<c_void>(),
                u32::try_from(size_of::<i32>()).unwrap_or(4),
            );
        }
        Ok(())
    }

    unsafe extern "system" fn no_activate_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_MOUSEACTIVATE {
            return isize::try_from(MA_NOACTIVATE).unwrap_or(3);
        }
        let key = hwnd as isize;
        let orig = if msg == WM_NCDESTROY {
            let removed = wndproc_map().lock().remove(&key);
            if let Some(prev) = removed {
                let prev_ptr = prev.map_or(0, |f| (f as *const () as usize).cast_signed());
                // SAFETY: restoring the original window procedure before final destruction.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev_ptr);
                }
            }
            removed
        } else {
            wndproc_map().lock().get(&key).copied()
        };
        if let Some(prev) = orig {
            // SAFETY: forwarding unhandled messages to the original window procedure.
            unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
        } else {
            // SAFETY: fallback to default Win32 message processing.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }

    pub(super) struct TrayThread {
        hwnd: isize,
        join: Option<JoinHandle<()>>,
    }

    impl TrayThread {
        pub(super) fn stop(mut self) {
            if self.hwnd != 0 {
                // SAFETY: posting `WM_CLOSE` to our own message-only tray window is thread-safe.
                unsafe {
                    PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.join.take() {
                handle.join().ok();
            }
        }
    }

    struct TrayContext {
        tx: Sender<TrayEvent>,
        labels: TrayLabels,
    }

    fn utf16_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn start_tray(
        labels: TrayLabels,
    ) -> Result<(Receiver<TrayEvent>, TrayThread), PopupStyleError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);

        let join = thread::Builder::new()
            .name("agent-screen-win-tray".into())
            .spawn(move || run_tray_loop(tx, &labels, &ready_tx))
            .map_err(|e| PopupStyleError::Platform(format!("failed to spawn tray thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(hwnd)) => Ok((
                rx,
                TrayThread {
                    hwnd,
                    join: Some(join),
                },
            )),
            Ok(Err(err)) => {
                join.join().ok();
                Err(PopupStyleError::Platform(err))
            }
            Err(_) => {
                join.join().ok();
                Err(PopupStyleError::Platform(
                    "tray thread exited before initialization".into(),
                ))
            }
        }
    }

    fn run_tray_loop(
        tx: Sender<TrayEvent>,
        labels: &TrayLabels,
        ready_tx: &mpsc::SyncSender<Result<isize, String>>,
    ) {
        let class_name = utf16_nul(TRAY_CLASS);
        let title = tray_title();
        // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle.
        let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };

        let wc = WNDCLASSEXW {
            cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
            style: 0,
            lpfnWndProc: Some(tray_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        // SAFETY: registering a process-local message window class; re-registration
        // returns 0 with ERROR_CLASS_ALREADY_EXISTS which is safe to ignore.
        unsafe {
            RegisterClassExW(&raw const wc);
        }

        let ctx = Box::new(TrayContext {
            tx,
            labels: labels.clone(),
        });
        let ctx_ptr = Box::into_raw(ctx);

        // SAFETY: creating a message-only window (`HWND_MESSAGE`) owned by this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: `ctx_ptr` was just allocated by `Box::into_raw` and never stored.
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            ready_tx
                .send(Err("CreateWindowExW for tray failed".into()))
                .ok();
            return;
        }
        // SAFETY: storing our heap-allocated `TrayContext` pointer on the window we own.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
        }

        // SAFETY: `NOTIFYICONDATAW` is a plain C struct where all-zeros is a valid initial state.
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0);
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        // GPUI loads the application icon from resource 1 in the executable.
        // SAFETY: The module handle is live and the low word names an integer resource.
        nid.hIcon = unsafe { LoadIconW(hinstance, std::ptr::without_provenance(1)) };
        nid.szTip = encode_tray_tooltip(&labels.tooltip);

        // SAFETY: `nid` is initialized with valid size, window handle, and NUL-terminated tip.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const nid) };
        if added == 0 {
            // SAFETY: cleaning up the message window and owned context on failure.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DestroyWindow(hwnd);
                drop(Box::from_raw(ctx_ptr));
            }
            ready_tx
                .send(Err("Shell_NotifyIconW(NIM_ADD) failed".into()))
                .ok();
            return;
        }

        ready_tx.send(Ok(hwnd as isize)).ok();

        // SAFETY: `MSG` is a plain C struct where all-zeros is a valid initial state.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: standard Win32 thread message loop for our message-only window.
        while unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            // SAFETY: translating and dispatching queued window messages.
            unsafe {
                TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }

        // SAFETY: removing our tray icon and freeing `TrayContext` before thread exit.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &raw const nid);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ctx_ptr));
        }
    }

    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAY_CALLBACK | WM_PRESENT => {
                // SAFETY: reading `GWLP_USERDATA` on our own message-only window.
                let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
                if raw != 0 {
                    // SAFETY: `GWLP_USERDATA` holds our live `TrayContext` while the window runs.
                    let ctx = unsafe { &*(raw as *const c_void).cast::<TrayContext>() };
                    let event_code = u32::try_from(lparam & 0xFFFF).unwrap_or(0);
                    if msg == WM_PRESENT {
                        ctx.tx.send(TrayEvent::Present).ok();
                    } else if event_code == WM_LBUTTONUP {
                        ctx.tx.send(TrayEvent::TogglePanel).ok();
                    } else if event_code == WM_RBUTTONUP || event_code == WM_CONTEXTMENU {
                        show_tray_menu(hwnd, ctx);
                    }
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: destroying our own message-only window triggers `WM_DESTROY`.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: posting quit exits this thread's `GetMessageW` loop.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            // SAFETY: forwarding default messages.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn show_tray_menu(hwnd: HWND, ctx: &TrayContext) {
        // SAFETY: creating a temporary popup menu on the tray thread.
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let show = utf16_nul(&ctx.labels.show_panel);
        let setup = utf16_nul(&ctx.labels.setup_diagnostics);
        let stop = utf16_nul(&ctx.labels.stop_autonomy);
        let quit = utf16_nul(&ctx.labels.quit);

        // SAFETY: `menu` is valid and all UTF-16 strings are NUL-terminated.
        unsafe {
            AppendMenuW(menu, MF_STRING, MENU_ID_TOGGLE, show.as_ptr());
            AppendMenuW(menu, MF_STRING, MENU_ID_SETUP, setup.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_ID_STOP_AUTONOMY, stop.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_ID_QUIT, quit.as_ptr());
        }

        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: reading cursor position and tracking a tray popup menu per MSDN Q135788.
        unsafe {
            GetCursorPos(&raw mut pt);
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenuEx(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            if chosen > 0
                && let Ok(cmd) = usize::try_from(chosen)
                && let Some(ev) = tray_event_from_command(cmd)
            {
                ctx.tx.send(ev).ok();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_activate_style_preserves_existing_bits() {
        let base: isize = 0x0000_0100;
        let combined = with_no_activate_ex_style(base);
        assert_eq!(combined & base, base);
        assert_ne!(combined & 0x0800_0000, 0);
        assert_ne!(combined & 0x0000_0080, 0);
        assert_ne!(combined & 0x0000_0008, 0);
    }

    #[test]
    fn tooltip_encoding_truncates_and_nul_terminates() {
        let long = "Agent Screen ".repeat(20);
        let encoded = encode_tray_tooltip(&long);
        assert_eq!(encoded[127], 0);
        let decoded = String::from_utf16_lossy(&encoded[..127]);
        assert!(decoded.starts_with("Agent Screen"));
    }

    #[test]
    fn tray_command_mapping_covers_all_menu_items() {
        assert_eq!(
            tray_event_from_command(MENU_ID_TOGGLE),
            Some(TrayEvent::TogglePanel)
        );
        assert_eq!(
            tray_event_from_command(MENU_ID_SETUP),
            Some(TrayEvent::OpenSetup)
        );
        assert_eq!(
            tray_event_from_command(MENU_ID_STOP_AUTONOMY),
            Some(TrayEvent::StopAutonomy)
        );
        assert_eq!(tray_event_from_command(MENU_ID_QUIT), Some(TrayEvent::Quit));
        assert_eq!(tray_event_from_command(9999), None);
    }

    #[test]
    fn apply_no_activate_rejects_null_handle() {
        assert!(matches!(
            apply_no_activate_style(0),
            Err(PopupStyleError::InvalidHandle)
        ));
    }
}
