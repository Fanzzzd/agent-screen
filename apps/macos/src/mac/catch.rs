//! Catch an app's new windows as macOS creates them and move them onto an
//! Agent Display at once. Found by polling instead, a window shows on the
//! user's screen for a moment, and AeroSpace files it in the user's
//! workspace and lays their windows out around it.

use super::ax;
use super::windows;
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::new_window::{self, ACTION_WINDOW, Listing, Owner, Role, Seen};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::CFString;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Observer = *mut c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXObserverCreate(
        pid: i32,
        callback: extern "C" fn(Observer, *const AXUIElement, *const CFString, *mut c_void),
        observer: *mut Observer,
    ) -> i32;
    fn AXObserverAddNotification(
        observer: Observer,
        element: *const AXUIElement,
        notification: *const CFString,
        refcon: *mut c_void,
    ) -> i32;
    fn AXObserverGetRunLoopSource(observer: Observer) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut SourceContext,
    ) -> *mut c_void;
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRelease(object: *const c_void);
    static kCFRunLoopDefaultMode: *const CFString;
}

/// Until when each display counts as just driven: by its agent's input,
/// element actions and launches, or by the user through its viewer. An
/// entry with a pid counts only for that app's windows, as for a cold
/// start's first window.
static ACTED: std::sync::Mutex<Vec<(DisplayId, Option<i32>, std::time::Instant)>> =
    std::sync::Mutex::new(Vec::new());

/// The user's clicks and key presses outside Agent Screen in the last few
/// seconds, and where each went. Events Agent Screen posts to an app's pid
/// never reach the global monitors that note these.
static USER_INPUT: std::sync::Mutex<Vec<(std::time::Instant, Towards)>> =
    std::sync::Mutex::new(Vec::new());

/// Where a press of the user's went.
#[derive(Clone, Copy, Debug)]
pub enum Towards {
    /// A key press, to the app with keyboard focus.
    App(i32),
    /// A click on the window under the pointer, with the frontmost app at
    /// the time for a window gone since, such as a menu. The owner is read
    /// when a new window needs it, not on every click.
    Window(u32, Option<i32>),
    Unknown,
}

/// Note that the display was just driven.
pub fn agent_acted(display: DisplayId) {
    drive(display, None, ACTION_WINDOW);
}

/// Count `pid`'s new windows on the display as the agent's for `span`, as
/// while an app it launched is still starting.
pub fn agent_acted_for(display: DisplayId, pid: i32, span: std::time::Duration) {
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
pub struct Launching {
    id: u64,
    pid: i32,
}

/// Mark `display` as launching the running app `pid` until the returned
/// guard drops.
pub fn launching(display: DisplayId, pid: i32) -> Launching {
    let now = std::time::Instant::now();
    // The launch may bring the app forward: its activation is Agent
    // Screen's own (ADR 0031), also when macOS reports it late.
    note_ours(pid);
    Launching {
        id: lock(&LAUNCHES).hold((display, pid), now),
        pid,
    }
}

impl Launching {
    /// Hold the mark `new_window::LAUNCH_MARK_MAX` from now, as the watch
    /// for the launch's late document begins, even if it lapsed during the
    /// launch call's wait. Returns when the mark ends, or None once the
    /// user's use of the app ended it.
    pub fn renew(&self) -> Option<std::time::Instant> {
        lock(&LAUNCHES).renew(self.id, std::time::Instant::now())
    }
}

impl Drop for Launching {
    fn drop(&mut self) {
        lock(&LAUNCHES).release(self.id);
        // An activation macOS reports after the launch returned.
        note_ours(self.pid);
    }
}

/// End the cold start's span for `pid` on the display, and its launches'
/// marks, once the user uses the app too (`Seen::ends_cold_start`) or
/// takes it back.
pub fn end_cold_start(display: DisplayId, pid: i32) {
    lock(&LAUNCHES).end((display, pid));
    ACTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(d, p, _)| !(*d == display && *p == Some(pid)));
}

