use super::{acted_recently, end_cold_start, lock, seen, user_acted_recently};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::new_window::{Owner, Seen};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::CFString;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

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
        let bounds = crate::mac::cg::display_bounds(display);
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
                        crate::mac::claims::claim(id, target.display);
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
    if is_stopped(&stopped) || crate::mac::aerospace::ignores_now() {
        return None;
    }
    let aerospace = crate::mac::aerospace::AeroSpace::current()?;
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
