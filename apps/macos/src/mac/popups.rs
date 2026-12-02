//! Pop-ups an app draws itself and shows only while it is in front (#348,
//! ADR 0028): what a background click's reply says about them, and which
//! apps are known to close them in the background. The rules are in
//! `agent_screen_model::popup_hold`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_screen_model::open_menu::Listed;
use agent_screen_model::popup_hold::{self, BackgroundNote, HoldEnd, Watch};

use super::cg;
use crate::model::DisplayId;

/// Apps seen to close a pop-up because they were in the background, by
/// pid, until Agent Screen quits.
static LEARNED: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

/// The displays whose agent was told that an app shows its pop-ups only in
/// front: the shorter note comes once for each, not after every click
/// that opens nothing.
static TOLD: Mutex<BTreeSet<(DisplayId, i32)>> = Mutex::new(BTreeSet::new());

/// The watches of the background clicks whose result no reply has taken
/// yet, oldest first: one for each click.
static WATCHES: Mutex<Vec<Clicked>> = Mutex::new(Vec::new());

/// The most watches kept for one display: an agent that never reads a
/// reply's news leaves them behind.
const KEPT: usize = 4;

struct Clicked {
    display: DisplayId,
    pid: i32,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    watch: Watch,
    /// When the click had gone out (`Watching::sent`): the watch runs
    /// `WATCH_MS` from then.
    sent: Option<Instant>,
    /// The watch's time is up: it looks no more.
    over: bool,
}

/// One click's watch, for the click to say what came of it.
pub struct Watching(Arc<Mutex<State>>);

/// The longest a watch runs whose click never reports itself sent.
const WATCH_LIMIT: Duration = Duration::from_secs(5);

/// App `pid` closes its pop-ups when it leaves the front.
pub fn learn(pid: i32) {
    if let Ok(mut learned) = LEARNED.lock()
        && learned.insert(pid)
    {
        log::info!("popups: app {pid} shows its pop-ups only while in front");
    }
}

pub fn learned(pid: i32) -> bool {
    LEARNED.lock().is_ok_and(|learned| learned.contains(&pid))
}

/// The on-screen windows before a click, for `watch` and
/// `popup_hold::opened`.
pub fn before() -> Vec<Listed> {
    cg::on_screen_listed()
}

/// Watch app `pid`'s windows around a background click on `display`, on a
/// thread of its own, until `WATCH_MS` after the click went out
/// (`Watching::sent`): a pop-up the app opens and closes at once is gone
/// before the reply's screenshot, and one that closes later is gone after
/// it. `before` is the window list from before the click. Call it before
/// the click goes out.
pub fn watch(display: DisplayId, pid: i32, before: Vec<Listed>) -> Watching {
    let state = Arc::new(Mutex::new(State::default()));
    if let Ok(mut watches) = WATCHES.lock() {
        // The oldest of a display's goes when it has too many.
        let kept = watches.iter().filter(|c| c.display == display).count();
        if kept >= KEPT
            && let Some(oldest) = watches.iter().position(|c| c.display == display)
        {
            watches.remove(oldest);
        }
        watches.push(Clicked {
            display,
            pid,
            state: state.clone(),
        });
    }
    let area = cg::display_bounds(display);
    let started = Instant::now();
    let watched = state.clone();
    std::thread::spawn(move || {
        let mut looks = 0;
        loop {
            let now = cg::on_screen_listed();
            looks += 1;
            // Only this thread and the table hold the watch: once a reply
            // took it, or the click forgot it, nobody reads a further look.
            let dropped = Arc::strong_count(&watched) == 1;
            let Ok(mut state) = watched.lock() else {
                return;
            };
            // The session's next input went out meanwhile (`acted`).
            let acted = state.over;
            if !acted {
                state.watch.look(&before, &now, pid, area);
            }
            let late = state
                .sent
                .is_some_and(|at| at.elapsed() >= Duration::from_millis(popup_hold::WATCH_MS));
            if acted || state.watch.settled() || late || started.elapsed() >= WATCH_LIMIT || dropped
            {
                state.over = true;
                log::debug!(
                    "popups: the watch of app {pid} on display {display} ended after {looks} looks in {} ms: opened {}, closed {}, elsewhere {}",
                    started.elapsed().as_millis(),
                    state.watch.seen_open,
                    state.watch.seen_closed,
                    state.watch.elsewhere
                );
                return;
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(popup_hold::WATCH_LOOK_MS));
        }
    });
    Watching(state)
}

/// The session sends its next input to `display`: the watches of its
/// earlier clicks there look no more, since this input may close a pop-up
/// itself, as a choice in a menu does. What they saw stays for the next
/// reply.
pub fn acted(display: DisplayId) {
    let Ok(watches) = WATCHES.lock() else {
        return;
    };
    for clicked in watches.iter().filter(|c| c.display == display) {
        if let Ok(mut state) = clicked.state.lock() {
            state.over = true;
        }
    }
}

