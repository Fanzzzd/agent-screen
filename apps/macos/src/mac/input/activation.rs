//! What an app must take for true before input posted to it reaches one of
//! its windows, and the one place that tells it so.
//!
//! `AppKit` delivers a click only in an app that counts itself active, to its
//! key window; the first click on any other window is spent on making it key.
//! Chromium does the same or not by its version: Electron 43 drops a click
//! that Electron 45 takes. So every app is told the same. Three messages
//! settle it, and none reaches `WindowServer`, whose front app, window order
//! and keyboard stay the user's:
//!
//! 1. the "application activated" record: the app counts itself active;
//! 2. mouse records off every window: the window becomes key if the app has
//!    no key window, and nothing happens if it has one;
//! 3. `AXMain`: key status moves from another window of the app, and nothing
//!    happens if it has no key window.
//!
//! Accessibility names a main window focused before it is key, so what it
//! says counts only after all three went out.

use super::focus::{Stops, WakeOutcome};
use super::hand_back::TakenBy;
use super::worker::Worker;
use super::{
    FrontState, SSFocusWithoutRaiseForHost, SSKeyForHost, SSUnfocusForHost,
    app_or_host_front_state, on_agent_display, on_agent_display_at,
};
use crate::mac::{ax, cg};
use crate::model::WindowTarget;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::{Duration, Instant};

/// How long an app may take to answer that it is active, or its window key.
/// Input goes out after that all the same: it queues behind the records.
const SETTLE: Duration = Duration::from_millis(300);

/// How long an app stays active after an agent's last input: longer than an
/// agent thinks between two steps, since a popover closes when its app
/// stops being active.
const KEPT: Duration = Duration::from_secs(60);

/// What is about to be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum For {
    /// A click, a scroll or a hover.
    Pointer,
    Keys,
}

/// What this process told each app, whichever display's input did.
#[derive(Default)]
struct Told {
    /// How many leases each active app has.
    active: BTreeMap<i32, u32>,
    /// Apps that showed the user a window as they became active.
    refusing: BTreeSet<i32>,
}

static TOLD: Mutex<Told> = Mutex::new(Told {
    active: BTreeMap::new(),
    refusing: BTreeSet::new(),
});

/// An app told that it is active, until its last lease drops.
pub(super) struct Lease {
    window: WindowTarget,
    pub(super) until: Instant,
}

impl Lease {
    /// The lease, and whether it is the app's first.
    fn take(window: WindowTarget) -> (Self, bool) {
        let mut told = TOLD.lock();
        let leases = told.active.entry(window.pid).or_default();
        *leases += 1;
        let first = *leases == 1;
        let until = Instant::now() + KEPT;
        (Self { window, until }, first)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let WindowTarget { pid, window_id } = self.window;
        // Held over the record: a lease another display takes meanwhile
        // sends its own after this one.
        let mut told = TOLD.lock();
        let left = told.active.get(&pid).map_or(0, |leases| leases - 1);
        if left > 0 {
            told.active.insert(pid, left);
            return;
        }
        told.active.remove(&pid);
        // SAFETY: plain integers in; the native side checks SkyLight's symbols and the processes before acting on them.
        unsafe { SSUnfocusForHost(pid, pid, window_id) };
    }
}

/// Whether the app counts itself active. None when it didn't answer.
fn counts_itself_active(pid: i32) -> Option<bool> {
    ax::attribute(&ax::application(pid), "AXFrontmost")?
        .downcast_ref::<objc2_core_foundation::CFBoolean>()
        .map(objc2_core_foundation::CFBoolean::as_bool)
}

/// The app's windows that show on a screen of the user's.
fn on_users_screens(pid: i32) -> BTreeSet<u32> {
    cg::on_screen_where(|owner, _, bounds| owner == pid && !on_agent_display_at(bounds))
        .into_iter()
        .map(|w| w.target.window_id)
        .collect()
}

