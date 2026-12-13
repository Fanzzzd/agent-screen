//! Keeps an agent's open pop-up menu from taking the user's keys. The
//! rules are in `agent_screen_model::menu_guard`: after an agent's input
//! to an app, a menu of that app open on an Agent Display while the user
//! has another app in front holds the user's input (`key_hold`); at their
//! first key, modifier tap or press the agents' menus close, through
//! `AXCancel`, and the input goes on to their app. One thread guards every
//! app, with one hold, which yields to any other hold and starts again
//! after it.

use agent_screen_model::menu_guard::{
    CLOSE_WAIT, Dismissal, End, Hold, LIST_EVERY, LOOK_EVERY, Look, Menu, Opening, Step, Why,
    after_close, close_poll, closes, step, watch_after_timeout, watching,
};
use agent_screen_model::open_menu::MENU_LAYER;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::model::Rect;

/// The apps the guard watches, the last agent input to each, and the
/// one thread watching them.
struct Guarding {
    apps: Vec<(i32, Instant)>,
    opening: Option<Prepared>,
    worker: Option<std::thread::Thread>,
}

struct Prepared {
    opening: Opening,
    // A launch or another guard can already be holding. Its input
    // still counts toward closing the first menu that appears.
    hold: Option<super::key_hold::Hold>,
    since: Instant,
}

static GUARDING: Mutex<Guarding> = Mutex::new(Guarding {
    apps: Vec::new(),
    opening: None,
    worker: None,
});

fn lock() -> std::sync::MutexGuard<'static, Guarding> {
    GUARDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The guard's last list showed an agent's menu. A hold that ends by its
/// backstop or is abandoned drops key downs only then
/// (`hold_takeover::yielding_destination`). Read without the watch lock.
static MENUS_LISTED: AtomicBool = AtomicBool::new(false);

/// Whether the guard's last list showed an agent's menu open.
pub(crate) fn menu_listed() -> bool {
    MENUS_LISTED.load(Ordering::Relaxed)
}

fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// Wake a known menu's guard on the first held key or press. The
/// input tap must never wait for the guard. If it is listing a new
/// menu or updating its watch, the usual timed look still sees the
/// input count. An early notification stays pending until the park.
pub(crate) fn input_held() {
    if let Ok(guarding) = GUARDING.try_lock()
        && guarding.opening.is_none()
        && let Some(worker) = &guarding.worker
    {
        worker.unpark();
    }
}

/// The open menus of `pids` on the Agent Displays: an app's first menu
/// window, its id and bounds. Leaves out the windows in `not_menus`, and
/// forgets those that are gone.
fn open_menus(pids: &[i32], not_menus: &mut Vec<u32>) -> Vec<(i32, u32, Rect)> {
    let listed = super::cg::on_screen_listed();
    not_menus.retain(|id| listed.iter().any(|w| w.window == *id));
    let mut menus: Vec<(i32, u32, Rect)> = Vec::new();
    for w in listed {
        if pids.contains(&w.pid)
            && w.layer == MENU_LAYER
            && w.alpha >= 0.99
            && !not_menus.contains(&w.window)
            && !menus.iter().any(|(p, _, _)| *p == w.pid)
            && super::input::on_agent_display_at(w.bounds)
        {
            menus.push((w.pid, w.window, w.bounds));
        }
    }
    menus
}

/// The agent just sent input to app `pid` that may open a menu: if one of
/// it opens on an Agent Display, guard the user's keys from it. Returns
/// at once; the guard runs on a thread of its own.
pub(crate) fn after_input(pid: i32) {
    watch(pid, None);
}

/// Right before dispatching a known menu opener, cover the gap between
/// AppKit starting menu tracking and WindowServer listing the window.
/// A hold already in progress stays in charge. Never wait on the OS
/// with the watch lock held.
pub(crate) fn before_menu(pid: i32) {
    if pid == own_pid() {
        return;
    }
    let prepared = Opening::new(
        pid,
        super::input::front(),
        own_pid(),
        super::key_hold::user_input_seen(),
    )
    .map(|opening| Prepared {
        hold: super::key_hold::start_yielding(opening.front),
        opening,
        since: Instant::now(),
    });
    watch(pid, prepared);
}

