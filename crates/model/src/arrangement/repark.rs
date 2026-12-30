use super::{Bounced, window_belongs_to_area};
use crate::model::{DisplayId, Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

pub type WindowShift = (WindowTarget, Rect);
pub type DisplayMove = (DisplayId, Rect, Rect);

pub const MAX_PENDING_SHIFT_FAILURES: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingShift {
    target: WindowTarget,
    display: DisplayId,
    failed_bounds: Rect,
    dest: Rect,
    failures: u32,
}

/// Serializes window-shift planning and tracks each adopted display's verified
/// `parked_rects` baseline with a monotonic generation counter (H1).
/// Overlapping `ScreensChanged` notifications coalesce into a single follow-up
/// pass (`rerun`) that starts only after in-flight AX moves finish, so
/// unrecorded windows never shift twice and stale runs cannot overwrite newer
/// baselines. Failed AX moves stay in `pending_shifts` (rebased across any
/// further display moves) while the window stays at its failed frame, and
/// expire after [`MAX_PENDING_SHIFT_FAILURES`] failures (`L1`, `L2`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReparkState {
    parked_rects: BTreeMap<DisplayId, Rect>,
    pending_shifts: BTreeMap<u32, PendingShift>,
    planned_in_pass: BTreeMap<u32, (DisplayId, Rect, Rect)>,
    in_flight: bool,
    rerun: bool,
    generation: u64,
}

impl ReparkState {
    pub fn note_adopted(&mut self, id: DisplayId, rect: Rect) {
        if rect.width > 0.0 && rect.height > 0.0 {
            self.parked_rects.insert(id, rect);
        }
    }

    pub fn remove_display(&mut self, id: DisplayId) {
        self.parked_rects.remove(&id);
        self.pending_shifts.retain(|_, ps| ps.display != id);
        self.planned_in_pass.retain(|_, (d, _, _)| *d != id);
    }

    #[cfg(test)]
    pub(super) fn parked_rect(&self, id: DisplayId) -> Option<Rect> {
        self.parked_rects.get(&id).copied()
    }

    /// Whether display `id`, at `now`, moved since its windows last followed it.
    pub fn has_moved(&self, id: DisplayId, now: &Rect) -> bool {
        self.parked_rects
            .get(&id)
            .is_some_and(|old| origin_moved(old, now))
    }

    pub fn has_pending_retries(&self, adopted: &[DisplayId]) -> bool {
        self.pending_shifts
            .values()
            .any(|ps| adopted.contains(&ps.display))
    }

    pub fn max_pending_failures(&self, adopted: &[DisplayId]) -> u32 {
        self.pending_shifts
            .values()
            .filter(|ps| adopted.contains(&ps.display))
            .map(|ps| ps.failures)
            .max()
            .unwrap_or(0)
    }

    /// Start a serialized shift pass for `adopted` displays. If a pass is
    /// already running, marks `rerun` and returns `None`.
    pub fn begin(&mut self, adopted: &[DisplayId]) -> Option<(u64, Vec<(DisplayId, Rect)>)> {
        if self.in_flight {
            self.rerun = true;
            return None;
        }
        self.in_flight = true;
        self.rerun = false;
        self.generation += 1;
        self.planned_in_pass.clear();
        let snapshot = adopted
            .iter()
            .filter_map(|&id| self.parked_rects.get(&id).copied().map(|r| (id, r)))
            .collect();
        Some((self.generation, snapshot))
    }

