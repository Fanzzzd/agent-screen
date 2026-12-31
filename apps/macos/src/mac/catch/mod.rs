//! Catch an app's new windows as macOS creates them and move them onto an
//! Agent Display at once. Found by polling instead, a window shows on the
//! user's screen for a moment, and AeroSpace files it in the user's
//! workspace and lays their windows out around it.

mod authority;
mod follow;
mod observer;
mod settle;
mod tabs;
pub(crate) use tabs::{BlockedTab, TabGuard};
mod ticket;
mod workers;

pub(crate) use authority::{Authority, Hold};
pub(crate) use observer::{Catch, MoveGuard};

use super::{ax, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::new_window;
use agent_screen_model::new_window::{ACTION_WINDOW, Listing, Role, Seen};
use objc2_application_services::AXError;
use parking_lot::Mutex;
use std::sync::OnceLock;

static REOPEN_USER_INPUT: OnceLock<fn(Towards)> = OnceLock::new();

pub(crate) fn set_reopen_user_input_hook(hook: fn(Towards)) {
    REOPEN_USER_INPUT.get_or_init(|| hook);
}

/// Until when each display counts as just driven: by its agent's input,
/// element actions and launches, or by the user through its viewer. An
/// entry with a pid counts only for that app's windows, as for a cold
/// start's first window.
static ACTED: Mutex<Vec<(DisplayId, Option<i32>, std::time::Instant)>> = Mutex::new(Vec::new());

/// What a display's latest agent action may have opened.
pub(crate) type Scan = std::sync::Arc<Mutex<new_window::LateScan>>;

/// Each display's latest `Scan`, for as long as its owner keeps it.
static SCANS: Mutex<Vec<(DisplayId, std::sync::Weak<Mutex<new_window::LateScan>>)>> =
    Mutex::new(Vec::new());

/// `scan` is what display `display`'s latest agent action may have opened,
/// in place of the action before.
pub(crate) fn note_scan(display: DisplayId, scan: &Scan) {
    let mut scans = SCANS.lock();
    scans.retain(|(d, s)| *d != display && s.strong_count() > 0);
    scans.push((display, std::sync::Arc::downgrade(scan)));
}

/// The user's clicks and key presses outside Agent Screen in the last few
/// seconds, and where each went. Events Agent Screen posts to an app's pid
/// never reach the global monitors that note these.
static USER_INPUT: Mutex<Vec<(std::time::Instant, Towards)>> = Mutex::new(Vec::new());

/// Where a press of the user's went.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Towards {
    /// A key press, to the app with keyboard focus.
    App(i32),
    /// A click on the window under the pointer, with the frontmost app at
    /// the time for a window gone since, such as a menu. The owner is read
    /// when a new window needs it, not on every click.
    Window(u32, Option<i32>),
    Unknown,
}

/// Note that the display was just driven.
pub(crate) fn agent_acted(display: DisplayId) {
    drive(display, None, ACTION_WINDOW);
}

/// Count `pid`'s new windows on the display as the agent's for `span`, as
/// while an app it launched is still starting.
pub(crate) fn agent_acted_for(display: DisplayId, pid: i32, span: std::time::Duration) {
    drive(display, Some(pid), span);
}

/// The launches of running apps, which mark their display as driving the
/// app (`new_window::Other::for_app`) while they last, one entry each.
static LAUNCHES: Mutex<new_window::LaunchMarks<(DisplayId, i32), std::time::Instant>> =
    Mutex::new(new_window::LaunchMarks::new());

/// A launch of the running app `pid` on a display, which marks the display
/// as driving the app while it lives, up to `new_window::LAUNCH_MARK_MAX`
/// from when it was last held anew (`new_window::Other::for_app`). Each
/// launch holds its own mark: dropped as the launch ends, it leaves the
/// display's other launches of the app and its cold start's span.
pub(crate) struct Launching {
    id: u64,
    pid: i32,
}

/// Mark `display` as launching the running app `pid` until the returned
/// guard drops.
pub(crate) fn launching(display: DisplayId, pid: i32) -> Launching {
    let now = std::time::Instant::now();
    // The launch may bring the app forward: its activation is Agent
    // Screen's own (ADR 0031), also when macOS reports it late.
    note_ours(pid);
    Launching {
        id: LAUNCHES.lock().hold((display, pid), now),
        pid,
    }
}

