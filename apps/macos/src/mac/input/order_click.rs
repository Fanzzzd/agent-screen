//! `WindowServer` drops a background app's request to order a window front,
//! and reports success, when another app's window went front last and got a
//! click after the asking app's own last one. `AXRaise` then does nothing.
//! A click sent to the window makes its app the one clicked last.

use super::forwarder::Forwarder;
use super::stamping::{deliver_guarded, post_now, stamp_routing};
use super::{Button, SSEventSetIntegerField};
use crate::mac::cg;
use crate::model::WindowTarget;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::CGEvent;
use std::time::Duration;

/// So far outside the window that it is on no control and no resize edge.
const OUTSIDE: f64 = 9000.0;
const HELD: Duration = Duration::from_millis(5);

impl Forwarder {
    /// Click `target` outside its bounds, which presses nothing in it, moves
    /// no pointer and leaves the user's front app in front. On the display's
    /// input thread, in the app's App Turn up to the release, and sent only
    /// while the agent may act, no button is held and `allowed` right before.
    /// False when nothing was sent. Blocking.
    pub(crate) fn click_outside(
        &self,
        target: WindowTarget,
        allowed: impl FnOnce() -> bool + Send + 'static,
    ) -> bool {
        let stopped = self.stopped.clone().until_takeover();
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(move |worker| {
            let sent = worker.posted.is_none() && click(target, || !stopped.is_set(), allowed);
            tx.send(sent).ok();
        });
        rx.recv().unwrap_or(false)
    }
}

fn click(target: WindowTarget, go: impl Fn() -> bool, allowed: impl FnOnce() -> bool) -> bool {
    let Some(bounds) = cg::routing_window_bounds(target) else {
        return false;
    };
    let at = (bounds.x - OUTSIDE, bounds.y - OUTSIDE);
    let button = Button::Left;
    let event = |kind| -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_mouse_event(None, kind, CGPoint::new(at.0, at.1), button.cg())?;
        // SAFETY: `event` is a live CGEvent owned here; the field and value are plain integers, and the native side checks SkyLight's symbols.
        unsafe {
            SSEventSetIntegerField(&event, 1, 1); // kCGMouseEventClickState
        }
        stamp_routing(&event, at, target);
        Some(event)
    };
    let (Some(down), Some(up)) = (event(button.down()), event(button.up())) else {
        return false;
    };
    if !deliver_guarded(&down, target.pid, false, &go, || allowed() && go()) {
        return false;
    }
    std::thread::sleep(HELD);
    post_now(&up, target.pid, false);
    true
}
