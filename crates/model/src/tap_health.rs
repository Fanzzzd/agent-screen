//! Whether an event tap is live, read without asking `WindowServer`.
//!
//! `CGEventTapIsEnabled` is a synchronous `WindowServer` call, and one blocked
//! Agent Screen's main thread for 377 ms while `WindowServer` was busy. A
//! thread of its own asks instead, every `CHECK_EVERY_MS`, and keeps the
//! answer as a `Check`: the observer's token that stayed the same across a
//! call that said enabled, and when the call began. A reader on any thread
//! trusts the tap while its current token is that one and the check is at
//! most `MAX_AGE_US` old. A disable, recovery or debug outage changes the
//! token, so no check made before it vouches for the tap after it.

/// How often the tap's own thread asks `WindowServer`, in ms.
pub const CHECK_EVERY_MS: u64 = 250;

/// How old a check may be and still vouch for the tap, in µs. A
/// `WindowServer` stall longer than this leaves readers without a check, and
/// they act as if the tap were down, as when it isn't watching.
pub const MAX_AGE_US: u64 = 1_000_000;

/// One answer from `WindowServer` that the tap was enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Check<T> {
    /// The observer's token, the same before and after the call.
    pub token: T,
    /// When the call began, in µs on the reader's clock.
    pub at_us: u64,
}

/// Whether `check` vouches that the tap is live for `current` at `now_us`.
pub fn vouches<T: PartialEq>(check: Option<&Check<T>>, current: &T, now_us: u64) -> bool {
    check.is_some_and(|c| c.token == *current && now_us.saturating_sub(c.at_us) <= MAX_AGE_US)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_check_of_the_same_token_vouches() {
        let check = Check {
            token: 3,
            at_us: 10_000_000,
        };
        assert!(vouches(Some(&check), &3, 10_000_000));
        assert!(vouches(Some(&check), &3, 10_000_000 + MAX_AGE_US));
    }

    #[test]
    fn no_check_vouches_for_nothing() {
        assert!(!vouches::<u64>(None, &3, 10_000_000));
    }

    #[test]
    fn a_new_token_needs_a_new_check() {
        // The tap went down and came back after the check: its token moved.
        let check = Check {
            token: 3,
            at_us: 10_000_000,
        };
        assert!(!vouches(Some(&check), &5, 10_000_100));
    }

    #[test]
    fn an_old_check_stops_vouching() {
        // WindowServer stalled the checking thread past the limit.
        let check = Check {
            token: 3,
            at_us: 10_000_000,
        };
        assert!(!vouches(Some(&check), &3, 10_000_001 + MAX_AGE_US));
    }

    #[test]
    fn a_check_from_the_reader_s_future_still_vouches() {
        // The check began after the reader read its clock.
        let check = Check {
            token: 3,
            at_us: 10_000_500,
        };
        assert!(vouches(Some(&check), &3, 10_000_000));
    }
}