impl Launching {
    /// Hold the mark `new_window::LAUNCH_MARK_MAX` from now, as the watch
    /// for the launch's late document begins, even if it lapsed during the
    /// launch call's wait. Returns when the mark ends, or None once the
    /// user's use of the app ended it.
    pub(crate) fn renew(&self) -> Option<std::time::Instant> {
        LAUNCHES.lock().renew(self.id, std::time::Instant::now())
    }
}

impl Drop for Launching {
    fn drop(&mut self) {
        LAUNCHES.lock().release(self.id);
        // An activation macOS reports after the launch returned.
        note_ours(self.pid);
    }
}

/// The apps whose launch is still inside its watch (ADR 0007): a cold
/// start's span, or a running app's launch mark. Their windows keep their
/// claims while it lasts (`stranding::Held`).
pub(crate) fn launching_pids() -> std::collections::BTreeSet<i32> {
    let now = std::time::Instant::now();
    let mut pids: std::collections::BTreeSet<i32> = ACTED
        .lock()
        .iter()
        .filter(|(_, _, until)| *until > now)
        .filter_map(|(_, pid, _)| *pid)
        .collect();
    pids.extend(LAUNCHES.lock().marked(now).into_iter().map(|(_, pid)| pid));
    pids
}

/// End the cold start's span for `pid` on the display, and its launches'
/// marks, once the user uses the app too (`Seen::ends_cold_start`) or
/// takes it back.
pub(crate) fn end_cold_start(display: DisplayId, pid: i32) {
    LAUNCHES.lock().end((display, pid));
    ACTED
        .lock()
        .retain(|(d, p, _)| !(*d == display && *p == Some(pid)));
}

/// What is left of `pid`'s cold start goes on from display `from` to `to`,
/// which started the app from now on (#702). The marks of launches running
/// now stay: each is its own launch's, onto its own display.
pub(crate) fn hand_on_cold_start(from: DisplayId, to: DisplayId, pid: i32) {
    let mut acted = ACTED.lock();
    let Some(at) = acted
        .iter()
        .position(|(d, p, _)| *d == from && *p == Some(pid))
    else {
        return;
    };
    let (_, _, until) = acted.swap_remove(at);
    match acted
        .iter_mut()
        .find(|(d, p, _)| *d == to && *p == Some(pid))
    {
        Some(at) => at.2 = at.2.max(until),
        None => acted.push((to, Some(pid), until)),
    }
}

/// When an agent last drove a display, or the user one through its viewer.
static LAST_DRIVEN: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// When a display was last driven (`agent_acted`), if ever.
pub(crate) fn last_driven() -> Option<std::time::Instant> {
    *LAST_DRIVEN.lock()
}

/// When the user last pressed something outside Agent Screen that can
/// move the keyboard focus to a text field: a click, Tab, or a Command
/// shortcut such as Command-L.
static LAST_FOCUS_PRESS: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// The user pressed Tab, Shift-Tab or a Command shortcut outside Agent
/// Screen.
pub(crate) fn user_pressed_focus_key() {
    *LAST_FOCUS_PRESS.lock() = Some(std::time::Instant::now());
}

/// When the user last clicked, or pressed Tab or a Command shortcut,
/// outside Agent Screen: the presses that focus a field. Typing into a field already focused does
/// not.
pub(crate) fn last_focus_press() -> Option<std::time::Instant> {
    *LAST_FOCUS_PRESS.lock()
}

fn drive(display: DisplayId, pid: Option<i32>, span: std::time::Duration) {
    let now = std::time::Instant::now();
    *LAST_DRIVEN.lock() = Some(now);
    let mut acted = ACTED.lock();
    acted.retain(|(_, _, until)| *until > now);
    let until = now + span;
    match acted
        .iter_mut()
        .find(|(d, p, _)| *d == display && *p == pid)
    {
        Some(at) => at.2 = at.2.max(until),
        None => acted.push((display, pid, until)),
    }
}

