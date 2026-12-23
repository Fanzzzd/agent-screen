//! Whether a catch moves a new window at all (`new_window::caught`, #702):
//! not one the app opened beside its window on another display of the
//! session, and a pop-up only once its app had a moment to anchor it.

use super::observer::Aim;
use crate::mac::{ax, cg, windows};
use crate::model::Rect;
use agent_screen_model::new_window::caught::{self, Look, caught};
use objc2_application_services::AXUIElement;
use parking_lot::{Condvar, Mutex};
use std::time::Duration;

/// Whether the window goes onto the display the catch aims at. Waits up to
/// 150 ms (`caught::LOOKS_AGAIN`) for a pop-up that isn't in place, on the
/// app's own catch worker, and ends at once when the catch stops. Blocking.
pub(super) fn goes(
    stopped: &(Mutex<bool>, Condvar),
    aim: &Aim,
    window: &AXUIElement,
    kept: bool,
    still_valid: &dyn Fn() -> bool,
) -> bool {
    let siblings: Vec<Rect> = windows::session_siblings(aim.display)
        .into_iter()
        .map(cg::display_bounds)
        .collect();
    let subrole = ax::string_attribute(window, "AXSubrole");
    let id = ax::window_id(window);
    // Asked once: a busy app takes a while to answer.
    let described = ax::frame(window);
    let look = || {
        let listed = id.and_then(cg::listed);
        Look {
            frame: listed.map(|w| w.bounds).or(described),
            layer: listed.map(|w| w.layer),
        }
    };
    let goes = caught::goes(
        |look| caught(aim.bounds, &siblings, kept, subrole.as_deref(), look),
        look,
        |span| waited(stopped, span, still_valid),
    );
    if !goes {
        tracing::info!(
            "catch: window {id:?} opened beside its app's window on another display of the session, or its catch ended; not moved to display {}",
            aim.display
        );
    }
    goes
}

/// Wait `span`, or until the catch stops. Returns whether the window may
/// still be moved.
fn waited(
    stopped: &(Mutex<bool>, Condvar),
    span: Duration,
    still_valid: &dyn Fn() -> bool,
) -> bool {
    {
        let mut guard = stopped.0.lock();
        stopped.1.wait_while_for(&mut guard, |s| !*s, span);
    }
    // Takes the lock itself.
    still_valid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::open_menu::MENU_LAYER;
    use std::cell::Cell;
    use std::time::Instant;

    /// Agent Displays 1 and 2 of one session, right of the user's screen.
    const FIRST: Rect = Rect::new(2000.0, 0.0, 1280.0, 800.0);
    const SECOND: Rect = Rect::new(3280.0, 0.0, 1280.0, 800.0);

    fn completer(x: f64, y: f64) -> Look {
        Look {
            frame: Some(Rect::new(x, y, 476.0, 23.0)),
            layer: Some(MENU_LAYER),
        }
    }

    /// Run the catch of `aim` on a completer the app anchors on its second
    /// look, waiting for real.
    fn run(aim: Rect, sibling: Rect, stopped: &(Mutex<bool>, Condvar)) -> (bool, u32) {
        let looks = Cell::new(0);
        let goes = caught::goes(
            |look| caught(aim, &[sibling], true, Some("AXDialog"), look),
            || {
                looks.set(looks.get() + 1);
                if looks.get() == 1 {
                    completer(0.0, 0.0)
                } else {
                    completer(3500.0, 200.0)
                }
            },
            |span| waited(stopped, span, &|| !*stopped.0.lock()),
        );
        (goes, looks.get())
    }

    #[test]
    fn a_completer_anchored_late_is_not_taken_to_the_first_display() {
        let running = (Mutex::new(false), Condvar::new());
        assert_eq!(run(FIRST, SECOND, &running), (false, 2));
        // The catch of its own display takes it where it is.
        assert_eq!(run(SECOND, FIRST, &running), (true, 2));
    }

    #[test]
    fn a_stopped_catch_leaves_the_popup_without_waiting() {
        let stopped = (Mutex::new(true), Condvar::new());
        let before = Instant::now();
        assert!(!waited(&stopped, Duration::from_secs(30), &|| {
            !*stopped.0.lock()
        }));
        assert!(before.elapsed() < Duration::from_secs(10));
        assert_eq!(run(FIRST, SECOND, &stopped), (false, 1));
    }
}
