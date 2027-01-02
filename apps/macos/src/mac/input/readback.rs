use crate::mac::ax::{MIN_READ_TIMEOUT, StringRead};
use agent_screen_model::typing::{READ_EVERY_MS, Readback, readback};
use std::time::Duration;

pub(super) const READBACK_DEADLINE: Duration = Duration::from_secs(5);
pub(super) const READBACK_SLICE: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadbackOutcome {
    Landed,
    Unconfirmed,
    Dropped(String),
    Unverified,
    Stopped,
}

pub(super) fn wait_readback_with(
    text: &str,
    before: &str,
    mut stopped: impl FnMut() -> bool,
    mut elapsed: impl FnMut() -> Duration,
    mut read_with_budget: impl FnMut(Duration) -> StringRead,
    mut sleep: impl FnMut(Duration),
) -> ReadbackOutcome {
    let deadline = elapsed() + READBACK_DEADLINE;
    let step = Duration::from_millis(READ_EVERY_MS);
    let mut shown = before.to_string();
    let mut still = 0;
    let mut last_unreadable = false;
    for _ in 0..200 {
        if stopped() {
            return ReadbackOutcome::Stopped;
        }
        let Some(remaining) = deadline.checked_sub(elapsed()) else {
            break;
        };
        if remaining < MIN_READ_TIMEOUT {
            break;
        }
        let budget = remaining.min(READBACK_SLICE);
        let read = read_with_budget(budget);
        if stopped() {
            return ReadbackOutcome::Stopped;
        }
        match read {
            StringRead::Text(value) => {
                last_unreadable = false;
                still = if value == shown { still + 1 } else { 0 };
                shown = value;
                match readback(text, before, &shown, still) {
                    Readback::Landed => return ReadbackOutcome::Landed,
                    Readback::Unconfirmed => return ReadbackOutcome::Unconfirmed,
                    Readback::Dropped => return ReadbackOutcome::Dropped(shown),
                    Readback::Wait => {}
                }
            }
            StringRead::NoValue | StringRead::Unavailable => {
                last_unreadable = true;
                still = 0;
            }
        }
        let remaining = deadline.saturating_sub(elapsed());
        if remaining < MIN_READ_TIMEOUT {
            break;
        }
        sleep(step.min(remaining));
    }
    if stopped() {
        return ReadbackOutcome::Stopped;
    }
    if last_unreadable {
        ReadbackOutcome::Unverified
    } else {
        ReadbackOutcome::Unconfirmed
    }
}
