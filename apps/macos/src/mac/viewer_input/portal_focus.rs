//! Focus and activation guard for the Viewer Pointer Portal.
//!
//! When the user interacts with an app on an Agent Display through the Portal,
//! macOS activates that app directly through WindowServer. This module tracks
//! which Agent Display is authorized for user-driven Portal focus, remembers
//! the user's prior frontmost app to restore when Takeover ends or the Viewer
//! leaves that display, and prevents Agent Screen's focus-steal guards from
//! fighting the user's Portal clicks.

use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Grace window after a Portal click or scroll during which a delayed
/// `NSWorkspaceDidActivateApplicationNotification` is still recognized as
/// user-authorized.
const GRACE: Duration = Duration::from_millis(1500);

/// Short cache lifetime for PIDs observed on the active Portal display so
/// repeated activation checks within one event burst avoid redundant
/// WindowServer window-list queries.
const PID_CACHE_TTL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct PortalFocusState {
    portal_display: Option<u32>,
    authorized_until: Option<(u32, Instant)>,
    saved_user_front: Option<i32>,
    pid_cache: Option<(u32, Instant, HashSet<i32>)>,
}

impl PortalFocusState {
    const fn new() -> Self {
        Self {
            portal_display: None,
            authorized_until: None,
            saved_user_front: None,
            pid_cache: None,
        }
    }

    fn active_display(&self, now: Instant) -> Option<u32> {
        if let Some(display) = self.portal_display {
            return Some(display);
        }
        self.authorized_until
            .filter(|&(_, until)| now <= until)
            .map(|(display, _)| display)
    }

    #[cfg(test)]
    fn display_authorized(&self, display: u32, now: Instant) -> bool {
        self.portal_display == Some(display)
            || self
                .authorized_until
                .is_some_and(|(d, until)| d == display && now <= until)
    }

    fn record_interaction(&mut self, display: u32, now: Instant) {
        if self.portal_display != Some(display) {
            self.pid_cache = None;
        }
        self.portal_display = Some(display);
        self.authorized_until = Some((display, now + GRACE));
    }

    fn maybe_save_user_front(
        &mut self,
        display: u32,
        candidate: Option<i32>,
        own_pid: i32,
        is_agent_or_on_display: bool,
    ) {
        if self.saved_user_front.is_some() || self.portal_display != Some(display) {
            return;
        }
        if let Some(pid) = candidate
            && pid > 0
            && pid != own_pid
            && !is_agent_or_on_display
        {
            self.saved_user_front = Some(pid);
        }
    }

    #[cfg(test)]
    fn allows_activation_at(
        &self,
        pid: i32,
        own_pid: i32,
        app_displays: &[u32],
        now: Instant,
    ) -> bool {
        if pid <= 0 || pid == own_pid {
            return false;
        }
        app_displays
            .iter()
            .any(|&display| self.display_authorized(display, now))
    }

    fn clear_all(&mut self) {
        self.portal_display = None;
        self.authorized_until = None;
        self.saved_user_front = None;
        self.pid_cache = None;
    }

    fn finish_display(&mut self, display: u32) -> Option<i32> {
        // Never clobber state if the user has already moved to another display.
        if let Some(active) = self.portal_display
            && active != display
        {
            return None;
        }
        if self.portal_display == Some(display) {
            self.portal_display = None;
        }
        if self.authorized_until.is_some_and(|(d, _)| d == display) {
            self.authorized_until = None;
        }
        if self
            .pid_cache
            .as_ref()
            .is_some_and(|(d, _, _)| *d == display)
        {
            self.pid_cache = None;
        }
        self.saved_user_front.take()
    }
}

static STATE: Mutex<PortalFocusState> = Mutex::new(PortalFocusState::new());

/// Serial queue ordering `maybe_save_user_front` ahead of `take_return_front`
/// so a rapid Portal click followed by closing the Viewer or ending Takeover
/// never drops the user's saved frontmost app.
static FOCUS_QUEUE: LazyLock<dispatch2::DispatchRetained<dispatch2::DispatchQueue>> =
    LazyLock::new(|| dispatch2::DispatchQueue::new("app.agentscreen.portal-focus", None));

/// Record a user Portal click/scroll on `display`, extend the authorization
/// grace window synchronously, and asynchronously verify and capture
/// `current_front` as the user's return-to app so the HID tap thread never
/// blocks on a `CGWindowList` query.
pub(crate) fn note_portal_interaction(display: u32, current_front: Option<i32>) {
    let now = Instant::now();
    let own = crate::num::own_pid();
    let candidate = {
        let mut state = STATE.lock();
        state.record_interaction(display, now);
        if state.saved_user_front.is_some() {
            None
        } else {
            current_front
                .filter(|&pid| pid > 0 && pid != own && !crate::mac::devtools::is_agents(pid))
        }
    };
    let Some(front) = candidate else {
        return;
    };
    FOCUS_QUEUE.exec_async(move || {
        let on_display = pid_has_window_on_display(front, display, now);
        STATE
            .lock()
            .maybe_save_user_front(display, Some(front), own, on_display);
    });
}

