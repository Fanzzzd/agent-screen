//! Randomized state-machine property tests for `crates/model` safety invariants.
//!
//! Covers the five highest-risk domain protocols:
//! - ADR 0004 / 0027 Takeover Done Signal & resume guard (`takeover_end::Watch`)
//! - ADR 0013 / 0025 Input Queue exclusivity & Protected App gating (`input_queue::Queue`)
//! - ADR 0030 Window Turn availability & waiter lifecycle (`window_turn`)
//! - ADR 0007 New Window ownership & multi-launch marks (`new_window`)
//! - ADR 0017 Held Window transfer rollback & word-boundary matching (`held`)

mod algorithms;
mod takeover_and_queue;
mod windows_and_turns;

use std::time::Instant;

#[expect(
    clippy::disallowed_methods,
    reason = "Instant has no public constructor; property tests anchor on one arbitrary epoch"
)]
pub(crate) fn epoch() -> Instant {
    Instant::now()
}
