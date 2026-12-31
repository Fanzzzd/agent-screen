//! Windows `WH_MOUSE_LL` low-level mouse hook cursor fence.
//!
//! Keeps the user's real pointer off hidden virtual Agent Displays while
//! leaving physical User Displays untouched, pausing cleanly during an
//! authorized foreground Input Loan or Viewer Pointer Portal.
//!
//! Pure geometry decisions delegate directly to `agent_screen_model::cursor_guard`.

use crate::win::ccd::{ActiveDisplay, ScreenRect};
use crate::win::sudovda::AdapterLuid;
use agent_screen_model::cursor_guard::{
    Decision, GuardDisplay, GuardLayout, GuardRole, classify_display,
};
use agent_screen_model::model::Rect;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;

/// Result of evaluating one observed mouse move against the cursor guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorGuardAction {
    /// Let the pointer move proceed normally.
    Allow,
    /// Pointer entered a guarded Agent Display: swallow the move and snap back.
    PullBack { to_x: i32, to_y: i32 },
}

/// Build a [`GuardLayout`] from the live Windows CCD display list.
///
/// Any display whose `(adapter_luid, target_id)` is in `owned_targets` is
/// classified as guarded unless it is currently in `portal_targets` (Viewer
/// Pointer Portal). Physical displays are classified as [`GuardRole::User`],
/// with the primary physical monitor chosen as the fallback target.
pub fn build_guard_layout(
    active_displays: &[ActiveDisplay],
    owned_targets: &HashSet<(AdapterLuid, u32)>,
    portal_targets: &HashSet<(AdapterLuid, u32)>,
) -> GuardLayout {
    let mut main_display = None;
    let mut displays = Vec::with_capacity(active_displays.len());

    for (idx, disp) in active_displays.iter().enumerate() {
        let id = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let key = (disp.adapter_luid, disp.target_id);
        let owned = owned_targets.contains(&key);
        let allowed = portal_targets.contains(&key);
        let role = classify_display(owned, false, owned, allowed);
        if disp.primary && role == GuardRole::User {
            main_display = Some(id);
        }
        displays.push(GuardDisplay {
            id,
            bounds: screen_rect_to_model(disp.bounds),
            role,
        });
    }

    GuardLayout::from_displays(&displays, main_display)
}

fn screen_rect_to_model(rect: ScreenRect) -> Rect {
    Rect::new(
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width),
        f64::from(rect.height),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped finite screen coordinates always fit in i32"
)]
fn round_to_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Shared, platform-independent state consulted by the `WH_MOUSE_LL` callback.
#[derive(Debug, Default)]
pub struct CursorGuardState {
    layout: GuardLayout,
    last_good: Option<(f64, f64)>,
    loan_depth: u32,
}

impl CursorGuardState {
    pub fn new(layout: GuardLayout) -> Self {
        Self {
            layout,
            last_good: None,
            loan_depth: 0,
        }
    }

    pub fn set_layout(&mut self, layout: GuardLayout) {
        self.layout = layout;
    }

    pub fn is_active(&self) -> bool {
        self.layout.is_active() && self.loan_depth == 0
    }

    pub fn loan_depth(&self) -> u32 {
        self.loan_depth
    }

    /// Pause pointer fencing while an authorized foreground Input Loan runs.
    /// Supports nested/balanced acquire and release calls.
    pub fn begin_loan(&mut self) {
        self.loan_depth = self.loan_depth.saturating_add(1);
    }

    pub fn end_loan(&mut self) {
        self.loan_depth = self.loan_depth.saturating_sub(1);
    }

    /// Evaluate a pointer coordinate observed by `WH_MOUSE_LL`.
    ///
    /// During an active Input Loan (`loan_depth > 0`), pointer moves are allowed
    /// through without recording virtual display coordinates into `last_good`.
    pub fn evaluate_pointer(&mut self, x: i32, y: i32, _injected: bool) -> CursorGuardAction {
        if self.loan_depth > 0 || !self.layout.is_active() {
            return CursorGuardAction::Allow;
        }
        match self
            .layout
            .decide((f64::from(x), f64::from(y)), self.last_good)
        {
            Decision::Keep { last_good } => {
                self.last_good = Some(last_good);
                CursorGuardAction::Allow
            }
            Decision::Ignore => CursorGuardAction::Allow,
            Decision::PullBack { to } => CursorGuardAction::PullBack {
                to_x: round_to_i32(to.0),
                to_y: round_to_i32(to.1),
            },
        }
    }
}

