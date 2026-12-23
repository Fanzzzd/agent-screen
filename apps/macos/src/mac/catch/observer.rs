use super::authority::{Aim, Authority};
use super::follow::{Place, follow, not_elsewhere};
use super::settle::Newcomer;
use super::ticket::Ticket;
use super::workers::{self, Lease};
use super::{acted_recently, end_cold_start, others_acted_recently, seen, user_acted_recently};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::new_window::asked::{Asked, Turn};
use agent_screen_model::new_window::caught::{Caught, LOOK_EVERY, Settled, Waited};
use agent_screen_model::new_window::made::Made;
use agent_screen_model::new_window::{Owner, Seen};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::CFString;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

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
    target: Arc<Target>,
    /// Taken by `stop`, which tears the observer down itself.
    lease: Option<Lease>,
}

// SAFETY: the observer is created, used and torn down only on the app's worker (`Lease::ask` and `run`), and `Target`
// is `Sync`: its fields are atomics, mutexes and values nothing changes.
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
    tabs: super::TabGuard,
    can_move: Option<MoveGuard>,
    kept: bool,
}

struct Target {
    tabs: super::TabGuard,
    can_move: Option<MoveGuard>,
    pid: i32,
    /// Which display it takes windows onto, and until when.
    authority: Arc<Authority>,
    made: Mutex<Made>,
    /// Which of the app's new windows to take.
    asked: Arc<Mutex<Asked>>,
    /// The last window taken.
    taken: Mutex<Option<u32>>,
    /// The first window the app made that it couldn't describe as it
    /// showed, as a busy app does (#270), by its number where the app
    /// gave even that: the launch's watch decides it.
    undescribed: Mutex<Option<Undescribed>>,
    /// The threads that look at a pop-up again or follow a window for this
    /// catch, joined before `Catch::stop` returns (#413).
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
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
    fn joins(&self, thread: Option<std::thread::JoinHandle<()>>) {
        if let Some(thread) = thread {
            let mut threads = self.threads.lock();
            threads.retain(|t| !t.is_finished());
            threads.push(thread);
        }
    }
}

/// A window the app just made, until the catch moved it or left it where it
/// is (`Made`).
struct Deciding(Arc<Target>);

impl Deciding {
    fn begin(target: &Arc<Target>) -> Self {
        target.made.lock().another(Instant::now());
        Self(Arc::clone(target))
    }
}

impl Drop for Deciding {
    fn drop(&mut self) {
        self.0.made.lock().decided();
    }
}

impl Catch {
    /// A catch kept from the start (`keep`), under `authority`, which may
    /// end or turn to another display before the app takes the observer.
    /// None while the app doesn't take observers yet, as just after launch.
    pub(crate) async fn start_kept(pid: i32, authority: Arc<Authority>) -> Option<Self> {
        let options = Options {
            kept: true,
            ..Options::default()
        };
        Self::start_with(pid, authority, None, options).await
    }

    /// `limit` caps how many windows it takes: an app the user runs too
    /// makes windows of the user's in the meantime, so take only the one
    /// Agent Screen asks for.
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
            Authority::new(display, screen, initially_paused),
            limit,
            Options {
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
            Authority::new(display, None, false),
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
            Authority::new(display, screen, false),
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
        authority: Arc<Authority>,
        limit: Option<usize>,
        options: Options,
    ) -> Option<Self> {
        let Options {
            document,
            home,
            tabs,
            can_move,
            kept,
        } = options;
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
                let target = Arc::new(Target {
                    tabs,
                    can_move,
                    pid,
                    authority,
                    made: Mutex::new(Made::default()),
                    asked: Arc::new(Mutex::new(Asked::new(limit))),
                    taken: Mutex::new(None),
                    undescribed: Mutex::new(None),
                    threads: Mutex::new(Vec::new()),
                    document,
                    kept: AtomicBool::new(kept),
                    skipped: Mutex::new(Vec::new()),
                    undecided: Mutex::new(Vec::new()),
                    home,
                });
                let context = Arc::into_raw(Arc::clone(&target));
                let app = ax::application(pid);
                let name = CFString::from_static_str("AXWindowCreated");
                // SAFETY: `observer` was just created and is non-null; `app` and `name` are live CF objects for the
                // call; `context` is the `Target` the callback receives as its `refcon`, whose count `tear_down` gives
                // back.
                let added = unsafe {
                    AXObserverAddNotification(
                        observer,
                        &raw const *app,
                        &raw const *name,
                        context.cast_mut().cast(),
                    )
                };
                if added != 0 {
                    // SAFETY: the observer was never put on the run loop, so releasing it ends its only reference;
                    // `context` came from `Arc::into_raw` above and no callback will use it.
                    unsafe {
                        CFRelease(observer);
                        drop(Arc::from_raw(context));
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
                Some((observer as usize, target))
            })
            .await
            .flatten()?;
        Some(Self {
            observer: observer as Observer,
            target,
            lease: Some(lease),
        })
    }

    /// From now on, take only windows the agent's actions make.
    pub(crate) fn keep(&self) {
        self.target.kept.store(true, Ordering::Relaxed);
    }