    /// Compute window shifts for `generation` from the current `parked_rects`
    /// baseline to `settled`, advancing `parked_rects` atomically so a later
    /// pass sees the updated origins, and including any previously failed
    /// shifts whose window has not yet reached its destination.
    pub fn plan_shifts(
        &mut self,
        generation: u64,
        adopted: &[DisplayId],
        settled: &[(DisplayId, Rect)],
        stationary: &[Rect],
        windows: &[(WindowTarget, Rect, Option<DisplayId>)],
    ) -> (Vec<WindowShift>, Vec<DisplayMove>) {
        if !self.in_flight || generation != self.generation {
            return (Vec::new(), Vec::new());
        }
        let mut moved = Vec::new();
        for &(id, now) in settled {
            if !adopted.contains(&id) || now.width <= 0.0 || now.height <= 0.0 {
                continue;
            }
            if let Some(&old) = self.parked_rects.get(&id) {
                moved.push((id, old, now));
            }
        }
        let active_moves: Vec<DisplayMove> = moved
            .iter()
            .copied()
            .filter(|(_, old, now)| origin_moved(old, now))
            .collect();

        // Rebase any pending failed shifts whose display moved again.
        for &(id, old, now) in &active_moves {
            for ps in self.pending_shifts.values_mut() {
                if ps.display == id {
                    ps.dest = carried(&ps.dest, &old, &now);
                }
            }
        }

        let owned_shifts = window_shifts_with_owner(&moved, stationary, windows);
        for &(id, now) in settled {
            if adopted.contains(&id) && now.width > 0.0 && now.height > 0.0 {
                self.parked_rects.insert(id, now);
            }
        }

        self.planned_in_pass.clear();
        let mut shifts = Vec::new();
        for (target, owner, dest) in owned_shifts {
            let cur_bounds = windows
                .iter()
                .find(|&&(t, _, _)| t == target)
                .map_or(dest, |&(_, b, _)| b);
            self.planned_in_pass
                .insert(target.window_id, (owner, cur_bounds, dest));
            shifts.push((target, dest));
        }

        // Retry previously failed shifts only while the window still sits at
        // the frame it had when the shift failed (neither moved by the user /
        // `place_window` since, nor already at `dest`, `L1`).
        self.pending_shifts.retain(|&wid, ps| {
            if !adopted.contains(&ps.display) {
                return false;
            }
            let Some(&(_, cur_bounds, rec_owner)) =
                windows.iter().find(|&&(t, _, _)| t.window_id == wid)
            else {
                return false;
            };
            if rec_owner.is_some_and(|o| o != ps.display) {
                return false;
            }
            let arrived =
                (cur_bounds.x - ps.dest.x).abs() <= 2.0 && (cur_bounds.y - ps.dest.y).abs() <= 2.0;
            !arrived && same_frame(&cur_bounds, &ps.failed_bounds)
        });
        for ps in self.pending_shifts.values() {
            if let alloc::collections::btree_map::Entry::Vacant(e) =
                self.planned_in_pass.entry(ps.target.window_id)
            {
                e.insert((ps.display, ps.failed_bounds, ps.dest));
                shifts.push((ps.target, ps.dest));
            }
        }

        (shifts, active_moves)
    }

    /// Add the put backs of `bounced` to `generation`'s pass, in place of any
    /// shift it planned for them. One that fails is retried as a shift is.
    pub fn plan_put_backs(&mut self, generation: u64, bounced: &[Bounced]) -> Vec<WindowShift> {
        if !self.in_flight || generation != self.generation {
            return Vec::new();
        }
        bounced
            .iter()
            .map(|b| {
                self.planned_in_pass
                    .insert(b.target.window_id, (b.display, b.from, b.dest));
                (b.target, b.dest)
            })
            .collect()
    }

    /// Whether a failed move of `window` waits for its retry.
    pub fn is_pending(&self, window: u32) -> bool {
        self.pending_shifts.contains_key(&window)
    }