fn drive(display: DisplayId, pid: Option<i32>, span: std::time::Duration) {
    let now = std::time::Instant::now();
    let mut acted = ACTED.lock().unwrap_or_else(|e| e.into_inner());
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
pub fn user_acted(towards: Towards) {
    crate::control::agent::note_reopen_user_input(towards);
    let now = std::time::Instant::now();
    let mut input = USER_INPUT.lock().unwrap_or_else(|e| e.into_inner());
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
pub fn user_pressed_key() {
    static FOCUS: std::sync::OnceLock<std::sync::mpsc::Sender<()>> = std::sync::OnceLock::new();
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
    let _ = focus.send(());
}

/// A key press of the user's that went to `pid`, the app with keyboard
/// focus.
pub fn user_key_to(pid: i32) {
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
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(d, p, until)| *d == display && p.is_none_or(|p| p == pid) && now < *until)
        || lock(&LAUNCHES).marks((display, pid), now)
}

/// Whether the user clicked or pressed a key outside Agent Screen within
/// `span`, as the global monitors record: Agent Screen's posted events
/// never reach them.
pub fn user_acted_within(span: std::time::Duration) -> bool {
    USER_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(at, _)| at.elapsed() < span)
}

/// Whether an agent drove `pid` just now: its input, or an element action,
/// to a display that shows a window of it, in the last `ACTION_WINDOW`. A
/// launch's cold start doesn't count: links that reach the agents'
/// instance in its first 30 s are the user's too.
pub fn agent_drove(pid: i32) -> bool {
    let now = std::time::Instant::now();
    let driven: Vec<DisplayId> = ACTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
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
fn others_acted_recently(display: DisplayId, pid: i32) -> bool {
    let now = std::time::Instant::now();
    let mut others: Vec<(DisplayId, bool)> = ACTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(d, p, until)| *d != display && p.is_none_or(|p| p == pid) && now < *until)
        .map(|(d, p, _)| (*d, p.is_some()))
        .collect();
    others.extend(
        lock(&LAUNCHES)
            .marked(now)
            .into_iter()
            .filter(|(d, p)| *d != display && *p == pid)
            .map(|(d, _)| (d, true)),
    );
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
pub fn user_acted_recently(pid: i32) -> bool {
    user_acted_where(pid, |at| at.elapsed() < ACTION_WINDOW, true)
}

/// The apps Agent Screen brought forward itself, and when: a front hold's
/// give-back, an Input Loan's or a Keyboard Borrow's front and its return,
/// an activation fallback. macOS reports each activation later, so the
/// Transit Display reads these for `transit::OURS_MS` (ADR 0031).
static OURS: Mutex<Vec<(i32, std::time::Instant)>> = Mutex::new(Vec::new());

/// Note that Agent Screen is bringing `pid` to the front.
pub fn note_ours(pid: i32) {
    let now = std::time::Instant::now();
    let span = std::time::Duration::from_millis(agent_screen_model::transit::OURS_MS);
    let mut ours = lock(&OURS);
    ours.retain(|(p, at)| *p != pid && now.duration_since(*at) <= span);
    ours.push((pid, now));
}

/// What brought `pid` to the front, as the Transit Display reads it (rule
/// 7 of ADR 0031): Agent Screen's own Input Loan, front hold, Keyboard
/// Borrow, activation or launch of it, else the user's latest Dock click
/// or launcher key. Typing in an app is no such gesture, nor a
/// click on one of `pid`'s own windows: the user asked for that window.
/// Agent Screen's posted events never reach the monitors that note these.
/// Blocking.
pub fn activation_front(pid: i32) -> agent_screen_model::transit::Front {
    use agent_screen_model::transit::{GESTURE_MS, Press, front};
    let ms = |at: std::time::Instant| at.elapsed().as_millis() as u64;
    let holding =
        super::ime::holding(pid) || super::armed_hold::holding() || super::real_input::holding(pid);
    let now = std::time::Instant::now();
    let ours = lock(&OURS)
        .iter()
        .filter(|(p, _)| *p == pid)
        .map(|&(_, at)| ms(at))
        .min()
        .or_else(|| {
            // An agent's launch_app of it.
            lock(&LAUNCHES)
                .marked(now)
                .iter()
                .any(|(_, p)| *p == pid)
                .then_some(0)
        });
    let span = std::time::Duration::from_millis(GESTURE_MS);
    let recent: Vec<(std::time::Instant, Towards)> = USER_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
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
pub fn user_acted_since(pid: i32, since: std::time::Instant) -> bool {
    user_acted_where(pid, |at| at >= since, false)
}

/// Whether the user brought `pid` forward themselves at `since` or later:
/// a click on one of its windows, or on the Dock's, Finder's or a
/// launcher's, or a key in a launcher. Keys typed to `pid` don't count:
/// they went to it because it came to the front (`launch_front`).
/// Blocking.
pub fn user_brought_forward(pid: i32, since: std::time::Instant) -> bool {
    let input: Vec<Towards> = USER_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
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
pub fn recent_windows() -> Vec<(u32, u64)> {
    USER_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|(at, towards)| match towards {
            Towards::Window(window, _) => Some((*window, at.elapsed().as_millis() as u64)),
            _ => None,
        })
        .collect()
}

/// Where the user's presses just now went, oldest first, as the agents'
/// browser instance `pid` comes to the front (ADR 0022).
pub fn recent_presses(pid: i32) -> Vec<agent_screen_model::agent_browser::Press> {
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
        .unwrap_or_else(|e| e.into_inner())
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
                Towards::App(p) => Some(p),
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
pub fn opener_presses(pid: i32) -> Vec<std::time::Instant> {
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
pub fn seen(display: DisplayId, pid: i32, bounds: Rect, new: Option<u32>) -> Seen {
    // Another session with a window of this app, driving its display just
    // now, may have made it: then it's nobody's for sure.
    Seen::from(
        acted_recently(display, pid),
        others_acted_recently(display, pid),
        user_acted_recently(pid),
        || only_on(pid, bounds, new),
    )
}

/// What Accessibility says the window is, as the catch reads it. Blocking:
/// a busy app takes up to the messaging timeout to not answer.
pub fn role(target: WindowTarget) -> Role {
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

/// CFRunLoopSourceContext, version 0.
#[repr(C)]
struct SourceContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
    schedule: *const c_void,
    cancel: *const c_void,
    perform: extern "C" fn(*mut c_void),
}

type Job = Box<dyn FnOnce() + Send>;

/// The thread whose run loop holds every catch's observer. Registering an
/// observer waits on the app, a quarter second or more for one that is
/// starting or busy, and each notification asks the app about the window:
/// none of it holds up the main thread, which draws the menu bar icon and
/// the Viewer.
struct Runner {
    jobs: std::sync::Mutex<std::sync::mpsc::Sender<Job>>,
    run_loop: usize,
    source: usize,
}

static RUNNER: std::sync::OnceLock<Runner> = std::sync::OnceLock::new();
static JOBS: std::sync::Mutex<Option<std::sync::mpsc::Receiver<Job>>> = std::sync::Mutex::new(None);

extern "C" fn perform(_: *mut c_void) {
    loop {
        let job = JOBS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        match job {
            Some(job) => job(),
            None => break,
        }
    }
}

fn runner() -> &'static Runner {
    RUNNER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        *JOBS.lock().unwrap_or_else(|e| e.into_inner()) = Some(rx);
        let (ready, started) = std::sync::mpsc::channel::<(usize, usize)>();
        std::thread::Builder::new()
            .name("agent-screen-catch".into())
            .spawn(move || unsafe {
                let mut context = SourceContext {
                    version: 0,
                    info: std::ptr::null_mut(),
                    retain: std::ptr::null(),
                    release: std::ptr::null(),
                    copy_description: std::ptr::null(),
                    equal: std::ptr::null(),
                    hash: std::ptr::null(),
                    schedule: std::ptr::null(),
                    cancel: std::ptr::null(),
                    perform,
                };
                let source = CFRunLoopSourceCreate(std::ptr::null(), 0, &mut context);
                let run_loop = CFRunLoopGetCurrent();
                CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode);
                let _ = ready.send((run_loop as usize, source as usize));
                // The source keeps the loop running for good.
                CFRunLoopRun();
            })
            .expect("catch thread");
        let (run_loop, source) = started.recv().expect("catch thread started");
        Runner {
            jobs: std::sync::Mutex::new(tx),
            run_loop,
            source,
        }
    })
}