/// Wait until `done`, at most `SETTLE`. False when it never was.
fn settles(done: impl Fn() -> bool, stopped: &dyn Fn() -> bool) -> bool {
    let until = Instant::now() + SETTLE;
    while !done() {
        if stopped() || Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

impl Worker {
    /// Have `input` posted to `target` from now on reach it, and later keys
    /// go there. `host` is the app window that shows `target`, and mostly the
    /// same. An app in front is the user's and stays as it is.
    pub(super) fn reach(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        input: For,
        by: TakenBy,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        if (stops.full)() {
            return WakeOutcome::Stopped;
        }
        if app_or_host_front_state(target, host) == FrontState::Unknown {
            return WakeOutcome::Regate;
        }
        self.select_target(target, host);
        self.prepare(target, host, input, by, stops)
    }

    /// `reach`, leaving where keys go: a hover moves no keyboard.
    pub(super) fn prepare(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        input: For,
        by: TakenBy,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        let stopped = stops.full;
        let front = app_or_host_front_state(target, host);
        let focused = ax::read_focused_window_id(target.pid).ok().flatten();
        if stopped() {
            return WakeOutcome::Stopped;
        }
        // Read again after the app's answer, which may have taken a while.
        match (front, app_or_host_front_state(target, host)) {
            (FrontState::Unknown, _) | (_, FrontState::Unknown) => return WakeOutcome::Regate,
            (FrontState::Background, FrontState::Front) => return WakeOutcome::Regate,
            _ => {}
        }
        if let Some(window_id) = focused.filter(|&id| id != target.window_id)
            && !on_agent_display(window_id)
        {
            let pid = target.pid;
            self.remember(WindowTarget { pid, window_id }, by);
        }
        if front == FrontState::Front {
            return WakeOutcome::Done;
        }
        if target.pid != host.pid {
            return self.wake_service(target, host, input, stops);
        }
        if TOLD.lock().refusing.contains(&target.pid) {
            if focused != Some(target.window_id) {
                make_main(host, stopped);
            }
            return WakeOutcome::Done;
        }
        self.hold_active(target, host, focused, stopped)
    }

    /// Have `target`'s app count itself active, with `target` key.
    fn hold_active(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        focused: Option<u32>,
        stopped: &dyn Fn() -> bool,
    ) -> WakeOutcome {
        let pid = target.pid;
        drop(self.active.take_if(|held| held.window.pid != pid));
        let first = if let Some(held) = &mut self.active {
            (held.window, held.until) = (target, Instant::now() + KEPT);
            false
        } else {
            let (lease, first) = Lease::take(target);
            self.active = Some(lease);
            first
        };
        // Its own answer can still be from before an earlier lease ended.
        let activate = first || counts_itself_active(pid) == Some(false);
        let own = [target, host].map(|w| Some(w.window_id));
        let there = own.contains(&focused) || ax::is_window_or_sheet_focused(host);
        if !activate && there {
            return WakeOutcome::Done;
        }
        let blocked = || app_or_host_front_state(target, host).blocks_background();
        if blocked() {
            self.active = None;
            return WakeOutcome::Regate;
        }
        if activate {
            let shown = on_users_screens(pid);
            // SAFETY: plain integers in; the native side checks SkyLight's symbols and the front process before posting.
            unsafe { SSFocusWithoutRaiseForHost(pid, host.pid, target.window_id) };
            let answered = settles(|| counts_itself_active(pid) == Some(true), stopped);
            tracing::debug!("input: told {target:?}'s app it is active, answered {answered}");
            // An app may show panels it hides while inactive.
            if !on_users_screens(pid).is_subset(&shown) {
                tracing::info!(
                    "input: {target:?}'s app showed a window as it became active; undone"
                );
                self.active = None;
                TOLD.lock().refusing.insert(pid);
                make_main(host, stopped);
                return WakeOutcome::Done;
            }
        }
        // The records below are a press outside a pop-up, which may close it.
        if target != host && there {
            return WakeOutcome::Done;
        }
        if stopped() {
            return WakeOutcome::Stopped;
        }
        if blocked() {
            self.active = None;
            return WakeOutcome::Regate;
        }
        // SAFETY: as above.
        unsafe { SSKeyForHost(pid, host.pid, host.window_id) };
        make_main(host, stopped);
        let key = || ax::is_window_or_sheet_focused(host);
        if !settles(key, stopped) {
            tracing::debug!("input: {host:?}'s app didn't say that its window is key");
        }
        if stopped() {
            WakeOutcome::Stopped
        } else {
            WakeOutcome::Done
        }
    }

    /// A panel another process draws, such as a file panel, becomes key on a
    /// click alone. Keys clicked it before they came here, or may not click.
    fn wake_service(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        input: For,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        if input == For::Keys || self.pressed_panels.contains(&target.window_id) {
            return WakeOutcome::Done;
        }
        let Some(bounds) = cg::window_bounds(target.window_id) else {
            return WakeOutcome::Done;
        };
        self.wake_checked(target, host, bounds, stops)
    }
}

/// Move key status within an app in the background.
fn make_main(window: WindowTarget, stopped: &dyn Fn() -> bool) {
    let background = || !stopped() && app_or_host_front_state(window, window).is_background();
    let made = background() && ax::make_main_if(window, background);
    tracing::debug!("input: made {window:?} main: {made}");
}
