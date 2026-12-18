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
    pub backing: f64,
}

impl Transform {
    fn position(self, (x, y): (f64, f64)) -> NSPoint {
        let dy = y - self.screen.1;
        NSPoint::new(
            self.origin.x + (x - self.screen.0),
            self.origin.y + if self.flipped { dy } else { -dy },
        )
    }

    fn pixel_position(self, at: (f64, f64)) -> NSPoint {
        let p = self.position(at);
        let align = |v: f64| (v * self.backing).round() / self.backing;
        NSPoint::new(align(p.x), align(p.y))
    }
}

struct Plane {
    layer: Retained<CALayer>,
    transform: Transform,
    drawn: Option<NSPoint>,
}

// SAFETY: This is a standalone, delegate-free Core Animation layer, never
// an AppKit view's backing layer. Only QUEUE changes position and hidden.
// The main thread owns attachment and the image sublayer.
unsafe impl Send for Plane {}

pub(super) fn publish(layer: Retained<CALayer>, transform: Transform) {
    let mut plane = Plane {
        layer,
        transform,
        drawn: None,
    };
    QUEUE.exec_async(move || {
        plane.drawn = (!plane.layer.isHidden()).then(|| plane.layer.position());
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
    let mut slot = PLANE.lock();
    let Some(plane) = slot.as_mut() else { return };
    let position = at.map(|p| plane.transform.pixel_position(p));
    if position == plane.drawn {
        return;
    }
    with_disabled_actions(|| {
        if let Some(point) = position {
            plane.layer.setPosition(point);
        }
        if position.is_none() != plane.drawn.is_none() {
            plane.layer.setHidden(position.is_none());
        }
    });
    plane.drawn = position;
    drop(slot);
    super::CATransaction::flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fine_motion_aligns_only_the_drawing_to_backing_pixels() {
        for backing in [1., 2.] {
            let t = Transform {
                screen: (-500., 250.),
                origin: NSPoint::new(42.12, 83.12),
                backing,
                flipped: true,
            };
            for step in [0., 0.1, -0.1, 1., 2., 1., 0.] {
                let at = (-500. + step / backing, 250.);
                assert_eq!(
                    t.pixel_position(at),
                    NSPoint::new(42. + step.round() / backing, 83.)
                );
            }
        }
    }

    #[test]
    fn motion_uses_screen_deltas_without_rounding_or_drift() {
        for flipped in [false, true] {
            let t = Transform {
                screen: (-1150.75, 200.25),
                origin: NSPoint::new(18.5, 51.25),
                backing: 2.,
                flipped,
            };
            let next = t.position((-1150.25, 202.5));
            assert_eq!(next, NSPoint::new(19., if flipped { 53.5 } else { 49. }));
            assert_eq!(t.position(t.screen), t.origin);
        }
    }
}
