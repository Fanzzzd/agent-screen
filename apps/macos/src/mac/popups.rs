//! Pop-ups an app draws itself and shows only while it is in front (#348,
//! ADR 0028): what a background click's reply says about them, and which
//! apps are known to close them in the background. The rules are in
//! `agent_screen_model::popup_hold`.

use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agent_screen_model::open_menu::Listed;
use agent_screen_model::popup_hold::{self, BackgroundNote, HoldEnd, Watch};

use super::cg;
use crate::model::{DisplayId, Rect};

/// Apps seen to close a pop-up because they were in the background, by
/// pid, until Agent Screen quits.
static LEARNED: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

/// The displays whose agent was told that an app shows its pop-ups only in
/// front: the shorter note comes once for each, not after every click
/// that opens nothing.
static TOLD: Mutex<BTreeSet<(DisplayId, i32)>> = Mutex::new(BTreeSet::new());

/// The watches of the background clicks whose result no reply has taken
/// yet, oldest first: one for each click. The watcher looks for those not
/// finished.
static WATCHES: Mutex<Vec<Clicked>> = Mutex::new(Vec::new());

/// Wakes the watcher when a click begins a watch.
static WAKE: Condvar = Condvar::new();

/// The next watch's number.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// The most watches kept for one display: an agent that never reads a
/// reply's news leaves them behind.
const KEPT: usize = 4;

/// One click's watch.
struct Clicked {
    id: u64,
    display: DisplayId,
    pid: i32,
    /// The display's bounds.
    area: Rect,
    /// The window list from before the click.
    before: Vec<Listed>,
    watch: Watch,
    started: Instant,
    /// When the click had gone out (`Watching::sent`): the watch runs
    /// `WATCH_MS` from then.
    sent: Option<Instant>,
    /// How often the watcher looked for it, when last, and the longest it
    /// went without a look, for the log.
    looks: u32,
    looked: Option<Instant>,
    gap: Duration,
    /// How long the watcher's reads took while it looked for this watch,
    /// and how much of its thread's processor time the looks used.
    spent: Duration,
    cpu: Duration,
}

impl Clicked {
    /// The watch's time is up.
    fn late(&self) -> bool {
        self.sent
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(popup_hold::WATCH_MS))
            || self.started.elapsed() >= WATCH_LIMIT
    }

    /// Whether the next look reads the front app for this watch: with the
    /// look that may see its pop-up gone, and as its time is up
    /// (`Watch::look`, `Watch::end`).
    fn asks_front(&self) -> bool {
        (self.watch.seen_open && !self.watch.seen_closed) || self.late()
    }

    /// One look of the watcher's: `now` is the window list, front to back,
    /// and `front` the front app read with it.
    fn look(&mut self, now: &[Listed], front: FrontRead) {
        let late = self.late();
        let in_front = match front {
            FrontRead::Read(front) => front == Some(self.pid),
            // This watch asks only since the read: its next look has it.
            FrontRead::Unread if late || self.asks_front() => return,
            FrontRead::Unread => false,
        };
        self.watch
            .look(&self.before, now, self.pid, self.area, || in_front);
        let at = Instant::now();
        if let Some(last) = self.looked.replace(at) {
            self.gap = self.gap.max(at - last);
        }
        self.looks += 1;
        if late {
            self.watch.end(in_front);
        }
        if self.watch.finished() {
            self.log();
        }
    }

    fn log(&self) {
        tracing::debug!(
            "popups: the watch of app {} on display {} ended after {} looks in {} ms, {} ms apart at most, {} us of reads, {} us of CPU: opened {}, closed {}, elsewhere {}",
            self.pid,
            self.display,
            self.looks,
            self.started.elapsed().as_millis(),
            self.gap.as_millis(),
            self.spent.as_micros(),
            self.cpu.as_micros(),
            self.watch.seen_open,
            self.watch.seen_closed,
            self.watch.elsewhere
        );
    }
}

/// One click's watch, for the click to say what came of it.
pub(crate) struct Watching(u64);