fn watch(pid: i32, prepared: Option<Prepared>) {
    if pid == own_pid() {
        return;
    }
    let mut guarding = lock();
    if let Some(next) = prepared {
        // Two presses can precede the first snapshot. Give the later
        // one a full interval without losing the earlier input count.
        if let Some(first) = &mut guarding.opening
            && next.hold.is_none()
        {
            first.since = next.since;
            first.opening.app = next.opening.app;
        } else {
            guarding.opening = Some(next);
        }
    }
    match guarding.apps.iter_mut().find(|(p, _)| *p == pid) {
        Some(entry) => entry.1 = Instant::now(),
        None => guarding.apps.push((pid, Instant::now())),
    }
    if guarding.worker.is_some() {
        return;
    }
    guarding.worker = std::thread::Builder::new()
        .name("menu-guard".into())
        .spawn(run)
        .ok()
        .map(|handle| handle.thread().clone());
    if guarding.worker.is_none() {
        guarding.apps.clear();
        guarding.opening = None;
    }
}

/// An open menu the guard has seen.
struct Open {
    pid: i32,
    window: u32,
    since: Instant,
    bounds: Rect,
    dismissal: Dismissal,
}

/// The guard's state between looks.
struct Guard {
    own: i32,
    /// Its hold's id and the front app whose input it holds.
    hold: Option<(u64, i32)>,
    open: Vec<Open>,
    listed: Option<Instant>,
    closed_at: Option<Instant>,
    /// What it closes the menus for, once it asked (`closes`).
    closing: Why,
    /// The holds' count of the user's input when the menus opened.
    input_from: u64,
    /// The front app it last couldn't hold for, logged once.
    failed: Option<i32>,
    /// Windows at the menu level where `AXCancel` found no menu, left
    /// alone until they go.
    not_menus: Vec<u32>,
    /// When its last sleep should have ended, and how late it woke.
    wake_at: Option<Instant>,
    late: std::time::Duration,
}

/// Whether a press that may open a menu still waits for its app's menu,
/// the apps with menus `open` (`Opening::waiting`).
fn opening_waits(open: &[i32]) -> bool {
    let front = super::input::front();
    lock()
        .opening
        .as_ref()
        .is_some_and(|p| p.opening.waiting(p.since.elapsed(), front, open))
}

fn run() {
    let mut guard = Guard {
        own: own_pid(),
        hold: None,
        open: Vec::new(),
        listed: None,
        closed_at: None,
        closing: Why::UserInput,
        input_from: super::key_hold::user_input_seen(),
        failed: None,
        not_menus: Vec::new(),
        wake_at: None,
        late: std::time::Duration::ZERO,
    };
    while guard.look() {
        let wait = guard.closed_at.map_or(LOOK_EVERY, |at| {
            close_poll(
                at.elapsed(),
                guard
                    .open
                    .iter()
                    .filter(|o| guard.closes(o))
                    .all(|o| !o.dismissal.pending()),
            )
        });
        guard.wake_at = Some(Instant::now() + wait);
        std::thread::park_timeout(wait);
    }
}

