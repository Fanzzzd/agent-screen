use super::{
    ABSOLUTE_TOLERANCE, ActivePortal, DragTiming, ENTRY_WARP_GRACE, MotionMode, Point,
    PortalEventKind, PortalInput, PortalMotion, PortalStep, Stamp, ViewerPortal, close_pt, dist_sq,
};
use alloc::collections::VecDeque;
use core::cmp::Ordering;

/// Direction only. The operating system applies its own speed curve to device counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceDirection(Ordering, Ordering);

impl DeviceDirection {
    pub(super) fn from_counts((x, y): Point) -> Option<Self> {
        if !super::is_finite_point((x, y)) {
            return None;
        }
        Some(Self(x.partial_cmp(&0.)?, y.partial_cmp(&0.)?))
    }

    fn is_zero(self) -> bool {
        self == Self(Ordering::Equal, Ordering::Equal)
    }

    fn agrees(self, raw: Point, origin: Point) -> bool {
        let axis = |d: f64, direction| match direction {
            Ordering::Less => d < 0.,
            Ordering::Greater => d > 0.,
            Ordering::Equal => d.abs() < 1.,
        };
        axis(raw.0 - origin.0, self.0) && axis(raw.1 - origin.1, self.1)
    }
}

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
            active.history.corrected(self.input.raw, at, completed);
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
                PortalMotion::Quartz(_) | PortalMotion::QuartzDirected { .. } => {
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
    /// Where the hardware was before the first correction since the last move.
    /// Quartz can measure the first move after a click from here, even when
    /// the click's drags already reported the corrected location.
    uncorrected: Option<Point>,
    device_observed: bool,
}

