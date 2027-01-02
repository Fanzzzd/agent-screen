//! Which spare displays to reuse, keep or retire so `WindowServer` unit numbers
//! stay contiguous from the bottom up.
//!
//! `WindowServer` assigns a new `CGVirtualDisplay` the unit number
//! `base + active_virtual_count` rather than filling a gap below an online
//! virtual display. Releasing a spare with unit 8 while unit 9 stays online
//! makes every later display creation collide with unit 9 ("unit twin"),
//! forcing a throwaway filler display and extra `WindowServer` reconfigurations.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

/// Facts about one spare display, gathered on the caller's side.
#[derive(Clone, Copy, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts gathered about one spare display"
)]
pub struct SpareInfo {
    pub size: (f64, f64),
    pub unit: Option<u32>,
    pub expired: bool,
    pub has_windows: bool,
    /// True when a window's center or majority area physically covers this
    /// spare even though `has_windows` is false (for example a window recorded
    /// on another live display whose shift has not completed yet). Blocks
    /// handing the spare out in [`pick_spare`] without causing [`keep_spares`]
    /// to release and recreate spares on idle tidy ticks (`M1`).
    pub physically_covered: bool,
    /// True when this spare sits on the old side after the user changed
    /// the side Agent Displays park on while something there is busy
    /// (`arrangement::OldSide::frozen`). It is no spare until then:
    /// [`keep_spares`] keeps it, [`pick_spare`] and [`retire_instead`]
    /// never take it, and it counts toward neither `ready` nor
    /// `max_spares` (ADR 0026).
    pub frozen: bool,
}

impl SpareInfo {
    /// Whether a new session may take this spare.
    fn free(&self) -> bool {
        !self.has_windows && !self.physically_covered && !self.frozen
    }
}

/// How many spares the idle tidy makes ready, and how many that a session
/// could take it then keeps past `SPARE_LIFE` (`keep_spares`).
///
/// Within an hour of the last use, two are ready, so that several sessions
/// in a row add no display. Each one costs `WindowServer` about 90 MB, more
/// on a Retina screen, so after that hour, and for an app no agent used yet,
/// one stays for a day: the next task takes it rather than adding a display
/// while the user works.
///
/// `used` is the time since a display was last taken on, `running` since the
/// app started.
pub fn standing(used: Option<Duration>, running: Duration, max_spares: usize) -> (usize, usize) {
    const HOUR: Duration = Duration::from_hours(1);
    const DAY: Duration = Duration::from_hours(24);
    match used {
        Some(used) if used < HOUR => (2, max_spares),
        _ if used.unwrap_or(running) < DAY => (1, 1),
        _ => (0, 0),
    }
}

/// How many of `spares` count as spares: all but the frozen ones.
pub fn pool(spares: &[SpareInfo]) -> usize {
    spares.iter().filter(|s| !s.frozen).count()
}

/// Whether `window_bounds` physically covers `spare_area`: either its center
/// lies on `spare_area`, or more than half of the window's area sits on
/// `spare_area`. A narrow overhang from a window on an adjacent display does
/// not count (`M1`).
pub fn window_covers_spare(window_bounds: &Rect, spare_area: &Rect) -> bool {
    if spare_area.contains(window_bounds.mid()) {
        return true;
    }
    let ix0 = window_bounds.x.max(spare_area.x);
    let iy0 = window_bounds.y.max(spare_area.y);
    let ix1 = window_bounds.max_x().min(spare_area.max_x());
    let iy1 = window_bounds.max_y().min(spare_area.max_y());
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    let total = (window_bounds.width * window_bounds.height).max(0.0);
    total > 0.0 && inter > 0.5 * total
}

fn unit_key(unit: Option<u32>, index: usize) -> (u32, usize) {
    (unit.unwrap_or(u32::MAX), index)
}

/// Index of the windowless spare to reuse for `wanted`: a matching size with
/// the lowest unit number, or when none matches `wanted`, the windowless spare
/// with the lowest unit number overall so the caller can resize it. A spare
/// holding a stray window or physically covered by another display's window is
/// never handed to a new session, nor is a `frozen` one.
pub fn pick_spare(spares: &[SpareInfo], wanted: (f64, f64)) -> Option<usize> {
    spares
        .iter()
        .enumerate()
        .filter(|(_, s)| s.free() && s.size == wanted)
        .min_by_key(|&(i, s)| unit_key(s.unit, i))
        .or_else(|| {
            spares
                .iter()
                .enumerate()
                .filter(|(_, s)| s.free())
                .min_by_key(|&(i, s)| unit_key(s.unit, i))
        })
        .map(|(i, _)| i)
}