impl Guard {
    /// One look. False when the guard has nothing left to watch, and its
    /// thread ends.
    fn look(&mut self) -> bool {
        // A loaded Mac wakes the guard late: a press's menu may show late
        // too (`menu_guard::opening_wait`).
        self.late = self
            .wake_at
            .take()
            .map_or(std::time::Duration::ZERO, |at| at.elapsed());
        let due = self.closed_at.is_some()
            || lock().opening.is_some()
            || self.listed.is_none_or(|at| at.elapsed() >= LIST_EVERY);
        if due && !self.list() {
            return false;
        }
        if let Some((id, front)) = self.hold
            && !super::key_hold::holds(id)
        {
            log::info!("menu guard: its hold of pid {front}'s input was taken over or ended");
            self.hold = None;
        }
        // A release looks again at once, as the guard may hold for a new
        // front app; one more look is enough.
        for _ in 0..2 {
            let menus: Vec<Menu> = self
                .open
                .iter()
                .map(|o| Menu {
                    app: o.pid,
                    since_open: o.since.elapsed(),
                })
                .collect();
            let l = Look {
                menus: &menus,
                front: super::input::front(),
                own: self.own,
                hold: self
                    .hold
                    .map_or(Hold::None, |(_, front)| Hold::Holding { front }),
                other_hold: super::key_hold::other_holding(),
                user_input: super::key_hold::user_input_seen() != self.input_from,
                since_close: self.closed_at.map(|at| at.elapsed()),
                opening: opening_waits(&self.open_apps()),
                closing: self.closing,
            };
            match step(l) {
                Step::Keep => break,
                Step::Hold(front) => {
                    self.start(front);
                    break;
                }
                Step::Close(why) => {
                    // Include the time spent waiting on accessibility,
                    // even for several apps or repeated attempts.
                    self.closed_at = Some(Instant::now());
                    self.closing = why;
                    log::debug!("menu guard: closing menus for {why:?}");
                    break;
                }
                Step::Release(end) => self.release(end),
                Step::KeepForOpening => {
                    self.keep_for_opening();
                    break;
                }
            }
        }
        if let Some(started) = self.closed_at {
            self.close_pending(started + CLOSE_WAIT);
        }
        true
    }

