//! Executing approved Input Loans with the user's pointer (ADR 0013).
//!
//! Runs off the UI thread after `Shell::drive_queue` hands out a `Plan`,
//! re-checking display bounds, window geometry, and containment before every
//! real input event.

mod actions;
mod baseline;
mod direct;
mod permit;
mod report;

pub(crate) use baseline::{Baseline, Location, Stage, Watched};
pub(crate) use permit::{GestureMark, Permit};
pub(crate) use report::{Report, Reporting};

use crate::mac::armed_hold::LoanGate;
use crate::mac::real_input::{self, Outcome};
use crate::mac::{app_turn, ax, cg, input};
use crate::model::{DisplayId, Rect, WindowTarget};
use actions::{execute_click, execute_drag, execute_menu_item};
use agent_screen_model::app_turn::What;
use agent_screen_model::direct_input::EndpointPids;
use agent_screen_model::input_queue::Plan;
use direct::execute_direct;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

static DIRECT_ELEMENTS: Mutex<BTreeMap<u64, ax::Named>> = Mutex::new(BTreeMap::new());
static NEXT_DIRECT_ELEMENT: AtomicU64 = AtomicU64::new(1);

/// Why a loan leaves an element alone that no longer is what the agent saw.
pub(crate) const STALE_ELEMENT: &str = "the element or its window changed while the action waited, so it may belong to another view; call get_window_state again";

pub(crate) const EXPIRED_ELEMENT: &str =
    "the element reference expired while waiting; call get_window_state again";

/// Why a loan leaves an element alone, for its receipt.
fn unfit(why: ax::Unfit) -> &'static str {
    match why {
        ax::Unfit::Stale(_) | ax::Unfit::Moved => STALE_ELEMENT,
        ax::Unfit::Gone => "the element is no longer in this window; call get_window_state again",
        ax::Unfit::Unanswered => {
            "the app didn't answer accessibility in time; it may be busy, so try again shortly"
        }
    }
}

/// Stash the element an agent named, so an OS-free request in the
/// `InputQueue` can carry its numeric token.
pub(crate) fn stash_direct_element(element: ax::Named) -> u64 {
    let token = NEXT_DIRECT_ELEMENT.fetch_add(1, Ordering::Relaxed);
    DIRECT_ELEMENTS.lock().insert(token, element);
    token
}

/// The element of a request that may still wait after it.
pub(crate) fn stashed_element(token: u64) -> Option<ax::Named> {
    DIRECT_ELEMENTS.lock().get(&token).cloned()
}

/// Drop a stashed AX element when its queued request is retired or fails to
/// enqueue.
pub(crate) fn release_direct_element(token: u64) {
    DIRECT_ELEMENTS.lock().remove(&token);
}

fn take_direct_element(token: u64) -> Option<ax::Named> {
    let named = DIRECT_ELEMENTS.lock().remove(&token);
    named.map(ax::Named::delivering)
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

/// Authorization tying a running Input Loan to both the queue's cancellation
/// flag and the exact hard input lock generation (`LockId`).
pub(crate) type LoanAuth<'a> = LoanGate<'a>;

/// Gate mouse detach and loan execution on `auth`: refuses to detach if already
/// cancelled/unlocked, and re-checks immediately after detaching so an
/// emergency unlock racing with `detach` drops the detach guard (re-associating
/// the mouse) and aborts without executing `work`.
pub(crate) fn run_gated<G, R>(
    auth: LoanAuth<'_>,
    required: bool,
    detach: impl FnOnce() -> Result<G, &'static str>,
    work: impl FnOnce() -> R,
) -> Result<R, &'static str> {
    run_gated_with(|| auth.valid(), required, detach, work)
}

fn run_gated_with<G, R>(
    valid: impl Fn() -> bool,
    required: bool,
    detach: impl FnOnce() -> Result<G, &'static str>,
    work: impl FnOnce() -> R,
) -> Result<R, &'static str> {
    if !valid() {
        return Err("the loan was cancelled");
    }
    agent_screen_model::pointer_turn::with_loan_mouse(required, detach, || {
        if !valid() {
            return Err("the loan was cancelled");
        }
        Ok(work())
    })?
}

