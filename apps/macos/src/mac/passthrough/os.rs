//! What Passthrough asks of macOS, behind one trait, so the effects'
//! interpreter runs in tests against a fake that refuses on cue.

use super::layer;
use crate::mac::real_input::{Associated, PointerTurn};
use crate::model::DisplayId;
use agent_screen_model::passthrough::Point;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton};
use std::time::Instant;

/// Marks the presses and scrolls Passthrough posts for the user, so its
/// own tap and the private press let them through: "ASPT". The observer
/// and the armed hold count them as the user's input, which they are.
pub(crate) const OWN_TAG: i64 = 0x4153_5054;

/// Marks the move Passthrough posts to put the cursor back after a forced
/// end: "ASPM". Agent Screen's own (`real_input::is_agent_screen_tag`),
/// so the observer never takes it for the user touching an Input Grant.
pub(crate) const MOVE_TAG: i64 = 0x4153_504D;

pub(super) trait Os {
    /// An Input Loan owns the pointer now, read under the turn.
    fn loan(&self) -> bool;
    /// A Keyboard Borrow runs on any display, read under the turn: a
    /// borrow's start ends Passthrough in a turn of its own after it
    /// counts itself.
    fn borrowing(&self) -> bool;
    /// Detach (`false`) or attach the mouse from the cursor.
    fn associate(&mut self, connected: bool) -> Associated;
    /// Warp the system cursor. Whether WindowServer took it.
    fn warp(&mut self, p: Point) -> bool;
    /// Hide or show the system cursor. Whether WindowServer took it.
    fn cursor_hidden(&mut self, hide: bool) -> bool;
    /// Stop the agent's input on `display` now, from the tap's thread,
    /// before the user's input arrives there.
    fn exclude_agent(&mut self, display: DisplayId);
    /// Tell Core the user took `display` over, on the main thread.
    fn start_takeover(&mut self, display: DisplayId);
    fn set_location(&mut self, event: &CGEvent, p: Point);
    /// Allocate before entry so a failed copy leaves the original untouched.
    fn copy_event(&self, event: &CGEvent) -> Option<CFRetained<CGEvent>> {
        CGEvent::new_copy(Some(event))
    }
    /// Post the prepared press or scroll at `p`.
    fn deliver(&mut self, event: &CGEvent, p: Point);
    /// Post a mouse move at `p`, marked `MOVE_TAG`.
    fn post_move(&mut self, p: Point);
    /// Draw the cursor layer at `at`, or stop drawing it.
    fn draw(&mut self, at: Option<Point>, tapped: Instant);
    /// The Takeover's watch of `display` hears the user's input.
    fn report(&mut self, display: DisplayId, held: bool, at: Instant);
}

/// macOS itself, while pointer ownership is held.
pub(super) struct Real<'a> {
    turn: &'a PointerTurn,
}

impl<'a> Real<'a> {
    pub(super) fn new(turn: &'a PointerTurn) -> Self {
        Self { turn }
    }
}

impl Os for Real<'_> {
    fn loan(&self) -> bool {
        self.turn.loan()
    }

    fn borrowing(&self) -> bool {
        crate::mac::ime::borrowing()
    }

    fn associate(&mut self, connected: bool) -> Associated {
        self.turn.associate(connected)
    }

    fn warp(&mut self, p: Point) -> bool {
        objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint::new(p.x, p.y)).0 == 0
    }

    fn cursor_hidden(&mut self, hide: bool) -> bool {
        let display = crate::mac::cg::main_display();
        let error = if hide {
            objc2_core_graphics::CGDisplayHideCursor(display)
        } else {
            objc2_core_graphics::CGDisplayShowCursor(display)
        };
        error.0 == 0
    }

    fn exclude_agent(&mut self, display: DisplayId) {
        crate::mac::input::user_takes(display);
    }

    fn start_takeover(&mut self, display: DisplayId) {
        crate::mac::native::main_async(move || {
            crate::mac::native::send(crate::mac::native::Native::ScreenTouched { display });
        });
    }

    fn set_location(&mut self, event: &CGEvent, p: Point) {
        CGEvent::set_location(Some(event), CGPoint::new(p.x, p.y));
    }

    fn deliver(&mut self, copy: &CGEvent, p: Point) {
        CGEvent::set_location(Some(copy), CGPoint::new(p.x, p.y));
        CGEvent::set_integer_value_field(Some(copy), CGEventField::EventSourceUserData, OWN_TAG);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(copy));
    }

    fn post_move(&mut self, p: Point) {
        let Some(event) = CGEvent::new_mouse_event(
            None,
            CGEventType::MouseMoved,
            CGPoint::new(p.x, p.y),
            CGMouseButton::Left,
        ) else {
            return;
        };
        CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, MOVE_TAG);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }

    fn draw(&mut self, at: Option<Point>, tapped: Instant) {
        layer::schedule(at, tapped);
    }

    fn report(&mut self, display: DisplayId, held: bool, at: Instant) {
        let report = pointer_report(display, held, at);
        crate::mac::native::main_async(move || crate::mac::native::send(report));
    }
}

/// The Takeover's watch of `display` hears the user's input, on the main
/// thread.
pub(super) fn pointer_report(
    display: DisplayId,
    held: bool,
    at: Instant,
) -> crate::mac::native::Native {
    crate::mac::native::Native::Passthrough {
        input: agent_screen_model::takeover_end::NativeInput::Pointer { display, held },
        at,
        pending: std::sync::Arc::new(super::PendingInput::begin(Some(display))),
    }
}