/// Run `job` on the catch thread.
fn on_catch_thread(job: impl FnOnce() + Send + 'static) {
    let runner = runner();
    let _ = runner
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(Box::new(job));
    unsafe {
        CFRunLoopSourceSignal(runner.source as *mut c_void);
        CFRunLoopWakeUp(runner.run_loop as *mut c_void);
    }
}

/// `job`'s answer from the catch thread.
async fn from_catch_thread<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    on_catch_thread(move || {
        let _ = tx.send(job());
    });
    rx.await.ok()
}

/// Moves each window `pid` creates onto a display while it lives. Its
/// observer lives on the catch thread, which gets the notifications.
pub struct Catch {
    observer: Observer,
    target: *mut Target,
}

// The observer and target are used on the catch thread, apart from the
// target's fields, which are atomics and mutexes.
unsafe impl Send for Catch {}

/// Where caught windows go.
struct Target {
    pid: i32,
    display: DisplayId,
    bounds: Rect,
    /// The display's screen name, for AeroSpace.
    screen: Option<String>,
    /// How many more windows to take; None for every one.
    left: Mutex<Option<usize>>,
    /// The last window taken.
    taken: Mutex<Option<u32>>,
    /// The first window the app made that it couldn't describe as it
    /// showed, as a busy app does (#270), by its number where the app
    /// gave even that: the launch's watch decides it.
    undescribed: Mutex<Option<Option<u32>>>,
    /// Set while a launch of the same app runs its own catch, or before a
    /// running-app launch has confirmed a New Window menu item to press (#413).
    paused: Arc<AtomicBool>,
    /// Signalled by `Catch::stop` so any already-spawned AeroSpace follower
    /// wakes immediately and stops before moving a window, and joined before
    /// `Catch::stop()` returns (#413).
    stopped: Arc<(Mutex<bool>, Condvar)>,
    /// Spawned AeroSpace follower threads belonging to this catch (#413).
    followers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// Take only a window that shows this file.
    document: Option<std::path::PathBuf>,
    /// Kept while the display lives, past the launch.
    kept: AtomicBool,
    /// Windows left alone because the user made them.
    skipped: Mutex<Vec<u32>>,
    /// Windows left where they opened because both the agent and the user
    /// had just acted, or neither: the agent may place them.
    undecided: Mutex<Vec<u32>>,
    /// For an app the user took back: where to return a new window that
    /// opens on the display without the agent acting, as an app does next
    /// to its main window.
    home: Option<Rect>,
}