    /// Complete `generation`, recording `failed` targets so the next pass
    /// retries them up to [`MAX_PENDING_SHIFT_FAILURES`] failures. Returns
    /// `(rerun, first_failures)` where `first_failures` lists targets failing
    /// for the first time.
    pub fn finish_with_failures(
        &mut self,
        generation: u64,
        failed: &[WindowTarget],
    ) -> (bool, Vec<WindowTarget>) {
        if !self.in_flight || generation != self.generation {
            return (false, Vec::new());
        }
        let planned = core::mem::take(&mut self.planned_in_pass);
        for &wid in planned.keys() {
            if !failed.iter().any(|t| t.window_id == wid) {
                self.pending_shifts.remove(&wid);
            }
        }
        let mut first_failures = Vec::new();
        for &target in failed {
            let wid = target.window_id;
            let resolved = planned.get(&wid).copied().or_else(|| {
                self.pending_shifts
                    .get(&wid)
                    .map(|ps| (ps.display, ps.failed_bounds, ps.dest))
            });
            let Some((display, failed_bounds, dest)) = resolved else {
                continue;
            };
            let prev = self.pending_shifts.get(&wid).map_or(0, |ps| ps.failures);
            let failures = prev.saturating_add(1);
            if failures >= MAX_PENDING_SHIFT_FAILURES {
                self.pending_shifts.remove(&wid);
                continue;
            }
            self.pending_shifts.insert(
                wid,
                PendingShift {
                    target,
                    display,
                    failed_bounds,
                    dest,
                    failures,
                },
            );
            if failures == 1 {
                first_failures.push(target);
            }
        }
        self.in_flight = false;
        (core::mem::take(&mut self.rerun), first_failures)
    }
}

fn origin_moved(old: &Rect, now: &Rect) -> bool {
    (now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5
}

/// Whether two samples of a window's frame are the same frame, within the
/// rounding AX and CoreGraphics differ by. A repark shift runs only while
/// the window is still at the frame its pass sampled (`L1`, #413).
pub fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= 2.0
        && (a.y - b.y).abs() <= 2.0
        && (a.width - b.width).abs() <= 4.0
        && (a.height - b.height).abs() <= 4.0
}

pub(super) fn window_shifts_with_owner(
    moved: &[(DisplayId, Rect, Rect)],
    stationary_areas: &[Rect],
    windows: &[(WindowTarget, Rect, Option<DisplayId>)],
) -> Vec<(WindowTarget, DisplayId, Rect)> {
    let active_moves: Vec<(DisplayId, Rect, Rect)> = moved
        .iter()
        .copied()
        .filter(|&(_, old, new)| new.width > 0.0 && new.height > 0.0 && origin_moved(&old, &new))
        .collect();
    if active_moves.is_empty() {
        return Vec::new();
    }
    let all_old: Vec<(Option<DisplayId>, Rect)> = moved
        .iter()
        .map(|&(id, old, _)| (Some(id), old))
        .chain(stationary_areas.iter().map(|&r| (None, r)))
        .collect();
    let mut shifts: Vec<(WindowTarget, DisplayId, Rect)> = Vec::new();
    for &(id, old, new) in &active_moves {
        let others: Vec<Rect> = all_old
            .iter()
            .filter(|&&(oid, _)| oid != Some(id))
            .map(|&(_, r)| r)
            .collect();
        for &(target, bounds, recorded_owner) in windows {
            if shifts.iter().any(|&(t, _, _)| t == target) {
                continue;
            }
            let belongs = match recorded_owner {
                Some(owner) => owner == id && bounds.intersects(&old),
                None => window_belongs_to_area(&bounds, &old, &others),
            };
            if belongs {
                shifts.push((target, id, carried(&bounds, &old, &new)));
            }
        }
    }
    shifts
}

/// Where a window at `frame` belongs once its display went from `old` to
/// `new`: the same place on it, kept inside only if the display's size changed.
pub(super) fn carried(frame: &Rect, old: &Rect, new: &Rect) -> Rect {
    let moved = frame.offset(new.x - old.x, new.y - old.y);
    let resized = (new.width - old.width).abs() > 0.5 || (new.height - old.height).abs() > 0.5;
    if resized {
        moved.kept_inside(new)
    } else {
        moved
    }
}
