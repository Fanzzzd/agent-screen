//! Interpreting the model's effects, and the one exit path.

use super::{GUARD, OWN_TAG, Shared, Stats, layer, shared};
use agent_screen_model::passthrough::{Effect, Leave, Point, State};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventTapLocation, CGEventType, CGMouseButton};
use serde_json::json;
use std::time::Instant;

/// Interpret the model's effects in order. `event` is the tapped event,
/// None for a forced end, which has no event to stamp.
pub(super) fn apply(s: &mut Shared, effects: &[Effect], event: Option<&CGEvent>, tapped: Instant) {
    let mut warped = None;
    for effect in effects {
        match *effect {
            Effect::Disassociate => {
                crate::mac::real_input::associate_for_passthrough(false);
                s.disassociated = true;
            }
            Effect::Reassociate => {
                crate::mac::real_input::associate_for_passthrough(true);
                s.disassociated = false;
                // Associating again puts the cursor on whole points: a
                // forced end, with no tapped event to carry the place on,
                // left it up to 2 device px off `drawn`. A move posted
                // there lands on the fraction, as a tapped move does.
                if event.is_none()
                    && let Some(p) = warped
                {
                    post_move(p);
                }
            }
            Effect::HideSystemCursor => set_cursor_hidden(s, true),
            Effect::ShowSystemCursor => set_cursor_hidden(s, false),
            Effect::StartTakeover(display) => {
                crate::mac::native::main_async(move || {
                    crate::mac::native::send(crate::mac::native::Native::ScreenTouched { display });
                });
            }
            Effect::SetEventLocation(p) => {
                if let Some(event) = event {
                    CGEvent::set_location(Some(event), CGPoint::new(p.x, p.y));
                }
            }
            Effect::WarpTo(p) => {
                warped = Some(p);
                let _ = objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint::new(p.x, p.y));
                if s.state.is_on() {
                    s.display_point = Some(p);
                    note_display_point(&mut s.stats, p);
                } else {
                    s.display_point = None;
                }
            }
            Effect::DrawCursor(p) => layer::schedule(Some(p), tapped),
            Effect::ClearDrawnCursor => layer::schedule(None, tapped),
            Effect::Deliver(_, p) => {
                if let Some(event) = event {
                    deliver(event, p);
                }
            }
        }
    }
    GUARD.lock().on = s.state.display();
}

fn set_cursor_hidden(s: &mut Shared, hide: bool) {
    if s.hidden == hide {
        return;
    }
    let display = crate::mac::cg::main_display();
    let _ = if hide {
        objc2_core_graphics::CGDisplayHideCursor(display)
    } else {
        objc2_core_graphics::CGDisplayShowCursor(display)
    };
    s.hidden = hide;
}

/// Post a copy of the press or scroll that entered at the display point,
/// as the user's own HID input, marked so the taps let it by.
fn deliver(event: &CGEvent, p: Point) {
    let Some(copy) = CGEvent::new_copy(Some(event)) else {
        return;
    };
    CGEvent::set_location(Some(&copy), CGPoint::new(p.x, p.y));
    CGEvent::set_integer_value_field(Some(&copy), CGEventField::EventSourceUserData, OWN_TAG);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&copy));
}

/// A mouse move at `p`, marked as this module's, so the taps let it by.
fn post_move(p: Point) {
    let Some(event) = CGEvent::new_mouse_event(
        None,
        CGEventType::MouseMoved,
        CGPoint::new(p.x, p.y),
        CGMouseButton::Left,
    ) else {
        return;
    };
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, OWN_TAG);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
}

fn note_display_point(stats: &mut Stats, p: Point) {
    let min = stats.display_min.get_or_insert(p);
    min.x = min.x.min(p.x);
    min.y = min.y.min(p.y);
    let max = stats.display_max.get_or_insert(p);
    max.x = max.x.max(p.x);
    max.y = max.y.max(p.y);
}

/// Note a leave: the log, the measures, and the place the cursor guard
/// leaves alone for a moment.
pub(super) fn note_leave(s: &mut Shared, why: Leave, drawn: Point, effects: &[Effect]) {
    let warp = effects.iter().find_map(|e| match e {
        Effect::WarpTo(p) => Some(*p),
        _ => None,
    });
    let leave = json!({
        "why": format!("{why:?}"),
        "drawn": point_json(drawn),
        "warp": warp.map(point_json),
        "ms": crate::mac::activity::now_ms(),
    });
    log::info!("passthrough: off ({why:?}) at {warp:?}");
    GUARD.lock().last_leave = Some((Instant::now(), warp.unwrap_or(drawn)));
    s.stats.leaves.push(leave);
    if s.stats.leaves.len() > 32 {
        s.stats.leaves.remove(0);
    }
    s.entered = None;
    s.saw_takeover = false;
}

/// The one exit path for a forced end, with the lock held.
pub(super) fn end_locked(s: &mut Shared, why: Leave) {
    let State::On { drawn, .. } = s.state else {
        return;
    };
    let g = s.last_geometry();
    let effects = s.state.end(why, &g);
    note_leave(s, why, drawn, &effects);
    apply(s, &effects, None, Instant::now());
}

/// End Passthrough for `why`, from any thread: `debugPassthroughEnd`
/// stands in for a lock or an Input Grant, which a test can't cause.
pub(crate) fn end(why: &str) -> Result<(), String> {
    let why = match why {
        "lock" => Leave::ScreenLocked,
        "grant" => Leave::InputGrant,
        "borrow" => Leave::KeyboardBorrow,
        "collapse" => Leave::ViewerCollapsed,
        other => {
            return Err(format!(
                "no forced end {other:?}: lock, grant, borrow or collapse"
            ));
        }
    };
    end_locked(&mut shared(), why);
    Ok(())
}

pub(super) fn point_json(p: Point) -> serde_json::Value {
    json!([p.x, p.y])
}
