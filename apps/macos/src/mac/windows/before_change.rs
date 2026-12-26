//! Where the windows on Agent Displays were just before the displays
//! changed (`arrangement::BeforeChange`). macOS tells of a change some 10 ms
//! before apps answer it, and the window server's list can take longer than
//! that then, so the windows are noted while the displays rest.

use super::all;
use crate::mac::{activity, cg, ime};
use crate::model::{DisplayRole, Rect, WindowTarget};
use agent_screen_model::arrangement::BeforeChange;
use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// How long after the last display change apps may still answer it.
const APPS_ANSWER: Duration = Duration::from_secs(2);

/// Windows noted longer ago may have moved before the change.
const STALE: Duration = Duration::from_secs(3);

/// What the user did since windows noted this long ago says nothing of the
/// change. Several changes in a row fit in it.
const EVIDENCE: Duration = Duration::from_secs(10);

/// What the user's hardware sent so far that can move a window.
#[derive(Clone, Copy, PartialEq)]
struct Touches {
    /// `kCGEventLeftMouseDragged`.
    drags: u64,
    /// `kCGEventFlagsChanged`: a window manager's shortcut takes a modifier.
    modifiers: u64,
}

impl Touches {
    fn now() -> Self {
        Self {
            drags: ime::hid_count(&[6]),
            modifiers: ime::hid_count(&[12]),
        }
    }
}

struct Noted {
    at: Instant,
    touches: Touches,
    windows: BeforeChange,
}

/// The windows while the displays rested last.
static AT_REST: Mutex<Option<Noted>> = Mutex::new(None);
/// The windows before the change that began last.
static BEFORE: Mutex<Option<Noted>> = Mutex::new(None);

/// Note the windows, unless the displays are changing. `watch_alerts` calls
/// this every second while an Agent Display is open. Blocking: the window
/// server answers, no app does.
pub(crate) fn note_at_rest() {
    if apps_may_answer() {
        return;
    }
    let (at, touches) = (Instant::now(), Touches::now());
    let windows = read();
    if let Some(windows) = windows
        && !apps_may_answer()
    {
        *AT_REST.lock() = Some(Noted {
            at,
            touches,
            windows,
        });
    }
}

/// A display begins to change. Called on the main thread, before the change
/// is stamped.
pub(crate) fn change_begins() {
    if apps_may_answer() {
        return;
    }
    let at_rest = AT_REST.lock().take();
    let mut before = BEFORE.lock();
    // With no rest since the last change, what was noted before it counts:
    // the user may have moved a window in between.
    let noted = at_rest
        .or_else(|| before.take())
        .filter(|noted| noted.at.elapsed() < EVIDENCE)
        .map(|mut noted| {
            if noted.at.elapsed() >= STALE {
                noted.windows.forget_spots();
            }
            noted
        })
        .unwrap_or_else(|| Noted {
            at: Instant::now(),
            touches: Touches::now(),
            windows: BeforeChange::default(),
        });
    let at = noted.at;
    *before = Some(noted);
    drop(before);
    // Also those opened since.
    std::thread::Builder::new()
        .name("before-change".into())
        .spawn(move || {
            // By now `BEFORE` may tell of a later change.
            if let Some(now) = read()
                && let Some(noted) = BEFORE.lock().as_mut().filter(|noted| noted.at == at)
            {
                noted.windows.add_missing(now);
            }
        })
        .ok();
}

/// Whether `target`, wherever it is now, may be there by the user's hand: for
/// right before a write that moves it. A window that shows in part on a user's
/// screen may, also with its middle off every display; so may one that can't
/// be found. One on an Agent Display, or that shows nowhere, may not.
pub(crate) fn may_be_users_by_now(target: WindowTarget) -> bool {
    if !may_be_users_move(target, None) {
        return false;
    }
    let now = cg::routing_window_bounds(target);
    now.is_none_or(|now| {
        let (agents, users): (Vec<_>, Vec<_>) = cg::active_displays()
            .into_iter()
            .partition(|&id| cg::window_display_role(id) == DisplayRole::Agent);
        !agents
            .into_iter()
            .any(|id| cg::display_bounds(id).contains(now.mid()))
            && users
                .into_iter()
                .any(|id| cg::display_bounds(id).intersects(&now))
    }) && may_be_users_move(target, now.as_ref())
}

/// None when a display moved meanwhile: a window's spot on it is unknown.
fn read() -> Option<BeforeChange> {
    let displays = || -> Vec<_> {
        cg::active_displays()
            .into_iter()
            .map(|id| {
                let agent = cg::window_display_role(id) == DisplayRole::Agent;
                (id, cg::display_bounds(id), agent)
            })
            .collect()
    };
    let areas = displays();
    let windows = BeforeChange::new(&areas, all().into_iter().map(|w| (w.target, w.bounds)));
    (displays() == areas).then_some(windows)
}

/// Whether apps may still answer the last display change.
pub(crate) fn apps_may_answer() -> bool {
    cg::displays_changed_within(APPS_ANSWER)
}

/// `f` with the windows before the last change. None before any.
pub(crate) fn before_change<T>(f: impl FnOnce(&mut BeforeChange) -> T) -> Option<T> {
    BEFORE.lock().as_mut().map(|noted| f(&mut noted.windows))
}

fn touched_since(noted: &Noted) -> bool {
    Touches::now() != noted.touches || activity::modifier_held()
}

/// Whether the user may have moved a window since shortly before the
/// displays began to change: by a drag, or a window manager's shortcut.
pub(crate) fn user_touched() -> bool {
    BEFORE.lock().as_ref().is_some_and(touched_since)
}

/// Whether `target`, at `frame` on a user's screen or anywhere, may be there by the
/// user's hand, however long ago the displays changed: a window can wait for
/// its turn to go back. Their move can't be told from the app's then, and it
/// stays (#413).
pub(crate) fn may_be_users_move(target: WindowTarget, frame: Option<&Rect>) -> bool {
    BEFORE.lock().as_ref().is_some_and(|noted| {
        noted
            .windows
            .may_be_users_move(target, frame, touched_since(noted))
    })
}