/// Note a click or key press of the user's outside Agent Screen.
pub(crate) fn user_acted(towards: Towards) {
    if let Some(hook) = REOPEN_USER_INPUT.get() {
        hook(towards);
    }
    let now = std::time::Instant::now();
    if matches!(towards, Towards::Window(..) | Towards::Unknown) {
        *LAST_FOCUS_PRESS.lock() = Some(now);
    }
    let mut input = USER_INPUT.lock();
    // Kept as long as the launch's watch may ask what came after a
    // window showed.
    input.retain(|(at, _)| now.duration_since(*at) < new_window::RESOLVE_BY);
    // Typing fast fills this with the same app; one entry per place will do.
    if !matches!(input.last(), Some((_, Towards::App(p))) if matches!(towards, Towards::App(q) if q == *p))
    {
        input.push((now, towards));
    } else if let Some(last) = input.last_mut() {
        last.0 = now;
    }
}

/// Note a key press of the user's: to the frontmost app at once, and to
/// the app with keyboard focus once Accessibility says which. A launcher
/// such as Spotlight takes keys without coming to the front.
pub(crate) fn user_pressed_key() {
    static FOCUS: OnceLock<std::sync::mpsc::Sender<()>> = OnceLock::new();
    if let Some(pid) = super::input::front() {
        user_acted(Towards::App(pid));
    }
    let focus = FOCUS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                // A burst of keys needs one lookup.
                while rx.try_recv().is_ok() {}
                if let Some(pid) = ax::focused_app_pid() {
                    user_key_to(pid);
                }
            }
        });
        tx
    });
    // The lookup thread lives as long as the process; a send fails only at exit.
    focus.send(()).ok();
}

/// A key press of the user's that went to `pid`, the app with keyboard
/// focus.
pub(crate) fn user_key_to(pid: i32) {
    user_acted(Towards::App(pid));
    if super::app::is_launcher(pid) {
        // Called off the main thread, where the shell hears events.
        dispatch2::DispatchQueue::main()
            .exec_async(|| super::native::send(super::native::Native::LauncherTyped));
    }
}

fn acted_recently(display: DisplayId, pid: i32) -> bool {
    let now = std::time::Instant::now();
    ACTED
        .lock()
        .iter()
        .any(|(d, p, until)| *d == display && p.is_none_or(|p| p == pid) && now < *until)
        || LAUNCHES.lock().marks((display, pid), now)
}

/// Whether the user clicked or pressed a key outside Agent Screen within
/// `span`, as the global monitors record: Agent Screen's posted events
/// never reach them.
pub(crate) fn user_acted_within(span: std::time::Duration) -> bool {
    USER_INPUT.lock().iter().any(|(at, _)| at.elapsed() < span)
}

/// Whether an agent drove `pid` just now: its input, or an element action,
/// to a display that shows a window of it, in the last `ACTION_WINDOW`. A
/// launch's cold start doesn't count: links that reach the agents'
/// instance in its first 30 s are the user's too.
pub(crate) fn agent_drove(pid: i32) -> bool {
    let now = std::time::Instant::now();
    let driven: Vec<DisplayId> = ACTED
        .lock()
        .iter()
        .filter(|(_, p, until)| p.is_none() && now < *until)
        .map(|(d, _, _)| *d)
        .collect();
    if driven.is_empty() {
        return false;
    }
    let shown = windows::all();
    driven.iter().any(|d| {
        let area = super::cg::display_bounds(*d);
        shown
            .iter()
            .any(|w| w.target.pid == pid && area.contains(w.bounds.mid()))
    })
}

/// Whether another Agent Display was driven just now in a way that may
/// have made the new window: it shows a window of `pid`, or it is
/// launching `pid` (`new_window::another_may_have_made`).
pub(crate) fn others_acted_recently(display: DisplayId, pid: i32) -> bool {
    others_may_have_made(display, pid, None)
}