/// Whether to take a new window, and how many are left after it.
fn take(left: Option<usize>) -> (bool, Option<usize>) {
    match left {
        None => (true, None),
        Some(0) => (false, Some(0)),
        Some(n) => (true, Some(n - 1)),
    }
}

impl Catch {
    /// None while the app doesn't take observers yet, as just after launch.
    /// `limit` caps how many windows it takes: an app the user runs too
    /// makes windows of the user's in the meantime, so take only the one
    /// Agent Screen asks for.
    pub async fn start(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
    ) -> Option<Catch> {
        Self::start_with(pid, display, screen, limit, None, None, false).await
    }

    /// Like `start`, starting paused until the caller arms it right before
    /// pressing a New Window command (#413).
    pub async fn start_paused(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
    ) -> Option<Catch> {
        Self::start_with(pid, display, screen, limit, None, None, true).await
    }

    /// A catch for an app the user took back: it returns to `home` each new
    /// window that opens on the display while the agent isn't acting there.
    pub async fn returning(pid: i32, display: DisplayId, home: Rect) -> Option<Catch> {
        Self::start_with(pid, display, None, None, None, Some(home), false).await
    }

    /// A catch for the one window that shows `document`, for a running app
    /// still opening a file: no window of the user's can match it.
    pub async fn for_document(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        document: std::path::PathBuf,
    ) -> Option<Catch> {
        Self::start_with(pid, display, screen, Some(1), Some(document), None, false).await
    }