/// RAII handle for a running `WH_MOUSE_LL` cursor guard hook thread on Windows
/// (a lightweight state container on non-Windows hosts).
pub struct WindowsCursorGuard {
    state: Arc<Mutex<CursorGuardState>>,
    #[cfg(windows)]
    hook_thread: Mutex<Option<win_hook::HookThread>>,
}

impl Default for WindowsCursorGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsCursorGuard {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CursorGuardState::default())),
            #[cfg(windows)]
            hook_thread: Mutex::new(None),
        }
    }

    pub fn state(&self) -> Arc<Mutex<CursorGuardState>> {
        Arc::clone(&self.state)
    }

    /// Update the active display geometry. On Windows, installs the `WH_MOUSE_LL`
    /// hook when at least one Agent Display is guarded and uninstalls it when none remain.
    pub fn update_layout(&self, layout: GuardLayout) {
        let should_run = layout.is_active();
        self.state.lock().set_layout(layout);
        #[cfg(windows)]
        {
            let mut slot = self.hook_thread.lock();
            if should_run {
                if slot.is_none() {
                    match win_hook::HookThread::spawn(Arc::clone(&self.state)) {
                        Ok(thread) => *slot = Some(thread),
                        Err(err) => {
                            tracing::warn!(%err, "windows: failed to install WH_MOUSE_LL hook");
                        }
                    }
                }
            } else if let Some(thread) = slot.take() {
                thread.stop();
            }
        }
        #[cfg(not(windows))]
        {
            let _ = should_run;
        }
    }

    /// Let the pointer into Agent Displays until the result drops, for the input of a loan.
    pub fn pause(&self) -> FencePause<'_> {
        self.state.lock().begin_loan();
        FencePause(self)
    }
}

/// The cursor fence is open while this lives.
#[must_use]
pub struct FencePause<'a>(&'a WindowsCursorGuard);

impl Drop for FencePause<'_> {
    fn drop(&mut self) {
        self.0.state.lock().end_loan();
    }
}

#[cfg(windows)]
impl Drop for WindowsCursorGuard {
    fn drop(&mut self) {
        if let Some(thread) = self.hook_thread.lock().take() {
            thread.stop();
        }
    }
}

