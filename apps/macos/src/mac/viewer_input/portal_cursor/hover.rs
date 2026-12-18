//! AppKit can leave the system cursor at the arrow over a background
//! window, even when the view receives mouse-entered notifications.
use super::Desired;
use crate::mac::{
    ax::{self, CursorHint},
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
    shape: Option<CursorHint>,
}

impl Hover {
    fn observe(&mut self, sample: Sample, tick: bool, now: Instant) -> bool {
        if self.sample != Some(sample) {
            self.sample = tick.then_some(sample);
            self.checked = None;
            self.shape = None;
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

    fn complete(&mut self, sample: Sample, shape: Option<CursorHint>) {
        self.pending = false;
        if self.sample == Some(sample) {
            self.checked = Some(Instant::now());
            self.shape = shape;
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
    let (check, shape) =
        HOVER.with_borrow_mut(|h| (h.observe(sample, tick, Instant::now()), h.shape));
    if check {
        DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::Default,
        ))
        .exec_async(move || {
            let shape = desired
                .hover
                .filter(|_| super::DESIRED.lock().latest == Some(desired))
                .and_then(|at| background_shape(at, shape));
            DispatchQueue::main().exec_async(move || {
                HOVER.with_borrow_mut(|h| h.complete(sample, shape));
            });
        });
    }
    shape
}

fn background_shape(at: (f64, f64), previous: Option<CursorHint>) -> Option<CursorHint> {
    let display = super::super::portal::active_display()?;
    if cg::window_display_role(display) != crate::model::DisplayRole::Agent
        || !cg::display_bounds(display).contains(at)
    {
        return None;
    }
    let window = cg::hit_window_at(at)?;
    let pid = cg::listed(window)?.pid;
    if pid <= 0 || pid == crate::num::own_pid() || pid == input::front()? {
        return None;
    }
    ax::cursor_hint(pid, at).unwrap_or(previous)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            hover.complete(first, Some(CursorHint::Text));
            assert_eq!(hover.shape, None);
        }
        assert!(!hover.observe(first, false, now));
        assert!(!hover.observe(first, true, now));
        assert!(hover.observe(first, true, now));
        assert!(!hover.observe(first, true, now));
        hover.complete(first, Some(CursorHint::Link));
        assert!(!hover.observe(first, true, now));
        assert_eq!(hover.shape, Some(CursorHint::Link));
    }
}
