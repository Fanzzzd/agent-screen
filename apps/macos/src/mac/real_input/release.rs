//! The button a loan holds down, and every way it goes up.

use super::abort::{Footing, Point, alone, place, send_due};
use super::buttons::{LEFT, OTHER, RIGHT, buttons};
use super::returning::settle;
use super::{Outcome, Poster, cursor_location, interruption, noting, post_in};
use super::{secure_blocked, touched};
use crate::mac::cg;
use agent_screen_model::real_click::{Button, Click, Event, GAP_MS, HOLD_MS};
use agent_screen_model::real_drag::Held;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton};
use std::thread;
use std::time::Duration;

/// `button`'s bit in `USER_DOWN`, and its press, drag and release.
const fn parts(button: Button) -> (CGMouseButton, u8, [CGEventType; 3]) {
    match button {
        Button::Left => (
            CGMouseButton::Left,
            LEFT,
            [
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseDragged,
                CGEventType::LeftMouseUp,
            ],
        ),
        Button::Right => (
            CGMouseButton::Right,
            RIGHT,
            [
                CGEventType::RightMouseDown,
                CGEventType::RightMouseDragged,
                CGEventType::RightMouseUp,
            ],
        ),
        Button::Middle => (
            CGMouseButton::Center,
            OTHER,
            [
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseDragged,
                CGEventType::OtherMouseUp,
            ],
        ),
    }
}

/// A button the loan holds down. Its release is allocated before the press
/// and goes out only while the button is the loan's: one the user holds by
/// then is theirs to release.
pub(super) struct Release<'a> {
    poster: &'a Poster<'a>,
    button: Button,
    event: CFRetained<CGEvent>,
    /// Where the loan last put the pointer.
    at: Point,
    pressed: bool,
}

impl<'a> Release<'a> {
    /// Press `button` at `at`, with click state `state`.
    pub(super) fn press(
        poster: &'a Poster<'a>,
        button: Button,
        at: Point,
        state: i64,
    ) -> Result<Self, &'static str> {
        let (cg_button, _, [down, _, up]) = parts(button);
        let mut release = Self {
            poster,
            button,
            event: poster
                .mouse(up, at, cg_button, state)
                .ok_or("the release event could not be created before pressing")?,
            at,
            pressed: false,
        };
        poster
            .send_gated(poster.mouse(down, at, cg_button, state))
            .map_err(|err| err.reason("the press could not be created"))?;
        release.pressed = true;
        Ok(release)
    }

    /// Drag on to `to`.
    pub(super) fn drag(&mut self, to: Point) -> Result<(), &'static str> {
        self.poster
            .send_gated(self.dragged(to))
            .map_err(|err| err.reason("a drag event could not be created"))?;
        self.at = to;
        Ok(())
    }

    fn dragged(&self, to: Point) -> Option<CFRetained<CGEvent>> {
        let (button, _, [_, dragged, _]) = parts(self.button);
        self.poster.mouse(dragged, to, button, 1)
    }

    fn due(&self) -> bool {
        buttons().should_release_synthetic(parts(self.button).1)
    }

    fn set_location(&self, at: Point) {
        CGEvent::set_location(Some(&self.event), CGPoint::new(at.0, at.1));
    }

    /// Post the release at `at` through `gated`. True too when the user holds
    /// the button.
    fn post(&self, at: Point, gated: impl FnOnce(&dyn Fn()) -> bool) -> bool {
        self.set_location(at);
        let send = || CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.event));
        noting(|| send_due(|| self.due(), send, gated)) || !self.due()
    }

    /// End a press that ran its course, while the loan's input still goes
    /// out.
    pub(super) fn finish(&mut self) -> Result<(), &'static str> {
        if !self.post(self.at, |send| self.poster.gate.post(send)) {
            return Err(interruption().unwrap_or("the approval ended before the release"));
        }
        self.pressed = false;
        Ok(())
    }

    /// End a press that has to stop. The button goes up where `find` says
    /// from the screen as it is now, and `safe` still does. The pointer goes
    /// there first, but only while the loan holds it: after that the button
    /// goes up where the pointer is. When it may go up nowhere, the app and
    /// place `to_app` gives alone get the release.
    pub(super) fn back_out(
        &mut self,
        find: impl Fn(Held) -> Option<Point>,
        safe: impl Fn(Point) -> bool,
        to_app: impl FnOnce() -> Option<(i32, Point)>,
    ) {
        let gate = self.poster.gate;
        let up = place(
            self.at,
            || {
                settle(|| cg::display_change_state().reconfiguring, || true);
                let now = cg::display_change_state();
                (!now.reconfiguring).then(|| Footing {
                    change: now.generation,
                    may_move: gate.holds() && !touched(),
                })
            },
            cursor_location,
            find,
            safe,
            |to| {
                self.dragged(to)
                    .is_some_and(|event| post_in(&event, |send| gate.post_cancelled(send)))
            },
            |held, stands| {
                self.post(held.at, |send| {
                    if !stands() {
                        return false;
                    }
                    if held.may_move {
                        return gate.post_cancelled(send);
                    }
                    send();
                    true
                })
            },
        );
        self.pressed = false;
        if up.is_some() {
            return;
        }
        tracing::warn!(
            "input queue: a stopped press may go up nowhere on screen; only its app gets the release"
        );
        noting(|| {
            let Some((pid, at)) = alone(to_app, secure_blocked, || self.due()) else {
                return false;
            };
            self.set_location(at);
            CGEvent::post_to_pid(pid, Some(&self.event));
            true
        });
    }
}

/// Only an unwind gets here with the button down. It goes up where the loan
/// put the pointer, if it is still there.
impl Drop for Release<'_> {
    fn drop(&mut self) {
        if self.pressed {
            self.post(self.at, |send| {
                self.poster.gate.post_cancelled(send)
                    || (cursor_location() == Some(self.at) && {
                        send();
                        true
                    })
            });
        }
    }
}

/// Click at `at`, resting there for `hover` first. `ready` goes before each
/// event, and `back_out` ends a press that has to stop.
pub(super) fn click_through(
    poster: &Poster<'_>,
    at: Point,
    click: Click,
    hover: Duration,
    mut ready: impl FnMut(Event) -> Result<(), &'static str>,
    back_out: impl Fn(&mut Release<'_>),
) -> Outcome {
    let mut held: Option<Release<'_>> = None;
    let mut pressed = false;
    for event in click.events() {
        let done = ready(event).and_then(|()| match (event, held.as_mut()) {
            (Event::Up(_), Some(held)) => held.finish(),
            _ => Ok(()),
        });
        if let Err(why) = done {
            if let Some(held) = held.as_mut().filter(|held| held.pressed) {
                back_out(held);
            }
            return Outcome::fail(pressed, why);
        }
        match event {
            Event::Move => {
                if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
                    return err.outcome(pressed, "the mouse event could not be created");
                }
                thread::sleep(hover);
            }
            Event::Down(state) => {
                match Release::press(poster, click.button, at, state) {
                    Ok(release) => held = Some(release),
                    Err(why) => return Outcome::fail(pressed, why),
                }
                pressed = true;
                thread::sleep(Duration::from_millis(HOLD_MS));
            }
            Event::Up(_) => thread::sleep(Duration::from_millis(GAP_MS)),
        }
    }
    Outcome::Done
}
