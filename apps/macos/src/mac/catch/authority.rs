//! What a catch may do, and until when: which display it takes windows
//! onto, and an end that reaches the work it left on other threads, such as
//! a pop-up it looks at again or a follower waiting for AeroSpace. Made
//! before the catch registers, so a display that loses the app meanwhile
//! can take it back (`agent_screen_model::kept_catches`).

use crate::model::{DisplayId, Rect};
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The display a catch moves windows onto.
#[derive(Clone, Debug)]
pub(super) struct Aim {
    pub(super) display: DisplayId,
    pub(super) bounds: Rect,
    /// The display's screen name, for AeroSpace.
    pub(super) screen: Option<String>,
    /// Goes up as the app goes on to another display. What was decided for
    /// an earlier one is void, also once the app is back on its display.
    generation: u64,
}

/// One window's work under an aim.
#[derive(Clone, Debug)]
pub(super) struct Errand {
    aim: Aim,
    /// The display it keeps the window on: the aim's, or for a window its
    /// app opened on a sibling, that one. The latter goes on if the app
    /// next moves to that sibling, and ends with any other move.
    onto: DisplayId,
}

impl Aim {
    pub(super) fn errand(&self) -> Errand {
        self.errand_on(self.display)
    }

    pub(super) fn errand_on(&self, onto: DisplayId) -> Errand {
        Errand {
            aim: self.clone(),
            onto,
        }
    }
}

struct State {
    aim: Aim,
    over: bool,
}

impl State {
    fn allows(&self, errand: &Errand) -> bool {
        !self.over
            && match self.aim.generation - errand.aim.generation {
                0 => true,
                1 => errand.onto != errand.aim.display && errand.onto == self.aim.display,
                _ => false,
            }
    }
}

pub(crate) struct Authority {
    state: Mutex<State>,
    changed: Condvar,
    /// Set while a launch of the same app runs its own catch, or before a
    /// running-app launch has confirmed a New Window menu item to press
    /// (#413).
    paused: Arc<AtomicBool>,
}

impl Authority {
    pub(crate) fn new(display: DisplayId, screen: Option<String>, paused: bool) -> Arc<Self> {
        Self::within(
            display,
            crate::mac::cg::display_bounds(display),
            screen,
            paused,
        )
    }

    fn within(display: DisplayId, bounds: Rect, screen: Option<String>, paused: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                aim: Aim {
                    display,
                    bounds,
                    screen,
                    generation: 0,
                },
                over: false,
            }),
            changed: Condvar::new(),
            paused: Arc::new(AtomicBool::new(paused)),
        })
    }

    pub(super) fn aim(&self) -> Aim {
        self.state.lock().aim.clone()
    }

    /// Take the app's windows onto `display` from now on (#702). Work for
    /// the display before ends: a window it brings there stays where it is.
    pub(crate) fn aim_at(&self, display: DisplayId, screen: Option<String>) {
        self.turn_to(display, crate::mac::cg::display_bounds(display), screen);
    }

    fn turn_to(&self, display: DisplayId, bounds: Rect, screen: Option<String>) {
        let mut state = self.state.lock();
        state.aim = Aim {
            display,
            bounds,
            screen,
            generation: state.aim.generation + 1,
        };
        self.changed.notify_all();
    }

    /// The catch moves nothing any more.
    pub(crate) fn end(&self) {
        self.state.lock().over = true;
        self.changed.notify_all();
    }

    pub(super) fn allows(&self, errand: &Errand) -> bool {
        self.state.lock().allows(errand)
    }

    /// Wait `span`, or until `errand` is void. Returns whether it goes on.
    pub(super) fn wait(&self, errand: &Errand, span: Duration) -> bool {
        let mut state = self.state.lock();
        self.changed
            .wait_while_for(&mut state, |s| s.allows(errand), span);
        state.allows(errand)
    }

    /// Let a launch of the same app take its window alone.
    pub(crate) fn pause(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub(super) fn paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub(super) fn pause_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }
}

/// `Core`'s hold on a kept catch, one that still registers too: its
/// authority ends as `Core` drops it.
pub(crate) struct Hold(pub(super) Arc<Authority>);

impl Hold {
    pub(crate) fn new(authority: &Arc<Authority>) -> Self {
        Self(Arc::clone(authority))
    }

    pub(crate) fn authority(&self) -> &Authority {
        &self.0
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.end();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::time::Instant;

    pub(in crate::mac::catch) const FIRST: Rect = Rect::new(2000.0, 0.0, 1280.0, 800.0);
    pub(in crate::mac::catch) const SECOND: Rect = Rect::new(3280.0, 0.0, 1280.0, 800.0);

    /// A catch's authority for display 1, at `FIRST`.
    pub(in crate::mac::catch) fn on_first() -> Arc<Authority> {
        Authority::within(1, FIRST, Some("Agent Screen 1".into()), false)
    }

    /// Its app goes on to display 2, at `SECOND`.
    pub(in crate::mac::catch) fn turn_to_second(authority: &Authority) {
        authority.turn_to(2, SECOND, Some("Agent Screen 2".into()));
    }

    #[test]
    fn a_retarget_voids_the_work_for_the_display_before() {
        let authority = on_first();
        let before = authority.aim();
        assert!(authority.allows(&before.errand()));
        turn_to_second(&authority);
        assert!(!authority.allows(&before.errand()));
        assert!(authority.allows(&authority.aim().errand()));
        // The app came back: the earlier work stays void.
        authority.turn_to(1, FIRST, None);
        assert!(!authority.allows(&before.errand()));
    }

    #[test]
    fn work_that_keeps_a_window_on_a_sibling_goes_on_there() {
        let authority = on_first();
        let on_sibling = authority.aim().errand_on(2);
        turn_to_second(&authority);
        assert!(authority.allows(&on_sibling), "the app came to it");
        authority.turn_to(3, SECOND, None);
        assert!(!authority.allows(&on_sibling), "and went on");
        turn_to_second(&authority);
        assert!(!authority.allows(&on_sibling), "for good, also once back");
    }

    #[test]
    fn work_on_a_sibling_ends_as_the_app_goes_elsewhere_first() {
        let authority = on_first();
        let on_sibling = authority.aim().errand_on(2);
        authority.turn_to(3, SECOND, None);
        turn_to_second(&authority);
        assert!(!authority.allows(&on_sibling));
    }

    #[test]
    fn a_wait_ends_as_its_errand_is_void() {
        for end in [turn_to_second as fn(&Authority), Authority::end] {
            let authority = on_first();
            let errand = authority.aim().errand();
            let waiting = Arc::clone(&authority);
            let began = Instant::now();
            let waits = std::thread::spawn(move || waiting.wait(&errand, Duration::from_secs(30)));
            end(&authority);
            assert!(!waits.join().unwrap());
            assert!(began.elapsed() < Duration::from_secs(10));
        }
    }

    #[test]
    fn a_catch_core_let_go_of_moves_nothing_before_it_registers() {
        let authority = on_first();
        let hold = Hold::new(&authority);
        assert!(authority.allows(&authority.aim().errand()));
        drop(hold);
        assert!(!authority.allows(&authority.aim().errand()));
    }
}