/// When `spares` is full (`pool(spares) >= max_spares`) and an empty display
/// with `incoming_unit` ends, return the index of a windowless spare with a
/// higher unit number to retire in its place so the lower unit stays in the
/// pool.
pub fn retire_instead(
    spares: &[SpareInfo],
    max_spares: usize,
    incoming_unit: Option<u32>,
) -> Option<usize> {
    if pool(spares) < max_spares {
        return None;
    }
    let incoming = incoming_unit?;
    spares
        .iter()
        .enumerate()
        .filter(|(_, s)| s.free() && s.unit.is_none_or(|u| u > incoming))
        .max_by_key(|&(i, s)| unit_key(s.unit, i))
        .map(|(i, _)| i)
}

/// Which spares stay in the pool (`true`) vs release (`false`) during idle
/// tidy, after the caller has attempted to move any stray windows off spares
/// back to the user's screen.
///
/// - Any spare that still holds an unrecorded/stray window (`has_windows`)
///   releases so `WindowServer` moves the stuck window onto the user's screen
///   instead of hiding it on an invisible spare forever.
/// - `physically_covered` spares (covered by another live display's recorded
///   window) stay in the pool rather than releasing onto the user's screen or
///   triggering 15-second remake churn (`M1`).
/// - A `frozen` spare stays, expired or not, and counts toward no
///   `max_spares` (`arrangement::OldSide`).
/// - Unexpired windowless spares stay.
/// - Expired windowless spares stay until `usable` of those kept could go to
///   a session, up to `max_spares`, preferring the lowest unit numbers so higher units
///   release from the top down. Each release is a display reconfiguration
///   that Universal Control recomputes and sends to a linked Mac, and the
///   pool remade a released spare within 30 minutes after 8 of 15 releases
///   (displays.log, 2026-12-03/04): a spare an ended display left goes to
///   the next session instead.
/// - Within `max_spares`, an expired spare whose unit lies below an online
///   live display or kept spare stays rather than opening a unit gap below it.
pub fn keep_spares(
    spares: &[SpareInfo],
    usable: usize,
    max_spares: usize,
    live_units: &[u32],
) -> Vec<bool> {
    let mut keep: Vec<bool> = spares
        .iter()
        .map(|s| s.frozen || (!s.has_windows && s.physically_covered))
        .collect();
    let mut kept_count = (0..spares.len())
        .filter(|&i| keep[i] && !spares[i].frozen)
        .count();

    // Unexpired windowless spares stay up to `max_spares`, preferring the
    // lowest unit numbers so overflow after an old side thaws releases from
    // the top down.
    let mut fresh_low_first: Vec<usize> = (0..spares.len())
        .filter(|&i| !keep[i] && !spares[i].has_windows && !spares[i].expired)
        .collect();
    fresh_low_first.sort_by_key(|&i| unit_key(spares[i].unit, i));
    for &i in &fresh_low_first {
        if kept_count >= max_spares {
            break;
        }
        keep[i] = true;
        kept_count += 1;
    }

    let mut expired_low_first: Vec<usize> = (0..spares.len())
        .filter(|&i| !keep[i] && !spares[i].has_windows && spares[i].expired)
        .collect();
    expired_low_first.sort_by_key(|&i| unit_key(spares[i].unit, i));

    let fresh = (0..spares.len())
        .filter(|&i| keep[i] && spares[i].free())
        .count();
    let room = max_spares.saturating_sub(kept_count);
    for &i in expired_low_first
        .iter()
        .take(usable.saturating_sub(fresh).min(room))
    {
        keep[i] = true;
        kept_count += 1;
    }

    // Recompute highest active unit as low-unit spares below it are retained.
    loop {
        if kept_count >= max_spares {
            break;
        }
        let highest = live_units
            .iter()
            .copied()
            .chain(
                spares
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| keep[i])
                    .filter_map(|(_, s)| s.unit),
            )
            .max();
        let Some(highest) = highest else {
            break;
        };
        let Some(&next) = expired_low_first
            .iter()
            .find(|&&i| !keep[i] && spares[i].unit.is_some_and(|u| u < highest))
        else {
            break;
        };
        keep[next] = true;
        kept_count += 1;
    }

    keep
}