/// The longest a watch runs whose click never reports itself sent.
const WATCH_LIMIT: Duration = Duration::from_secs(5);

/// App `pid` closes its pop-ups when it leaves the front.
pub(crate) fn learn(pid: i32) {
    if LEARNED.lock().insert(pid) {
        tracing::info!("popups: app {pid} shows its pop-ups only while in front");
    }
}

pub(crate) fn learned(pid: i32) -> bool {
    LEARNED.lock().contains(&pid)
}

/// The on-screen windows before a click, for `watch` and
/// `popup_hold::opened`.
pub(crate) fn before() -> Vec<Listed> {
    cg::on_screen_listed()
}

/// Watch app `pid`'s windows around a background click on `display`,
/// until `WATCH_MS` after the click went out (`Watching::sent`): a pop-up
/// the app opens and closes at once is gone before the reply's screenshot,
/// and one that closes later is gone after it. `before` is the window list
/// from before the click. Call it before the click goes out.
///
/// One thread watches for every click (`watcher`), and sleeps while there
/// is none.
pub(crate) fn watch(display: DisplayId, pid: i32, before: Vec<Listed>) -> Watching {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let area = cg::display_bounds(display);
    {
        let mut watches = WATCHES.lock();
        // The oldest of a display's goes when it has too many.
        let kept = watches.iter().filter(|c| c.display == display).count();
        if kept >= KEPT
            && let Some(oldest) = watches.iter().position(|c| c.display == display)
        {
            watches.remove(oldest);
        }
        watches.push(Clicked {
            id,
            display,
            pid,
            area,
            before,
            watch: Watch::default(),
            started: Instant::now(),
            sent: None,
            looks: 0,
            looked: None,
            gap: Duration::ZERO,
            spent: Duration::ZERO,
            cpu: Duration::ZERO,
        });
    }
    watcher();
    WAKE.notify_one();
    Watching(id)
}

/// Start the thread that looks for every watch, once.
fn watcher() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("popup-watch".into())
            .spawn(watching);
        if let Err(why) = spawned {
            tracing::warn!("popups: no thread to watch pop-ups with: {why}");
        }
    });
}

/// The watcher: while a click is watched, look every `WATCH_LOOK_MS` at
/// which windows are on screen, once for all the watches, less often
/// while all that is left to see is an open pop-up's close
/// (`Watch::look_in_ms`), and sleep while there is none. A look reads the
/// windows' ids only (`Scene::look`), so it can come more than once in a
/// frame, and a pop-up that was on screen for a frame is seen. At one
/// look every 25 ms, each with every window's description, a pop-up open
/// for 66 ms came and went between two looks while the Mac was busy.
fn watching() {
    // The looks must come on time while the Mac is busy, as during a
    // build: a late one is a pop-up missed.
    // SAFETY: sets the calling thread's own QoS class; the arguments are a valid class and a zero relative priority, and nothing is shared with other threads.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    let mut scene = Scene::default();
    loop {
        // Sleep until a click is watched. Then, under the lock: whose
        // windows to read anew, and whether to read the front app.
        let (pids, asks_front) = {
            let mut watches = WATCHES.lock();
            while !watches.iter().any(|c| !c.watch.finished()) {
                scene = Scene::default();
                WAKE.wait(&mut watches);
            }
            let active = || watches.iter().filter(|c| !c.watch.finished());
            // A new watch's list is the newest reading of those windows.
            for clicked in active().filter(|c| c.looks == 0) {
                scene.learn(&clicked.before);
            }
            let pids: Vec<i32> = active().map(|c| c.pid).collect();
            (pids, active().any(Clicked::asks_front))
        };
        // Outside the lock: a click must not wait for WindowServer. The
        // front app is read with the windows, for the look that may see a
        // pop-up gone.
        let (began, cpu) = (Instant::now(), thread_cpu());
        let now = scene.look(&pids);
        let front = if asks_front {
            FrontRead::Read(objc2::rc::autoreleasepool(|_| super::app::frontmost_pid()))
        } else {
            FrontRead::Unread
        };
        let (took, used) = (began.elapsed(), thread_cpu().saturating_sub(cpu));
        // The next look comes as soon as the watch that needs it soonest
        // asks (`Watch::look_in_ms`).
        let mut pause = popup_hold::WATCH_OPEN_LOOK_MS;
        let mut watches = WATCHES.lock();
        for clicked in watches.iter_mut().filter(|c| !c.watch.finished()) {
            clicked.spent += took;
            clicked.cpu += used;
            clicked.look(&now, front);
            pause = pause.min(clicked.watch.look_in_ms());
        }
        // A new click's watch ends the pause: its first look comes at once.
        WAKE.wait_for(&mut watches, Duration::from_millis(pause));
    }
}

