//! The watch: ends Passthrough when a condition goes while no event comes,
//! keeps the picture's place current when the Viewer moves without a
//! repaint, retries what macOS refused at a leave, and finds the app a
//! press reached. Sleeps while Off with nothing to do.

use super::effects::{end_locked, recover};
use super::heard::resolve_press;
use super::os::Os;
use super::{Seen, Shared, WAKE, shared};
use crate::model::Rect;
use agent_screen_model::passthrough::Leave;
use std::time::Duration;

/// How often the watch looks while it has something to do.
const WATCH_EVERY: Duration = Duration::from_millis(50);

pub(super) fn run() {
    loop {
        let window = {
            let mut s = shared();
            while !s.state.is_on() && !s.needs_recovery() && s.pressed.is_none() {
                WAKE.wait(&mut s);
            }
            s.picture.map(|p| p.window)
        };
        std::thread::sleep(WATCH_EVERY);
        resolve_press();
        let bounds = window.and_then(crate::mac::cg::window_bounds);
        let held = crate::mac::real_input::user_button_down();
        let borrow = crate::mac::ime::borrowing();
        let locked = crate::mac::cg::screen_locked();
        let turn = crate::mac::real_input::pointer_turn();
        let seen = Seen {
            held,
            grant: turn.loan(),
            borrow,
            locked,
        };
        let mut s = shared();
        tick(&mut super::os::Real::new(&turn), &mut s, seen, bounds);
    }
}

/// One look, with the turn held and the lock taken.
pub(super) fn tick(os: &mut impl Os, s: &mut Shared, seen: Seen, bounds: Option<Rect>) {
    if !s.state.is_on() {
        recover(os, s);
        return;
    }
    let why = if seen.grant {
        Some(Leave::InputGrant)
    } else if seen.borrow {
        Some(Leave::KeyboardBorrow)
    } else if seen.locked {
        Some(Leave::ScreenLocked)
    } else {
        None
    };
    if let Some(why) = why {
        end_locked(os, s, why);
        return;
    }
    if let (Some(bounds), Some(picture)) = (bounds, s.picture.as_mut()) {
        let moved = (bounds.x, bounds.y) != (picture.frame.x, picture.frame.y);
        picture.frame = Rect::new(
            bounds.x,
            bounds.y,
            picture.frame.width,
            picture.frame.height,
        );
        if moved && seen.held {
            end_locked(os, s, Leave::ViewerCollapsed);
        }
    }
}
