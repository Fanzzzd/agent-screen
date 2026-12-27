use super::{
    ABSOLUTE_TOLERANCE, ENTRY_WARP_GRACE, Point, PortalEventKind, PortalInput, PortalMotion, Stamp,
    close_pt, is_finite_point,
};
use alloc::collections::VecDeque;
use core::cmp::Ordering;

/// Direction only. The operating system applies its own speed curve to device counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceDirection(Ordering, Ordering);

impl DeviceDirection {
    /// Quartz reports zero counts both at rest and when the fields are absent.
    pub(super) fn from_counts(counts: Point) -> Option<Self> {
        let sign = |n: f64| n.partial_cmp(&0.);
        (is_finite_point(counts) && counts != (0., 0.))
            .then_some(Self(sign(counts.0)?, sign(counts.1)?))
    }

    /// Slow motion can round to no travel, so only a whole point the wrong way counts.
    fn opposes(self, travel: Point) -> bool {
        let axis = |d: f64, direction| match direction {
            Ordering::Less => d >= 1.,
            Ordering::Greater => d <= -1.,
            Ordering::Equal => d.abs() >= 1.,
        };
        axis(travel.0, self.0) || axis(travel.1, self.1)
    }
}

#[derive(Clone, Copy, Debug)]
struct Correction {
    to: Point,
    landed: Stamp,
}

/// Where the hardware pointer can be, which tells how far each packet moved it.
///
/// Agent Screen moves the pointer after some packets, and `WindowServer` keeps
/// delivering packets located before that correction. It can also stamp a
/// packet before the correction and locate it after. A packet's location is
/// where the pointer is, but its delta can start at any earlier location. So
/// travel is the distance from the place the packet left. The delta only
/// counts when it starts somewhere this trail doesn't know, or when the
/// screen's edge stopped the pointer.
///
/// Places are numbered in the order the pointer reaches them: `here`, each
/// correction, then a repost.
#[derive(Clone, Debug)]
pub(super) struct PointerTrail {
    /// Where the last packet left the pointer.
    here: Point,
    /// Corrections no packet has shown yet, oldest first.
    corrections: VecDeque<Correction>,
    /// A stationary event can name a place the pointer never went.
    reposted: Option<Point>,
    /// Where the pointer was before the first correction since the last move.
    /// Quartz can measure the next move from here.
    uncorrected: Option<Point>,
    /// When the entry warp landed, until a packet arrives from it.
    entered: Option<Stamp>,
    /// The device reports counts, so a packet without them is at rest.
    counted: bool,
}

impl PointerTrail {
    pub(super) fn new(target: Point, landed: Stamp) -> Self {
        Self {
            here: target,
            corrections: VecDeque::new(),
            reposted: None,
            uncorrected: None,
            entered: Some(landed),
            counted: false,
        }
    }

    pub(super) fn entry_completed(&mut self, time: Stamp) {
        self.entered = self.entered.map(|_| time);
    }

    pub(super) fn in_entry_grace(&self, time: Stamp) -> bool {
        self.entered
            .is_some_and(|entered| time.0 <= entered.0.saturating_add(ENTRY_WARP_GRACE))
    }

    pub(super) fn entry_target(&self) -> Option<Point> {
        self.entered.map(|_| self.here)
    }

    /// The pointer is at `at`, whatever led there.
    pub(super) fn restart(&mut self, at: Point) {
        self.leave(self.corrections.len(), at);
    }

    /// Agent Screen moved the pointer after this packet.
    pub(super) fn corrected(&mut self, input: PortalInput, to: Point, landed: Stamp) {
        self.uncorrected.get_or_insert(input.raw);
        if !input.kind.moves_pointer() {
            let shown = self.corrections.iter().rposition(|c| c.to == input.raw);
            self.leave(shown.map_or(0, |i| i + 1), input.raw);
        }
        self.corrections.push_back(Correction { to, landed });
    }

