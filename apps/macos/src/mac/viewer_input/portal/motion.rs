//! Decode native pointer samples and write routed movement in Agent Display points.

use crate::num::round_i64;
use agent_screen_model::viewer_portal::{DragTiming, Point, PortalEventKind, PortalMotion};
use core_foundation::{
    array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef},
    base::{CFRelease, CFTypeRef},
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags};

const POINTER: u32 = 17;
const ACCELERATED: u32 = 1 << 16;
const POINTER_X: u32 = POINTER << 16;
const POINTER_Y: u32 = POINTER_X + 1;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCopyIOHIDEvent(event: &CGEvent) -> CFTypeRef;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventGetChildren(event: CFTypeRef) -> CFArrayRef;
    fn IOHIDEventGetType(event: CFTypeRef) -> u32;
    fn IOHIDEventGetEventFlags(event: CFTypeRef) -> u32;
    fn IOHIDEventIsAbsolute(event: CFTypeRef) -> bool;
    fn IOHIDEventGetFloatValue(event: CFTypeRef, field: u32) -> f64;
}

pub(super) fn entry_motion(cg: &CGEvent) -> PortalMotion {
    pointer_motion(cg).unwrap_or(PortalMotion::Quartz((0., 0.)))
}

pub(super) fn read_motion(kind: PortalEventKind, cg: &CGEvent, active: bool) -> PortalMotion {
    if !active || !kind.moves_pointer() {
        return PortalMotion::Quartz((0., 0.));
    }
    if let Some(motion) = pointer_motion(cg) {
        return motion;
    }
    let field = |key| CGEvent::double_value_field(Some(cg), key);
    let delta = (
        field(CGEventField::MouseEventDeltaX),
        field(CGEventField::MouseEventDeltaY),
    );
    if matches!(kind, PortalEventKind::Move | PortalEventKind::Drag(0)) {
        let timing = if CGEvent::flags(Some(cg)).contains(CGEventFlags::MaskNonCoalesced) {
            DragTiming::Single
        } else {
            DragTiming::MayCoalesce
        };
        PortalMotion::quartz_directed(
            delta,
            (
                field(CGEventField::EventUnacceleratedPointerMovementX),
                field(CGEventField::EventUnacceleratedPointerMovementY),
            ),
            timing,
        )
    } else {
        PortalMotion::Quartz(delta)
    }
}

fn pointer_motion(cg: &CGEvent) -> Option<PortalMotion> {
    // SAFETY: the tap keeps cg alive. The copy owns its children and their array
    // until CFRelease, and only the copied motion leaves this scope.
    unsafe {
        let root = CGEventCopyIOHIDEvent(cg);
        if root.is_null() {
            return None;
        }
        let read = |event| {
            if IOHIDEventGetType(event) != POINTER
                || IOHIDEventIsAbsolute(event)
                || IOHIDEventGetEventFlags(event) & ACCELERATED == 0
            {
                return None;
            }
            let x = IOHIDEventGetFloatValue(event, POINTER_X);
            let y = IOHIDEventGetFloatValue(event, POINTER_Y);
            (x.is_finite() && y.is_finite()).then_some(PortalMotion::Relative((x, y)))
        };
        let motion = if IOHIDEventIsAbsolute(root) {
            (IOHIDEventGetType(root) == POINTER).then_some(PortalMotion::Absolute)
        } else {
            read(root).or_else(|| {
                let children = IOHIDEventGetChildren(root);
                if children.is_null() {
                    return None;
                }
                (0..CFArrayGetCount(children))
                    .find_map(|i| read(CFArrayGetValueAtIndex(children, i)))
            })
        };
        CFRelease(root);
        motion
    }
}

pub(super) struct MotionDeltas {
    origin: Point,
    total: (i64, i64),
}

impl MotionDeltas {
    pub(super) const fn new(origin: Point) -> Self {
        Self {
            origin,
            total: (0, 0),
        }
    }

    // Quartz stores integer mouse deltas even with the double setter.
    // Rounding cumulative travel bounds the error to half a point per axis.
    fn advance(&mut self, target: Point) -> (i64, i64) {
        let next = (
            round_i64(target.0 - self.origin.0),
            round_i64(target.1 - self.origin.1),
        );
        let last = std::mem::replace(&mut self.total, next);
        (next.0 - last.0, next.1 - last.1)
    }

    pub(super) fn write(&mut self, cg: &CGEvent, kind: PortalEventKind, target: Point) {
        CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
        if kind.moves_pointer() {
            let (dx, dy) = self.advance(target);
            CGEvent::set_integer_value_field(Some(cg), CGEventField::MouseEventDeltaX, dx);
            CGEvent::set_integer_value_field(Some(cg), CGEventField::MouseEventDeltaY, dy);
        }
    }
}

#[test]
fn fractional_motion_preserves_every_prefix_and_reverses_to_zero() {
    use objc2_core_graphics::{CGEventType, CGMouseButton};
    let start = (1752.5, -741.5);
    for kind in [CGEventType::MouseMoved, CGEventType::LeftMouseDragged] {
        let event = CGEvent::new_mouse_event(
            None,
            kind,
            CGPoint::new(start.0, start.1),
            CGMouseButton::Left,
        )
        .unwrap();
        let mut deltas = MotionDeltas::new(start);
        let mut sum = (0., 0.);
        for i in (1..=1000).chain((0..1000).rev()) {
            let travel = f64::from(i) * 0.25 * 1280. / 1_052.800_048_828_125;
            let target = (start.0 + travel, start.1 - travel / 3.);
            deltas.write(
                &event,
                super::events::portal_event_kind(kind, &event).unwrap(),
                target,
            );
            let p = CGEvent::location(Some(&event));
            assert!((p.x - target.0).hypot(p.y - target.1) < 0.001);
            sum.0 += CGEvent::double_value_field(Some(&event), CGEventField::MouseEventDeltaX);
            sum.1 += CGEvent::double_value_field(Some(&event), CGEventField::MouseEventDeltaY);
            assert!(
                (sum.0 - (target.0 - start.0)).abs() <= 0.5,
                "step {i}: {sum:?}"
            );
            assert!(
                (sum.1 - (target.1 - start.1)).abs() <= 0.5,
                "step {i}: {sum:?}"
            );
        }
        assert_eq!(sum, (0., 0.));
    }
}