    /// Windows the user made in the app.
    pub(crate) fn skipped(&self) -> Vec<u32> {
        self.target.skipped.lock().clone()
    }

    /// Windows left where they opened, nobody's for sure.
    pub(crate) fn undecided(&self) -> Vec<u32> {
        self.target.undecided.lock().clone()
    }

    /// What the catch acts under, to pause, turn or end it.
    pub(crate) fn authority(&self) -> &Arc<Authority> {
        &self.target.authority
    }

    pub(crate) fn made(&self) -> Made {
        *self.target.made.lock()
    }

    pub(crate) fn pid(&self) -> i32 {
        self.target.pid
    }

    /// The first window the app made that it couldn't describe as it
    /// showed, which a launch's catch would have taken.
    pub(crate) fn undescribed(&self) -> Option<Undescribed> {
        *self.target.undescribed.lock()
    }

    /// The window id of the last window taken, if any.
    pub(crate) fn taken(&self) -> Option<u32> {
        *self.target.taken.lock()
    }

    /// Shared pause flag so an off-thread New Window press can unpause right
    /// before pressing (#413).
    pub(crate) fn pause_handle(&self) -> Arc<AtomicBool> {
        self.target.authority.pause_handle()
    }

    /// End its authority and await AX observer teardown on the catch thread,
    /// wake and join the threads it left looking at or following a window, so
    /// no in-flight move can finish after this returns (#413).
    pub(crate) async fn stop(mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        self.target.authority.end();
        let (observer, target) = (self.observer as usize, Arc::clone(&self.target));
        drop(self);
        let (tx, rx) = futures::channel::oneshot::channel();
        lease.run(move || {
            // SAFETY: this runs on the app's worker, and `stop` took the lease, so nothing else tears this pair down.
            unsafe { tear_down(observer, &target) };
            // `stop` may have been dropped before the teardown ran, which
            // leaves nobody to tell.
            if target.threads.lock().is_empty() {
                tx.send(()).ok();
            } else {
                // Join the threads off the catch and main threads so
                // `stop().await` only returns once every in-flight AeroSpace
                // move has finished (#413).
                std::thread::spawn(move || {
                    // One that looks at a pop-up may leave a follower.
                    loop {
                        let threads = std::mem::take(&mut *target.threads.lock());
                        if threads.is_empty() {
                            break;
                        }
                        for thread in threads {
                            if thread.join().is_err() {
                                tracing::warn!("catch: a thread of it panicked");
                            }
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
        // A kept catch goes as the app stops being the display's: what it
        // left looking at or following a window ends with it. A launch's
        // threads end with their launch (`MoveGuard`).
        if self.target.kept.load(Ordering::Relaxed) {
            self.target.authority.end();
        }
        let (observer, target) = (self.observer as usize, Arc::clone(&self.target));
        lease.run(move || {
            // SAFETY: this runs on the app's worker, and a dropped `Catch` leaves nothing else to tear this pair down.
            unsafe { tear_down(observer, &target) };
        });
    }
}

/// End the observer and give back its count of `target`, on the app's
/// worker, once for each observer.
unsafe fn tear_down(observer: usize, target: &Arc<Target>) {
    let observer = observer as Observer;
    // SAFETY: per the contract, `observer` is the live observer whose source is on this thread's run loop in default
    // mode, so removing the source and dropping the observer's only reference are both valid. No callback follows, so
    // the count `start_with` took for its `refcon` is free.
    unsafe {
        CFRunLoopRemoveSource(
            CFRunLoopGetCurrent(),
            AXObserverGetRunLoopSource(observer),
            kCFRunLoopDefaultMode,
        );
        CFRelease(observer);
        Arc::decrement_strong_count(Arc::as_ptr(target));
    }
}

fn note_undescribed(target: &Target, window: &AXUIElement) {
    let mut undescribed = target.undescribed.lock();
    let mut asked = target.asked.lock();
    if undescribed.is_none() {
        let (keeps, _) = agent_screen_model::launch::keep_undescribed(
            target.kept.load(Ordering::Relaxed),
            target.home.is_some(),
            target.document.is_some(),
            asked.free(),
        );
        if keeps {
            *undescribed =
                Some(ax::window_id(window).map_or(Undescribed::Unnumbered, Undescribed::Numbered));
            let window = asked.enter();
            asked.take(window);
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
    // callback. `refcon` is the `Target` that `start_with` registered, whose count for this observer lasts until
    // `tear_down` runs on this same worker, after which no callback fires. This takes one more for the callback.
    let (window, target) = unsafe {
        let target = refcon.cast_const().cast::<Target>();
        Arc::increment_strong_count(target);
        (&*element, &Arc::from_raw(target))
    };
    let deciding = Deciding::begin(target);
    if target.authority.paused() {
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
    let aim = target.authority.aim();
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
    let ticket = Ticket::new(&target.asked);
    let turn = ticket.turn();
    if turn == Turn::Never {
        leave_another(target, ax::window_id(window));
        return;
    }
    let kept = target.kept.load(Ordering::Relaxed);
    let mut newcomer = Newcomer::new(window);
    match newcomer.caught(&aim, kept) {
        Caught::Goes if turn == Turn::Now => bring(target, &aim, kept, &newcomer, ticket),
        Caught::Stays => {
            ticket.pass();
            leave(target, &aim, &mut newcomer);
        }
        Caught::Goes | Caught::NotYet => settle_later(deciding, aim, kept, newcomer, ticket),
    }
}

/// One window more than Agent Screen asked for: it may be the user's.
fn leave_another(target: &Target, window: Option<u32>) {
    tracing::info!(
        "catch: pid {} made another window, {window:?}, after the one Agent Screen asked for; left where it is",
        target.pid
    );
}

/// Look at the window again on a thread of its own, while this one hears
/// of the app's other windows (`Newcomer::settle`), then move it, unless
/// the app or its display changed hands meanwhile, or the windows before it
/// turn out to be all Agent Screen asked for.
fn settle_later(deciding: Deciding, aim: Aim, kept: bool, mut newcomer: Newcomer, ticket: Ticket) {
    let target = Arc::clone(&deciding.0);
    let looks = std::thread::Builder::new()
        .name("agent-screen-catch-settle".into())
        .spawn(move || {
            let on = &deciding.0;
            let (errand, began) = (aim.errand(), Instant::now());
            let holding = |span| {
                on.authority.wait(&errand, span);
                still_authorized_for_move(on, &aim, kept)
            };
            let mut settled = newcomer.settle(&aim, kept, |span| {
                let holding = holding(span);
                Waited::after(began.elapsed(), holding)
            });
            if settled == Settled::Goes && !ticket.wait(|| holding(LOOK_EVERY)) {
                settled = Settled::Over;
            }
            // Somebody may have taken the window on or back since.
            let ours = newcomer
                .id()
                .is_none_or(|id| !windows::is_users(id) && not_elsewhere(id, aim.display));
            match settled {
                Settled::Goes if ours => bring(on, &aim, kept, &newcomer, ticket),
                Settled::Stays => {
                    ticket.pass();
                    leave(on, &aim, &mut newcomer);
                }
                Settled::Goes | Settled::Over => tracing::info!(
                    "catch: window {:?} or its app changed hands before it settled; not moved to display {}",
                    newcomer.id(),
                    aim.display
                ),
            }
        });
    match looks {
        Ok(thread) => target.joins(Some(thread)),
        Err(error) => tracing::warn!("catch: no thread to look at a pop-up again: {error}"),
    }
}

/// Move the window onto the display `aim` had as the app made it, while
/// the catch still has a say there. Blocking.
fn bring(target: &Target, aim: &Aim, kept: bool, newcomer: &Newcomer, ticket: Ticket) {
    let window: &AXUIElement = newcomer.window.get();
    let still_valid = || still_authorized_for_move(target, aim, kept);
    if !still_valid() {
        return;
    }
    if !ticket.take() {
        leave_another(target, newcomer.id());
        return;
    }
    if !kept && !target.tabs.allows(target.pid, window) {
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
    let (Some(window_id), Some(screen)) = (ax::window_id(window), aim.screen.clone()) else {
        return;
    };
    let place = Place {
        window: WindowTarget {
            pid: target.pid,
            window_id,
        },
        display: aim.display,
        screen,
        anchored: false,
    };
    let guard = (!target.kept.load(Ordering::Relaxed))
        .then(|| target.can_move.clone())
        .flatten();
    target.joins(follow(place, &target.authority, aim.errand(), guard));
}

/// Leave the window where the app opened it, beside its window on another
/// display of the session. AeroSpace still files a window it manages in the
/// user's focused workspace: have it file this one under that display. It
/// manages no pop-up, so one stays under its field. Blocking.
fn leave(target: &Target, aim: &Aim, newcomer: &mut Newcomer) {
    tracing::info!(
        "catch: window {:?} opened beside its app's window on another display of the session; not moved to display {}",
        newcomer.id(),
        aim.display
    );
    let Some(display) = newcomer.sibling(aim) else {
        return;
    };
    let (Some(window_id), Some(screen)) = (newcomer.id(), crate::mac::app::made_name(display))
    else {
        return;
    };
    let place = Place {
        window: WindowTarget {
            pid: target.pid,
            window_id,
        },
        display,
        screen,
        anchored: true,
    };
    let guard = (!target.kept.load(Ordering::Relaxed))
        .then(|| target.can_move.clone())
        .flatten();
    let errand = aim.errand_on(display);
    target.joins(follow(place, &target.authority, errand, guard));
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
        || others_acted_recently(target.authority.aim().display, target.pid)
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

/// Whether the window may still go onto the display the catch had for
/// `aim` as the app made it.
fn still_authorized_for_move(target: &Target, aim: &Aim, kept: bool) -> bool {
    target.authority.allows(&aim.errand())
        && !target.authority.paused()
        && (kept
            || (can_move_launch_target(target)
                && (target.document.is_none()
                    || (!user_acted_recently(target.pid)
                        && !others_acted_recently(aim.display, target.pid)))))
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