/// The same for the window `new`, which another display's latest action
/// may also have opened if it showed within the action's 3 s
/// (`LateScan`), however late this display asks.
pub(crate) fn others_may_have_made(display: DisplayId, pid: i32, new: Option<u32>) -> bool {
    let now = std::time::Instant::now();
    let mut others: Vec<(DisplayId, bool)> = ACTED
        .lock()
        .iter()
        .filter(|(d, p, until)| *d != display && p.is_none_or(|p| p == pid) && now < *until)
        .map(|(d, p, _)| (*d, p.is_some()))
        .collect();
    others.extend(
        LAUNCHES
            .lock()
            .marked(now)
            .into_iter()
            .filter(|(d, p)| *d != display && *p == pid)
            .map(|(d, _)| (d, true)),
    );
    if let Some(new) = new {
        others.extend(
            SCANS
                .lock()
                .iter()
                .filter(|(d, scan)| {
                    let opened = |s: Scan| s.lock().may_have_opened(new);
                    *d != display && scan.upgrade().is_some_and(opened)
                })
                .map(|(d, _)| (*d, false)),
        );
    }
    if others.is_empty() {
        return false;
    }
    let shown = windows::all();
    let others: Vec<new_window::Other> = others
        .into_iter()
        .map(|(d, for_app)| {
            let area = super::cg::display_bounds(d);
            new_window::Other {
                for_app,
                shows_app: shown
                    .iter()
                    .any(|w| w.target.pid == pid && area.contains(w.bounds.mid())),
            }
        })
        .collect();
    new_window::another_may_have_made(&others)
}

/// Whether the user just pressed something that could make `pid` open a
/// window: a key or click in that app, or in Finder, the Dock or a
/// launcher such as Spotlight, which open files and apps. Typing in
/// another app doesn't count.
pub(crate) fn user_acted_recently(pid: i32) -> bool {
    user_acted_where(pid, |at| at.elapsed() < ACTION_WINDOW, true)
}

/// The apps Agent Screen brought forward itself, and when: a front hold's
/// give-back, an Input Loan's or a Keyboard Borrow's front and its return,
/// an activation fallback. macOS reports each activation later, so the
/// Transit Display reads these for `transit::OURS_MS` (ADR 0031).
static OURS: Mutex<Vec<(i32, std::time::Instant)>> = Mutex::new(Vec::new());

/// Note that Agent Screen is bringing `pid` to the front.
pub(crate) fn note_ours(pid: i32) {
    let now = std::time::Instant::now();
    let span = std::time::Duration::from_millis(agent_screen_model::transit::OURS_MS);
    let mut ours = OURS.lock();
    ours.retain(|(p, at)| *p != pid && now.duration_since(*at) <= span);
    ours.push((pid, now));
}

/// Whether Agent Screen brought `pid` forward itself in the last
/// `transit::OURS_MS` (`note_ours`).
pub(crate) fn ours_lately(pid: i32) -> bool {
    let span = std::time::Duration::from_millis(agent_screen_model::transit::OURS_MS);
    OURS.lock()
        .iter()
        .any(|&(p, at)| p == pid && at.elapsed() <= span)
}

/// What brought `pid` to the front, as the Transit Display reads it (rule
/// 7 of ADR 0031): Agent Screen's own Input Loan, front hold, Keyboard
/// Borrow, activation or launch of it, else the user's latest Dock click
/// or launcher key. Typing in an app is no such gesture, nor a
/// click on one of `pid`'s own windows: the user asked for that window.
/// Agent Screen's posted events never reach the monitors that note these.
/// Blocking.
pub(crate) fn activation_front(pid: i32) -> agent_screen_model::transit::Front {
    use agent_screen_model::transit::{GESTURE_MS, Press, front};
    let ms = |at: std::time::Instant| crate::num::millis(at.elapsed());
    let holding = super::ime::holding(pid) || super::real_input::holding(pid);
    let now = std::time::Instant::now();
    let ours = OURS
        .lock()
        .iter()
        .filter(|(p, _)| *p == pid)
        .map(|&(_, at)| ms(at))
        .min()
        .or_else(|| {
            // An agent's launch_app of it.
            LAUNCHES
                .lock()
                .marked(now)
                .iter()
                .any(|(_, p)| *p == pid)
                .then_some(0)
        });
    let span = std::time::Duration::from_millis(GESTURE_MS);
    let recent: Vec<(std::time::Instant, Towards)> = USER_INPUT
        .lock()
        .iter()
        .filter(|(at, _)| at.elapsed() <= span)
        .copied()
        .collect();
    let shown = if recent.iter().any(|(_, t)| matches!(t, Towards::Window(..))) {
        super::cg::on_screen_windows()
    } else {
        Vec::new()
    };
    let presses: Vec<(Press, u64)> = recent
        .into_iter()
        .map(|(at, towards)| {
            let press = match towards {
                Towards::App(p) => Press::Key {
                    launcher: super::app::is_launcher(p),
                },
                Towards::Window(id, front) => Press::Click {
                    opener: shown
                        .iter()
                        .find(|w| w.target.window_id == id)
                        .map(|w| w.target.pid)
                        .or(front)
                        .is_some_and(|p| p != pid && super::app::opens_things(p)),
                },
                Towards::Unknown => Press::Unknown,
            };
            (press, ms(at))
        })
        .collect();
    front(holding, ours, presses)
}

