//! Has a background app take itself for active while an agent works in one
//! of its windows. `AppKit` drops input in an app it counts as inactive: a
//! click on a table row, a menu shortcut, type-ahead in a pop-up button.
//! Only the app hears of it: `WindowServer`'s front app, the window order
//! and the user's keyboard stay as they are.

use super::focus::WakeOutcome;
use super::worker::Worker;
use super::{app_or_host_front_state, on_agent_display_at};
use crate::mac::{ax, cg, devtools};
use crate::model::WindowTarget;
use agent_screen_model::devtools::Engine;
use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

/// How long an app may take to take itself for active, with the window key.
const SETTLE: Duration = Duration::from_millis(300);

/// How long an app stays active after an agent's last input: longer than an
/// agent thinks between two steps, since a popover closes when its app
/// stops being active.
const KEPT: Duration = Duration::from_secs(60);

/// An app told that it is active, until this drops.
pub(super) struct Active {
    window: WindowTarget,
    pub(super) until: Instant,
}

impl Drop for Active {
    fn drop(&mut self) {
        let WindowTarget { pid, window_id } = self.window;
        // SAFETY: plain integers in; the native side checks SkyLight's symbols and the processes before acting on them.
        unsafe { super::SSUnfocusForHost(pid, pid, window_id) };
    }
}

/// Whether the app says it is active, and `window` its key window.
fn is_active_on(window: WindowTarget) -> bool {
    ax::attribute(&ax::application(window.pid), "AXFrontmost").is_some_and(|value| {
        value
            .downcast_ref::<objc2_core_foundation::CFBoolean>()
            .is_some_and(objc2_core_foundation::CFBoolean::as_bool)
    }) && ax::focused_window_id(window.pid) == Some(window.window_id)
}

/// The app's windows that show on a screen of the user's.
fn on_users_screens(pid: i32) -> BTreeSet<u32> {
    cg::on_screen_where(|owner, _, bounds| owner == pid && !on_agent_display_at(bounds))
        .into_iter()
        .map(|w| w.target.window_id)
        .collect()
}

/// Electron reports an activation to its app as the user's (#273), and a
/// Chromium page takes background input without one.
fn takes_activation(pid: i32) -> bool {
    matches!(devtools::engine(pid), Some(Engine::WebKit))
}

impl Worker {
    /// Have `window`'s app take itself for active with `window` key, or stay
    /// so. False when it can't be, and the window needs waking otherwise.
    pub(super) fn hold_active(&mut self, window: WindowTarget, stopped: &dyn Fn() -> bool) -> bool {
        let background = || app_or_host_front_state(window, window).is_background();
        if !background() || self.never_active.contains(&window.pid) {
            return false;
        }
        drop(self.active.take_if(|held| held.window.pid != window.pid));
        if self.active.is_some() && is_active_on(window) {
            self.keep_active(window);
            return true;
        }
        if !takes_activation(window.pid) {
            self.never_active.insert(window.pid);
            return false;
        }
        let shown = on_users_screens(window.pid);
        // Held before the record goes out: a stop may come right after it.
        self.keep_active(window);
        if self.send_focus_checked(window, window, stopped) != WakeOutcome::Done {
            self.active = None;
            return false;
        }
        // SAFETY: plain integers in; the native side checks SkyLight's symbols and the front process before posting.
        unsafe { super::SSKeyForHost(window.pid, window.pid, window.window_id) };
        let until = Instant::now() + SETTLE;
        while !is_active_on(window) {
            if stopped() || Instant::now() >= until {
                self.active = None;
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        // An app may show panels it hides while inactive.
        if !on_users_screens(window.pid).is_subset(&shown) {
            tracing::info!("input: {window:?}'s app showed a window as it became active; undone");
            self.active = None;
            self.never_active.insert(window.pid);
            return false;
        }
        tracing::debug!("input: {window:?}'s app takes itself for active");
        true
    }

    fn keep_active(&mut self, window: WindowTarget) {
        let until = Instant::now() + KEPT;
        match &mut self.active {
            Some(held) => (held.window, held.until) = (window, until),
            None => self.active = Some(Active { window, until }),
        }
    }
}
