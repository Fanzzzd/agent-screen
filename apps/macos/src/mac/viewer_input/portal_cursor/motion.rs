//! Only the position and visibility of the private cursor layer change on
//! this serial queue. AppKit view conversions and cursor images stay on main.
use super::{CALayer, DESIRED, DispatchQueue, Mutex, NSPoint, Retained, with_disabled_actions};
use std::sync::LazyLock;

static QUEUE: LazyLock<dispatch2::DispatchRetained<DispatchQueue>> = LazyLock::new(|| {
    let target = DispatchQueue::global_queue(dispatch2::GlobalQueueIdentifier::QualityOfService(
        dispatch2::DispatchQoS::UserInteractive,
    ));
    DispatchQueue::new_with_target("app.agentscreen.viewer-cursor", None, Some(&target))
});
static PLANE: Mutex<Option<Plane>> = Mutex::new(None);

#[derive(Clone, Copy)]
pub(super) struct Transform {
    pub screen: (f64, f64),
    pub origin: NSPoint,
    pub flipped: bool,
}

impl Transform {
    fn position(self, (x, y): (f64, f64)) -> NSPoint {
        let dy = y - self.screen.1;
        NSPoint::new(
            self.origin.x + (x - self.screen.0),
            self.origin.y + if self.flipped { dy } else { -dy },
        )
    }
}

struct Plane {
    layer: Retained<CALayer>,
    transform: Transform,
}

// SAFETY: This is a standalone, delegate-free Core Animation layer, never
// an AppKit view's backing layer. Only QUEUE changes position and hidden.
// The main thread owns attachment and the image sublayer.
unsafe impl Send for Plane {}

pub(super) fn publish(layer: Retained<CALayer>, transform: Transform) {
    let plane = Plane { layer, transform };
    QUEUE.exec_async(move || {
        *PLANE.lock() = Some(plane);
        let at = DESIRED.lock().latest.map(|d| d.at);
        render(at);
    });
}

pub(super) fn detach() {
    QUEUE.exec_async(|| {
        render(None);
        PLANE.lock().take();
    });
}

pub(super) fn enqueue() {
    QUEUE.exec_async(|| {
        let next = DESIRED.lock().take();
        render(next.map(|d| d.at));
    });
}

fn render(at: Option<(f64, f64)>) {
    let plane = PLANE.lock();
    let Some(plane) = plane.as_ref() else { return };
    with_disabled_actions(|| {
        if let Some(at) = at {
            plane.layer.setPosition(plane.transform.position(at));
        }
        if plane.layer.isHidden() != at.is_none() {
            plane.layer.setHidden(at.is_none());
        }
    });
    super::CATransaction::flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_uses_screen_deltas_without_rounding_or_drift() {
        for flipped in [false, true] {
            let t = Transform {
                screen: (-1150.75, 200.25),
                origin: NSPoint::new(18.5, 51.25),
                flipped,
            };
            let next = t.position((-1150.25, 202.5));
            assert_eq!(next, NSPoint::new(19., if flipped { 53.5 } else { 49. }));
            assert_eq!(t.position(t.screen), t.origin);
        }
    }
}