impl MotionHistory {
    pub(super) fn new(target: Point, completed: Stamp) -> Self {
        Self {
            origin: Origin::Entry { target, completed },
            pending: VecDeque::new(),
            uncorrected: None,
            device_observed: false,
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

    fn corrected(&mut self, raw: Point, at: Point, completed: Stamp) {
        self.origin = Origin::Quartz(raw);
        self.uncorrected.get_or_insert(raw);
        self.pending.push_back(Correction { completed, at });
    }

    pub(super) fn travel(
        &mut self,
        input: PortalInput,
        mode: MotionMode,
        target: Point,
        window_drag: bool,
        on_agent: bool,
    ) -> Point {
        if input.kind == PortalEventKind::Down(0) {
            self.device_observed = matches!(self.origin, Origin::Device(_));
        }
        let raw = input.raw;
        let delta = input.motion.delta();
        let stationary = input.kind == PortalEventKind::Move && delta == (0., 0.);
        let ready = self
            .pending
            .partition_point(|warp| warp.completed <= input.timestamp);
        if !on_agent
            || !input.kind.moves_pointer()
            || mode == MotionMode::Absolute
            || (stationary
                && !self.pending.is_empty()
                && matches!(
                    input.motion,
                    PortalMotion::Quartz(_) | PortalMotion::QuartzDirected { .. }
                ))
        {
            // Stationary reposts and button events leave the last hardware correction in effect.
            self.pending.drain(..ready.saturating_sub(1));
            return (0., 0.);
        }
        let from = (raw.0 - delta.0, raw.1 - delta.1);
        let timed = if input.timestamp.0.is_zero() {
            self.pending.len()
        } else {
            ready
        };
        let previous = core::mem::replace(&mut self.origin, Origin::Quartz(raw));
        let since = |base: Point| (raw.0 - base.0, raw.1 - base.1);
        let drag = input.kind == PortalEventKind::Drag(0);
        if drag
            && let PortalMotion::QuartzDirected {
                direction, timing, ..
            } = input.motion
        {
            self.device_observed |= !direction.is_zero();
            if window_drag
                && let Origin::Quartz(old) | Origin::Device(old) = previous
                && let Some(origin) = self.drag_origin(raw, from, old, direction, timing, timed)
            {
                return since(origin);
            }
        }
        let arrived = match previous {
            Origin::Quartz(old) | Origin::Device(old)
                if !window_drag
                    && !matches!(input.motion, PortalMotion::Relative(_))
                    && mode == MotionMode::Relative
                    && close_pt(from, old, ABSOLUTE_TOLERANCE) =>
            {
                self.arrived(raw, old, input.motion, timed)
            }
            _ => timed,
        };
        let at = self.consume(arrived);
        let uncorrected = if input.kind == PortalEventKind::Move && !stationary {
            self.uncorrected.take()
        } else {
            self.uncorrected
        };
        if matches!(input.motion, PortalMotion::Relative(_)) {
            self.device_observed = true;
            self.origin = Origin::Device(raw);
            return delta;
        }
        if drag {
            if window_drag && let Origin::Quartz(old) | Origin::Device(old) = previous {
                let origin = at.unwrap_or(old);
                if close_pt(from, old, 0.5) || close_pt(from, origin, 0.5) {
                    return since(origin);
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
            Origin::Quartz(here) | Origin::Device(here) | Origin::Reposted { at: here, .. }
                if uncorrected.is_some_and(|base| {
                    close_pt(from, base, ABSOLUTE_TOLERANCE)
                        && dist_sq(raw, here) < dist_sq(raw, base)
                }) =>
            {
                since(at.unwrap_or(here))
            }
            _ => delta,
        }
    }

    fn consume(&mut self, n: usize) -> Option<Point> {
        self.pending.drain(..n).next_back().map(|warp| warp.at)
    }

    /// Count the corrections already in `raw`. `WindowServer` can stamp a packet
    /// before a correction and still locate it from there. A packet that was
    /// queued before the correction keeps its own travel from `old`.
    fn arrived(&self, raw: Point, old: Point, motion: PortalMotion, timed: usize) -> usize {
        let direction = match motion {
            PortalMotion::QuartzDirected {
                direction, timing, ..
            } if !direction.is_zero() => {
                let origin = timed.checked_sub(1).map_or(old, |i| self.pending[i].at);
                if timing == DragTiming::Single && direction.agrees(raw, origin) {
                    return timed;
                }
                Some(direction)
            }
            _ => None,
        };
        let includes = |at: Point| {
            let agrees = |base| direction.map(|d| d.agrees(raw, base));
            match (agrees(at), agrees(old)) {
                (Some(true), Some(false)) => true,
                (Some(false), Some(true)) => false,
                _ => dist_sq(raw, at) < dist_sq(raw, old),
            }
        };
        self.pending
            .iter()
            .rposition(|warp| includes(warp.at))
            .map_or(timed, |index| timed.max(index + 1))
    }

    // WindowServer can stamp a coalesced drag before a warp but report
    // a location measured from that warp. A queued drag can also predate
    // the warp entirely. Keep the accelerated distance in screen points.
    fn drag_origin(
        &mut self,
        raw: Point,
        from: Point,
        old: Point,
        direction: DeviceDirection,
        timing: DragTiming,
        timed: usize,
    ) -> Option<Point> {
        let agrees = |at| direction.agrees(raw, at);
        // Quartz reports zero counts both at rest and when the fields are
        // absent. A delta from the last raw point may include a warp.
        if !close_pt(from, old, 0.5) {
            let mut exact = self.pending.iter().enumerate().filter(|(_, warp)| {
                close_pt(from, warp.at, 0.5) && (direction.is_zero() || agrees(warp.at))
            });
            if let Some((index, _)) = exact.next()
                && exact.next().is_none()
            {
                return self.consume(index + 1);
            }
        }
        if !self.device_observed {
            // A coalesced location can already be at the correction even
            // when the timestamp predates it. A single packet stays queued.
            if timing == DragTiming::MayCoalesce
                && close_pt(from, old, 0.5)
                && let Some(index) = self.pending.iter().rposition(|warp| warp.at == raw)
                && index >= timed
            {
                return self.consume(index + 1);
            }
            return None;
        }
        let origin = self.consume(timed).unwrap_or(old);
        if timing == DragTiming::Single && agrees(origin) {
            return Some(origin);
        }
        if let Some(index) = self.pending.iter().rposition(|warp| agrees(warp.at)) {
            return self.consume(index + 1);
        }
        Some(if agrees(origin) || !agrees(old) {
            origin
        } else {
            old
        })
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
