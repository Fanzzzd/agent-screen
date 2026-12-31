use super::{
    ActivePortal, MotionMode, Point, PortalEventKind, PortalInput, PortalMotion, PortalStep, Stamp,
    ViewerPortal,
};

/// A routed sample holds the portal until the caller can move the pointer
/// outside the display-layout lock. Only successful warps enter its history.
#[must_use]
pub struct PointerDelivery<'a> {
    active: Option<&'a mut ActivePortal>,
    input: PortalInput,
    step: PortalStep,
}

impl PointerDelivery<'_> {
    /// Return the completion time of a successful warp, or None on failure.
    pub fn deliver(
        self,
        live: impl FnOnce() -> Option<Point>,
        warp: impl FnOnce(Point) -> Option<Stamp>,
    ) -> PortalStep {
        if let PortalStep::Route { .. } = self.step
            && let Some(active) = self.active
            && let Some(at) = active.pointer_correction(self.input, live)
            && let Some(completed) = warp(at)
            && self.input.kind != PortalEventKind::Move
            && active.motion_mode == MotionMode::Relative
        {
            // AppKit tracks a drag from the exact point it was given. A window
            // drag follows the pointer itself.
            let exact =
                matches!(self.input.kind, PortalEventKind::Drag(_)) && active.window_drag.is_none();
            let to = if exact { active.last_target } else { at };
            active.trail.corrected(self.input, to, completed);
        }
        self.step
    }
}

impl ViewerPortal {
    /// Resolve one input against the current layout before performing any pointer I/O.
    pub fn prepare(&mut self, input: PortalInput, users: &[super::Rect]) -> PointerDelivery<'_> {
        let step = self.step(input, users);
        PointerDelivery {
            active: self.active.as_mut(),
            input,
            step,
        }
    }
}

impl ActivePortal {
    fn pointer_correction(
        &self,
        input: PortalInput,
        live: impl FnOnce() -> Option<Point>,
    ) -> Option<Point> {
        let PortalInput {
            kind, motion, raw, ..
        } = input;
        let g = self.geometry;
        let target = self.last_target;
        let aligned = |p: Point| {
            g.display_bounds.contains(p)
                && (p.0 - target.0).abs() < 1.
                && (p.1 - target.1).abs() < 1.
        };
        let required = match kind {
            PortalEventKind::Move => {
                !g.display_bounds.contains(raw) && !g.active_entry().contains(raw)
            }
            // AppKit can track the hardware pointer between deliveries of
            // the rewritten drag event. Absolute devices own their origin.
            PortalEventKind::Drag(button) => match motion {
                PortalMotion::Absolute => !g.display_bounds.contains(raw),
                PortalMotion::Relative(_) => !aligned(raw),
                PortalMotion::Quartz { .. } => {
                    !g.display_bounds.contains(raw)
                        || (button == 0
                            && self.window_drag.is_some()
                            && self.motion_mode != MotionMode::Absolute
                            && raw != target)
                }
            },
            // CGEventCreate can report the delivered point while the next
            // drag still starts at the unscaled hardware position.
            PortalEventKind::Down(_) | PortalEventKind::Up(_) => !aligned(raw),
            PortalEventKind::Scroll => !aligned(raw) && !live().is_some_and(aligned),
        };
        required.then(|| (target.0.round(), target.1.round()))
    }
}