impl Watching {
    /// The click went out just now.
    pub fn sent(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.sent = Some(Instant::now());
        }
    }

    /// The click sent nothing after all: no note for it.
    pub fn forget(self) {
        if let Ok(mut watches) = WATCHES.lock() {
            watches.retain(|c| !Arc::ptr_eq(&c.state, &self.0));
        }
    }
}

/// What a reply on `display` says about its app's pop-ups after the
/// background clicks there, each told once: `app_front` tells whether an
/// app is in front now. A click's watch is taken once it is settled or
/// over (`Watch::taken`), and stays for a later reply until then. A pop-up
/// that opened and closed in the background teaches that the app shows
/// them only in front.
pub fn take_note(display: DisplayId, app_front: impl Fn(i32) -> bool) -> Option<BackgroundNote> {
    // Read each click's watch, and take the finished ones out.
    let mut seen = Vec::new();
    WATCHES.lock().ok()?.retain(|clicked| {
        if clicked.display != display {
            return true;
        }
        let Ok(state) = clicked.state.lock() else {
            return false;
        };
        seen.push((clicked.pid, state.watch.clone()));
        !state.watch.taken(state.over)
    });
    let mut told = None;
    for (pid, watch) in seen {
        let front = app_front(pid);
        if popup_hold::learns(watch.seen_open, watch.seen_closed, front) {
            learn(pid);
        }
        let Some(note) = watch.note(front, learned(pid)) else {
            continue;
        };
        let first = TOLD
            .lock()
            .is_ok_and(|mut told| told.insert((display, pid)));
        // What a click showed comes before what its app is known for.
        if popup_hold::tells(note, first) && (told.is_none() || note != BackgroundNote::Known) {
            told = Some(note);
        }
    }
    told
}

/// Whether window `window` is on screen and visible.
pub fn open(window: u32) -> bool {
    cg::on_screen_listed()
        .iter()
        .any(|w| w.window == window && w.alpha > 0.0)
}

/// A pop-up the grant was held for, as the hold ends: read before
/// anything is put back, for `learned_from_hold`.
#[derive(Clone, Copy, Debug)]
pub struct Held {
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
    pub fn at_end(pid: i32, window: u32, acted: bool) -> Held {
        Held {
            pid,
            window,
            acted,
            open_before: open(window),
            front_before: super::app::frontmost_pid() == Some(pid),
        }
    }

    /// The grant's end is done: learn that the app shows its pop-ups only
    /// in front when the front app changed away from it under the open
    /// pop-up, which then closed (`popup_hold::learned_from_hold`). On a
    /// thread of its own: the pop-up gets `OPENS_WAIT_MS` to close, and
    /// the user's held keys must not wait for it.
    pub fn learn_after(self) {
        let front_left = self.front_before && super::app::frontmost_pid() != Some(self.pid);
        if self.acted || !self.open_before || !front_left {
            return;
        }
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(popup_hold::OPENS_WAIT_MS));
            let end = HoldEnd {
                acted: self.acted,
                open_before: self.open_before,
                front_before: self.front_before,
                // Still so after the wait: the app did not come back.
                front_left: super::app::frontmost_pid() != Some(self.pid),
                open_after: open(self.window),
            };
            if popup_hold::learned_from_hold(end) {
                learn(self.pid);
            }
        });
    }
}

/// The pop-up a real click in app `pid` opened on `display`, looked for
/// until it shows, for `OPENS_WAIT_MS` at most, and not after `ok` went
/// false: the user took their pointer back. `before` is the window list
/// from before the click. Blocks.
pub fn opened_by_click(
    display: DisplayId,
    pid: i32,
    before: &[Listed],
    ok: &std::sync::atomic::AtomicBool,
) -> Option<popup_hold::Transient> {
    let area = cg::display_bounds(display);
    let until = Instant::now() + Duration::from_millis(popup_hold::OPENS_WAIT_MS);
    loop {
        let listed = cg::on_screen_listed();
        if let Some(found) = popup_hold::opened(before, &listed, pid, area) {
            return Some(found);
        }
        if Instant::now() >= until || !ok.load(std::sync::atomic::Ordering::Relaxed) {
            log::debug!(
                "popups: no pop-up of app {pid} after the real click; its windows: {:?}",
                listed
                    .iter()
                    .filter(|w| w.pid == pid)
                    .map(|w| {
                        let new = !before.iter().any(|b| b.window == w.window);
                        (w.window, w.layer, w.alpha, w.bounds, new)
                    })
                    .collect::<Vec<_>>()
            );
            return None;
        }
        std::thread::sleep(Duration::from_millis(popup_hold::OPENS_LOOK_MS));
    }
}