/// Whether the user pressed something in `pid` itself, a key to it or a
/// click on one of its windows, at `since` or later, up to `RESOLVE_BY`
/// ago. Finder, the Dock and launchers don't count here: they can make an
/// app open a window, but a press after the window showed didn't.
pub(crate) fn user_acted_since(pid: i32, since: std::time::Instant) -> bool {
    user_acted_where(pid, |at| at >= since, false)
}

/// Whether the user brought `pid` forward themselves at `since` or later:
/// a click on one of its windows, or on the Dock's, Finder's or a
/// launcher's, or a key in a launcher. Keys typed to `pid` don't count:
/// they went to it because it came to the front (`launch_front`).
/// Blocking.
pub(crate) fn user_brought_forward(pid: i32, since: std::time::Instant) -> bool {
    let input: Vec<Towards> = USER_INPUT
        .lock()
        .iter()
        .filter(|(at, _)| *at >= since)
        .map(|&(_, towards)| towards)
        .collect();
    if input.is_empty() {
        return false;
    }
    let shown = if input.iter().any(|t| matches!(t, Towards::Window(..))) {
        super::cg::on_screen_windows()
    } else {
        Vec::new()
    };
    input.into_iter().any(|towards| match towards {
        Towards::App(p) => super::app::is_launcher(p),
        Towards::Window(id, front) => shown
            .iter()
            .find(|w| w.target.window_id == id)
            .map(|w| w.target.pid)
            .or(front)
            .is_some_and(|p| p == pid || super::app::opens_things(p)),
        Towards::Unknown => false,
    })
}

/// The windows the user's recent clicks went to, with how many ms ago,
/// for the activity monitor's start (ADR 0025).
pub(crate) fn recent_windows() -> Vec<(u32, u64)> {
    USER_INPUT
        .lock()
        .iter()
        .filter_map(|(at, towards)| match towards {
            Towards::Window(window, _) => Some((*window, crate::num::millis(at.elapsed()))),
            _ => None,
        })
        .collect()
}

/// Where the user's presses just now went, oldest first, as the agents'
/// browser instance `pid` comes to the front (ADR 0022).
pub(crate) fn recent_presses(pid: i32) -> Vec<agent_screen_model::agent_browser::Press> {
    use agent_screen_model::agent_browser::Press;
    recent_targets(|at| at.elapsed() < ACTION_WINDOW)
        .into_iter()
        .map(|to| match to {
            Some(p) if p == pid => Press::ItsWindow,
            Some(p) if super::app::opens_things(p) => Press::Opener,
            _ => Press::Other,
        })
        .collect()
}

/// The apps the user's presses `when` went to, None where not known.
fn recent_targets(when: impl Fn(std::time::Instant) -> bool) -> Vec<Option<i32>> {
    timed_targets(when).into_iter().map(|(_, to)| to).collect()
}

/// As `recent_targets`, with when each press came.
fn timed_targets(
    when: impl Fn(std::time::Instant) -> bool,
) -> Vec<(std::time::Instant, Option<i32>)> {
    let input: Vec<(std::time::Instant, Towards)> = USER_INPUT
        .lock()
        .iter()
        .filter(|(at, _)| when(*at))
        .copied()
        .collect();
    if input.is_empty() {
        return Vec::new();
    }
    let shown = super::cg::on_screen_windows();
    input
        .into_iter()
        .map(|(at, towards)| {
            let to = match towards {
                // A key that went to an app only because an agent's input
                // had just brought it to the front was meant for the app
                // the user had in front (#466).
                Towards::App(p) => Some(super::launch_front::meant(p, at).unwrap_or(p)),
                Towards::Window(id, front) => shown
                    .iter()
                    .find(|w| w.target.window_id == id)
                    .map(|w| w.target.pid)
                    .or(front),
                Towards::Unknown => None,
            };
            (at, to)
        })
        .collect()
}