/// The processor time this thread has used.
fn thread_cpu() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `&raw mut time` points to a live, writable `timespec`, and the clock id is a valid per-thread CPU-time clock.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
    if status != 0 {
        return Duration::ZERO;
    }
    Duration::new(
        u64::try_from(time.tv_sec).unwrap_or(0),
        u32::try_from(time.tv_nsec).unwrap_or(0),
    )
}

#[derive(Clone, Copy)]
enum FrontRead {
    /// No watch had asked for it before the read.
    Unread,
    /// The front app's pid, None when there is none.
    Read(Option<i32>),
}

/// What the watcher knows of the windows on screen, so that a look reads
/// only which windows are there: their ids, a fraction of the cost of
/// their descriptions. Kept while a click is watched.
#[derive(Default)]
struct Scene {
    /// Each window's description, by id. None for one of Agent Screen's
    /// own, which `cg::on_screen_listed` leaves out.
    known: HashMap<u32, Option<Listed>>,
    /// The windows that came on screen while watching.
    came: HashSet<u32>,
}

impl Scene {
    /// A window list just read, as a click's `before`.
    fn learn(&mut self, listed: &[Listed]) {
        for window in listed {
            self.known.insert(window.window, Some(*window));
        }
    }

    fn reads(&self, id: u32, pids: &[i32]) -> bool {
        match self.known.get(&id) {
            None => true,
            Some(Some(window)) => {
                (window.alpha == 0.0 || self.came.contains(&id)) && pids.contains(&window.pid)
            }
            Some(None) => false,
        }
    }

    /// The windows on screen now, front to back, as `cg::on_screen_listed`
    /// reads them: their ids, and the description only of a window not
    /// seen before, and of one of the apps watched (`pids`) that came on
    /// screen while watching or was transparent, which may still fade in
    /// or move.
    fn look(&mut self, pids: &[i32]) -> Vec<Listed> {
        let me = crate::num::own_pid();
        let ids = cg::on_screen_ids_ordered();
        let mut unlisted = false;
        for &id in &ids {
            if !self.reads(id, pids) {
                continue;
            }
            match cg::listed(id) {
                Some(window) => {
                    self.came.insert(id);
                    self.known.insert(id, (window.pid != me).then_some(window));
                }
                None => unlisted |= !self.known.contains_key(&id),
            }
        }
        // On screen, and the lookup by id has none of it, as for a panel
        // another process draws: the whole list has it.
        if unlisted {
            for window in cg::on_screen_listed() {
                if !self.known.contains_key(&window.window) {
                    self.came.insert(window.window);
                    self.known.insert(window.window, Some(window));
                }
            }
        }
        ids.iter()
            .filter_map(|id| self.known.get(id).copied().flatten())
            .collect()
    }
}

/// The session sends its next input to `display`: the watches of its
/// earlier clicks there look no more, since this input may close a pop-up
/// itself, as a choice in a menu does. What they saw stays for the next
/// reply (`Watch::cut`).
pub(crate) fn acted(display: DisplayId) {
    let mut watches = WATCHES.lock();
    for clicked in watches.iter_mut().filter(|c| c.display == display) {
        if !clicked.watch.finished() {
            clicked.watch.cut();
            clicked.log();
        }
    }
}