/// Whether the idle tidy may release or make displays now. It asks before
/// its window probe and again after it, since the user may come back, an
/// app may start or the screen may lock meanwhile (#123, #423, #505). Each
/// display added or removed stops every window on the Mac from drawing for
/// a moment, so only while the user has been away for `idle_needed_secs`.
/// `awake_and_unlocked` asks `WindowServer`, so it runs last, only when the
/// rest allow.
pub fn tidy_may_change(
    idle_secs: f64,
    idle_needed_secs: f64,
    launching: bool,
    real_input_busy: bool,
    awake_and_unlocked: impl FnOnce() -> bool,
) -> bool {
    idle_secs >= idle_needed_secs && !launching && !real_input_busy && awake_and_unlocked()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: (f64, f64) = (1280.0, 800.0);
    const WIDE: (f64, f64) = (1728.0, 1117.0);

    fn spare(unit: u32, expired: bool) -> SpareInfo {
        SpareInfo {
            size: DEFAULT,
            unit: Some(unit),
            expired,
            has_windows: false,
            physically_covered: false,
            frozen: false,
        }
    }

    fn wide(mut s: SpareInfo) -> SpareInfo {
        s.size = WIDE;
        s
    }

    fn windowed(mut s: SpareInfo) -> SpareInfo {
        s.has_windows = true;
        s
    }

    fn frozen(mut s: SpareInfo) -> SpareInfo {
        s.frozen = true;
        s
    }

    #[test]
    fn pick_spare_prefers_matching_size_with_lowest_unit_then_lowest_unit_to_resize() {
        let spares = [spare(9, false), spare(8, false), wide(spare(7, false))];
        assert_eq!(pick_spare(&spares, DEFAULT), Some(1));
        assert_eq!(pick_spare(&spares, WIDE), Some(2));
        assert_eq!(pick_spare(&spares, (1024.0, 768.0)), Some(2));
    }

    #[test]
    fn tidy_keeps_lowest_units_and_never_opens_a_gap_below_a_live_display() {
        // Reproduction of displays.log unit-twin chain: spares at unit 8 and
        // unit 9 both aged past SPARE_LIFE while READY = 1; keeping unit 9 and
        // releasing unit 8 made every later create collide with unit 9.
        let spares = [spare(8, true), spare(9, true)];
        assert_eq!(keep_spares(&spares, 1, 1, &[]), vec![true, false]);

        // Even when cold (warm = false), an expired spare at unit 8 stays
        // while a live display at unit 9 is online, whereas unit 10 above it
        // releases.
        let spares_around_live = [spare(8, true), spare(10, true)];
        assert_eq!(
            keep_spares(&spares_around_live, 0, 3, &[9]),
            vec![true, false]
        );
    }

    #[test]
    fn spares_holding_stray_windows_are_never_reused_and_release_if_stuck() {
        let spares = [windowed(spare(7, false)), wide(spare(9, false))];
        // Unit 7 matches DEFAULT and has the lower unit, yet holds a window:
        // pick_spare skips it and chooses unit 9 instead; when all spares hold
        // windows, pick_spare returns None so no session inherits the window.
        assert_eq!(pick_spare(&spares, DEFAULT), Some(1));
        assert_eq!(pick_spare(&spares[..1], DEFAULT), None);

        // If a window refused to move off a spare during stray return, tidy
        // releases that spare (even unexpired or below a live unit) so macOS
        // brings the window back onto the user's screen.
        assert_eq!(keep_spares(&spares, 3, 3, &[10]), vec![false, true]);
        assert_eq!(retire_instead(&spares, 2, Some(8)), Some(1));
    }

    fn frozen_and_free() -> [SpareInfo; 2] {
        // Unit 7 is frozen on the old side after a change of side; unit 9
        // is free on the new side.
        [frozen(spare(7, true)), wide(spare(9, true))]
    }

    #[test]
    fn a_frozen_spare_is_never_handed_out_and_never_released() {
        let spares = frozen_and_free();
        // A matching size and a lower unit, yet the session gets unit 9.
        assert_eq!(pick_spare(&spares, DEFAULT), Some(1));
        assert_eq!(pick_spare(&spares[..1], DEFAULT), None);
        // Expired and cold: the frozen one stays, the free spare goes.
        assert_eq!(keep_spares(&spares, 0, 3, &[]), vec![true, false]);
        assert_eq!(keep_spares(&spares[..1], 0, 0, &[]), vec![true]);
        // A stray window that tidy couldn't move doesn't release it either.
        let stuck = windowed(spares[0]);
        assert_eq!(keep_spares(&[stuck], 0, 0, &[]), vec![true]);
        assert_eq!(pick_spare(&[stuck], DEFAULT), None);
        // Never retired in favor of an ending display either.
        assert_eq!(retire_instead(&spares[..1], 0, Some(3)), None);
    }

    #[test]
    fn a_frozen_spare_counts_toward_no_spare_target() {
        let spares = frozen_and_free();
        assert_eq!(pool(&spares), 1);
        // Warm, room for one spare: the frozen one leaves it to unit 9.
        // Counting the frozen one would release unit 9 and make a new
        // spare on the next tidy.
        assert_eq!(keep_spares(&spares, 1, 1, &[]), vec![true, true]);
        assert_eq!(keep_spares(&spares, 3, 3, &[]), vec![true, true]);
        // The pool is not full with only the frozen spare in it.
        assert_eq!(retire_instead(&spares[..1], 1, Some(3)), None);
        assert_eq!(retire_instead(&spares, 1, Some(3)), Some(1));
    }

    #[test]
    fn one_spare_stays_ready_for_a_day_after_the_last_use_or_the_start() {
        let (minute, hours) = (Duration::from_mins(1), Duration::from_hours);
        assert_eq!(standing(None, minute, 3), (1, 1));
        assert_eq!(standing(Some(minute), hours(90), 3), (2, 3));
        assert_eq!(standing(Some(hours(1)), hours(90), 3), (1, 1));
        assert_eq!(standing(Some(hours(23)), hours(90), 3), (1, 1));
        assert_eq!(standing(Some(hours(24)), hours(90), 3), (0, 0));
        assert_eq!(standing(None, hours(24), 3), (0, 0));
    }

    #[test]
    fn one_usable_spare_stays_beside_those_kept_for_another_reason() {
        // Of expired spares, the lowest unit.
        let spares = [8, 7, 9].map(|u| spare(u, true));
        assert_eq!(keep_spares(&spares, 1, 3, &[]), vec![false, true, false]);
        // None below a live display goes, as that opens a unit gap.
        let below = [spare(7, true), spare(8, true)];
        assert_eq!(keep_spares(&below, 1, 3, &[9]), vec![true, true]);
        let mixed = [spare(7, true), spare(8, false)];
        assert_eq!(keep_spares(&mixed, 1, 3, &[9]), vec![true, true]);
        // No session can take a covered one.
        let mut covered = spare(7, true);
        covered.physically_covered = true;
        let beside = [covered, spare(8, true), spare(9, true)];
        assert_eq!(keep_spares(&beside, 1, 3, &[]), vec![true, true, false]);
        // A fresh one is the usable one.
        let after = [spare(7, false), spare(8, true)];
        assert_eq!(keep_spares(&after, 1, 3, &[]), vec![true, false]);
    }

    #[test]
    fn warm_spares_never_expire_so_tidy_makes_no_display_change() {
        // Two spares the pool made and a third an ended display left, all
        // past SPARE_LIFE, a display used within the hour: an hour of tidy
        // ticks releases nothing, so nothing is remade when the next
        // session takes one.
        let spares = [7, 8, 9].map(|u| spare(u, true));
        for _ in 0..240 {
            assert_eq!(keep_spares(&spares, 3, 3, &[6]), vec![true; 3]);
        }
        assert_eq!(pool(&spares), 3);
    }

    #[test]
    fn warm_spares_past_the_cap_release_from_the_top_unit() {
        let spares = [9, 7, 8, 10].map(|u| spare(u, true));
        assert_eq!(
            keep_spares(&spares, 3, 3, &[]),
            vec![true, true, true, false]
        );
    }

    #[test]
    fn fresh_spares_past_the_cap_release_from_the_top_unit_after_thaw() {
        // Fresh spares from both sides after an old side thaws still respect
        // max_spares, releasing highest units first.
        let spares = [9, 7, 8, 10].map(|u| spare(u, false));
        assert_eq!(
            keep_spares(&spares, 3, 3, &[]),
            vec![true, true, true, false]
        );
        assert_eq!(
            keep_spares(&spares, 0, 3, &[]),
            vec![true, true, true, false]
        );
    }

    #[test]
    fn cold_expired_spares_release_and_fresh_ones_stay() {
        // A day after the last use: expired spares go, one made within SPARE_LIFE
        // stays until it expires too. (An expired spare below a kept one
        // stays, so no unit gap opens.)
        let spares = [spare(7, false), spare(8, true)];
        assert_eq!(keep_spares(&spares, 0, 3, &[]), vec![true, false]);
        let below = [spare(7, true), spare(8, false)];
        assert_eq!(keep_spares(&below, 0, 3, &[]), vec![true, true]);
        let spares = [spare(7, true), spare(8, true)];
        assert_eq!(keep_spares(&spares, 0, 3, &[]), vec![false, false]);
    }

    #[test]
    fn a_warm_spare_with_a_stuck_window_still_releases() {
        let spares = [windowed(spare(7, false)), spare(8, true)];
        assert_eq!(keep_spares(&spares, 3, 3, &[]), vec![false, true]);
    }

    #[test]
    fn the_tidy_changes_displays_only_while_the_user_is_away() {
        assert!(tidy_may_change(60.0, 60.0, false, false, || true));
        // The user came back during the probe.
        assert!(!tidy_may_change(0.5, 60.0, false, false, || true));
        assert!(!tidy_may_change(60.0, 60.0, true, false, || true));
        assert!(!tidy_may_change(60.0, 60.0, false, true, || panic!("busy")));
        assert!(!tidy_may_change(60.0, 60.0, false, false, || false));
        // WindowServer is asked only when nothing else stops the tidy.
        let mut asked = false;
        assert!(!tidy_may_change(1.0, 60.0, false, false, || {
            asked = true;
            true
        }));
        assert!(!asked);
    }
}