/// Check whether the next step of a loan may post: the loan and its lock
/// generation stand, the display keeps its geometry, the screen is unlocked
/// and awake with this session on the console (`activity::session_pause`), and
/// `check` passes. Every click, menu item, drag step and direct action reads
/// it right before it posts, on an Agent Display and a User Display alike.
fn check_containment(
    display: DisplayId,
    area: Rect,
    auth: LoanAuth<'_>,
    check: impl FnOnce() -> Option<&'static str>,
) -> Result<(), &'static str> {
    let why = if !auth.valid() {
        Some("the loan was cancelled")
    } else if cg::display_bounds(display) != area {
        Some("the display geometry changed")
    } else if let Some(why) = crate::mac::activity::session_pause() {
        Some(why)
    } else {
        check()
    };
    match why {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// The App Turns a loan needs before it runs (ADR 0030): its window's
/// process, and a drag's drop window's process too. Taken before the
/// user's mouse is detached, so a busy app never holds the mouse.
/// The wait ends at once when the user touches their mouse or keyboard,
/// the input lock is emergency-unlocked, or the grant ends,
/// and lasts `WAIT_MS` in all for both processes.
pub(crate) fn take_turns(
    display: DisplayId,
    plan: &Plan,
    auth: LoanAuth<'_>,
) -> Result<Vec<app_turn::Held>, Outcome> {
    if !auth.valid() {
        return Err(Outcome::Refused("the loan was cancelled"));
    }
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
    let go = || auth.valid() && !real_input::touched();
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
    auth: LoanAuth<'_>,
    user_allowed: bool,
    report: &Reporting,
) -> Outcome {
    if !auth.valid() {
        return Outcome::Refused("the loan was cancelled");
    }
    if !user_allowed
        && !matches!(plan, Plan::Direct(_))
        && plan.involves_pid(crate::autonomy::protected_pid)
    {
        return Outcome::Refused("a target app is protected and requires per-request approval");
    }
    let area = cg::display_bounds(display);
    report.begin(&plan);
    match plan {
        Plan::Click(click) => execute_click(display, area, &click, auth, user_allowed),
        Plan::MenuItem(item) => execute_menu_item(display, area, &item, auth, user_allowed),
        Plan::Drag(drag) => execute_drag(display, area, drag, auth, user_allowed),
        Plan::Direct(direct) => execute_direct(display, area, direct, auth, user_allowed, report),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn run_gated_blocks_detach_and_work_after_cancellation() {
        let detached = Cell::new(false);
        let ran = Cell::new(false);
        let res = run_gated_with(
            || false,
            true,
            || {
                detached.set(true);
                Ok(())
            },
            || ran.set(true),
        );
        assert_eq!(res, Err("the loan was cancelled"));
        assert!(!detached.get(), "cancelled loan must never detach mouse");
        assert!(!ran.get(), "cancelled loan must never execute");
    }

    #[test]
    fn run_gated_reattaches_and_aborts_if_cancelled_during_detach() {
        struct Reattach<'a>(&'a Cell<bool>);
        impl Drop for Reattach<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let valid = Cell::new(true);
        let reattached = Cell::new(false);
        let ran = Cell::new(false);
        let res = run_gated_with(
            || valid.get(),
            true,
            || {
                // Emergency unlock fires while detach is in flight.
                valid.set(false);
                Ok(Reattach(&reattached))
            },
            || ran.set(true),
        );
        assert_eq!(res, Err("the loan was cancelled"));
        assert!(
            reattached.get(),
            "detach guard must drop immediately to re-associate mouse"
        );
        assert!(
            !ran.get(),
            "loan must never post events after emergency unlock during detach"
        );
    }

    #[test]
    fn emergency_unlock_synchronously_blocks_run_gated_and_stale_lock_generation() {
        use crate::mac::armed_hold;
        use std::sync::Arc;

        let _g = armed_hold::TEST_LOCK.lock();
        let lock_id = armed_hold::test_start_lock(agent_screen_model::autonomy::Mode::Yolo);
        let loan_ok = Arc::new(AtomicBool::new(true));
        assert!(armed_hold::bind_loan(lock_id, &loan_ok));
        let auth = LoanAuth {
            ok: &loan_ok,
            lock_id,
        };
        assert!(auth.valid());

        // Emergency unlock (Stop chord or watchdog) fires synchronously off the
        // main thread: loan_ok and active lock generation clear at once.
        assert!(armed_hold::test_emergency_unlock(lock_id));
        assert!(!loan_ok.load(Ordering::SeqCst));
        assert!(!auth.valid());

        let detached = Cell::new(false);
        let executed = Cell::new(false);
        assert_eq!(
            run_gated(
                auth,
                true,
                || {
                    detached.set(true);
                    Ok(())
                },
                || executed.set(true),
            ),
            Err("the loan was cancelled")
        );
        assert!(!detached.get());
        assert!(!executed.get());

        // Even if a stale queue tick flips loan_ok back to true AND a newer
        // lock starts later, the cancelled loan's LockId never re-authorizes.
        loan_ok.store(true, Ordering::SeqCst);
        let next_id = armed_hold::test_start_lock(agent_screen_model::autonomy::Mode::Auto);
        assert!(!auth.valid());
        assert_eq!(
            run_gated(auth, true, || Ok(()), || executed.set(true)),
            Err("the loan was cancelled")
        );
        assert!(!executed.get());
        armed_hold::unlock_id(next_id);
    }
}