impl Watching {
    /// The click went out just now.
    pub(crate) fn sent(&self) {
        let mut watches = WATCHES.lock();
        if let Some(clicked) = watches.iter_mut().find(|c| c.id == self.0) {
            clicked.sent = Some(Instant::now());
        }
    }

    /// The click sent nothing after all: no note for it.
    pub(crate) fn forget(self) {
        WATCHES.lock().retain(|c| c.id != self.0);
    }
}

/// What a reply on `display` says about its app's pop-ups after the
/// background clicks there, each told once. Only a finished watch is
/// taken and has a note (`Watch::finished`): one still looking stays for
/// a later reply, and says nothing yet, so a pop-up that opens late is
/// not told as one that never opened. Whether the app was in front is
/// what the watch read with the change (`Watch::note`), not what is in
/// front as the reply comes. A pop-up that opened and closed in the
/// background teaches that the app shows them only in front.
pub(crate) fn take_note(display: DisplayId) -> Option<BackgroundNote> {
    // Take the finished watches out.
    let mut seen = Vec::new();
    WATCHES.lock().retain(|clicked| {
        let taken = clicked.display == display && clicked.watch.finished();
        if taken {
            seen.push((clicked.pid, clicked.watch.clone()));
        }
        !taken
    });
    let mut told = None;
    for (pid, watch) in seen {
        if watch.teaches() {
            learn(pid);
        }
        let Some(note) = watch.note(learned(pid)) else {
            continue;
        };
        let first = TOLD.lock().insert((display, pid));
        // What a click showed comes before what its app is known for.
        if popup_hold::tells(note, first) && (told.is_none() || note != BackgroundNote::Known) {
            told = Some(note);
        }
    }
    told
}

/// Whether window `window` is on screen and visible.
pub(crate) fn open(window: u32) -> bool {
    cg::on_screen_ids_ordered().contains(&window)
        && cg::listed(window).is_some_and(|w| w.alpha > 0.0)
}

/// A pop-up the grant was held for, as the hold ends: read before
/// anything is put back, for `learned_from_hold`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Held {
    pub pid: i32,
    pub window: u32,
    /// The session acted on the display since the pop-up opened.
    pub acted: bool,
    open_before: bool,
    front_before: bool,
}

impl Held {
    /// Pop-up `window` of app `pid`, as the hold ends. Call it before the
    /// user's front app is put back.
    pub(crate) fn at_end(pid: i32, window: u32, acted: bool) -> Self {
        Self {
            pid,
            window,
            acted,
            open_before: open(window),
            front_before: super::app::frontmost_pid() == Some(pid),
        }
    }

    /// The grant's end is done: learn that the app shows its pop-ups only
    /// in front when a confirmed restore put another app in front under
    /// the open pop-up, which then closed
    /// (`popup_hold::learned_from_hold`). `restored_to` is that app: None
    /// when the end only checked the user's front app, when the restore
    /// was not confirmed, and when the app to put back is not known. On a
    /// thread of its own: the pop-up gets `OPENS_WAIT_MS` to close, and
    /// the user's held keys must not wait for it.
    pub(crate) fn learn_after(self, restored_to: Option<i32>) {
        let end = move |open_after| HoldEnd {
            acted: self.acted,
            open_before: self.open_before,
            front_before: self.front_before,
            restored_to,
            front_after: super::app::frontmost_pid(),
            open_after,
        };
        // Nothing to learn even if the pop-up is gone.
        if !popup_hold::learned_from_hold(self.pid, end(false)) {
            return;
        }
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(popup_hold::OPENS_WAIT_MS));
            // The front app read again: still the one put back.
            if popup_hold::learned_from_hold(self.pid, end(open(self.window))) {
                learn(self.pid);
            }
        });
    }
}