    async fn start_with(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
        document: Option<std::path::PathBuf>,
        home: Option<Rect>,
        initially_paused: bool,
    ) -> Option<Catch> {
        let bounds = super::cg::display_bounds(display);
        from_catch_thread(move || {
            let mut observer: Observer = std::ptr::null_mut();
            if unsafe { AXObserverCreate(pid, created, &mut observer) } != 0 || observer.is_null() {
                return None;
            }
            let target = Box::into_raw(Box::new(Target {
                pid,
                display,
                bounds,
                screen,
                left: Mutex::new(limit),
                taken: Mutex::new(None),
                undescribed: Mutex::new(None),
                paused: Arc::new(AtomicBool::new(initially_paused)),
                stopped: Arc::new((Mutex::new(false), Condvar::new())),
                followers: Mutex::new(Vec::new()),
                document,
                kept: AtomicBool::new(false),
                skipped: Mutex::new(Vec::new()),
                undecided: Mutex::new(Vec::new()),
                home,
            }));
            let app = ax::application(pid);
            let name = CFString::from_static_str("AXWindowCreated");
            let added =
                unsafe { AXObserverAddNotification(observer, &*app, &*name, target.cast()) };
            if added != 0 {
                unsafe {
                    CFRelease(observer);
                    drop(Box::from_raw(target));
                }
                return None;
            }
            unsafe {
                CFRunLoopAddSource(
                    CFRunLoopGetCurrent(),
                    AXObserverGetRunLoopSource(observer),
                    kCFRunLoopDefaultMode,
                );
            }
            Some(Catch { observer, target })
        })
        .await
        .flatten()
    }

    /// From now on, take only windows the agent's actions make.
    pub fn keep(&self) {
        unsafe { (*self.target).kept.store(true, Ordering::Relaxed) }
    }

    /// Windows the user made in the app.
    pub fn skipped(&self) -> Vec<u32> {
        lock(unsafe { &(*self.target).skipped }).clone()
    }

    /// Windows left where they opened, nobody's for sure.
    pub fn undecided(&self) -> Vec<u32> {
        lock(unsafe { &(*self.target).undecided }).clone()
    }

    /// Let a launch of the same app take its window alone.
    pub fn pause(&self, paused: bool) {
        unsafe { (*self.target).paused.store(paused, Ordering::Release) }
    }

    pub fn pid(&self) -> i32 {
        unsafe { (*self.target).pid }
    }

    /// The first window the app made that it couldn't describe as it
    /// showed, which a launch's catch would have taken: Some(None) when
    /// the app didn't give its number either.
    pub fn undescribed(&self) -> Option<Option<u32>> {
        *lock(unsafe { &(*self.target).undescribed })
    }

    /// The window id of the last window taken, if any.
    pub fn taken(&self) -> Option<u32> {
        *lock(unsafe { &(*self.target).taken })
    }

    /// Shared pause flag so an off-thread New Window press can unpause right
    /// before pressing (#413).
    pub fn pause_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(unsafe { &(*self.target).paused })
    }

    /// Pause and await AX observer teardown on the catch thread, wake and join
    /// any already-spawned AeroSpace follower threads so no in-flight move can
    /// finish after this returns (#413).
    pub async fn stop(self) {
        unsafe {
            (*self.target).paused.store(true, Ordering::Release);
            let (lock_flag, cvar) = &*(*self.target).stopped;
            *lock(lock_flag) = true;
            cvar.notify_all();
        }
        let (observer, target) = (self.observer as usize, self.target as usize);
        std::mem::forget(self);
        let (tx, rx) = futures::channel::oneshot::channel();
        on_catch_thread(move || unsafe {
            let observer = observer as Observer;
            CFRunLoopRemoveSource(
                CFRunLoopGetCurrent(),
                AXObserverGetRunLoopSource(observer),
                kCFRunLoopDefaultMode,
            );
            CFRelease(observer);
            let boxed = Box::from_raw(target as *mut Target);
            let followers = std::mem::take(&mut *lock(&boxed.followers));
            drop(boxed);
            if followers.is_empty() {
                let _ = tx.send(());
            } else {
                // Join follower threads off the catch and main threads so
                // `stop().await` only returns once every in-flight AeroSpace
                // move has finished (#413).
                std::thread::spawn(move || {
                    for handle in followers {
                        let _ = handle.join();
                    }
                    let _ = tx.send(());
                });
            }
        });
        let _ = rx.await;
    }
}

