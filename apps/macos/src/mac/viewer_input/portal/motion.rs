//! Read macOS's accelerated relative pointer vector before cursor warps or
//! display-edge clamping can affect the event location and Quartz deltas.

use agent_screen_model::viewer_portal::Point;
use core_foundation::{
    array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef},
    base::{CFRelease, CFTypeRef},
};
use objc2_core_graphics::CGEvent;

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

pub(super) fn accelerated_delta(cg: &CGEvent) -> Option<Point> {
    // SAFETY: the tap keeps cg alive. The copy owns its children and their array
    // until CFRelease, and only the two numeric fields leave this scope.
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
            (x.is_finite() && y.is_finite()).then_some((x, y))
        };
        let delta = if IOHIDEventIsAbsolute(root) {
            None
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
        delta
    }
}