/// Queue focus restoration on the same serial queue as `note_portal_interaction`
/// so any pending `maybe_save_user_front` completes first.
pub(crate) fn restore_front_async(display: u32) {
    FOCUS_QUEUE.exec_async(move || {
        if let Some(pid) = take_return_front(display) {
            crate::mac::ime::return_front_unless(pid, || false);
        }
    });
}

/// Currently active or grace-window Portal display, if any.
pub(crate) fn active_display() -> Option<u32> {
    STATE.lock().active_display(Instant::now())
}

/// Whether Portal focus is currently active or within its grace window.
pub(crate) fn any_active() -> bool {
    active_display().is_some()
}

/// Whether activating `pid` (which has windows on `app_displays`) is
/// user-authorized by the currently active or recently interacted Portal
/// display.
#[cfg(test)]
pub(crate) fn allows_activation(pid: i32, app_displays: &[u32]) -> bool {
    let own = crate::num::own_pid();
    STATE
        .lock()
        .allows_activation_at(pid, own, app_displays, Instant::now())
}

/// Fast check for `launch_front`, `transit`, and `handover`: returns `true`
/// when `pid` has a visible window on the active or recently interacted Portal
/// display. Returns `false` immediately without touching WindowServer whenever
/// no Portal display is active or within its grace window.
pub(crate) fn allows_pid(pid: i32) -> bool {
    if pid <= 0 || pid == crate::num::own_pid() {
        return false;
    }
    let now = Instant::now();
    let display = {
        let state = STATE.lock();
        let Some(display) = state.active_display(now) else {
            return false;
        };
        if let Some((cached_display, fetched_at, ref pids)) = state.pid_cache
            && cached_display == display
            && now.saturating_duration_since(fetched_at) < PID_CACHE_TTL
            && pids.contains(&pid)
        {
            return true;
        }
        display
    };
    let pids = scan_pids_on_display(display);
    let allowed = pids.contains(&pid);
    let mut state = STATE.lock();
    if state.active_display(now) == Some(display) {
        state.pid_cache = Some((display, Instant::now(), pids));
    }
    allowed
}

/// Clear saved Portal focus state when the user explicitly switches to an app
/// on a User Display. Ignores Agent Screen itself, agents' browser instances,
/// and apps currently authorized on the Portal display.
pub(crate) fn note_user_switched_away(pid: i32) {
    if pid <= 0 || pid == crate::num::own_pid() || crate::mac::devtools::is_agents(pid) {
        return;
    }
    let now = Instant::now();
    let active = {
        let state = STATE.lock();
        if state.active_display(now).is_none() && state.saved_user_front.is_none() {
            return;
        }
        state.active_display(now)
    };
    if let Some(display) = active
        && pid_has_window_on_display(pid, display, now)
    {
        return;
    }
    STATE.lock().clear_all();
}

/// Called when Takeover ends or the Viewer closes/switches away from `display`.
/// Clears Portal focus state for `display` and returns `saved_user_front` when
/// the current frontmost app is Agent Screen itself (e.g. from clicking the
/// Viewer header's "Let ... Continue" or Close button), an app on `display`, or
/// an agents' browser instance, and is not already `saved_user_front`.
pub(crate) fn take_return_front(display: u32) -> Option<i32> {
    let saved = STATE.lock().finish_display(display)?;
    let front = current_front_pid()?;
    let front_on_display = front == crate::num::own_pid()
        || crate::mac::devtools::is_agents(front)
        || scan_pids_on_display(display).contains(&front);
    select_return_front(saved, Some(front), front_on_display)
}

fn select_return_front(
    saved: i32,
    current_front: Option<i32>,
    front_on_display_or_agents: bool,
) -> Option<i32> {
    let front = current_front?;
    if front == saved || !front_on_display_or_agents {
        return None;
    }
    Some(saved)
}

fn current_front_pid() -> Option<i32> {
    let front = crate::mac::input::server_front();
    if front > 0 {
        return Some(front);
    }
    crate::mac::input::front()
}

fn pid_has_window_on_display(pid: i32, display: u32, now: Instant) -> bool {
    {
        let state = STATE.lock();
        if let Some((cached_display, fetched_at, ref pids)) = state.pid_cache
            && cached_display == display
            && now.saturating_duration_since(fetched_at) < PID_CACHE_TTL
            && pids.contains(&pid)
        {
            return true;
        }
    }
    let pids = scan_pids_on_display(display);
    let present = pids.contains(&pid);
    let mut state = STATE.lock();
    if state.active_display(now) == Some(display) {
        state.pid_cache = Some((display, Instant::now(), pids));
    }
    present
}

