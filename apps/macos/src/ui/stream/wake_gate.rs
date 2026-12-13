//! Rate-limits main-thread wakeups for new frames of an Agent Display, always ending a burst with one trailing wake.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WakeAction {
    /// No UI subscriber is listening (`u64::MAX`).
    Suppress,
    /// Wake the UI immediately.
    WakeNow,
    /// A wake ran within `min_ns`; arm one trailing wake after `delay` with
    /// generation `generation` so the last frame of a burst is never left stale.
    ScheduleTrailing { delay: Duration, generation: u64 },
    /// A trailing wake is already armed for at least this soon.
    AlreadyScheduled,
}

#[derive(Default)]
struct WakeGateState {
    last_wake: Option<Instant>,
    trailing_due: Option<Instant>,
    trailing_gen: u64,
}

/// Rate-limits UI main-thread wakeups while guaranteeing a trailing wake after
/// any throttled burst so Peek, card thumbnails, and warm previews never stay
/// stuck on a stale frame.
#[derive(Default)]
pub(super) struct UiWakeGate(Mutex<WakeGateState>);

impl UiWakeGate {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn on_frame(&self, min_ns: u64, now: Instant) -> WakeAction {
        if min_ns == u64::MAX {
            return WakeAction::Suppress;
        }
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if min_ns == 0 {
            state.trailing_gen = state.trailing_gen.wrapping_add(1);
            state.trailing_due = None;
            state.last_wake = Some(now);
            return WakeAction::WakeNow;
        }
        let min = Duration::from_nanos(min_ns);
        if let Some(prev) = state.last_wake {
            let elapsed = now.saturating_duration_since(prev);
            if elapsed < min {
                let due = prev + min;
                if state.trailing_due.is_none_or(|existing| due < existing) {
                    state.trailing_gen = state.trailing_gen.wrapping_add(1);
                    let generation = state.trailing_gen;
                    state.trailing_due = Some(due);
                    return WakeAction::ScheduleTrailing {
                        delay: min.saturating_sub(elapsed),
                        generation,
                    };
                }
                return WakeAction::AlreadyScheduled;
            }
        }
        state.trailing_gen = state.trailing_gen.wrapping_add(1);
        state.trailing_due = None;
        state.last_wake = Some(now);
        WakeAction::WakeNow
    }

    pub(super) fn finish_trailing(&self, generation: u64, min_ns: u64, now: Instant) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.trailing_gen != generation || state.trailing_due.is_none() {
            return false;
        }
        state.trailing_due = None;
        if min_ns == u64::MAX {
            return false;
        }
        state.last_wake = Some(now);
        true
    }
}
