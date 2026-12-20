//! AppKit can leave the system cursor at the arrow over a background
//! window, even when the view receives mouse-entered notifications.
use super::Desired;
use crate::mac::{
    ax::{self, CursorHint, CursorRegion},
    cg, input,
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, GlobalQueueIdentifier};
use std::cell::RefCell;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    desired: Desired,
    seed: i32,
    activation: u64,
}

#[derive(Default)]
struct Hover {
    sample: Option<Sample>,
    pending: bool,
    checked: Option<Instant>,
    region: Option<CursorRegion>,
}

impl Hover {
    fn observe(&mut self, sample: Sample, tick: bool, now: Instant) -> bool {
        if self.sample != Some(sample) {
            let same_control = self.sample.is_some_and(|prev| {
                prev.desired.visit == sample.desired.visit
                    && prev.seed == sample.seed
                    && prev.activation == sample.activation
            }) && self
                .region
                .and_then(|r| r.bounds)
                .zip(sample.desired.hover)
                .is_some_and(|(bounds, at)| bounds.contains(at));
            self.sample = (tick || same_control).then_some(sample);
            if !same_control {
                self.checked = None;
                self.region = None;
            }
            return false;
        }
        if !tick
            || self.pending
            || sample.desired.hover.is_none()
            || self
                .checked
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(500))
        {
            return false;
        }
        self.pending = true;
        true
    }

    fn complete(&mut self, sample: Sample, region: Option<CursorRegion>) {
        self.pending = false;
        if self.sample == Some(sample) {
            self.checked = Some(Instant::now());
            self.region = region;
        }
    }
}

thread_local! {
    static HOVER: RefCell<Hover> = RefCell::new(Hover::default());
}

pub(super) fn hint(desired: Desired, seed: i32, tick: bool) -> Option<CursorHint> {
    let sample = Sample {
        desired,
        seed,
        activation: input::activations(),
    };
    let (check, region) =
        HOVER.with_borrow_mut(|h| (h.observe(sample, tick, Instant::now()), h.region));
    if check {
        DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::Default,
        ))
        .exec_async(move || {
            let result = if super::DESIRED.lock().latest == Some(desired) {
                desired
                    .hover
                    .and_then(|at| background_shape(desired.visit, at, region))
            } else {
                region
            };
            DispatchQueue::main().exec_async(move || {
                HOVER.with_borrow_mut(|h| h.complete(sample, result));
            });
        });
    }
    region.map(|r| r.shape)
}

fn background_shape(
    visit: u64,
    at: (f64, f64),
    previous: Option<CursorRegion>,
) -> Option<CursorRegion> {
    let display = super::super::portal::active_display()?;
    if cg::window_display_role(display) != crate::model::DisplayRole::Agent
        || !cg::display_bounds(display).contains(at)
    {
        return None;
    }
    let window = cg::listed(cg::hit_window_at(at)?)?;
    let pid = window.pid;
    if pid <= 0 || pid == crate::num::own_pid() {
        return None;
    }
    let background = pid != input::front()?;
    let Ok(hit) = ax::pointer_hit(pid, at) else {
        return previous.filter(|_| background);
    };
    let region = match &hit {
        ax::PointerHit::Control(region) if background => *region,
        _ => None,
    };
    super::super::portal::sample_hit(visit, window, at, hit);
    region
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_moves_keep_the_shape_only_inside_the_confirmed_control() {
        let mut hover = Hover::default();
        let now = Instant::now();
        let sample = |x| Sample {
            desired: Desired {
                at: (x, 25.),
                visit: 1,
                hover: Some((2. * x, 50.)),
            },
            seed: 42,
            activation: 1,
        };
        let region = CursorRegion {
            shape: CursorHint::Text,
            bounds: Some(crate::model::Rect::new(40., 40., 10., 20.)),
        };
        hover.observe(sample(21.), true, now);
        assert!(hover.observe(sample(21.), true, now));
        hover.complete(sample(21.), Some(region));
        for x in [21.5, 22., 21., 24.99] {
            assert!(!hover.observe(sample(x), false, now));
            assert!(!hover.observe(sample(x), true, now));
            assert_eq!(hover.region, Some(region));
            assert!(!hover.observe(sample(x), true, now));
        }
        assert!(hover.observe(sample(24.99), true, now + Duration::from_secs(1)));
        assert!(!hover.observe(sample(25.), true, now));
        hover.complete(sample(24.99), Some(region));
        assert_eq!(hover.region, None);
    }

    #[test]
    fn probe_only_on_settle_and_drop_stale_answers() {
        let mut hover = Hover::default();
        let now = Instant::now();
        let desired = Desired {
            at: (20., 30.),
            visit: 3,
            hover: Some((1440., 300.)),
        };
        let first = Sample {
            desired,
            seed: 1,
            activation: 1,
        };
        for next in [
            Sample {
                activation: 2,
                ..first
            },
            Sample { seed: 2, ..first },
            Sample {
                desired: Desired {
                    visit: 4,
                    ..desired
                },
                ..first
            },
            Sample {
                desired: Desired {
                    hover: None,
                    ..desired
                },
                ..first
            },
        ] {
            assert!(!hover.observe(first, false, now));
            assert!(!hover.observe(first, true, now));
            assert!(hover.observe(first, true, now));
            assert!(!hover.observe(next, true, now));
            hover.complete(
                first,
                Some(CursorRegion {
                    shape: CursorHint::Text,
                    bounds: None,
                }),
            );
            assert_eq!(hover.region, None);
        }
        assert!(!hover.observe(first, false, now));
        assert!(!hover.observe(first, true, now));
        assert!(hover.observe(first, true, now));
        assert!(!hover.observe(first, true, now));
        hover.complete(
            first,
            Some(CursorRegion {
                shape: CursorHint::Link,
                bounds: None,
            }),
        );
        assert!(!hover.observe(first, true, now));
        assert_eq!(hover.region.map(|r| r.shape), Some(CursorHint::Link));
    }
}
