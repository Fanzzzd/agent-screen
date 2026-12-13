//! Executing approved Input Loans with the user's pointer (ADR 0013).
//!
//! Runs off the UI thread after `Shell::drive_queue` hands out a `Plan`,
//! re-checking display bounds, window geometry, and containment before every
//! real input event.

mod actions;
mod direct;

use crate::mac::real_input::{self, Outcome};
use crate::mac::{app_turn, armed_hold, ax, cg, input};
use crate::model::{DisplayId, Rect, WindowTarget};
use actions::{execute_click, execute_drag, execute_menu_item};
use agent_screen_model::app_turn::What;
use agent_screen_model::direct_input::EndpointPids;
use agent_screen_model::input_queue::Plan;
use direct::execute_direct;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static DIRECT_ELEMENTS: Mutex<BTreeMap<u64, ax::Sendable>> = Mutex::new(BTreeMap::new());
static NEXT_DIRECT_ELEMENT: AtomicU64 = AtomicU64::new(1);

/// Stash an AX element so an OS-free `DirectAction::Element` plan can carry
/// its numeric token through `InputQueue` without linking macOS AX types.
pub(crate) fn stash_direct_element(element: ax::Element) -> u64 {
    let token = NEXT_DIRECT_ELEMENT.fetch_add(1, Ordering::Relaxed);
    let mut map = DIRECT_ELEMENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.insert(token, ax::Sendable(element));
    token
}

/// Drop a stashed AX element when its queued request is retired or fails to
/// enqueue.
pub(crate) fn release_direct_element(token: u64) {
    DIRECT_ELEMENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&token);
}

fn take_direct_element(token: u64) -> Option<ax::Sendable> {
    DIRECT_ELEMENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&token)
}

/// Resolve both process IDs (window host + optional hosted remote view panel)
/// and raw protection status for an on-screen `host` window at `at`. Keeping
/// both PIDs distinct ensures a matching hosted service PID can never authorize
/// a swapped host process (or vice versa).
pub(crate) fn resolve_user_display_target(
    at: (f64, f64),
    host: WindowTarget,
) -> (EndpointPids, bool) {
    let remote = input::remote_panel_pid_at(at, host);
    let pids = EndpointPids::new(host.pid, remote);
    let protected = pids.involves(crate::autonomy::is_protected_pid_raw);
    (pids, protected)
}

/// Whether the next step of a loan may post: the loan stands, the display
/// keeps its geometry, the screen is unlocked and awake with this session
/// on the console (`activity::session_pause`), and `check` passes. Every
/// click, menu item, drag step and direct action reads it right before it
/// posts, on an Agent Display and a User Display alike.
fn containment_ok(
    display: DisplayId,
    area: Rect,
    ok: &AtomicBool,
    check: impl FnOnce() -> Option<&'static str>,
) -> bool {
    let why = if !ok.load(Ordering::SeqCst) {
        Some("the loan was cancelled")
    } else if cg::display_bounds(display) != area {
        Some("the display geometry changed")
    } else if let Some(why) = crate::mac::activity::session_pause() {
        Some(why)
    } else {
        check()
    };
    if let Some(why) = why {
        log::debug!("input queue containment: {why}");
    }
    why.is_none()
}

/// The App Turns a loan needs before it runs (ADR 0030): its window's
/// process, and a drag's drop window's process too. Taken before the
/// user's mouse is detached in YOLO, so a busy app never holds the mouse.
/// The wait ends at once when the user touches their mouse or keyboard
/// (in YOLO, when the armed hold holds their press), or the grant ends,
/// and lasts `WAIT_MS` in all for both processes.
pub(crate) fn take_turns(
    display: DisplayId,
    plan: &Plan,
    ok: &AtomicBool,
) -> Result<Vec<app_turn::Held>, Outcome> {
    let (pid, drop) = match plan {
        Plan::Click(click) => (click.target.pid, None),
        Plan::MenuItem(item) => (item.target.pid, None),
        Plan::Drag(drag) => (
            drag.target.pid,
            (drag.drop.pid != drag.target.pid).then_some(drag.drop.pid),
        ),
        // On a User Display, no Agent Display sends background input.
        Plan::Direct(_) => return Ok(Vec::new()),
    };
    let since = std::time::Instant::now();
    // YOLO's armed hold is on for the whole grant: its held press is no
    // touch, and a loan must not start behind one.
    let _wait = armed_hold::turn_wait();
    let go = || ok.load(Ordering::SeqCst) && !real_input::touched() && !armed_hold::holding();
    let take = |pid: i32, busy: &'static str| {
        app_turn::hold_while(pid, display, What::Loan, since, go).map_err(|stop| match stop {
            app_turn::Stop::Busy(_) => Outcome::Refused(busy),
            app_turn::Stop::Cancelled => Outcome::Refused("the loan was cancelled"),
        })
    };
    let mut held = vec![take(pid, BUSY)?];
    if let Some(drop) = drop {
        held.push(take(drop, DROP_BUSY)?);
    }
    Ok(held)
}

/// A loan refused because background input kept its process's turn.
const BUSY: &str = "another Agent Session kept sending input to this app; nothing was sent";
const DROP_BUSY: &str =
    "another Agent Session kept sending input to the drop window's app; nothing was sent";

/// Run an approved loan. `user_allowed`: the user allowed this very
/// request on its card (`Request::approved` of an `each` request), which
/// lifts the Protected App and macOS prompt blocks for a direct action on
/// a User Display (ADR 0032).
pub(crate) fn execute(
    display: DisplayId,
    plan: Plan,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    if !user_allowed
        && !matches!(plan, Plan::Direct(_))
        && plan.involves_pid(crate::autonomy::protected_pid)
    {
        return Outcome::Refused("a target app is protected and requires per-request approval");
    }
    let area = cg::display_bounds(display);
    match plan {
        Plan::Click(click) => execute_click(display, area, &click, ok, user_allowed),
        Plan::MenuItem(item) => execute_menu_item(display, area, &item, ok, user_allowed),
        Plan::Drag(drag) => execute_drag(display, area, drag, ok, user_allowed),
        Plan::Direct(direct) => execute_direct(display, area, direct, ok, user_allowed),
    }
}
