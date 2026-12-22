use super::super::agent_keys::{
    READBACK_DEADLINE, READBACK_SLICE, ReadbackOutcome, wait_readback_with,
};
use crate::mac::ax::{MIN_READ_TIMEOUT, StringRead};
use std::cell::Cell;
use std::time::Duration;

#[test]
fn persistent_unreadable_readback_caps_each_read_and_total_wait_within_deadline() {
    for (initial_skew, read_cost) in [
        (Duration::ZERO, Duration::from_secs(1)),
        (Duration::from_millis(37), Duration::from_secs(1)),
        (Duration::ZERO, Duration::from_millis(60)),
    ] {
        let clock = Cell::new(initial_skew);
        let max_budget = Cell::new(Duration::ZERO);
        let outcome = wait_readback_with(
            "abc",
            "old",
            || false,
            || clock.get(),
            |budget| {
                assert!(budget >= MIN_READ_TIMEOUT);
                assert!(budget <= READBACK_SLICE);
                max_budget.set(max_budget.get().max(budget));
                // Hung AX query blocks up to the per-element timeout `budget`.
                clock.set(clock.get() + read_cost.min(budget));
                StringRead::Unavailable
            },
            |dt| clock.set(clock.get() + dt),
        );
        assert_eq!(outcome, ReadbackOutcome::Unverified);
        let total = clock.get().saturating_sub(initial_skew);
        assert!(
            total <= READBACK_DEADLINE,
            "elapsed {total:?} exceeded {READBACK_DEADLINE:?}"
        );
        assert_eq!(max_budget.get(), READBACK_SLICE);
    }
}

#[test]
fn transient_unreadable_readback_recovers_when_text_lands() {
    let clock = Cell::new(Duration::ZERO);
    let calls = Cell::new(0usize);
    let outcome = wait_readback_with(
        "abc",
        "old",
        || false,
        || clock.get(),
        |_| {
            let n = calls.get();
            calls.set(n + 1);
            if n < 2 {
                StringRead::Unavailable
            } else {
                StringRead::Text("oldabc".into())
            }
        },
        |dt| clock.set(clock.get() + dt),
    );
    assert_eq!(outcome, ReadbackOutcome::Landed);
    assert_eq!(calls.get(), 3);
}

#[test]
fn takeover_during_unreadable_readback_returns_stopped() {
    let clock = Cell::new(Duration::ZERO);
    let stopped = Cell::new(false);
    let outcome = wait_readback_with(
        "abc",
        "old",
        || stopped.get(),
        || clock.get(),
        |_| {
            stopped.set(true);
            StringRead::Unavailable
        },
        |dt| clock.set(clock.get() + dt),
    );
    assert_eq!(outcome, ReadbackOutcome::Stopped);
}
