//! Keep phone window input off the user's windows (ADR 0001): refuse input
//! while the phone's app is in front for an agent, or while another of its
//! windows holds key focus, and route background events with SkyLight's
//! focus-without-raise.

use super::post::warn_throttle;
use crate::mac::ax;
use crate::model::WindowTarget;
use std::cell::Cell;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn SSFocusWithoutRaise(pid: i32, window: u32) -> bool;
}

const FRONT_APP: &str = "the phone's window belongs to the app that is in front on the user's screen, so input would reach the user's window; wait until the user switches to another app, then retry";
const OTHER_WINDOW_FOCUSED: &str = "another window of the phone's app has key focus, so input would reach or take the user's window; ask the user to click the phone's window once, or close the other window, then retry";

thread_local! {
    /// Set while the input on this thread is the user's own, from the
    /// phone's Viewer (`as_user`).
    static USER: Cell<bool> = const { Cell::new(false) };
}

/// The last window focused for phone input: pid, window id, when, and the
/// activation count then.
type LastFocus = Option<(i32, u32, Instant, u64)>;

fn last_focus() -> std::sync::MutexGuard<'static, LastFocus> {
    static FOCUS: OnceLock<Mutex<LastFocus>> = OnceLock::new();
    FOCUS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Run `f` with its input to phone windows counted as the user's: their
/// click or key in the phone's Viewer. The phone's app being in front on
/// their screen is then no reason to refuse it, as the input is theirs and
/// goes to the phone's own window. The user had iPhone Mirroring in front
/// after opening it, and every Viewer button did nothing.
pub(crate) fn as_user<T>(f: impl FnOnce() -> T) -> T {
    struct ResetUser(bool);
    impl Drop for ResetUser {
        fn drop(&mut self) {
            USER.with(|u| u.set(self.0));
        }
    }
    let prev = USER.with(|u| u.replace(true));
    let _guard = ResetUser(prev);
    f()
}

/// Whether the phone's app in front on the user's screen refuses this
/// input: an agent's, not the user's own (`as_user`).
fn front_refuses(pid: i32) -> bool {
    !USER.with(Cell::get) && crate::mac::input::is_front(pid)
}

/// Refuse with the front-app reason when the user brought the phone's app
/// to the front mid-input (checked between typed chunks).
pub(super) fn still_background(pid: i32) -> Result<(), String> {
    if front_refuses(pid) {
        return Err(FRONT_APP.into());
    }
    Ok(())
}

/// Refuse input that would reach the user rather than the phone's window
/// (ADR 0001): iPhone Mirroring and Simulator.app windows sit on the user's
/// screen, so their app may be the one the user is using, or another of its
/// windows (a second Simulator device) may hold its key focus. The user's
/// own input from the Viewer may go to an app in front (`as_user`), never
/// to another of its windows.
pub(crate) fn guard(target: WindowTarget) -> Result<(), String> {
    still_background(target.pid)?;
    if let Some(focused) = ax::focused_window_id(target.pid)
        && focused != target.window_id
    {
        return Err(OTHER_WINDOW_FOCUSED.into());
    }
    Ok(())
}

/// What `focus_window` routes: pointer and scroll events carry their
/// window number; keys go to the app's key window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Routed {
    Pointer,
    Keys,
}

/// Whether `focus_window` may skip the synchronous AX `focused_window_id`
/// check for pointer/scroll input: allowed when we verified this exact window
/// within 400 ms with no app activation in between AND either the app is in
/// the background or the input is the user's own Viewer input (`as_user`).
fn can_skip_focus_check(recent: bool, routed: Routed, as_user: bool, is_front: bool) -> bool {
    recent && routed == Routed::Pointer && (as_user || !is_front)
}

/// Ask SkyLight to route background events to `target` without raising it,
/// after [`guard`] says the input stays off the user's windows.
/// Pointer input skips the focus lookup and the 45 ms settle pause when we
/// focused this window within 400 ms, so rapid Viewer clicks, drags and
/// trackpad scrolls stay zero-latency; keys are checked every time, since
/// they go to the app's key window whatever window number they carry.
pub(super) fn focus_window(target: WindowTarget, routed: Routed) -> Result<(), String> {
    let now = Instant::now();
    let mut last = last_focus();
    // An activation in between (the user switched apps or windows) voids
    // the shortcut: the focus lookup runs again.
    let activations = crate::mac::input::activations();
    let recent = last.is_some_and(|(p, w, at, seen)| {
        p == target.pid
            && w == target.window_id
            && seen == activations
            && now.duration_since(at) < Duration::from_millis(400)
    });
    let is_user = USER.with(Cell::get);
    let is_front = crate::mac::input::is_front(target.pid);
    // When the check may be skipped, either the target app is in the
    // background (so its focused window cannot change without incrementing
    // `activations`) or this is a continuous user-driven Viewer
    // pointer/scroll stream already verified within 400 ms.
    if !can_skip_focus_check(recent, routed, is_user, is_front) {
        guard(target)?;
    }
    if recent {
        *last = Some((target.pid, target.window_id, now, activations));
        return Ok(());
    }
    drop(last);
    // SAFETY: `SSFocusWithoutRaise` takes a pid and window number by value
    // and touches no caller memory.
    let focused = unsafe { SSFocusWithoutRaise(target.pid, target.window_id) };
    if focused {
        warn_throttle().clear(&format!("focus:{}:{}", target.pid, target.window_id));
        *last_focus() = Some((target.pid, target.window_id, now, activations));
        thread::sleep(Duration::from_millis(45));
    } else if is_front {
        // Expected by design: `SSFocusWithoutRaise` intentionally leaves the
        // front app alone (e.g. `as_user` clicking into a front Mirroring window).
        *last_focus() = Some((target.pid, target.window_id, now, activations));
    } else {
        warn_throttle().warn(
            &format!("focus:{}:{}", target.pid, target.window_id),
            &format!(
                "window_input: SSFocusWithoutRaise returned false for background pid={} window={}",
                target.pid, target.window_id
            ),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_window_shortcut_allows_as_user_front_window_and_blocks_agent_front_window() {
        use Routed::{Keys, Pointer};
        assert!(can_skip_focus_check(true, Pointer, true, true));
        assert!(!can_skip_focus_check(true, Pointer, false, true));
        assert!(can_skip_focus_check(true, Pointer, false, false));
        assert!(!can_skip_focus_check(true, Keys, true, true));
        assert!(!can_skip_focus_check(false, Pointer, true, true));
        assert!(!can_skip_focus_check(false, Pointer, false, false));
    }

    #[test]
    fn as_user_restores_flag_across_nesting_and_panic() {
        assert!(!USER.with(Cell::get));
        as_user(|| {
            assert!(USER.with(Cell::get));
            as_user(|| {
                assert!(USER.with(Cell::get));
            });
            assert!(USER.with(Cell::get));
        });
        assert!(!USER.with(Cell::get));

        let panicked = std::panic::catch_unwind(|| {
            as_user(|| {
                assert!(USER.with(Cell::get));
                panic!("simulated failure inside as_user");
            });
        });
        assert!(panicked.is_err());
        assert!(!USER.with(Cell::get));
    }
}
