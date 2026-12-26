//! Window snapshotting and Accessibility shift execution for `Core::repark`.

use crate::mac::{ax, display, windows};
use crate::model::DisplayId;
use agent_screen_model::arrangement::{
    ShiftExecutionCheck, ShiftOwnerKind, ShiftPassKind, should_execute_shift,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::time::{Duration, Instant};

/// Window frames and online display geometry captured immediately before a
/// display configuration moves Agent Displays (#785).
pub(crate) struct PreMoveSnapshot {
    /// When window frames were captured before the display move (used for
    /// `user_acted_since` so user input during the move aborts pulling an
    /// unrecorded window from a User Display).
    pub(super) captured_at: Instant,
    /// When the display change finished and handed this snapshot to `Core`
    /// (used for `PRE_MOVE_MAX_AGE` expiry so slow `arrange`/`tuck_away` calls
    /// do not consume the retry window).
    pub(super) recorded_at: Instant,
    /// All online `(display_id, bounds)` at snapshot time (user displays,
    /// Agent Displays, spares, and retiring displays).
    pub(super) displays: Vec<(DisplayId, crate::model::Rect)>,
    /// Non-virtual display bounds at snapshot time.
    pub(super) stationary: Vec<crate::model::Rect>,
    pub(super) windows: FxHashMap<u32, (i32, crate::model::Rect)>,
}

pub(super) const PRE_MOVE_MAX_AGE: Duration = Duration::from_secs(8);

pub(super) fn snapshot_before_move(virtual_ids: &[DisplayId]) -> PreMoveSnapshot {
    let online = crate::mac::cg::active_displays();
    let displays: Vec<(DisplayId, crate::model::Rect)> = online
        .iter()
        .map(|&id| (id, crate::mac::cg::display_bounds(id)))
        .collect();
    let stationary = displays
        .iter()
        .filter(|(id, _)| !virtual_ids.contains(id))
        .map(|&(_, rect)| rect)
        .collect();
    let windows = windows::all()
        .into_iter()
        .map(|w| (w.target.window_id, (w.target.pid, w.bounds)))
        .collect();
    let now = Instant::now();
    PreMoveSnapshot {
        captured_at: now,
        recorded_at: now,
        displays,
        stationary,
        windows,
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShiftGuard {
    pub(super) owner: Option<(DisplayId, u64, u64, Option<u64>)>,
    pub(super) reopen_token: Option<u64>,
    /// Where the window was when this pass sampled it.
    pub(super) from: Option<crate::model::Rect>,
    /// Display rect the window is moving from.
    pub(super) old_rect: crate::model::Rect,
    /// Destination display rect after the move.
    pub(super) display_rect: crate::model::Rect,
    /// True for an active display move pass (not a delayed retry).
    pub(super) allow_bounce: bool,
    /// Timestamp of the pre-move snapshot (or pass start), used to abort
    /// pulling an unrecorded window from a User Display if the user acted on
    /// its app since.
    pub(super) captured_at: Option<Instant>,
}

pub(super) async fn sample_for_shifts(
    recorded: Vec<(DisplayId, crate::model::Rect)>,
    pre_displays: Vec<(DisplayId, crate::model::Rect)>,
    virtual_ids: Vec<DisplayId>,
    has_retries: bool,
) -> (
    Vec<(DisplayId, crate::model::Rect)>,
    Vec<crate::model::Rect>,
    Vec<crate::model::Rect>,
    Vec<windows::Window>,
) {
    let (settled_rects, stationary, user_areas, any_moved) = display::configure(move || {
        let online = crate::mac::cg::active_displays();
        let mut settled_rects = Vec::new();
        let mut any_moved = false;
        for &(id, old) in &recorded {
            if display::is_tucked(id, &virtual_ids) {
                let now = crate::mac::cg::display_bounds(id);
                if now.width > 0.0 {
                    let moved_from_parked =
                        (now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5;
                    let moved_from_pre = pre_displays.iter().any(|&(did, pre)| {
                        did == id && ((now.x - pre.x).abs() > 0.5 || (now.y - pre.y).abs() > 0.5)
                    });
                    if moved_from_parked || moved_from_pre {
                        any_moved = true;
                    }
                }
                settled_rects.push((id, now));
            }
        }
        let stationary: Vec<crate::model::Rect> = online
            .iter()
            .copied()
            .filter(|d| !recorded.iter().any(|(rid, _)| rid == d))
            .map(crate::mac::cg::display_bounds)
            .collect();
        let user_areas: Vec<crate::model::Rect> = online
            .into_iter()
            .filter(|&d| {
                !virtual_ids.contains(&d)
                    && !crate::mac::cg::is_agent_screen(d)
                    && !crate::mac::cg::is_closet(d)
            })
            .map(crate::mac::cg::display_bounds)
            .collect();
        (settled_rects, stationary, user_areas, any_moved)
    })
    .await;
    let raw_windows = if any_moved || has_retries {
        windows::all()
    } else {
        Vec::new()
    };
    (settled_rects, stationary, user_areas, raw_windows)
}

/// Move one window to `next` in its move lane, after rechecking that the
/// move still stands: a Keep commit, Take Back, newly claimed owner, `left`
/// mark, or user interaction on a User Display is never undone (#413, #785).
/// A skipped write counts as done, and its pending retry drops.
pub(super) fn shift_window(
    target: crate::model::WindowTarget,
    next: crate::model::Rect,
    guard: ShiftGuard,
    user_areas: &[crate::model::Rect],
    failed_frames: &mut FxHashMap<u32, crate::model::Rect>,
) -> Result<(), ax::ReparkMoveError> {
    // Serialize repark writes in the per-window move lane and revalidate
    // before every AX write, retries included.
    windows::in_window_lane(target.window_id, || {
        let still_valid = || {
            !windows::is_users(target.window_id)
                && match guard.owner {
                    Some((owner_id, lt, ser, ho)) => {
                        windows::has_record_serial(owner_id, lt, target.window_id, ser, ho)
                    }
                    None => windows::recorded_owner(target.window_id).is_none(),
                }
                && guard
                    .reopen_token
                    .is_none_or(|t| super::super::hooks::reopened_can_return(target, t))
        };
        if !still_valid() {
            return Ok(());
        }
        let Some(live) = windows::find(target.window_id) else {
            return Ok(());
        };
        let live_on_users = user_areas.iter().any(|r| r.contains(live.bounds.mid()));
        let from_on_users = guard
            .from
            .is_some_and(|from| user_areas.iter().any(|r| r.contains(from.mid())));
        let still_on_old = live.bounds.intersects(&guard.old_rect) && !live_on_users;
        let reopened_user_took = live_on_users
            && !still_on_old
            && guard
                .reopen_token
                .is_some_and(|tok| super::super::hooks::reopened_user_took_for(target, Some(tok)));
        let owner_kind = match guard.owner {
            Some((owner_id, _, _, _)) => ShiftOwnerKind::Recorded {
                marked_left: windows::is_record_left(owner_id, target.window_id),
            },
            None => ShiftOwnerKind::Unrecorded {
                user_acted_since_capture: live_on_users
                    && guard
                        .captured_at
                        .is_none_or(|since| crate::mac::catch::user_acted_since(target.pid, since)),
            },
        };
        let pass = if guard.allow_bounce {
            ShiftPassKind::ActiveMove
        } else {
            ShiftPassKind::Retry { from_on_users }
        };
        let check = ShiftExecutionCheck {
            live: live.bounds,
            from: guard.from,
            old_rect: guard.old_rect,
            next,
            display_rect: guard.display_rect,
            pass,
            owner: owner_kind,
            live_on_users,
            reopened_user_took,
        };
        if !should_execute_shift(check) {
            return Ok(());
        }
        let still_valid_with_left = || {
            still_valid()
                && guard.owner.is_none_or(|(owner_id, _, _, _)| {
                    still_on_old || !windows::is_record_left(owner_id, target.window_id)
                })
        };
        if !still_valid_with_left() {
            return Ok(());
        }
        let result = ax::set_frame_repark_if(target, next, 0.25, still_valid_with_left);
        if result.is_err() {
            // Re-read the live frame after a failed AX write so a partial move
            // (e.g. position succeeded, size timed out) stays retryable.
            let after = windows::find(target.window_id).map_or(live.bounds, |w| w.bounds);
            failed_frames.insert(target.window_id, after);
        }
        result
    })
}

/// Execute planned repark window shifts under a total pass time budget (`M3`,
/// `L2`). Stops sending further AX writes to a `pid` in this pass after its
/// first `ReparkMoveError::TimedOut`, and returns every unshifted target so
/// `ReparkState` retries it on a later pass.
pub(in crate::core) fn execute_repark_writes(
    shifts: &[(crate::model::WindowTarget, crate::model::Rect)],
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut write_one: impl FnMut(
        crate::model::WindowTarget,
        crate::model::Rect,
    ) -> Result<(), ax::ReparkMoveError>,
) -> Vec<crate::model::WindowTarget> {
    let mut timed_out_pids = FxHashSet::default();
    let mut failed = Vec::new();
    for (idx, &(target, next)) in shifts.iter().enumerate() {
        if elapsed() >= budget {
            failed.extend(shifts[idx..].iter().map(|&(t, _)| t));
            break;
        }
        if timed_out_pids.contains(&target.pid) {
            failed.push(target);
            continue;
        }
        match write_one(target, next) {
            Ok(()) => {}
            Err(ax::ReparkMoveError::TimedOut) => {
                timed_out_pids.insert(target.pid);
                failed.push(target);
            }
            Err(ax::ReparkMoveError::Failed) => {
                failed.push(target);
            }
        }
    }
    failed
}
