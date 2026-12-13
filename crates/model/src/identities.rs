//! Which display identities ColorSync reclaim keeps, and how instances
//! wait for each other around it (ADR 0009).
//!
//! Every instance reclaims records of displays not connected, keeping the
//! identities in the machine's `identities` record. An identity is held
//! from before its display comes online until it is saved there, and
//! reclaim runs only while no instance holds one: otherwise one instance
//! could read the record while another's write still waits, after that
//! display has gone (#489).

use std::time::Duration;

/// Serial slots whose identities reclaim keeps, per instance: a record
/// macOS makes anew has all 39 names. Each display size keeps one of the
/// first `SIZE_SLOTS` (`model::SerialSizes`); the rest go to displays held
/// at once past those.
pub const KEPT_SLOTS: u32 = 16;

/// Whether reclaim keeps the identity of a display in `slot` (from 1), so
/// its identity is held until saved.
pub fn kept(slot: u32) -> bool {
    (1..=KEPT_SLOTS).contains(&slot)
}

/// How long reclaim waits for this instance's queued identities, then for
/// other instances' holds, before it skips this run.
pub const RECLAIM_WAIT: Duration = Duration::from_secs(10);

/// A helper run that takes longer is killed. A run takes a second or two.
pub const RUN_LIMIT: Duration = Duration::from_secs(60);

/// How long an agent's new display waits for a reclaim that runs now:
/// longer than a run keeps holds back, so it is refused only when that
/// reclaim's process hangs.
pub const HOLD_WAIT: Duration = Duration::from_secs(RUN_LIMIT.as_secs() + 5);

/// How long a display the user asked for waits: a run takes a second or
/// two, and the user hears why within moments of the click otherwise.
pub const USER_HOLD_WAIT: Duration = Duration::from_secs(5);

/// A spare made while the user is away doesn't wait: the idle and launch
/// checks that let it be made would be stale after a wait. The next tidy
/// tries again.
pub const SPARE_HOLD_WAIT: Duration = Duration::ZERO;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_one_to_sixteen_are_kept() {
        assert!(!kept(0));
        assert!((1..=16).all(kept));
        assert!(!kept(17));
        // Every size slot is kept.
        assert!((1..=crate::model::SIZE_SLOTS).all(kept));
    }

    #[test]
    fn a_hold_outwaits_a_whole_reclaim_run() {
        assert!(HOLD_WAIT > RUN_LIMIT);
        assert!(SPARE_HOLD_WAIT.is_zero() && USER_HOLD_WAIT < HOLD_WAIT);
    }
}
