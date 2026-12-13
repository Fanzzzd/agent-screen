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
//!
//! `WindowServer` may turn the tap off before the tap's thread hears of it,
//! and then the token stays the same until it does. So a check vouches only
//! for input up to the moment it began: an event since then counts as the
//! user's unless it was one of Agent Screen's posts (`idle_since_check`).

use crate::ime::resolve_user_idle;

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

/// The latest finished check. Checks run on several threads and may finish
/// out of order: each takes a number as it begins, and an answer older than
/// the one kept is dropped, so an early "enabled" never overwrites a later
/// "disabled".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Health<T> {
    seq: u64,
    check: Option<Check<T>>,
}

impl<T> Health<T> {
    pub const fn new() -> Self {
        Self {
            seq: 0,
            check: None,
        }
    }

    /// Keep the answer of check `seq` (numbered from 1), `None` when the tap
    /// was off or the token moved, unless a later check already answered.
    pub fn record(&mut self, seq: u64, check: Option<Check<T>>) {
        if seq > self.seq {
            self.seq = seq;
            self.check = check;
        }
    }

    pub fn check(&self) -> Option<&Check<T>> {
        self.check.as_ref()
    }
}

impl<T> Default for Health<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `check` vouches that the tap is live for `current` at `now_us`.
pub fn vouches<T: PartialEq>(check: Option<&Check<T>>, current: &T, now_us: u64) -> bool {
    check.is_some_and(|c| c.token == *current && now_us.saturating_sub(c.at_us) <= MAX_AGE_US)
}

/// The user's idle seconds from the observer's `tapped` idle, vouched by a
/// check `check_age_secs` old. An HID event since the check (the timer reads
/// `raw_hid_secs`) the tap may have missed: it counts as the user's unless
/// `recent_posts` say Agent Screen posted it.
pub fn idle_since_check(
    tapped: f64,
    check_age_secs: f64,
    raw_hid_secs: f64,
    recent_posts: &[(f64, f64)],
) -> f64 {
    if raw_hid_secs < check_age_secs {
        resolve_user_idle(raw_hid_secs, Some(tapped), recent_posts)
    } else {
        tapped
    }
}

/// What a grant may do with a snapshot taken off the main thread: the
/// user's front saved, then a live check of the tap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snapshot {
    /// The check found the observer watching, still vouches for that span,
    /// and the observer saw no user event since the snapshot began.
    Holds,
    /// The tap was off, or its span ended since: no real input.
    Unwatched,
    /// The user's input since the snapshot began may have moved their
    /// front: take it again.
    Touched,
}

/// Judge a grant's snapshot: `checked`, the live check's token; `vouched`,
/// the token the latest check vouches for now; `seq_before` and `seq_now`,
/// the observer's count of the user's events when the snapshot began and now.
pub fn snapshot_holds<T: PartialEq>(
    checked: Option<&T>,
    vouched: Option<&T>,
    seq_before: u64,
    seq_now: u64,
) -> Snapshot {
    if checked.is_none() || checked != vouched {
        Snapshot::Unwatched
    } else if seq_now != seq_before {
        Snapshot::Touched
    } else {
        Snapshot::Holds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 0.001;

    fn check(token: u64, at_us: u64) -> Check<u64> {
        Check { token, at_us }
    }

    #[test]
    fn a_fresh_check_of_the_same_token_vouches() {
        let c = check(3, 10_000_000);
        assert!(vouches(Some(&c), &3, 10_000_000));
        assert!(vouches(Some(&c), &3, 10_000_000 + MAX_AGE_US));
    }

    #[test]
    fn no_check_vouches_for_nothing() {
        assert!(!vouches::<u64>(None, &3, 10_000_000));
    }

    #[test]
    fn a_new_token_needs_a_new_check() {
        // The tap went down and came back after the check: its token moved.
        let c = check(3, 10_000_000);
        assert!(!vouches(Some(&c), &5, 10_000_100));
    }

    #[test]
    fn an_old_check_stops_vouching() {
        // WindowServer stalled the checking thread past the limit.
        let c = check(3, 10_000_000);
        assert!(!vouches(Some(&c), &3, 10_000_001 + MAX_AGE_US));
    }

    #[test]
    fn a_check_from_the_reader_s_future_still_vouches() {
        // The check began after the reader read its clock.
        let c = check(3, 10_000_500);
        assert!(vouches(Some(&c), &3, 10_000_000));
    }

    #[test]
    fn an_earlier_check_finishing_late_never_overwrites_a_later_one() {
        // Check 1 began while the tap was on; check 2 began later, found it
        // off, and finished first.
        let mut health = Health::new();
        health.record(2, None);
        health.record(1, Some(check(3, 10_000_000)));
        assert_eq!(health.check(), None);
        health.record(3, Some(check(3, 10_500_000)));
        assert_eq!(health.check(), Some(&check(3, 10_500_000)));
        health.record(3, None);
        assert_eq!(health.check(), Some(&check(3, 10_500_000)));
    }

    #[test]
    fn input_before_the_check_is_the_observer_s_to_judge() {
        // The last HID event (an Agent Screen post) came before the check.
        let idle = idle_since_check(4.0, 0.2, 0.5, &[]);
        assert!((idle - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_user_event_after_the_check_counts_though_the_tap_missed_it() {
        // WindowServer turned the tap off after the check; the user moved
        // the mouse 50 ms ago and the observer never saw it.
        let idle = idle_since_check(4.0, 0.2, 50.0 * MS, &[]);
        assert!((idle - 50.0 * MS).abs() < 1e-9);
    }

    #[test]
    fn agent_screen_s_post_after_the_check_does_not_count() {
        // Agent Screen posted 50 ms ago, after 4 s of the user's idle.
        let idle = idle_since_check(4.05, 0.2, 50.0 * MS, &[(50.0 * MS, 4.0)]);
        assert!((idle - 4.05).abs() < 1e-9);
    }

    #[test]
    fn a_missed_user_event_survives_a_post_right_after_it() {
        // The tap missed the user's move 30 ms ago; Agent Screen posts now.
        // The idle stored for the post is the move's, not the observer's 4 s.
        let before_post = idle_since_check(4.0, 0.2, 30.0 * MS, &[]);
        assert!((before_post - 30.0 * MS).abs() < 1e-9);
        // 10 ms later the timer reads the post: idle runs on from the move.
        let idle = idle_since_check(4.01, 0.21, 10.0 * MS, &[(10.0 * MS, before_post)]);
        assert!((idle - 40.0 * MS).abs() < 1e-9);
    }

    #[test]
    fn a_grant_snapshot_holds_only_while_watched_and_untouched() {
        assert_eq!(snapshot_holds(Some(&3), Some(&3), 7, 7), Snapshot::Holds);
        // The check found the tap off.
        assert_eq!(snapshot_holds::<u64>(None, None, 7, 7), Snapshot::Unwatched);
        // A later check found it off, or the span ended since.
        assert_eq!(snapshot_holds(Some(&3), None, 7, 7), Snapshot::Unwatched);
        assert_eq!(
            snapshot_holds(Some(&3), Some(&5), 7, 7),
            Snapshot::Unwatched
        );
        // The user switched windows while the front was saved.
        assert_eq!(snapshot_holds(Some(&3), Some(&3), 7, 9), Snapshot::Touched);
    }
}