/// The pop-up a real click in app `pid` opened on `display`, looked for
/// until it shows, for `OPENS_WAIT_MS` at most, and not after `ok` went
/// false: the user took their pointer back. `before` is the window list
/// from before the click. Blocks.
pub(crate) fn opened_by_click(
    display: DisplayId,
    pid: i32,
    before: &[Listed],
    ok: &std::sync::atomic::AtomicBool,
) -> Option<popup_hold::Transient> {
    let area = cg::display_bounds(display);
    let found = |listed: &[Listed]| popup_hold::opened(before, listed, pid, area);
    look_for(found, || ok.load(Ordering::Relaxed))
        .inspect_err(|listed| {
            tracing::debug!(
                "popups: no pop-up of app {pid} after the real click; its windows: {:?}",
                listed
                    .iter()
                    .filter(|w| w.pid == pid)
                    .map(|w| {
                        let new = !popup_hold::visible(before, w.window);
                        (w.window, w.layer, w.alpha, w.bounds, new)
                    })
                    .collect::<Vec<_>>()
            );
        })
        .ok()
}

/// The menu a real press in app `pid` opened on `display`, looked for as
/// `opened_by_click` does while `go` holds. `before` is the window list from
/// right before the press. Blocks: call it before the App Turn is let go, as
/// another session's input can open a menu of the same app.
pub(crate) fn menu_opened_by_press(
    display: DisplayId,
    pid: i32,
    before: &[Listed],
    go: impl Fn() -> bool,
) -> Option<u32> {
    let area = cg::display_bounds(display);
    let found = |listed: &[Listed]| popup_hold::opened_menu(before, listed, pid, area);
    look_for(found, go).ok()
}

/// What `find` finds on screen within `OPENS_WAIT_MS`, or the last window
/// list once the time is up or `go` no longer holds. Blocks.
fn look_for<T>(
    find: impl Fn(&[Listed]) -> Option<T>,
    go: impl Fn() -> bool,
) -> Result<T, Vec<Listed>> {
    let until = Instant::now() + Duration::from_millis(popup_hold::OPENS_WAIT_MS);
    loop {
        let listed = cg::on_screen_listed();
        if let Some(found) = find(&listed) {
            return Ok(found);
        }
        if Instant::now() >= until || !go() {
            return Err(listed);
        }
        std::thread::sleep(Duration::from_millis(popup_hold::OPENS_LOOK_MS));
    }
}

/// The hold a real click's pop-up began, with what was on screen before
/// that click: a pop-up the session's typing makes the app draw is one not
/// on screen then (`popup_hold::follows`).
struct HoldBase {
    request: u64,
    display: DisplayId,
    pid: i32,
    before: Vec<Listed>,
}

/// The latest hold's base. A new hold replaces it.
static HOLD: Mutex<Option<HoldBase>> = Mutex::new(None);

/// Real click `request` in app `pid` on `display` opened a pop-up that
/// holds the grant; `before` is the window list from before the click.
pub(crate) fn hold_began(request: u64, display: DisplayId, pid: i32, before: Vec<Listed>) {
    *HOLD.lock() = Some(HoldBase {
        request,
        display,
        pid,
        before,
    });
}

/// A pop-up of the held app open on its display, for the hold of real
/// click `request`: `window`, the one the hold is for, while it is open,
/// otherwise another the app opened since the click. None when there is
/// none, or the hold is not this one's. Blocks on a window list.
pub(crate) fn held_open(request: u64, window: u32) -> Option<u32> {
    let (display, pid, before) = HOLD
        .lock()
        .as_ref()
        .filter(|hold| hold.request == request)
        .map(|hold| (hold.display, hold.pid, hold.before.clone()))?;
    if open(window) {
        return Some(window);
    }
    let area = cg::display_bounds(display);
    popup_hold::opened(&before, &cg::on_screen_listed(), pid, area).map(|found| found.window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_reads_again_only_a_watched_apps_transparent_window() {
        let window = |window, pid, alpha| Listed {
            window,
            pid,
            layer: 3,
            alpha,
            bounds: Rect::new(0.0, 0.0, 180.0, 90.0),
        };
        let mut scene = Scene::default();
        scene.learn(&[window(1, 7, 1.0), window(2, 7, 0.0), window(3, 9, 0.0)]);
        assert_eq!(
            [1, 2, 3].map(|id| scene.reads(id, &[7])),
            [false, true, false]
        );
    }
}