impl Drop for Catch {
    /// On the catch thread, between notifications, which use the target.
    fn drop(&mut self) {
        let (observer, target) = (self.observer as usize, self.target as usize);
        on_catch_thread(move || unsafe {
            let observer = observer as Observer;
            CFRunLoopRemoveSource(
                CFRunLoopGetCurrent(),
                AXObserverGetRunLoopSource(observer),
                kCFRunLoopDefaultMode,
            );
            CFRelease(observer);
            drop(Box::from_raw(target as *mut Target));
        });
    }
}

extern "C" fn created(
    observer: Observer,
    element: *const AXUIElement,
    _notification: *const CFString,
    refcon: *mut c_void,
) {
    if element.is_null() || refcon.is_null() {
        return;
    }
    let (window, target) = unsafe { (&*element, &*refcon.cast::<Target>()) };
    if target.paused.load(Ordering::Acquire) {
        return;
    }
    // Panels and sheets stay where the app puts them; Agent Screen places
    // those through the usual path.
    let role = ax::string_attribute(window, "AXRole");
    if role.as_deref() != Some("AXWindow") {
        // An app whose main thread is busy, as a large one building its
        // main window is, doesn't answer within the messaging timeout.
        // The launch's watch decides such a window of an app the display
        // started cold, once it shows.
        if role.is_none() {
            log::info!(
                "catch: pid {} made a window it doesn't describe yet, {:?}; left to the launch's watch",
                target.pid,
                ax::window_id(window)
            );
            // A launch's catch that would take it: the launch takes it
            // once the app describes it, rather than give up waiting.
            let mut undescribed = lock(&target.undescribed);
            let mut left = lock(&target.left);
            if undescribed.is_none() {
                let (keeps, after) = agent_screen_model::launch::keep_undescribed(
                    target.kept.load(Ordering::Relaxed),
                    target.home.is_some(),
                    target.document.is_some(),
                    *left,
                );
                if keeps {
                    *undescribed = Some(ax::window_id(window));
                    *left = after;
                }
            }
        }
        return;
    }
    // The user's app: send back what opens on the agent's display by itself.
    if let Some(home) = target.home {
        let on_display = ax::frame(window).is_some_and(|f| target.bounds.contains(f.mid()));
        // The app is the user's: a tie goes to them.
        if on_display
            && (!acted_recently(target.display, target.pid) || user_acted_recently(target.pid))
        {
            let moved = ax::move_element_into(window, home).is_ok();
            log::debug!("catch: returned a window of the user's app: {moved}");
        }
        return;
    }
    // A kept catch takes a window only right after its display was driven,
    // and records one the user made so nothing moves it later.
    if target.kept.load(Ordering::Relaxed) {
        let seen = seen(
            target.display,
            target.pid,
            target.bounds,
            ax::window_id(window),
        );
        let Seen { agent, user, .. } = seen;
        if seen.ends_cold_start() {
            end_cold_start(target.display, target.pid);
        }
        match seen.owner() {
            Owner::Agent => {}
            Owner::User => {
                log::info!(
                    "catch: pid {} made window {:?} while the user acted on it; theirs",
                    target.pid,
                    ax::window_id(window)
                );
                if let Some(id) = ax::window_id(window) {
                    lock(&target.skipped).push(id);
                }
                return;
            }
            Owner::Unknown => {
                log::info!(
                    "catch: pid {} made window {:?}; agent acted: {agent}, user acted: {user}; left where it is",
                    target.pid,
                    ax::window_id(window)
                );
                if let Some(id) = ax::window_id(window) {
                    lock(&target.undecided).push(id);
                    if ax::frame(window).is_some_and(|f| target.bounds.contains(f.mid())) {
                        super::claims::claim(id, target.display);
                    }
                }
                return;
            }
        }
    }
    // A window that doesn't name its document yet may be the file's: look
    // again when its title changes, as it does once the file loads.
    if let Some(document) = &target.document {
        if lock(&target.taken).is_some() {
            return;
        }
        match ax::document_path(window) {
            Some(shown) if shown == *document => {}
            Some(_) => return,
            None => {
                let name = CFString::from_static_str("AXTitleChanged");
                unsafe { AXObserverAddNotification(observer, window, &*name, refcon) };
                return;
            }
        }
    }
    let (taken, left) = take(*lock(&target.left));
    *lock(&target.left) = left;
    if !taken {
        log::info!(
            "catch: pid {} made another window, {:?}, after the one Agent Screen asked for; left where it is",
            target.pid,
            ax::window_id(window)
        );
        return;
    }
    *lock(&target.taken) = ax::window_id(window);
    let moved = ax::move_element_into(window, target.bounds).is_ok();
    log::debug!("catch: a new window, moved onto the display: {moved}");
    // AeroSpace registers the window a moment later, in the user's focused
    // workspace, and lays it out there. Move it to the display's workspace
    // as soon as AeroSpace knows it.
    let (Some(id), Some(screen)) = (ax::window_id(window), target.screen.clone()) else {
        return;
    };
    if let Some(handle) = follow_aerospace_unless(
        WindowTarget {
            pid: target.pid,
            window_id: id,
        },
        target.display,
        screen,
        Arc::clone(&target.stopped),
    ) {
        let mut followers = lock(&target.followers);
        followers.retain(|h| !h.is_finished());
        followers.push(handle);
    }
}

