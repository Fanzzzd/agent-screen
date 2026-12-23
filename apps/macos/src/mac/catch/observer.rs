use super::workers::{self, Lease};
use super::{acted_recently, end_cold_start, others_acted_recently, seen, user_acted_recently};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::new_window::{Owner, Seen};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::CFString;
use parking_lot::{Condvar, Mutex};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRelease(object: *const c_void);
    static kCFRunLoopDefaultMode: *const CFString;
}

/// Moves each window `pid` creates onto a display while it lives. Its
/// observer lives on its app's catch worker (`workers`), which gets the
/// notifications.
pub(crate) struct Catch {
    observer: Observer,
    target: *mut Target,
    /// Taken by `stop`, which tears the observer down itself.
    lease: Option<Lease>,
}

// SAFETY: the observer is created, used and torn down only on the app's worker (`Lease::ask` and `run`), and the
// `target` pointer is read from other threads only through `Catch::target`, whose fields are atomics and mutexes.
unsafe impl Send for Catch {}

/// A window an app made without describing it yet.
#[derive(Clone, Copy)]
pub(crate) enum Undescribed {
    /// The app gave the window's number.
    Numbered(u32),
    /// The app gave not even that.
    Unnumbered,
}

impl Undescribed {
    /// The window's number, if the app gave one.
    pub(crate) fn window_id(self) -> Option<u32> {
        match self {
            Self::Numbered(id) => Some(id),
            Self::Unnumbered => None,
        }
    }
}

/// Thread-safe authorization predicate evaluated on the catch worker thread
/// immediately before moving a newly created window (or before an AeroSpace
/// follower moves it).
pub(crate) type MoveGuard = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Default)]
struct Options {
    document: Option<std::path::PathBuf>,
    home: Option<Rect>,
    initially_paused: bool,
    tabs: super::TabGuard,
    can_move: Option<MoveGuard>,
}

/// The display a catch moves windows onto.
#[derive(Clone)]
pub(super) struct Aim {
    pub(super) display: DisplayId,
    pub(super) bounds: Rect,
    /// The display's screen name, for AeroSpace.
    screen: Option<String>,
}

struct Target {
    tabs: super::TabGuard,
    can_move: Option<MoveGuard>,
    pid: i32,
    /// Changes when the app goes on to another display (`Catch::aim_at`).
    aim: Mutex<Aim>,
    /// How many more windows to take; None for every one.
    left: Mutex<Option<usize>>,
    /// The last window taken.
    taken: Mutex<Option<u32>>,
    /// The first window the app made that it couldn't describe as it
    /// showed, as a busy app does (#270), by its number where the app
    /// gave even that: the launch's watch decides it.
    undescribed: Mutex<Option<Undescribed>>,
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

impl Target {
    fn display(&self) -> DisplayId {
        self.aim.lock().display
    }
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
    pub(crate) async fn start(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
    ) -> Option<Self> {
        Self::start_with(pid, display, screen, limit, Options::default()).await
    }

    pub(crate) async fn for_launch(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
        initially_paused: bool,
        tabs: super::TabGuard,
        can_move: Option<MoveGuard>,
    ) -> Option<Self> {
        Self::start_with(
            pid,
            display,
            screen,
            limit,
            Options {
                initially_paused,
                tabs,
                can_move,
                ..Options::default()
            },
        )
        .await
    }

    /// A catch for an app the user took back: it returns to `home` each new
    /// window that opens on the display while the agent isn't acting there.
    pub(crate) async fn returning(pid: i32, display: DisplayId, home: Rect) -> Option<Self> {
        Self::start_with(
            pid,
            display,
            None,
            None,
            Options {
                home: Some(home),
                ..Options::default()
            },
        )
        .await
    }

    /// A catch for the one window that shows `document`, for a running app
    /// still opening a file. Moves only while `can_move` authorizes the launch
    /// and ADR 0007 sees no competing user or other-display activity.
    pub(crate) async fn for_document(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        document: std::path::PathBuf,
        tabs: super::TabGuard,
        can_move: MoveGuard,
    ) -> Option<Self> {
        Self::start_with(
            pid,
            display,
            screen,
            Some(1),
            Options {
                document: Some(document),
                tabs,
                can_move: Some(can_move),
                ..Options::default()
            },
        )
        .await
    }