#[cfg(windows)]
mod win_hook {
    use super::{CursorGuardAction, CursorGuardState};
    use parking_lot::Mutex;
    use std::io;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, LLMHF_INJECTED, MSG,
        MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetCursorPos,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_MOUSEMOVE,
        WM_QUIT,
    };

    static ACTIVE_STATE: Mutex<Option<Arc<Mutex<CursorGuardState>>>> = Mutex::new(None);

    pub(super) struct HookThread {
        thread_id: u32,
        exited: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl HookThread {
        pub(super) fn spawn(state: Arc<Mutex<CursorGuardState>>) -> io::Result<Self> {
            let (tx, rx) = mpsc::sync_channel::<io::Result<u32>>(1);
            let exited = Arc::new(AtomicBool::new(false));
            let exited_bg = Arc::clone(&exited);
            let handle = thread::Builder::new()
                .name("agent-screen-cursor-guard".into())
                .spawn(move || {
                    run_hook_loop(state, &tx);
                    exited_bg.store(true, Ordering::SeqCst);
                })?;
            match rx.recv() {
                Ok(Ok(thread_id)) => Ok(Self {
                    thread_id,
                    exited,
                    handle: Some(handle),
                }),
                Ok(Err(err)) => {
                    drop(handle.join());
                    Err(err)
                }
                Err(_) => {
                    drop(handle.join());
                    Err(io::Error::other("cursor guard thread exited prematurely"))
                }
            }
        }

        pub(super) fn stop(mut self) {
            let mut posted = false;
            for _ in 0..5 {
                if self.exited.load(Ordering::SeqCst) {
                    posted = true;
                    break;
                }
                // SAFETY: `PostThreadMessageW(WM_QUIT)` targets a thread whose message
                // queue was created via `PeekMessageW` prior to signaling readiness.
                if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } != 0 {
                    posted = true;
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if !posted {
                tracing::warn!(
                    thread_id = self.thread_id,
                    "windows: failed to post WM_QUIT to WH_MOUSE_LL cursor guard thread"
                );
                let deadline = Instant::now() + Duration::from_millis(200);
                while !self.exited.load(Ordering::SeqCst) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            if (posted || self.exited.load(Ordering::SeqCst))
                && let Some(handle) = self.handle.take()
            {
                drop(handle.join());
            }
        }
    }

    fn run_hook_loop(
        state: Arc<Mutex<CursorGuardState>>,
        ready: &mpsc::SyncSender<io::Result<u32>>,
    ) {
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let thread_id = unsafe { GetCurrentThreadId() };
        // SAFETY: `MSG` is a C POD struct.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: `PeekMessageW(..., PM_NOREMOVE)` forces Windows to create this thread's
        // message queue before `ready` is signaled.
        unsafe {
            PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        }
        *ACTIVE_STATE.lock() = Some(state);

        // SAFETY: `low_level_mouse_proc` matches `HOOKPROC`; `hmod` is null for `WH_MOUSE_LL`.
        let hook: HHOOK =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), null_mut(), 0) };
        if hook.is_null() {
            let err = io::Error::last_os_error();
            *ACTIVE_STATE.lock() = None;
            drop(ready.send(Err(err)));
            return;
        }
        drop(ready.send(Ok(thread_id)));

        // SAFETY: standard Win32 thread message loop for a low-level hook.
        while unsafe { GetMessageW(&raw mut msg, null_mut(), 0, 0) } > 0 {
            // SAFETY: `msg` was populated by `GetMessageW` on this thread.
            unsafe {
                TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }

        // SAFETY: `hook` is a valid HHOOK installed on this thread.
        unsafe {
            UnhookWindowsHookEx(hook);
        }
        *ACTIVE_STATE.lock() = None;
    }

    unsafe extern "system" fn low_level_mouse_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code >= HC_ACTION.cast_signed() && w_param == WM_MOUSEMOVE as WPARAM && l_param != 0 {
            // SAFETY: When `n_code >= 0`, Windows guarantees `l_param` points to `MSLLHOOKSTRUCT`.
            let info = unsafe { &*(l_param as *const MSLLHOOKSTRUCT) };
            let injected = (info.flags & LLMHF_INJECTED) != 0;
            // Never block inside WH_MOUSE_LL: use `try_lock` so the OS hook timeout cannot trigger.
            let action = ACTIVE_STATE
                .try_lock()
                .and_then(|slot| {
                    slot.as_ref().and_then(|arc| {
                        arc.try_lock()
                            .map(|mut s| s.evaluate_pointer(info.pt.x, info.pt.y, injected))
                    })
                })
                .unwrap_or(CursorGuardAction::Allow);
            if let CursorGuardAction::PullBack { to_x, to_y } = action {
                // SAFETY: `SetCursorPos` takes screen coordinates on the current desktop.
                unsafe {
                    SetCursorPos(to_x, to_y);
                }
                return 1;
            }
        }
        // SAFETY: Forwarding unhandled hook events to the next hook in the chain.
        unsafe { CallNextHookEx(null_mut(), n_code, w_param, l_param) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical_primary() -> ActiveDisplay {
        ActiveDisplay {
            adapter_luid: AdapterLuid {
                low_part: 1,
                high_part: 0,
            },
            source_id: 0,
            target_id: 10,
            device_name: r"\\.\DISPLAY1".into(),
            friendly_name: "Primary".into(),
            bounds: ScreenRect::new(0, 0, 2560, 1440),
            primary: true,
            refresh_hz: 60,
        }
    }

    fn virtual_agent_display() -> ActiveDisplay {
        ActiveDisplay {
            adapter_luid: AdapterLuid {
                low_part: 77,
                high_part: 0,
            },
            source_id: 1,
            target_id: 101,
            device_name: r"\\.\DISPLAY2".into(),
            friendly_name: "Agent Screen".into(),
            bounds: ScreenRect::new(2560, 1440, 1920, 1080),
            primary: false,
            refresh_hz: 60,
        }
    }

    #[test]
    fn cursor_guard_pulls_pointer_back_from_agent_display_to_last_good() {
        let displays = vec![physical_primary(), virtual_agent_display()];
        let owned = HashSet::from([(
            AdapterLuid {
                low_part: 77,
                high_part: 0,
            },
            101,
        )]);
        let layout = build_guard_layout(&displays, &owned, &HashSet::new());
        let mut guard = CursorGuardState::new(layout);
        assert!(guard.is_active());

        // Move on physical monitor updates `last_good`.
        assert_eq!(
            guard.evaluate_pointer(500, 600, false),
            CursorGuardAction::Allow
        );

        // Crossing into the Agent Display pulls back to `last_good`.
        assert_eq!(
            guard.evaluate_pointer(2800, 1600, false),
            CursorGuardAction::PullBack {
                to_x: 500,
                to_y: 600
            }
        );
    }

    #[test]
    fn cursor_guard_falls_back_to_primary_center_without_prior_last_good() {
        let displays = vec![physical_primary(), virtual_agent_display()];
        let owned = HashSet::from([(
            AdapterLuid {
                low_part: 77,
                high_part: 0,
            },
            101,
        )]);
        let layout = build_guard_layout(&displays, &owned, &HashSet::new());
        let mut guard = CursorGuardState::new(layout);

        assert_eq!(
            guard.evaluate_pointer(2800, 1600, false),
            CursorGuardAction::PullBack {
                to_x: 1280,
                to_y: 720
            }
        );
    }

    #[test]
    fn cursor_guard_pauses_during_nested_loan_and_never_pollutes_last_good() {
        let displays = vec![physical_primary(), virtual_agent_display()];
        let owned = HashSet::from([(
            AdapterLuid {
                low_part: 77,
                high_part: 0,
            },
            101,
        )]);
        let layout = build_guard_layout(&displays, &owned, &HashSet::new());
        let mut guard = CursorGuardState::new(layout);

        assert_eq!(
            guard.evaluate_pointer(300, 400, false),
            CursorGuardAction::Allow
        );
        guard.begin_loan();
        guard.begin_loan();
        assert!(!guard.is_active());

        // Loan pointer moves on the Agent Display are allowed through.
        assert_eq!(
            guard.evaluate_pointer(3000, 1800, true),
            CursorGuardAction::Allow
        );

        guard.end_loan();
        assert!(!guard.is_active());
        guard.end_loan();
        assert!(guard.is_active());

        // After the loan ends, crossing back into the Agent Display returns to (300, 400).
        assert_eq!(
            guard.evaluate_pointer(3000, 1800, false),
            CursorGuardAction::PullBack {
                to_x: 300,
                to_y: 400
            }
        );
    }

    #[test]
    fn portal_display_is_not_guarded() {
        let displays = vec![physical_primary(), virtual_agent_display()];
        let key = (
            AdapterLuid {
                low_part: 77,
                high_part: 0,
            },
            101,
        );
        let owned = HashSet::from([key]);
        let portal = HashSet::from([key]);
        let layout = build_guard_layout(&displays, &owned, &portal);
        let mut guard = CursorGuardState::new(layout);
        assert!(!guard.is_active());
        assert_eq!(
            guard.evaluate_pointer(3000, 1800, false),
            CursorGuardAction::Allow
        );
    }

    #[test]
    fn the_fence_opens_only_while_a_loan_sends() {
        let guard = WindowsCursorGuard::new();
        let sending = guard.pause();
        assert_eq!(guard.state.lock().loan_depth(), 1);
        drop(sending);
        assert_eq!(guard.state.lock().loan_depth(), 0);
    }
}