/// When each of the user's kept presses came that could make `pid` open a
/// window: in the app itself, or in Finder, the Dock, a launcher or
/// nothing known (`new_window::adopts`).
pub(crate) fn opener_presses(pid: i32) -> Vec<std::time::Instant> {
    timed_targets(|_| true)
        .into_iter()
        .filter(|(_, to)| match to {
            Some(p) => *p == pid || super::app::opens_things(*p),
            None => true,
        })
        .map(|(at, _)| at)
        .collect()
}

/// `openers`: input to Finder, the Dock, a launcher, or to nothing known,
/// counts too.
fn user_acted_where(pid: i32, when: impl Fn(std::time::Instant) -> bool, openers: bool) -> bool {
    recent_targets(when).into_iter().any(|to| match to {
        Some(p) => p == pid || (openers && super::app::opens_things(p)),
        None => openers,
    })
}

/// What is known as `pid` makes the window `new` while its catch targets
/// `display` at `bounds`: whose it is follows (ADR 0007).
pub(crate) fn seen(display: DisplayId, pid: i32, bounds: Rect, new: Option<u32>) -> Seen {
    // Another session with a window of this app, driving its display as
    // the window showed, may have made it: then it's nobody's for sure.
    Seen::from(
        acted_recently(display, pid),
        others_may_have_made(display, pid, new),
        user_acted_recently(pid),
        || only_on(pid, bounds, new),
    )
}

/// Live ADR 0007 activity tuple for a late-arriving window of `pid`:
/// `(user_acted, other_display_active, only_on_display)`.
pub(crate) fn probe_activity(
    display: DisplayId,
    pid: i32,
    bounds: Rect,
    new: Option<u32>,
    since: std::time::Instant,
) -> (bool, bool, bool) {
    let user_acted = user_acted_recently(pid) || user_acted_since(pid, since);
    let other_display_active = others_acted_recently(display, pid);
    let only_on_display = only_on(pid, bounds, new);
    (user_acted, other_display_active, only_on_display)
}

/// What Accessibility says the window is, as the catch reads it. Blocking:
/// a busy app takes up to the messaging timeout to not answer.
pub(crate) fn role(target: WindowTarget) -> Role {
    let listed = match ax::try_elements_attribute(&ax::application(target.pid), "AXWindows") {
        Ok(listed) => listed,
        Err(e) if e == AXError::CannotComplete => return new_window::role(Listing::TimedOut),
        Err(_) => return new_window::role(Listing::Failed),
    };
    let window = listed
        .iter()
        .find(|w| ax::window_id(w) == Some(target.window_id));
    let role = window.map(|w| ax::string_attribute(w, "AXRole"));
    new_window::role(Listing::Answered(role.as_ref().map(|r| r.as_deref())))
}

/// Whether every window of `pid` but `new` is on the display.
fn only_on(pid: i32, bounds: Rect, new: Option<u32>) -> bool {
    windows::all()
        .iter()
        .filter(|w| w.target.pid == pid && w.layer == 0 && Some(w.target.window_id) != new)
        .all(|w| bounds.contains(w.bounds.mid()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cold_start_goes_on_with_its_app() {
        // Ids no display has: the marks are the process's.
        let (from, to, pid, other) = (u32::MAX - 702, u32::MAX - 703, -702, -703);
        agent_acted_for(from, pid, std::time::Duration::from_secs(30));
        agent_acted_for(from, other, std::time::Duration::from_secs(30));
        let launch = launching(from, pid);
        hand_on_cold_start(from, to, pid);
        assert!(acted_recently(to, pid));
        assert!(acted_recently(from, pid), "a launch still running there");
        drop(launch);
        assert!(!acted_recently(from, pid), "nothing left of it on `from`");
        assert!(acted_recently(from, other), "another app's");
        end_cold_start(from, other);
        end_cold_start(to, pid);
        // Over already: nothing goes on.
        hand_on_cold_start(from, to, pid);
        assert!(!acted_recently(to, pid));
    }
}