/// Once AeroSpace registers a new window, which it files in the user's
/// focused workspace whatever the window's position, move it to the
/// display's workspace unless `stopped` turns true (#413). Polls on a thread
/// of its own, 6 times over 630 ms, waking immediately on cancellation.
fn follow_aerospace_unless(
    target: WindowTarget,
    display: DisplayId,
    screen: String,
    stopped: Arc<(Mutex<bool>, Condvar)>,
) -> Option<std::thread::JoinHandle<()>> {
    let is_stopped = |signal: &(Mutex<bool>, Condvar)| *lock(&signal.0);
    let id = target.window_id;
    // With ignored-monitors, AeroSpace leaves the window alone.
    if is_stopped(&stopped) || super::aerospace::ignores_now() {
        return None;
    }
    let aerospace = super::aerospace::AeroSpace::current()?;
    Some(std::thread::spawn(move || {
        for wait in [10, 20, 40, 80, 160, 320] {
            if is_stopped(&stopped) {
                return;
            }
            if let Ok(Some((monitor, _))) = aerospace.whereabouts(id) {
                if monitor != screen && !is_stopped(&stopped) {
                    let check = Arc::clone(&stopped);
                    let _ =
                        windows::place_for_agent_if(target, display, Some(&screen), move || {
                            !*lock(&check.0)
                        });
                }
                log::debug!("catch: AeroSpace first had window {id} on {monitor}");
                return;
            }
            let guard = lock(&stopped.0);
            let (guard, _) = stopped
                .1
                .wait_timeout_while(guard, std::time::Duration::from_millis(wait), |s| !*s)
                .unwrap_or_else(|e| e.into_inner());
            if *guard {
                return;
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::take;

    #[test]
    fn takes_only_as_many_windows_as_asked() {
        assert_eq!(take(Some(1)), (true, Some(0)));
        assert_eq!(
            take(Some(0)),
            (false, Some(0)),
            "the user's next window stays"
        );
        assert_eq!(take(None), (true, None));
    }
}