    /// List the open menus of the apps it watches, and stop watching an
    /// app with none whose agent's input is too long ago. False when no
    /// app is left and nothing goes on, and the thread ends: decided in
    /// the lock `after_input` takes, so its input starts a new thread.
    fn list(&mut self) -> bool {
        let listed = Instant::now();
        self.listed = Some(listed);
        let pids: Vec<i32> = lock().apps.iter().map(|(p, _)| *p).collect();
        let menus = open_menus(&pids, &mut self.not_menus);
        let delay = self.late.max(listed.elapsed());
        let was_empty = self.open.is_empty();
        if was_empty && !menus.is_empty() {
            self.input_from = super::key_hold::user_input_seen();
        }
        self.open
            .retain(|o| menus.iter().any(|(p, _, _)| *p == o.pid));
        MENUS_LISTED.store(!menus.is_empty(), Ordering::Relaxed);
        for (pid, window, bounds) in menus {
            if let Some(o) = self.open.iter_mut().find(|o| o.pid == pid) {
                if o.window != window {
                    o.dismissal = Dismissal::default();
                }
                o.window = window;
                o.bounds = bounds;
                continue;
            }
            log::info!("menu guard: pid {pid}'s menu is open on an Agent Display");
            self.open.push(Open {
                pid,
                window,
                since: Instant::now(),
                bounds,
                dismissal: Dismissal::default(),
            });
        }
        let open_apps = self.open_apps();
        let mut guarding = lock();
        let open = &self.open;
        if let Some(p) = &mut guarding.opening {
            p.opening.note_delay(delay);
        }
        // A snapshot begun before the press can't rule out its menu.
        // Adopt the hold, including any input that arrived before this
        // snapshot. With no menu, step() immediately releases it.
        if let Some(p) = guarding.opening.take_if(|p| {
            !p.opening.waiting(
                listed.saturating_duration_since(p.since),
                super::input::front(),
                &open_apps,
            )
        }) {
            if let Some(hold) = p.hold {
                self.hold = Some((hold.detach(), p.opening.front));
            }
            if was_empty {
                self.input_from = p.opening.input_from;
            }
        }
        guarding
            .apps
            .retain(|(pid, last)| watching(last.elapsed(), open.iter().any(|o| o.pid == *pid)));
        if guarding.apps.is_empty()
            && guarding.opening.is_none()
            && self.hold.is_none()
            && self.closed_at.is_none()
        {
            guarding.worker = None;
            MENUS_LISTED.store(false, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Hold the input of the user's front app `front`, if it may start.
    /// The hold needs no window of theirs, as it never moves the focus.
    fn start(&mut self, front: i32) {
        let Some(hold) = super::key_hold::start_yielding(front) else {
            if self.failed != Some(front) {
                self.failed = Some(front);
                log::info!("menu guard: can't hold pid {front}'s input yet; looking again");
            }
            return;
        };
        self.failed = None;
        self.hold = Some((hold.detach(), front));
        log::info!(
            "menu guard: holding pid {front}'s input while {} agent menu(s) are open",
            self.open.len()
        );
    }

    /// Retry only unconfirmed windows still present on the next list.
    /// An accepted `AXCancel` can take a moment to dismiss the menu.
    /// For the time limit, only expired menus close; another agent's
    /// fresh menu stays watched.
    fn close_pending(&mut self, deadline: Instant) {
        use super::ax::Cancel;
        let why = self.closing;
        for o in self
            .open
            .iter_mut()
            .filter(|o| o.dismissal.pending() && closes(why, o.since.elapsed()))
        {
            if Instant::now() >= deadline {
                break;
            }
            let answer = super::ax::cancel_menu_until(o.pid, o.bounds.mid(), deadline, || true);
            log::info!("menu guard: closing pid {}'s menu: {answer:?}", o.pid);
            match answer {
                Cancel::Requested => o.dismissal.accept(),
                Cancel::NotMenu => self.not_menus.push(o.window),
                Cancel::Unconfirmed => {}
            }
        }
        self.open.retain(|o| !self.not_menus.contains(&o.window));
        if self.open.is_empty() {
            MENUS_LISTED.store(false, Ordering::Relaxed);
        }
        if !self.open.iter().any(|o| self.closes(o)) {
            let others = !self.open.is_empty();
            let opening = opening_waits(&self.open_apps());
            match after_close(End::NotMenu, self.hold.is_some(), opening, others) {
                Step::KeepForOpening => self.keep_for_opening(),
                _ => self.release(End::NotMenu),
            }
        }
    }

    /// The apps with a menu open.
    fn open_apps(&self) -> Vec<i32> {
        self.open.iter().map(|o| o.pid).collect()
    }

    /// Whether the close under way covers menu `o` (`closes`).
    fn closes(&self, o: &Open) -> bool {
        closes(self.closing, o.since.elapsed())
    }

    /// The menus it closed went while a press may be opening another, or
    /// a younger menu stays: keep the hold, and stop waiting on the close.
    /// The input count stays, so input held meanwhile closes the menu
    /// still open at the next look.
    fn keep_for_opening(&mut self) {
        if self.closed_at.take().is_some() {
            log::info!("menu guard: menus closed; holding on for another menu");
        }
        self.closing = Why::UserInput;
    }

    /// A menu still tracking at the deadline could take a replayed key.
    fn release(&mut self, end: End) {
        if let Some((id, front)) = self.hold.take() {
            super::key_hold::finish(id, end.hold_end());
            log::info!("menu guard: released pid {front}'s input: {end:?}");
        }
        let close_started = self.closed_at.take();
        let why = std::mem::replace(&mut self.closing, Why::UserInput);
        self.input_from = super::key_hold::user_input_seen();
        if end == End::CloseTimedOut {
            // A fresh hold can protect a later key as the app recovers.
            // The second look in look() starts it before we sleep.
            let mut stayed = Vec::new();
            self.open.retain_mut(|o| {
                if !closes(why, o.since.elapsed()) {
                    return true;
                }
                let retry = o.dismissal.rearm(o.since.elapsed());
                if !retry {
                    stayed.push(o.pid);
                }
                retry
            });
            if !stayed.is_empty() {
                log::info!("menu guard: menus of {stayed:?} stayed open; no longer guarded");
                // An agent's input during the close may open a new menu.
                lock().apps.retain(|(pid, last)| {
                    let stays = stayed.contains(pid);
                    close_started
                        .map_or(!stays, |started| watch_after_timeout(stays, *last, started))
                });
            }
        }
    }
}
