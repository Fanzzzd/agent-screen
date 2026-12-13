//! The key hold's event taps: creating them, and what kind of input each
//! tapped event is.

use super::{MODIFIER_FLAGS, Tap, seen};
use agent_screen_model::key_hold::Kind;
use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
};
use std::time::Duration;

/// The tap, on a thread of its own, disabled until a hold starts.
pub(super) fn install() -> Option<Tap> {
    install_at(CGEventTapLocation::HIDEventTap)
}

/// The tap after WindowServer named each event's target, for `activation`.
pub(super) fn install_annotated() -> Option<Tap> {
    install_at(CGEventTapLocation::AnnotatedSessionEventTap)
}

/// A tap at `location`, on a thread of its own, disabled until a hold or a
/// watch needs it. The annotated tap's events carry a non-null context.
fn install_at(location: CGEventTapLocation) -> Option<Tap> {
    let annotated = location == CGEventTapLocation::AnnotatedSessionEventTap;
    let mask = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ]
    .iter()
    .fold(0_u64, |mask, kind| mask | (1_u64 << kind.0));
    let (ready, made) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(
            if annotated {
                "key-hold-annotated"
            } else {
                "key-hold"
            }
            .into(),
        )
        .spawn(move || {
            let context = if annotated {
                std::ptr::NonNull::<std::ffi::c_void>::dangling().as_ptr()
            } else {
                std::ptr::null_mut()
            };
            // SAFETY: `seen` has the tap callback's signature and reads
            // the context only as a flag; the tap lives as long as the
            // thread's run loop.
            let tap = unsafe {
                CGEvent::tap_create(
                    location,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(seen),
                    context,
                )
            };
            let Some(tap) = tap else {
                ready.send(None).ok();
                return;
            };
            let (Some(source), Some(run_loop)) = (
                CFMachPort::new_run_loop_source(None, Some(&tap), 0),
                CFRunLoop::current(),
            ) else {
                ready.send(None).ok();
                return;
            };
            // SAFETY: a static CoreFoundation constant, set once at load.
            let mode = unsafe { kCFRunLoopDefaultMode };
            run_loop.add_source(Some(&source), mode);
            CGEvent::tap_enable(&tap, false);
            ready.send(Some(Tap(tap))).ok();
            CFRunLoop::run();
        });
    if spawned.is_err() {
        return None;
    }
    let tap = made.recv_timeout(Duration::from_secs(1)).ok().flatten();
    if tap.is_none() {
        log::warn!("key hold: no tap; keys typed during a launch go as they are");
    }
    tap
}

/// What the hold sees of a tapped event: its kind, and its key code or
/// mouse button.
pub(super) fn kind_of(kind: CGEventType, cg: &CGEvent) -> (Kind, i64) {
    let field = |f| CGEvent::integer_value_field(Some(cg), f);
    match kind {
        CGEventType::KeyDown => (Kind::KeyDown, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::KeyUp => (Kind::KeyUp, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::FlagsChanged if CGEvent::flags(Some(cg)).0 & MODIFIER_FLAGS == 0 => {
            (Kind::ModifiersUp, field(CGEventField::KeyboardEventKeycode))
        }
        CGEventType::FlagsChanged => (Kind::Modifiers, field(CGEventField::KeyboardEventKeycode)),
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            (Kind::MouseDown, field(CGEventField::MouseEventButtonNumber))
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            (Kind::MouseUp, field(CGEventField::MouseEventButtonNumber))
        }
        CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => (
            Kind::MouseDragged,
            field(CGEventField::MouseEventButtonNumber),
        ),
        _ => (Kind::Other, 0),
    }
}
