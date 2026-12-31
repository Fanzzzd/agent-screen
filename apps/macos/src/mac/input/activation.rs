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
use crate::mac::app::process_start;
use crate::mac::{ax, cg};
use crate::model::WindowTarget;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::{Duration, Instant};

/// How long to ask an app whether it is active, or its window key; a busy
/// app can take one Accessibility timeout longer over its last answer. Input goes out after that all the same: it queues behind the records.
const SETTLE: Duration = Duration::from_millis(300);

/// How long an app stays active after an agent's last input: longer than an
/// agent thinks between two steps, since a popover closes when its app
/// stops being active.
const KEPT: Duration = Duration::from_secs(60);

/// One run of an app: macOS gives a pid out again once its process exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct App {
    pid: i32,
    started: u64,
}

impl App {
    /// None once the process exited. macOS doesn't say when another user's
    /// process started.
    fn running(pid: i32) -> Option<Self> {
        let started = match process_start(pid) {
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return None,
            started => started.unwrap_or(0),
        };
        Some(Self { pid, started })
    }
}

/// What this process told each app, whichever display's input did.
#[derive(Default)]
struct Told {
    /// How many leases each active app has.
    active: BTreeMap<App, u32>,
    /// Apps that showed the user a window as they became active.
    refusing: BTreeSet<App>,
}

static TOLD: Mutex<Told> = Mutex::new(Told {
    active: BTreeMap::new(),
    refusing: BTreeSet::new(),
});

/// Whether key status may move from another window of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Moves,
    Stays,
}

/// An app told that it is active, until its last lease drops.
pub(super) struct Lease {
    app: App,
    window: WindowTarget,
    pub(super) until: Instant,
}

impl Lease {
    /// The lease, and whether it is the app's first.
    fn take(app: App, window: WindowTarget) -> (Self, bool) {
        let mut told = TOLD.lock();
        let leases = told.active.entry(app).or_default();
        *leases += 1;
        let first = *leases == 1;
        let until = Instant::now() + KEPT;
        (Self { app, window, until }, first)
    }
}

#[cfg(test)]
impl Lease {
    /// A lease of an app that exited, so its end sends nothing.
    pub(super) fn over(window: WindowTarget) -> Self {
        let app = App {
            pid: window.pid,
            started: 0,
        };
        let mut lease = Self::take(app, window).0;
        lease.until = Instant::now();
        lease
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let WindowTarget { pid, window_id } = self.window;
        // Held over the record: a lease another display takes meanwhile
        // sends its own after this one.
        let mut told = TOLD.lock();
        let left = told.active.get(&self.app).map_or(0, |leases| leases - 1);
        if left > 0 {
            told.active.insert(self.app, left);
            return;
        }
        told.active.remove(&self.app);
        if App::running(pid) != Some(self.app) {
            return;
        }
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
    /// same. `wakes` is `Hit::needs_wake`, for input that may click a panel
    /// first. An app in front is the user's and stays as it is.
    pub(super) fn reach(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        wakes: bool,
        by: TakenBy,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        let stopped = stops.full;
        if stopped() {
            return WakeOutcome::Stopped;
        }
        if app_or_host_front_state(target, host) == FrontState::Unknown {
            return WakeOutcome::Regate;
        }
        self.select_target(target, host);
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
            // A panel another process draws, such as a file panel, becomes key
            // on a click alone.
            return match cg::window_bounds(target.window_id).filter(|_| wakes) {
                Some(bounds) => self.wake_checked(target, host, bounds, stops),
                None => WakeOutcome::Done,
            };
        }
        self.hold_active(target, host, focused, Key::Moves, stopped)
    }

    /// Input went to `pid` with no need to tell it anything again.
    pub(super) fn keep_active(&mut self, pid: i32) {
        if let Some(held) = self.active.as_mut().filter(|held| held.app.pid == pid) {
            held.until = Instant::now() + KEPT;
        }
    }

    /// The time of the app told last is up. It stays active under a held
    /// button or a resting pointer, which both end on their own.
    pub(super) fn end_idle_lease(&mut self) {
        match &mut self.active {
            Some(held) if self.posted.is_some() || self.hover.is_some() => {
                held.until = Instant::now() + KEPT;
            }
            active => *active = None,
        }
    }