    async fn start_with(
        pid: i32,
        display: DisplayId,
        screen: Option<String>,
        limit: Option<usize>,
        options: Options,
    ) -> Option<Self> {
        let Options {
            document,
            home,
            initially_paused,
            tabs,
            can_move,
        } = options;
        let bounds = crate::mac::cg::display_bounds(display);
        let lease = workers::lease(pid)?;
        let (observer, target) = lease
            .ask(move || {
                let mut observer: Observer = std::ptr::null_mut();
                // SAFETY: `created` is an `extern "C"` function with the callback signature AX expects, and `observer`
                // is a live slot the call writes the new observer into.
                if unsafe { AXObserverCreate(pid, created, &raw mut observer) } != 0
                    || observer.is_null()
                {
                    return None;
                }
                let target = Box::into_raw(Box::new(Target {
                    tabs,
                    can_move,
                    pid,
                    aim: Mutex::new(Aim {
                        display,
                        bounds,
                        screen,
                    }),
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
                // SAFETY: `observer` was just created and is non-null; `app` and `name` are live CF objects for the
                // call; `target` is the boxed `Target` the callback receives as its `refcon`, and it stays allocated
                // until `tear_down`.
                let added = unsafe {
                    AXObserverAddNotification(
                        observer,
                        &raw const *app,
                        &raw const *name,
                        target.cast(),
                    )
                };
                if added != 0 {
                    // SAFETY: the observer was never put on the run loop, so releasing it ends its only reference;
                    // `target` came from `Box::into_raw` above and nothing else holds it now.
                    unsafe {
                        CFRelease(observer);
                        drop(Box::from_raw(target));
                    }
                    return None;
                }
                // SAFETY: this runs on the app's worker thread, whose run loop is current; `observer` is live and its
                // run-loop source and the default-mode constant are valid for the call.
                unsafe {
                    CFRunLoopAddSource(
                        CFRunLoopGetCurrent(),
                        AXObserverGetRunLoopSource(observer),
                        kCFRunLoopDefaultMode,
                    );
                }
                Some((observer as usize, target as usize))
            })
            .await
            .flatten()?;
        Some(Self {
            observer: observer as Observer,
            target: target as *mut Target,
            lease: Some(lease),
        })
    }

    fn target(&self) -> &Target {
        // SAFETY: `target` comes from `Box::into_raw` in `start_with` and is freed only by `tear_down`, which `stop`
        // and `drop` run after they end this `Catch`; so it is allocated for as long as `&self` lives. Its fields are
        // atomics and mutexes, so sharing it is sound.
        unsafe { &*self.target }
    }

    /// From now on, take only windows the agent's actions make.
    pub(crate) fn keep(&self) {
        self.target().kept.store(true, Ordering::Relaxed);
    }

    /// Windows the user made in the app.
    pub(crate) fn skipped(&self) -> Vec<u32> {
        self.target().skipped.lock().clone()
    }

    /// Windows left where they opened, nobody's for sure.
    pub(crate) fn undecided(&self) -> Vec<u32> {
        self.target().undecided.lock().clone()
    }

    /// Let a launch of the same app take its window alone.
    pub(crate) fn pause(&self, paused: bool) {
        self.target().paused.store(paused, Ordering::Release);
    }

    /// Take the app's windows onto `display` from now on (#702). A window
    /// it is moving onto the display before stays where it is.
    pub(crate) fn aim_at(&self, display: DisplayId, screen: Option<String>) {
        let bounds = crate::mac::cg::display_bounds(display);
        *self.target().aim.lock() = Aim {
            display,
            bounds,
            screen,
        };
    }

    pub(crate) fn pid(&self) -> i32 {
        self.target().pid
    }

    /// The first window the app made that it couldn't describe as it
    /// showed, which a launch's catch would have taken.
    pub(crate) fn undescribed(&self) -> Option<Undescribed> {
        *self.target().undescribed.lock()
    }

    /// The window id of the last window taken, if any.
    pub(crate) fn taken(&self) -> Option<u32> {
        *self.target().taken.lock()
    }

    /// Shared pause flag so an off-thread New Window press can unpause right
    /// before pressing (#413).
    pub(crate) fn pause_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.target().paused)
    }

    /// Pause and await AX observer teardown on the catch thread, wake and join
    /// any already-spawned AeroSpace follower threads so no in-flight move can
    /// finish after this returns (#413).
    pub(crate) async fn stop(mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        {
            let target = self.target();
            target.paused.store(true, Ordering::Release);
            let (lock_flag, cvar) = &*target.stopped;
            *lock_flag.lock() = true;
            cvar.notify_all();
        }
        let (observer, target) = (self.observer as usize, self.target as usize);
        std::mem::forget(self);
        let (tx, rx) = futures::channel::oneshot::channel();
        lease.run(move || {
            // SAFETY: this runs on the app's worker, `stop` took `self` so nothing else will tear this pair down or touch the target.
            let boxed = unsafe { tear_down(observer, target) };
            let followers = std::mem::take(&mut *boxed.followers.lock());
            drop(boxed);
            // `stop` may have been dropped before the teardown ran, which
            // leaves nobody to tell.
            if followers.is_empty() {
                tx.send(()).ok();
            } else {
                // Join follower threads off the catch and main threads so
                // `stop().await` only returns once every in-flight AeroSpace
                // move has finished (#413).
                std::thread::spawn(move || {
                    for handle in followers {
                        if handle.join().is_err() {
                            tracing::warn!("catch: an AeroSpace follower panicked");
                        }
                    }
                    tx.send(()).ok();
                });
            }
        });
        // Its worker ends after the teardown when this was its app's last.
        drop(lease);
        // A teardown that never ran drops its sender; nothing more to wait for.
        rx.await.ok();
    }
}

impl Drop for Catch {
    /// On the app's worker, between notifications, which use the target.
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        // A kept catch goes as the app stops being the display's: it moves
        // no window it is still looking at (`settle`).
        if self.target().kept.load(Ordering::Relaxed) {
            self.target().paused.store(true, Ordering::Release);
        }
        let (observer, target) = (self.observer as usize, self.target as usize);
        lease.run(move || {
            // SAFETY: this runs on the app's worker, and a dropped `Catch` leaves nothing else to tear this pair down or touch the target.
            drop(unsafe { tear_down(observer, target) });
        });
    }
}

unsafe fn tear_down(observer: usize, target: usize) -> Box<Target> {
    let observer = observer as Observer;
    // SAFETY: per the contract, `observer` is the live observer whose source is on this thread's run loop in default
    // mode, so removing the source and dropping the observer's only reference are both valid.
    unsafe {
        CFRunLoopRemoveSource(
            CFRunLoopGetCurrent(),
            AXObserverGetRunLoopSource(observer),
            kCFRunLoopDefaultMode,
        );
        CFRelease(observer);
    }
    // SAFETY: per the contract, `target` is the address `Box::into_raw` gave in `start_with`, now unshared, and the
    // observer that held it as its callback context was just released.
    unsafe { Box::from_raw(target as *mut Target) }
}

fn note_undescribed(target: &Target, window: &AXUIElement) {
    let mut undescribed = target.undescribed.lock();
    let mut left = target.left.lock();
    if undescribed.is_none() {
        let (keeps, after) = agent_screen_model::launch::keep_undescribed(
            target.kept.load(Ordering::Relaxed),
            target.home.is_some(),
            target.document.is_some(),
            *left,
        );
        if keeps {
            *undescribed =
                Some(ax::window_id(window).map_or(Undescribed::Unnumbered, Undescribed::Numbered));
            *left = after;
        }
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
    // SAFETY: AX delivers the window element it was notified about, non-null (checked above) and live for this
    // callback. `refcon` is the `Target` that `start_with` registered, which stays allocated until `tear_down` runs on
    // this same worker, after which no callback fires.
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
            tracing::info!(
                "catch: pid {} made a window it doesn't describe yet, {:?}; left to the launch's watch",
                target.pid,
                ax::window_id(window)
            );
            note_undescribed(target, window);
        }
        return;
    }
    let aim = target.aim.lock().clone();
    // The user's app: send back what opens on the agent's display by itself.
    if let Some(home) = target.home {
        let on_display = ax::frame(window).is_some_and(|f| aim.bounds.contains(f.mid()));
        // The app is the user's: a tie goes to them.
        if on_display
            && (!acted_recently(aim.display, target.pid) || user_acted_recently(target.pid))
        {
            return_users_window(window, home);
        }
        return;
    }
    // A kept catch takes a window only right after its display was driven,
    // and records one the user made so nothing moves it later.
    if target.kept.load(Ordering::Relaxed) {
        let seen = seen(aim.display, target.pid, aim.bounds, ax::window_id(window));
        let Seen { agent, user, .. } = seen;
        if seen.ends_cold_start() {
            end_cold_start(aim.display, target.pid);
        }
        match seen.owner() {
            Owner::Agent => {}
            Owner::User => {
                tracing::info!(
                    "catch: pid {} made window {:?} while the user acted on it; theirs",
                    target.pid,
                    ax::window_id(window)
                );
                if let Some(id) = ax::window_id(window) {
                    target.skipped.lock().push(id);
                }
                return;
            }
            Owner::Unknown => {
                tracing::info!(
                    "catch: pid {} made window {:?}; agent acted: {agent}, user acted: {user}; left where it is",
                    target.pid,
                    ax::window_id(window)
                );
                if let Some(id) = ax::window_id(window) {
                    target.undecided.lock().push(id);
                    if ax::frame(window).is_some_and(|f| aim.bounds.contains(f.mid())) {
                        crate::mac::claims::claim(id, aim.display);
                    }
                }
                return;
            }
        }
    }
    if target.document.is_some() && !match_document_target(observer, window, refcon, target) {
        return;
    }
    if !target.kept.load(Ordering::Relaxed) && !can_move_launch_target(target) {
        return;
    }
    let (taken, left) = take(*target.left.lock());
    if !taken {
        tracing::info!(
            "catch: pid {} made another window, {:?}, after the one Agent Screen asked for; left where it is",
            target.pid,
            ax::window_id(window)
        );
        return;
    }
    let is_kept = target.kept.load(Ordering::Relaxed);
    let still_valid = || still_authorized_for_move(target, aim.display, is_kept);
    if !super::settle::goes(&target.stopped, &aim, window, is_kept, &still_valid) {
        return;
    }
    *target.left.lock() = left;
    if !is_kept && !target.tabs.allows(target.pid, window) {
        return;
    }
    if !still_valid() {
        return;
    }
    let bounds = crate::mac::cg::display_bounds(aim.display);
    let move_result = ax::move_element_into_if(window, bounds, &still_valid);
    let moved = move_result.is_ok();
    tracing::debug!("catch: a new window, moved onto the display: {moved}");
    if matches!(move_result, Err(ax::MoveError::Cancelled)) || !still_valid() {
        return;
    }
    *target.taken.lock() = ax::window_id(window);
    // AeroSpace registers the window a moment later, in the user's focused
    // workspace, and lays it out there. Move it to the display's workspace
    // as soon as AeroSpace knows it.
    let (Some(id), Some(screen)) = (ax::window_id(window), aim.screen) else {
        return;
    };
    let follow_guard = (!target.kept.load(Ordering::Relaxed))
        .then(|| target.can_move.clone())
        .flatten();
    if let Some(handle) = follow_aerospace_unless(
        WindowTarget {
            pid: target.pid,
            window_id: id,
        },
        aim.display,
        screen,
        Arc::clone(&target.stopped),
        follow_guard,
    ) {
        let mut followers = target.followers.lock();
        followers.retain(|h| !h.is_finished());
        followers.push(handle);
    }
}

