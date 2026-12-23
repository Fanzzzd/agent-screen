//! Whether a catch moves a new window at all (`new_window::caught`, #702):
//! not one the app opened beside its window on another display of the
//! session, and a pop-up only once its app had a moment to anchor it.

use super::authority::Aim;
use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, Rect};
use agent_screen_model::new_window::caught::{self, Caught, Look, Settled, Waited, caught};
use objc2_application_services::AXUIElement;
use std::cell::RefCell;
use std::time::Duration;

/// A new window as its app and `WindowServer` come to describe it.
pub(super) struct Newcomer {
    pub(super) window: ax::Sendable,
    /// None while the app gives no number for it.
    id: Option<u32>,
    subrole: Option<String>,
}

impl Newcomer {
    pub(super) fn new(window: &AXUIElement) -> Self {
        use objc2_core_foundation::Type;
        Self {
            window: ax::Sendable(window.retain()),
            id: None,
            subrole: None,
        }
    }

    pub(super) fn id(&self) -> Option<u32> {
        self.id
    }

    fn look(&mut self) -> Look {
        let window = self.window.get();
        if self.subrole.is_none() {
            self.subrole = ax::string_attribute(window, "AXSubrole");
        }
        look(
            &mut self.id,
            || ax::window_id(window),
            |id| cg::listed(id).map(|w| (w.bounds, w.layer)),
            || ax::frame(window),
        )
    }

    /// One look, for a catch of `aim`. Blocking.
    pub(super) fn caught(&mut self, aim: &Aim, kept: bool) -> Caught {
        let look = self.look();
        let siblings = siblings(aim);
        caught(aim.bounds, &siblings, kept, self.subrole.as_deref(), look)
    }

    /// Look again until the window settled. Blocking, up to
    /// `caught::SETTLE_BY` and the app's last answer: off the thread that
    /// hears of the app's windows.
    pub(super) fn settle(
        &mut self,
        aim: &Aim,
        kept: bool,
        wait: impl FnMut(Duration) -> Waited,
    ) -> Settled {
        let siblings = siblings(aim);
        let window = RefCell::new(self);
        caught::settle(
            |look| {
                let subrole = &window.borrow().subrole;
                caught(aim.bounds, &siblings, kept, subrole.as_deref(), look)
            },
            || window.borrow_mut().look(),
            wait,
        )
    }

    /// The display of the session the window is on, other than the aim's.
    pub(super) fn sibling(&mut self, aim: &Aim) -> Option<DisplayId> {
        let mid = self.look().frame?.mid();
        windows::session_siblings(aim.display)
            .into_iter()
            .find(|&d| cg::display_bounds(d).contains(mid))
    }
}

fn siblings(aim: &Aim) -> Vec<Rect> {
    windows::session_siblings(aim.display)
        .into_iter()
        .map(cg::display_bounds)
        .collect()
}

/// Read the window's frame and level anew. The app may give its number
/// late, and `WindowServer` lists it later still: until then the frame is
/// what the app says now, not what it said as it made the window.
fn look(
    id: &mut Option<u32>,
    number: impl FnOnce() -> Option<u32>,
    listed: impl FnOnce(u32) -> Option<(Rect, i64)>,
    described: impl FnOnce() -> Option<Rect>,
) -> Look {
    if id.is_none() {
        *id = number();
    }
    match id.and_then(listed) {
        Some((frame, layer)) => Look {
            frame: Some(frame),
            layer: Some(layer),
        },
        None => Look {
            frame: described(),
            layer: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::authority::tests::{FIRST, SECOND, on_first, turn_to_second};
    use super::super::authority::{Authority, Errand};
    use super::*;
    use agent_screen_model::open_menu::MENU_LAYER;
    use std::cell::Cell;
    use std::time::Instant;

    const UNPLACED: Rect = Rect::new(0.0, 0.0, 476.0, 23.0);
    const ANCHOR: Rect = Rect::new(3500.0, 200.0, 476.0, 23.0);

    /// Settle, for the catch of `authority`, a completer the app anchors on
    /// `SECOND` by its look `anchored`, waiting for real. The app numbers it
    /// a look before, and it is never listed.
    fn run(authority: &Authority, errand: &Errand, anchored: u32) -> (Settled, u32) {
        let (aim, looks) = (authority.aim(), Cell::new(0));
        let mut id = None;
        let began = Instant::now();
        let settled = caught::settle(
            |look| caught(aim.bounds, &[SECOND], true, Some("AXDialog"), look),
            || {
                looks.set(looks.get() + 1);
                look(
                    &mut id,
                    || (looks.get() + 1 >= anchored).then_some(9),
                    |_| None,
                    || {
                        Some(if looks.get() >= anchored {
                            ANCHOR
                        } else {
                            UNPLACED
                        })
                    },
                )
            },
            |span| Waited::after(began.elapsed(), authority.wait(errand, span)),
        );
        (settled, looks.get())
    }

    #[test]
    fn a_completer_anchored_late_is_not_taken_to_the_first_display() {
        let authority = on_first();
        let errand = authority.aim().errand();
        assert_eq!(run(&authority, &errand, 3), (Settled::Stays, 3));
    }

    #[test]
    fn a_retarget_or_the_end_of_the_catch_stops_the_looks() {
        for end in [turn_to_second as fn(&Authority), Authority::end] {
            let authority = on_first();
            let errand = authority.aim().errand();
            end(&authority);
            assert_eq!(run(&authority, &errand, 3), (Settled::Over, 1));
        }
    }

    #[test]
    fn a_popup_never_anchored_goes_after_its_span() {
        let authority = on_first();
        let errand = authority.aim().errand();
        let began = Instant::now();
        assert_eq!(run(&authority, &errand, u32::MAX).0, Settled::Goes);
        assert!(began.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn a_window_numbered_late_is_looked_up_from_then_on() {
        let mut id = None;
        let unnumbered = look(&mut id, || None, |_| panic!("no number"), || Some(UNPLACED));
        assert_eq!((unnumbered.frame, unnumbered.layer), (Some(UNPLACED), None));
        // Numbered and moved by its app, not listed yet: the frame of now.
        let numbered = look(&mut id, || Some(9), |_| None, || Some(ANCHOR));
        assert_eq!((id, numbered.frame), (Some(9), Some(ANCHOR)));
        let listed = look(
            &mut id,
            || panic!("has its number"),
            |id| (id == 9).then_some((FIRST, MENU_LAYER)),
            || panic!("the window list says it"),
        );
        assert_eq!(
            (listed.frame, listed.layer),
            (Some(FIRST), Some(MENU_LAYER))
        );
    }
}