    /// Have a hover in `window` reach it. As under the user's own pointer, no
    /// window loses key status, so there is none to hand back.
    pub(super) fn reach_hover(
        &mut self,
        window: WindowTarget,
        stopped: &dyn Fn() -> bool,
    ) -> WakeOutcome {
        match app_or_host_front_state(window, window) {
            FrontState::Unknown => WakeOutcome::Regate,
            FrontState::Front => WakeOutcome::Done,
            FrontState::Background => {
                let focused = ax::read_focused_window_id(window.pid).ok().flatten();
                self.hold_active(window, window, focused, Key::Stays, stopped)
            }
        }
    }

    /// Have `target`'s app count itself active, with `target` key if `key`
    /// moves.
    fn hold_active(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        focused: Option<u32>,
        key: Key,
        stopped: &dyn Fn() -> bool,
    ) -> WakeOutcome {
        let pid = target.pid;
        let Some(app) = App::running(pid) else {
            return WakeOutcome::Regate;
        };
        if TOLD.lock().refusing.contains(&app) {
            if key == Key::Moves && focused != Some(target.window_id) {
                make_main(host, stopped);
            }
            return WakeOutcome::Done;
        }
        if self.active.take_if(|held| held.app != app).is_some() {
            self.leave_for(Some(target));
        }
        let first = if let Some(held) = &mut self.active {
            (held.window, held.until) = (target, Instant::now() + KEPT);
            false
        } else {
            let (lease, first) = Lease::take(app, target);
            self.active = Some(lease);
            first
        };
        // Its own answer can still be from before an earlier lease ended.
        let activate = first || counts_itself_active(pid) == Some(false);
        let own = [target, host].map(|w| Some(w.window_id));
        let there = own.contains(&focused) || ax::is_window_or_sheet_focused(host);
        let other = !there && focused.is_some();
        if !activate && (there || (other && key == Key::Stays)) {
            return WakeOutcome::Done;
        }
        let blocked = || app_or_host_front_state(target, host).blocks_background();
        if blocked() {
            self.active = None;
            return WakeOutcome::Regate;
        }
        if activate {
            let shown = on_users_screens(pid);
            if stopped() {
                self.active = None;
                return WakeOutcome::Stopped;
            }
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
                TOLD.lock().refusing.insert(app);
                if key == Key::Moves {
                    make_main(host, stopped);
                }
                return WakeOutcome::Done;
            }
        }
        // The records below are a press outside a pop-up, which may close it.
        if (target != host && there) || (other && key == Key::Stays) {
            return WakeOutcome::Done;
        }
        if blocked() {
            self.active = None;
            return WakeOutcome::Regate;
        }
        if stopped() {
            return WakeOutcome::Stopped;
        }
        // SAFETY: as above.
        unsafe { SSKeyForHost(pid, host.pid, host.window_id) };
        if key == Key::Stays {
            return WakeOutcome::Done;
        }
        make_main(host, stopped);
        if !settles(|| ax::is_window_or_sheet_focused(host), stopped) {
            tracing::debug!("input: {host:?}'s app didn't say that its window is key");
        }
        if stopped() {
            WakeOutcome::Stopped
        } else {
            WakeOutcome::Done
        }
    }
}

/// Move key status within an app in the background.
fn make_main(window: WindowTarget, stopped: &dyn Fn() -> bool) {
    let background = || app_or_host_front_state(window, window).is_background() && !stopped();
    let made = background() && ax::make_main_if(window, background);
    tracing::debug!("input: made {window:?} main: {made}");
}

#[test]
fn a_reused_pid_is_another_app() {
    let pid = std::process::id().cast_signed();
    let app = App::running(pid).unwrap();
    assert_eq!(App::running(pid), Some(app));
    assert_eq!(App::running(i32::MAX), None);
    // An earlier process had this pid: its lease counts apart from this one's.
    let before = App { started: 1, ..app };
    let window = WindowTarget { pid, window_id: 0 };
    let (old, first) = Lease::take(before, window);
    assert!(first);
    let (new, first) = Lease::take(app, window);
    assert!(first);
    drop(old);
    assert_eq!(TOLD.lock().active.get(&app), Some(&1));
    drop(new);
    assert!(!TOLD.lock().active.contains_key(&app));
}
