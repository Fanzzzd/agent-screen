use super::{
    ABSOLUTE_TOLERANCE, ENTRY_WARP_GRACE, MotionMode, Point, PortalEventKind, PortalInput,
    PortalMotion, Stamp, ViewerPortal, close_pt, dist_sq,
};
use alloc::collections::VecDeque;

impl ViewerPortal {
    /// Whole-point hardware correction for a routed event. Only report a
    /// successful correction to [`Self::note_pointer_warp`].
    pub fn pointer_correction(
        &self,
        kind: PortalEventKind,
        motion: PortalMotion,
        raw: Point,
        live: impl FnOnce() -> Option<Point>,
    ) -> Option<Point> {
        let active = self.active.as_ref()?;
        let g = active.geometry;
        let target = active.last_target;
        let aligned = |p: Point| {
            g.display_bounds.contains(p)
                && (p.0 - target.0).abs() < 1.
                && (p.1 - target.1).abs() < 1.
        };
        let required = match kind {
            PortalEventKind::Move => !g.display_bounds.contains(raw) && !g.entry.contains(raw),
            // AppKit can track the hardware pointer between deliveries of
            // the rewritten drag event. Absolute devices own their origin.
            PortalEventKind::Drag(button) => match motion {
                PortalMotion::Relative(_) => !aligned(raw),
                PortalMotion::Quartz(_) => {
                    !g.display_bounds.contains(raw)
                        || (button == 0
                            && active.window_drag.is_some()
                            && active.motion_mode != MotionMode::Absolute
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

#[derive(Clone, Copy, Debug)]
enum Origin {
    Entry { target: Point, completed: Stamp },
    Warped(Point),
    Quartz(Point),
    Reposted { old: Point, at: Point },
    Device(Point),
}

#[derive(Clone, Copy, Debug)]
struct Correction {
    completed: Stamp,
    at: Point,
}

#[derive(Clone, Debug)]
pub(super) struct MotionHistory {
    origin: Origin,
    pending: VecDeque<Correction>,
}

impl MotionHistory {
    pub(super) fn new(target: Point, completed: Stamp) -> Self {
        Self {
            origin: Origin::Entry { target, completed },
            pending: VecDeque::new(),
        }
    }

    pub(super) fn entry_completed(&mut self, time: Stamp) {
        if let Origin::Entry { completed, .. } = &mut self.origin {
            *completed = time;
        }
    }

    pub(super) fn in_entry_grace(&self, time: Stamp) -> bool {
        matches!(self.origin, Origin::Entry { completed, .. }
            if time.0 <= completed.0.saturating_add(ENTRY_WARP_GRACE))
    }

    pub(super) fn entry_target(&self) -> Option<Point> {
        match self.origin {
            Origin::Entry { target, .. } => Some(target),
            _ => None,
        }
    }

    pub(super) fn integer_entry(&mut self, raw: Point) {
        self.origin = Origin::Warped(raw);
    }

    pub(super) fn corrected(&mut self, raw: Point, at: Point, completed: Stamp) {
        self.origin = Origin::Quartz(raw);
        self.pending.push_back(Correction { completed, at });
    }

    // Quartz can queue a sample between two warps. Keep the last correction
    // in effect at capture and every correction that postdates the sample.
    pub(super) fn advance_clock(&mut self, time: Stamp) {
        while self
            .pending
            .get(1)
            .is_some_and(|next| next.completed <= time)
        {
            self.pending.pop_front();
        }
    }

    pub(super) fn travel(
        &mut self,
        input: PortalInput,
        mode: MotionMode,
        target: Point,
        window_drag: bool,
    ) -> Point {
        let delta = input.motion.delta();
        let stationary = input.kind == PortalEventKind::Move && delta == (0., 0.);
        if stationary && !self.pending.is_empty() && matches!(input.motion, PortalMotion::Quartz(_))
        {
            return delta;
        }
        let at = if input.timestamp.0.is_zero() {
            let latest = self.pending.back().map(|warp| warp.at);
            self.pending.clear();
            latest
        } else {
            self.pending
                .pop_front_if(|warp| warp.completed <= input.timestamp)
                .map(|warp| warp.at)
        };
        let raw = input.raw;
        if matches!(input.motion, PortalMotion::Relative(_)) {
            self.origin = Origin::Device(raw);
            return delta;
        }

        let previous = core::mem::replace(&mut self.origin, Origin::Quartz(raw));
        let from = (raw.0 - delta.0, raw.1 - delta.1);
        let since = |base: Point| (raw.0 - base.0, raw.1 - base.1);
        if input.kind == PortalEventKind::Drag(0) {
            // Quartz rounds deltas but retains fractional locations. Native
            // window tracking starts at the hardware point, even during click slop.
            if window_drag && let Origin::Quartz(old) | Origin::Device(old) = previous {
                let hardware = at.unwrap_or(old);
                if close_pt(from, old, 0.5) || close_pt(from, hardware, 0.5) {
                    return since(hardware);
                }
            }
            if (window_drag || mode == MotionMode::Relative)
                && self.pending.is_empty()
                && !whole_point(raw)
                && close_pt(from, target, 0.5)
            {
                return since(target);
            }
        }
        if mode != MotionMode::Relative {
            return delta;
        }
        match previous {
            Origin::Quartz(old) | Origin::Warped(old) | Origin::Reposted { old, .. }
                if stationary =>
            {
                self.origin = Origin::Reposted { old, at: raw };
                delta
            }
            // Quartz can include a correction even after reversing past it.
            Origin::Quartz(old) | Origin::Device(old)
                if close_pt(from, old, ABSOLUTE_TOLERANCE) =>
            {
                at.map_or(delta, since)
            }
            Origin::Warped(old) if whole_point(raw) => (
                after_warp(raw.0 - old.0, delta.0),
                after_warp(raw.1 - old.1, delta.1),
            ),
            Origin::Reposted { old, at }
                if close_pt(from, old, ABSOLUTE_TOLERANCE)
                    && dist_sq(raw, at) < dist_sq(raw, old) =>
            {
                since(at)
            }
            _ => delta,
        }
    }
}

pub(super) fn whole_point((x, y): Point) -> bool {
    x.fract() == 0. && y.fract() == 0.
}

// Quartz can round a reversal after a warp one point towards zero.
fn after_warp(observed: f64, reported: f64) -> f64 {
    if reported * observed > 0. && (observed.abs() - reported.abs() - 1.).abs() < f64::EPSILON {
        observed
    } else {
        reported
    }
}