/// Check document identity, revocable launch authorization, and ADR 0007
/// activity before a document catch claims or moves `window`.
fn match_document_target(
    observer: Observer,
    window: &AXUIElement,
    refcon: *mut c_void,
    target: &Target,
) -> bool {
    let Some(document) = &target.document else {
        return true;
    };
    if target.taken.lock().is_some()
        || !can_move_launch_target(target)
        || user_acted_recently(target.pid)
        || others_acted_recently(target.display(), target.pid)
    {
        return false;
    }
    match ax::document_path(window) {
        Some(shown) if shown == *document => true,
        Some(_) => false,
        None => {
            let name = CFString::from_static_str("AXTitleChanged");
            // SAFETY: `observer` is the one delivering this callback, `window` is live for it, `name` outlives the
            // call and `refcon` is the same `Target` as above.
            unsafe { AXObserverAddNotification(observer, window, &raw const *name, refcon) };
            false
        }
    }
}

fn can_move_launch_target(target: &Target) -> bool {
    target.can_move.as_ref().is_none_or(|guard| guard())
}

/// Whether the window may still go onto `display`, where the catch aimed
/// as the app made it.
fn still_authorized_for_move(target: &Target, display: DisplayId, is_kept: bool) -> bool {
    !*target.stopped.0.lock()
        && !target.paused.load(Ordering::Acquire)
        && target.display() == display
        && (is_kept
            || (can_move_launch_target(target)
                && (target.document.is_none()
                    || (!user_acted_recently(target.pid)
                        && !others_acted_recently(display, target.pid)))))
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
    can_move: Option<MoveGuard>,
) -> Option<std::thread::JoinHandle<()>> {
    let still_ok = |signal: &(Mutex<bool>, Condvar), guard: Option<&MoveGuard>| {
        !*signal.0.lock() && guard.is_none_or(|g| g())
    };
    let id = target.window_id;
    // With ignored-monitors, AeroSpace leaves the window alone.
    if !still_ok(&stopped, can_move.as_ref()) || crate::mac::aerospace::ignores_now() {
        return None;
    }
    let aerospace = crate::mac::aerospace::AeroSpace::current()?;
    Some(std::thread::spawn(move || {
        for wait in [10, 20, 40, 80, 160, 320] {
            if !still_ok(&stopped, can_move.as_ref()) {
                return;
            }
            if let Ok(Some((monitor, _))) = aerospace.whereabouts(id) {
                if monitor != screen && still_ok(&stopped, can_move.as_ref()) {
                    let check = Arc::clone(&stopped);
                    let guard = can_move.clone();
                    if let Err(error) =
                        windows::place_for_agent_if(target, display, Some(&screen), move || {
                            !*check.0.lock() && guard.as_ref().is_none_or(|g| g())
                        })
                    {
                        tracing::debug!("catch: moving window {id} after AeroSpace: {error}");
                    }
                }
                tracing::debug!("catch: AeroSpace first had window {id} on {monitor}");
                return;
            }
            let mut guard = stopped.0.lock();
            stopped
                .1
                .wait_while_for(&mut guard, |s| !*s, std::time::Duration::from_millis(wait));
            if *guard {
                return;
            }
        }
    }))
}

/// Send a window of the user's app that opened on an Agent Display back to
/// where the user's screen is now: the noted `home` may be an Agent
/// Display's place since a reconfiguration (`cg::return_to`). A move to
/// the user never claims (`claims::returning`). With no display of the
/// user's clear, the window stays. Blocking.
fn return_users_window(window: &AXUIElement, home: Rect) {
    use agent_screen_model::stranding::{Placement, Return};
    let placement = Placement::Centered {
        size: ax::element_return_size(window),
        near: Some(home.mid()),
    };
    let Return::Placed { frame, .. } = crate::mac::cg::return_to(placement) else {
        tracing::info!(
            "catch: a window of the user's app stays: no display of the user's is clear"
        );
        return;
    };
    let _returning = crate::mac::claims::returning();
    let moved = ax::set_element_frame_if(window, frame, &|| true).is_ok();
    tracing::debug!("catch: returned a window of the user's app: {moved}");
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
