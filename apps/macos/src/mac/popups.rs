//! Pop-ups an app draws itself and shows only while it is in front (#348,
//! ADR 0028): what a background click's reply says about them, and which
//! apps are known to close them in the background. The rules are in
//! `agent_screen_model::popup_hold`.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_screen_model::open_menu::Listed;
use agent_screen_model::popup_hold::{self, BackgroundNote, Watch};

use super::cg;
use crate::model::DisplayId;

/// Apps seen to close a pop-up because they were in the background, by
/// pid, until Agent Screen quits.
static LEARNED: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

/// The displays whose agent was told that an app shows its pop-ups only in
/// front: the shorter note comes once for each, not after every click
/// that opens nothing.
static TOLD: Mutex<BTreeSet<(DisplayId, i32)>> = Mutex::new(BTreeSet::new());

/// The watch of the last background click on each display.
static WATCHES: Mutex<Option<HashMap<DisplayId, Clicked>>> = Mutex::new(None);

struct Clicked {
    pid: i32,
    watch: Arc<Mutex<Watch>>,
    /// When the click had gone out (`sent`): the watch runs `WATCH_MS`
    /// from then.
    sent: Arc<Mutex<Option<Instant>>>,
}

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
/// thread of its own, until `WATCH_MS` after the click went out (`sent`):
/// a pop-up the app opens and closes at once is gone before the reply's
/// screenshot. `before` is the window list from before the click. Call it
/// before the click goes out.
pub fn watch(display: DisplayId, pid: i32, before: Vec<Listed>) {
    let watch = Arc::new(Mutex::new(Watch::default()));
    let sent = Arc::new(Mutex::new(None));
    if let Ok(mut watches) = WATCHES.lock() {
        watches.get_or_insert_with(HashMap::new).insert(
            display,
            Clicked {
                pid,
                watch: watch.clone(),
                sent: sent.clone(),
            },
        );
    }
    let area = cg::display_bounds(display);
    let started = Instant::now();
    std::thread::spawn(move || {
        loop {
            let now = cg::on_screen_listed();
            let settled = watch.lock().is_ok_and(|mut w| {
                w.look(&before, &now, pid, area);
                w.settled()
            });
            let over = sent.lock().is_ok_and(|sent| {
                sent.is_some_and(|at: Instant| {
                    at.elapsed() >= Duration::from_millis(popup_hold::WATCH_MS)
                })
            });
            // Only this thread and the table hold the watch: once the
            // note was taken, nobody reads what a further look finds.
            if settled || over || started.elapsed() >= WATCH_LIMIT || Arc::strong_count(&watch) == 1
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(popup_hold::WATCH_LOOK_MS));
        }
    });
}

/// The click on `display` went out just now.
pub fn sent(display: DisplayId) {
    if let Ok(watches) = WATCHES.lock()
        && let Some(clicked) = watches.as_ref().and_then(|w| w.get(&display))
        && let Ok(mut sent) = clicked.sent.lock()
    {
        *sent = Some(Instant::now());
    }
}

/// The click on `display` sent nothing after all: no note for it.
pub fn forget(display: DisplayId) {
    if let Ok(mut watches) = WATCHES.lock()
        && let Some(watches) = watches.as_mut()
    {
        watches.remove(&display);
    }
}

/// What the reply after the last background click on `display` says about
/// its app's pop-ups, once: `app_front` tells whether app `pid` is in
/// front now. A pop-up that opened and closed in the background teaches
/// that the app shows them only in front.
pub fn take_note(display: DisplayId, app_front: impl Fn(i32) -> bool) -> Option<BackgroundNote> {
    let clicked = WATCHES.lock().ok()?.as_mut()?.remove(&display)?;
    let watch = clicked.watch.lock().ok()?.clone();
    let front = app_front(clicked.pid);
    if popup_hold::learns(watch.seen_open, watch.seen_closed, front) {
        learn(clicked.pid);
    }
    let note = watch.note(front, learned(clicked.pid))?;
    let first = TOLD
        .lock()
        .is_ok_and(|mut told| told.insert((display, clicked.pid)));
    popup_hold::tells(note, first).then_some(note)
}

/// Whether window `window` is on screen and visible.
pub fn open(window: u32) -> bool {
    cg::on_screen_listed()
        .iter()
        .any(|w| w.window == window && w.alpha > 0.0)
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
