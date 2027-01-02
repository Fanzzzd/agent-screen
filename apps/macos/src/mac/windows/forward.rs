//! Brings a window above the others that share its Agent Display.

use super::lanes::{is_users, times_returned, unless_returned};
use crate::mac::app::frontmost_pid;
use crate::mac::input::{Forwarder, note_reordered, stacked_at, stacked_on};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::placement::{Described, Forward, Stacked, apart, bring_forward, misses};
use std::sync::Arc;
use std::time::Duration;

/// `target` on Agent Display `display`, as a plan reads them afresh.
#[derive(Clone)]
struct Spot {
    target: WindowTarget,
    display: DisplayId,
    /// Its app's other documents (`placement::apart`), read once: one that
    /// opens later counts as its dialog.
    apart: Arc<[u32]>,
}

impl Spot {
    fn new(target: WindowTarget, display: DisplayId) -> Self {
        let WindowTarget { pid, window_id } = target;
        let mut documents = None;
        let document = |id| {
            let documents = documents.get_or_insert_with(|| ax::Documents::of(pid));
            documents.describe(id) == Described::Document
        };
        let order = stacked_on(cg::display_bounds(display));
        Self {
            target,
            display,
            apart: apart(&order, window_id, pid, root, document).into(),
        }
    }

    fn order(&self) -> Vec<Stacked> {
        stacked_on(cg::display_bounds(self.display))
    }

    fn plan_in(&self, order: &[Stacked]) -> Forward {
        let WindowTarget { pid, window_id } = self.target;
        bring_forward(order, window_id, pid, &self.apart, frontmost_pid())
    }

    fn plan(&self) -> Forward {
        self.plan_in(&self.order())
    }

    /// The plan is also `Clear` once the target is gone, so one read of the
    /// display tells both.
    fn is_up(&self) -> bool {
        let order = self.order();
        let WindowTarget { pid, window_id } = self.target;
        order.iter().any(|w| (w.window, w.pid) == (window_id, pid))
            && self.plan_in(&order) == Forward::Clear
    }

    /// Whether `window_id`, of the target's app, may be raised there.
    fn raisable(&self, window_id: u32) -> bool {
        !is_users(window_id)
            && frontmost_pid().is_some_and(|front| front != self.target.pid)
            && self.order().iter().any(|w| w.window == window_id)
    }
}

/// The window at the top of what `window` is attached to.
fn root(window: u32) -> Option<u32> {
    cg::window_ancestors(window).map(|up| up.last().copied().unwrap_or(window))
}

/// The window of `target`'s app that a press at `at` would reach though it
/// has no part in `target` (`placement::misses`).
pub(crate) fn sibling_at(at: (f64, f64), target: WindowTarget) -> Option<u32> {
    let (hit, floats) = stacked_at(at).filter(|(hit, _)| hit.pid == target.pid)?;
    misses(
        &hit,
        floats,
        target.window_id,
        |id| root(id).unwrap_or(id),
        |id| ax::Documents::of(target.pid).describe(id),
    )
    .then_some(hit.window)
}

/// Raise `target` above the windows that cover it on Agent Display
/// `display`, with `AXRaise`, which puts a background app's window right
/// below those of the user's front app and activates nothing, and with a
/// click outside the window where that is dropped (`order_click`). A page of
/// Chromium's that another window covers stops drawing and refuses focus and
/// keys, and a click at its place goes to what covers it. Its dialogs and
/// panels stay above it (`placement::apart`); when one of those is no window
/// Accessibility can raise, as a file panel, nothing moves. Each raise is in
/// the window's lane, on a fresh read of the display. False when its dialogs
/// don't show in their order above it. Blocking: call it from no input
/// thread, as the click waits for `forwarder`'s.
pub(crate) fn bring_forward_if(
    target: WindowTarget,
    display: DisplayId,
    forwarder: &Forwarder,
    still_valid: impl Fn() -> bool + Clone + Send + 'static,
) -> bool {
    if cg::window_display_role(display) != crate::model::DisplayRole::Agent {
        return true;
    }
    let spot = Spot::new(target, display);
    let window = target.window_id;
    let raises = match spot.plan() {
        Forward::Clear => return true,
        Forward::Stuck => {
            tracing::info!(window, order = ?spot.order(), front = ?frontmost_pid(), "stays covered");
            return true;
        }
        Forward::Raise(windows) => windows,
    };
    let found: Option<Vec<_>> = raises
        .iter()
        .map(|&window_id| {
            let seen = times_returned(window_id);
            let pid = target.pid;
            ax::window_element(WindowTarget { pid, window_id }).map(|e| (window_id, seen, e))
        })
        .collect();
    let Some(found) = found else {
        tracing::info!(window, ?raises, "has no element to raise");
        return true;
    };
    let planned = Forward::Raise(raises.clone());
    // The lookups, the lane and the App Turn may all have waited, and the app
    // may have opened a dialog meanwhile.
    let target_may = {
        let (spot, planned, still_valid) = (spot.clone(), planned.clone(), still_valid.clone());
        // The reads take time in which the user may take over, so that is last.
        move || spot.plan() == planned && spot.raisable(window) && still_valid()
    };
    let raise_all = || {
        found.iter().all(|(window_id, seen, element)| {
            // Once the window shows up there, its app's others follow even if
            // the user takes over: stopping between them leaves a dialog
            // behind it.
            let here = || {
                if *window_id == window {
                    target_may()
                } else {
                    spot.raisable(*window_id) && (still_valid() || spot.is_up())
                }
            };
            let raised = unless_returned(*window_id, *seen, || {
                // An app may raise it and answer that it can't, as Calculator
                // does: the order below tells.
                ax::perform_if(element, "AXRaise", here).is_some()
            });
            // The click alone may have brought it up.
            let up = raised || (*window_id == window && !is_users(window) && spot.is_up());
            if !up {
                tracing::info!(window = window_id, ?planned, now = ?spot.plan(), "was not raised");
            }
            up
        })
    };
    // The raise is done before WindowServer shows the new order: input sent
    // right away still goes to the window that covered this one.
    let shows_within = |tries: u32| {
        (0..tries).any(|_| {
            let shown = spot.order();
            let own = shown.iter().rev().map(|w| &w.window);
            let kept = own.filter(|w| raises.contains(w)).eq(&raises);
            let up = kept && spot.is_up();
            if !up {
                std::thread::sleep(Duration::from_millis(5));
            }
            up
        })
    };
    // With no dialog to keep in order, a window that stays covered is as it
    // was, and the point that an action names tells whether it reaches it.
    let alone = raises.len() == 1;
    if !raise_all() {
        return alone;
    }
    let plain = shows_within(8);
    let up = plain || {
        let seen = found[0].1;
        let may = target_may.clone();
        // In no lane: the input thread may itself wait for one.
        forwarder.click_outside(target, move || times_returned(window) == seen && may())
            && raise_all()
            && shows_within(40)
    };
    note_reordered();
    if up {
        tracing::info!(window, clicked = !plain, "uncovered on its Agent Display");
    } else {
        tracing::info!(window, ?planned, order = ?spot.order(), "raised, yet still covered");
    }
    up || alone
}