    /// The packet's travel in screen points.
    pub(super) fn travel(&mut self, input: PortalInput) -> Point {
        let delta = input.motion.delta();
        let is_move = input.kind == PortalEventKind::Move;
        if self.entered.take().is_some() && is_move {
            self.restart(input.raw);
            return delta;
        }
        let from = (input.raw.0 - delta.0, input.raw.1 - delta.1);
        let (place, travel) = match input.motion {
            PortalMotion::Quartz {
                direction: None, ..
            } if is_move && delta == (0., 0.) => {
                if self.corrections.is_empty() {
                    self.reposted = Some(input.raw);
                }
                return delta;
            }
            PortalMotion::Quartz { direction, .. } => {
                self.counted |= direction.is_some();
                let place = self.quartz_origin(input, from, direction);
                (place, self.quartz_travel(place, input.raw, from, delta))
            }
            PortalMotion::Relative(_) | PortalMotion::Absolute => {
                self.counted = true;
                (self.device_origin(input, from), delta)
            }
        };
        self.leave(place, input.raw);
        if is_move {
            self.uncorrected = None;
        }
        travel
    }

    fn places(&self) -> usize {
        1 + self.corrections.len() + usize::from(self.reposted.is_some())
    }

    fn place(&self, i: usize) -> Point {
        let Some(i) = i.checked_sub(1) else {
            return self.here;
        };
        let correction = self.corrections.get(i).map(|c| c.to);
        correction.or(self.reposted).unwrap_or(self.here)
    }

    fn leave(&mut self, place: usize, at: Point) {
        self.corrections.drain(..place.min(self.corrections.len()));
        self.reposted = None;
        self.here = at;
    }

    /// The last correction that had landed by `time`. Packets without a time
    /// follow every correction.
    fn landed(&self, time: Stamp) -> usize {
        if time.0.is_zero() {
            return self.corrections.len();
        }
        self.corrections.partition_point(|c| c.landed <= time)
    }

    /// A device's own delta excludes corrections, so it names the place it left.
    fn device_origin(&self, input: PortalInput, from: Point) -> usize {
        let landed = self.landed(input.timestamp);
        (landed..=self.corrections.len())
            .find(|&i| self.place(i) == from)
            .unwrap_or(landed)
    }

    /// The place with the least evidence against it, strongest first.
    fn quartz_origin(
        &self,
        input: PortalInput,
        from: Point,
        direction: Option<DeviceDirection>,
    ) -> usize {
        let landed = self.landed(input.timestamp);
        let travel = |i| travel(self.place(i), input.raw);
        let opposed = |i| direction.is_some_and(|d| d.opposes(travel(i)));
        let still = |i| travel(i).0.abs() < 1. && travel(i).1.abs() < 1.;
        let resting = self.counted && direction.is_none();
        // A delta that starts at a correction shows that the correction landed.
        let ambiguous = starts(from, self.here) || (direction.is_some() && self.starts_stale(from));
        let shown = |i| !ambiguous && starts(from, self.place(i));
        // Even slow motion moves the pointer by a fraction of a point.
        let unmoved = |i| direction.is_some() && travel(i) == (0., 0.) && i != landed;
        let against = |i| {
            (
                opposed(i),
                resting && !still(i),
                !shown(i),
                unmoved(i),
                i < landed,
            )
        };
        let length = |i| travel(i).0.hypot(travel(i).1);
        // Most packets leave the latest place, unless an earlier one is clearly nearer.
        (0..self.places())
            .rev()
            .reduce(|best, i| match against(i).cmp(&against(best)) {
                Ordering::Less => i,
                Ordering::Equal if length(i) + ABSOLUTE_TOLERANCE < length(best) => i,
                _ => best,
            })
            .unwrap_or(landed)
    }

    fn quartz_travel(&self, place: usize, raw: Point, from: Point, delta: Point) -> Point {
        let origin = self.place(place);
        let travel = travel(origin, raw);
        if self.starts_stale(from) {
            return travel;
        }
        let short = |travel: f64, delta: f64| delta.abs() - travel.abs() >= 1.;
        let stopped = short(travel.0, delta.0) || short(travel.1, delta.1);
        let measured = starts(from, origin) && (place == 0 || !starts(from, self.here));
        let known = (0..self.places()).any(|i| starts(from, self.place(i)));
        if !known || (measured && stopped) {
            return delta;
        }
        travel
    }

    fn starts_stale(&self, from: Point) -> bool {
        self.uncorrected.is_some_and(|at| starts(from, at))
    }
}

fn starts(from: Point, at: Point) -> bool {
    close_pt(from, at, ABSOLUTE_TOLERANCE)
}

fn travel(from: Point, to: Point) -> Point {
    (to.0 - from.0, to.1 - from.1)
}