fn scan_pids_on_display(display: u32) -> HashSet<i32> {
    let bounds = crate::mac::cg::display_bounds(display);
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return HashSet::new();
    }
    let pids = std::cell::RefCell::new(HashSet::new());
    let _ = crate::mac::cg::on_screen_ids_where(|pid, layer, frame| {
        if (0..=8).contains(&layer)
            && frame.width > 40.0
            && frame.height > 40.0
            && bounds.contains(frame.mid())
        {
            pids.borrow_mut().insert(pid);
        }
        false
    });
    pids.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN_PID: i32 = 999;

    #[test]
    fn interaction_authorizes_portal_display_and_captures_first_user_front() {
        let mut state = PortalFocusState::new();
        let t0 = Instant::now();

        state.record_interaction(42, t0);
        state.maybe_save_user_front(42, Some(100), OWN_PID, false);
        assert_eq!(state.saved_user_front, Some(100));
        assert!(state.allows_activation_at(200, OWN_PID, &[42], t0));
        assert!(state.allows_activation_at(200, OWN_PID, &[7, 42], t0));
        assert!(!state.allows_activation_at(200, OWN_PID, &[7], t0));
        assert!(!state.allows_activation_at(OWN_PID, OWN_PID, &[42], t0));

        // Subsequent interactions preserve the original saved user front.
        state.record_interaction(42, t0 + Duration::from_millis(50));
        state.maybe_save_user_front(42, Some(200), OWN_PID, false);
        assert_eq!(state.saved_user_front, Some(100));
    }

    #[test]
    fn interaction_skips_saving_own_pid_or_app_on_portal_display() {
        let mut state = PortalFocusState::new();
        let t0 = Instant::now();

        state.record_interaction(42, t0);
        state.maybe_save_user_front(42, Some(OWN_PID), OWN_PID, false);
        assert_eq!(state.saved_user_front, None);

        state.maybe_save_user_front(42, Some(200), OWN_PID, true);
        assert_eq!(state.saved_user_front, None);

        state.maybe_save_user_front(42, Some(100), OWN_PID, false);
        assert_eq!(state.saved_user_front, Some(100));
    }

    #[test]
    fn grace_window_keeps_authorization_briefly_after_portal_display_clears() {
        let mut state = PortalFocusState::new();
        let t0 = Instant::now();

        state.record_interaction(42, t0);
        state.portal_display = None;

        assert!(state.allows_activation_at(200, OWN_PID, &[42], t0 + Duration::from_millis(1000)));
        assert!(state.allows_activation_at(200, OWN_PID, &[42], t0 + GRACE));
        assert!(!state.allows_activation_at(
            200,
            OWN_PID,
            &[42],
            t0 + GRACE + Duration::from_millis(1)
        ));
    }

    #[test]
    fn user_switch_clears_portal_state() {
        let mut state = PortalFocusState::new();
        let t0 = Instant::now();

        state.record_interaction(42, t0);
        state.maybe_save_user_front(42, Some(100), OWN_PID, false);
        state.clear_all();

        assert_eq!(state.portal_display, None);
        assert_eq!(state.authorized_until, None);
        assert_eq!(state.saved_user_front, None);
        assert!(!state.allows_activation_at(200, OWN_PID, &[42], t0));
    }

    #[test]
    fn finish_display_returns_saved_front_only_for_matching_display_and_valid_front() {
        let mut state = PortalFocusState::new();
        let t0 = Instant::now();

        state.record_interaction(42, t0);
        state.maybe_save_user_front(42, Some(100), OWN_PID, false);

        // Ending a different display must leave active display 42 untouched.
        assert_eq!(state.finish_display(99), None);
        assert_eq!(state.portal_display, Some(42));
        assert_eq!(state.saved_user_front, Some(100));

        // Ending display 42 clears state and yields saved front 100.
        let saved = state.finish_display(42).unwrap();
        assert_eq!(saved, 100);
        assert_eq!(state.portal_display, None);
        assert_eq!(state.authorized_until, None);
        assert_eq!(state.saved_user_front, None);

        // Return saved front only when the current frontmost app is on the display
        // (or is an agents' browser instance) and differs from saved.
        assert_eq!(select_return_front(saved, Some(200), true), Some(100));
        assert_eq!(select_return_front(saved, Some(200), false), None);
        assert_eq!(select_return_front(saved, Some(100), true), None);
        assert_eq!(select_return_front(saved, None, true), None);
    }

    #[test]
    fn public_api_rejects_invalid_and_own_pids() {
        let own = crate::num::own_pid();
        assert!(!allows_activation(0, &[42]));
        assert!(!allows_activation(-1, &[42]));
        assert!(!allows_activation(own, &[42]));
        assert!(!allows_pid(0));
        assert!(!allows_pid(-1));
        assert!(!allows_pid(own));
    }
}
