use super::window_belongs_to_area;
use crate::model::{DisplayId, Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

/// A planned Accessibility window move for a repark pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowShift {
    pub target: WindowTarget,
    pub next: Rect,
    /// Display rect the window is moving from (used to distinguish a window
    /// still sitting on its old display from one that bounced off it).
    pub old_rect: Rect,
    /// Destination display bounds after the move, so execution can skip if the
    /// window has already landed there.
    pub display_rect: Rect,
    /// True when planned from an active display move in this pass (not a
    /// delayed retry), so a mid-flight app bounce off `from` still moves to
    /// `next`.
    pub allow_bounce: bool,
}

/// One live window observed by a repark pass, with optional ownership and
/// pre-reconfiguration frame context.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSample {
    pub target: WindowTarget,
    /// Current live bounds observed after display reconfiguration.
    pub bounds: Rect,
    /// Active recorded Agent Display owner (`None` for unrecorded windows).
    pub recorded_owner: Option<DisplayId>,
    /// Whether a recorded owner may recover this window if its app bounced it
    /// off `old` during reconfiguration (`false` for ended/Review Displays or
    /// records marked `left` on their own).
    pub recover_if_bounced: bool,
    /// Bounds captured immediately before `tuck_away` / `arrange` moved the
    /// virtual displays, if available for this pass.
    pub pre_move_bounds: Option<Rect>,
}

/// Ownership context of a window being evaluated in `shift_window`.
#[derive(Clone, Copy, Debug)]
pub enum ShiftOwnerKind {
    Recorded { marked_left: bool },
    Unrecorded { user_acted_since_capture: bool },
}

/// Whether `shift_window` is executing an immediate active display move or a
/// delayed retry pass.
#[derive(Clone, Copy, Debug)]
pub enum ShiftPassKind {
    ActiveMove,
    Retry { from_on_users: bool },
}

/// Pure execution-time guard inputs for `shift_window` inside the per-window
/// move lane (#413, #785).
#[derive(Clone, Copy, Debug)]
pub struct ShiftExecutionCheck {
    pub live: Rect,
    pub from: Option<Rect>,
    pub old_rect: Rect,
    pub next: Rect,
    pub display_rect: Rect,
    pub pass: ShiftPassKind,
    pub owner: ShiftOwnerKind,
    pub live_on_users: bool,
    pub reopened_user_took: bool,
}

/// Decide whether a planned repark AX write should still run against `live`
/// bounds inside the per-window move lane (#413, #785).
pub fn should_execute_shift(c: ShiftExecutionCheck) -> bool {
    let allow_bounce = matches!(c.pass, ShiftPassKind::ActiveMove);
    // Skip if already at `next`, or if the app/macOS moved the window natively
    // onto its destination display (when `old` and `new` overlap, a partial
    // native move centered on `new` is treated as landed rather than risking
    // fighting the app).
    if same_frame(&c.live, &c.next)
        || (allow_bounce
            && c.display_rect.contains(c.live.mid())
            && c.from.is_some_and(|from| !same_frame(&c.live, &from)))
    {
        return false;
    }
    let still_on_old = c.live.intersects(&c.old_rect) && !c.live_on_users;
    // Reopened window that landed on a User Display after user interaction stays with the user.
    if c.live_on_users && !still_on_old && c.reopened_user_took {
        return false;
    }
    match c.owner {
        // Recorded window marked `left` on its own stays off-display once off `old`.
        ShiftOwnerKind::Recorded { marked_left: true } if !still_on_old => return false,
        // Unrecorded window on a User Display is never pulled back if the user
        // interacted with its app since the pre-move snapshot (active pass or retry).
        ShiftOwnerKind::Unrecorded {
            user_acted_since_capture: true,
        } if c.live_on_users => return false,
        _ => {}
    }
    let unrecorded = matches!(c.owner, ShiftOwnerKind::Unrecorded { .. });
    match c.pass {
        ShiftPassKind::ActiveMove => {
            // On an active move pass, an unrecorded window that moved away from
            // `from` is only shifted if it bounced onto a User Display, never if
            // it moved onto another Agent Display or elsewhere.
            !(unrecorded
                && c.from.is_none_or(|from| !same_frame(&c.live, &from))
                && !c.live_on_users)
        }
        ShiftPassKind::Retry { from_on_users } => {
            // Delayed retry: window must remain at its sampled frame, and an
            // unrecorded window that moved onto a User Display after sampling
            // stays there (#413).
            let moved_since = c.from.is_none_or(|from| !same_frame(&c.live, &from));
            let moved_to_users = unrecorded && !from_on_users && c.live_on_users;
            !moved_since && !moved_to_users
        }
    }
}

pub type DisplayMove = (DisplayId, Rect, Rect);

pub const MAX_PENDING_SHIFT_FAILURES: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingShift {
    target: WindowTarget,
    display: DisplayId,
    failed_bounds: Rect,
    old_rect: Rect,
    dest: Rect,
    display_rect: Rect,
    failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PlannedRecord {
    display: DisplayId,
    from: Rect,
    old_rect: Rect,
    dest: Rect,
    display_rect: Rect,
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
    planned_in_pass: BTreeMap<u32, PlannedRecord>,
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
        self.planned_in_pass.retain(|_, rec| rec.display != id);
    }

    pub fn has_parked_rect(&self, id: DisplayId) -> bool {
        self.parked_rects.contains_key(&id)
    }

    #[cfg(test)]
    pub(super) fn parked_rect(&self, id: DisplayId) -> Option<Rect> {
        self.parked_rects.get(&id).copied()
    }

    pub fn has_pending_retries(&self, adopted: &[DisplayId]) -> bool {
        self.pending_shifts
            .values()
            .any(|ps| adopted.contains(&ps.display))
    }

    pub fn is_pending_retry(&self, window_id: u32) -> bool {
        self.pending_shifts.contains_key(&window_id)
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
    ///
    /// `pre_displays` holds every online `(display_id, bounds)` captured right
    /// before `tuck_away` / `arrange` (empty when no pre-move snapshot exists),
    /// so pre-move ownership and offsets remain accurate even if macOS had
    /// already shifted a virtual display before `tuck_away` ran.
    pub fn plan_shifts(
        &mut self,
        generation: u64,
        adopted: &[DisplayId],
        settled: &[(DisplayId, Rect)],
        stationary: &[Rect],
        pre_displays: &[(DisplayId, Rect)],
        windows: &[WindowSample],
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
            .filter(|&(_, old, now)| (now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5)
            .collect();

        // Rebase any pending failed shifts whose display moved again.
        for &(id, old, now) in &active_moves {
            let resized =
                (now.width - old.width).abs() > 0.5 || (now.height - old.height).abs() > 0.5;
            for ps in self.pending_shifts.values_mut() {
                if ps.display == id {
                    let shifted = ps.dest.offset(now.x - old.x, now.y - old.y);
                    ps.dest = if resized {
                        shifted.kept_inside(&now)
                    } else {
                        shifted
                    };
                    ps.old_rect = old;
                    ps.display_rect = now;
                }
            }
        }

        let owned_shifts = window_shifts_with_owner(&moved, stationary, pre_displays, windows);
        for &(id, now) in settled {
            if adopted.contains(&id) && now.width > 0.0 && now.height > 0.0 {
                self.parked_rects.insert(id, now);
            }
        }

        self.planned_in_pass.clear();
        let mut shifts = Vec::new();
        for (target, owner, old_rect, dest, display_rect) in owned_shifts {
            let cur_bounds = windows
                .iter()
                .find(|w| w.target == target)
                .map_or(dest, |w| w.bounds);
            self.planned_in_pass.insert(
                target.window_id,
                PlannedRecord {
                    display: owner,
                    from: cur_bounds,
                    old_rect,
                    dest,
                    display_rect,
                },
            );
            shifts.push(WindowShift {
                target,
                next: dest,
                old_rect,
                display_rect,
                allow_bounce: true,
            });
        }

        // Retry previously failed shifts only while the window still sits at
        // the frame it had when the shift failed (neither moved by the user /
        // `place_window` since, nor already at `dest` in both origin and size, `L1`).
        self.pending_shifts.retain(|&wid, ps| {
            if !adopted.contains(&ps.display) {
                return false;
            }
            let Some(sample) = windows.iter().find(|w| w.target.window_id == wid) else {
                return false;
            };
            if sample.recorded_owner.is_some_and(|o| o != ps.display) {
                return false;
            }
            let arrived = same_frame(&sample.bounds, &ps.dest);
            !arrived && same_frame(&sample.bounds, &ps.failed_bounds)
        });
        for ps in self.pending_shifts.values() {
            if let alloc::collections::btree_map::Entry::Vacant(e) =
                self.planned_in_pass.entry(ps.target.window_id)
            {
                e.insert(PlannedRecord {
                    display: ps.display,
                    from: ps.failed_bounds,
                    old_rect: ps.old_rect,
                    dest: ps.dest,
                    display_rect: ps.display_rect,
                });
                shifts.push(WindowShift {
                    target: ps.target,
                    next: ps.dest,
                    old_rect: ps.old_rect,
                    display_rect: ps.display_rect,
                    allow_bounce: false,
                });
            }
        }

        (shifts, active_moves)
    }

    /// Complete `generation` when every planned shift succeeded.
    pub fn finish(&mut self, generation: u64) -> bool {
        self.finish_with_failures(generation, &[]).0
    }

    /// Complete `generation`, recording `failed` targets (with optional live
    /// frame observed after the failed AX write, updating `failed_bounds` if
    /// the window bounced mid-flight or partially applied position before
    /// timing out on size) so the next pass retries them up to
    /// [`MAX_PENDING_SHIFT_FAILURES`] failures. Returns `(rerun, first_failures)`.
    pub fn finish_with_failures(
        &mut self,
        generation: u64,
        failed: &[(WindowTarget, Option<Rect>)],
    ) -> (bool, Vec<WindowTarget>) {
        if !self.in_flight || generation != self.generation {
            return (false, Vec::new());
        }
        let planned = core::mem::take(&mut self.planned_in_pass);
        for &wid in planned.keys() {
            if !failed.iter().any(|(t, _)| t.window_id == wid) {
                self.pending_shifts.remove(&wid);
            }
        }
        let mut first_failures = Vec::new();
        for &(target, live_bounds) in failed {
            let wid = target.window_id;
            let resolved = planned.get(&wid).copied().or_else(|| {
                self.pending_shifts.get(&wid).map(|ps| PlannedRecord {
                    display: ps.display,
                    from: ps.failed_bounds,
                    old_rect: ps.old_rect,
                    dest: ps.dest,
                    display_rect: ps.display_rect,
                })
            });
            let Some(rec) = resolved else {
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
                    display: rec.display,
                    failed_bounds: live_bounds.unwrap_or(rec.from),
                    old_rect: rec.old_rect,
                    dest: rec.dest,
                    display_rect: rec.display_rect,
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

/// Whether two samples of a window's frame are the same frame, within the
/// rounding AX and CoreGraphics differ by. A repark shift runs only while
/// the window is still at the frame its pass sampled (`L1`, #413).
pub fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= 2.0
        && (a.y - b.y).abs() <= 2.0
        && (a.width - b.width).abs() <= 4.0
        && (a.height - b.height).abs() <= 4.0
}

fn origin_moved(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() > 0.5 || (a.y - b.y).abs() > 0.5
}

fn size_changed(a: Rect, b: Rect) -> bool {
    (a.width - b.width).abs() > 0.5 || (a.height - b.height).abs() > 0.5
}

fn shift_frame(bounds: Rect, reference: Rect, new: Rect, clamp: bool) -> Rect {
    let shifted = bounds.offset(new.x - reference.x, new.y - reference.y);
    if clamp {
        shifted.kept_inside(&new)
    } else {
        shifted
    }
}

struct PlannedDisplayMove {
    id: DisplayId,
    old: Rect,
    new: Rect,
    pre_old: Rect,
    /// True when `old == new` but `pre_old != new` (macOS shifted the display
    /// to an intermediate rect and `tuck_away` parked it back at `old`). Only
    /// windows that bounced off `new` are recovered; windows already on `new`
    /// stay untouched.
    round_trip: bool,
}

struct MoveContext<'a> {
    id: DisplayId,
    old: Rect,
    new: Rect,
    pre_old: Rect,
    round_trip: bool,
    stationary: &'a [Rect],
    others: &'a [Rect],
    pre_others: &'a [Rect],
}

enum WindowMoveAction {
    Skip,
    AlreadyLanded,
    Shift { old_rect: Rect, dest: Rect },
}

fn pre_display_context(
    id: DisplayId,
    old: Rect,
    pre_displays: &[(DisplayId, Rect)],
    fallback_others: &[Rect],
) -> (Rect, Vec<Rect>) {
    let pre_old = pre_displays
        .iter()
        .find(|&&(did, _)| did == id)
        .map_or(old, |&(_, r)| r);
    let pre_others = if pre_displays.is_empty() {
        fallback_others.to_vec()
    } else {
        pre_displays
            .iter()
            .filter(|&&(did, _)| did != id)
            .map(|&(_, r)| r)
            .collect()
    };
    (pre_old, pre_others)
}

/// Pick which pre-move display rect (`old` parked baseline vs `pre_old`
/// snapshot rect) a window's pre-move frame belongs to. Moving a display in
/// CoreGraphics shifts its viewport while `WindowServer` often leaves windows
/// at `old` (#204), so when `pre`'s center is inside `old` we prefer `old`
/// over `pre_old` and fall back to `pre_old` if the window followed it.
fn recorded_pre_ref(pre: Rect, old: Rect, pre_old: Rect) -> Option<Rect> {
    let center = pre.mid();
    if old.contains(center) {
        Some(old)
    } else if pre_old.contains(center) {
        Some(pre_old)
    } else if pre.intersects(&old) {
        Some(old)
    } else if pre.intersects(&pre_old) {
        Some(pre_old)
    } else {
        None
    }
}

fn unrecorded_pre_ref(pre: Rect, old: Rect, pre_old: Rect, pre_others: &[Rect]) -> Option<Rect> {
    let center = pre.mid();
    if pre_others.iter().any(|o| o.contains(center)) {
        return None;
    }
    recorded_pre_ref(pre, old, pre_old)
}

fn find_unrecorded_pre_owner(
    pre: Rect,
    active_moves: &[PlannedDisplayMove],
    all_old: &[(Option<DisplayId>, Rect)],
    pre_displays: &[(DisplayId, Rect)],
) -> Option<DisplayId> {
    let center = pre.mid();
    let mut intersect_match = None;
    for m in active_moves {
        let fallback: Vec<Rect> = all_old
            .iter()
            .filter(|&&(oid, _)| oid != Some(m.id))
            .map(|&(_, r)| r)
            .collect();
        let (_, pre_others) = pre_display_context(m.id, m.old, pre_displays, &fallback);
        if pre_others.iter().any(|o| o.contains(center)) {
            continue;
        }
        if m.old.contains(center) || m.pre_old.contains(center) {
            return Some(m.id);
        }
        if intersect_match.is_none() && (pre.intersects(&m.old) || pre.intersects(&m.pre_old)) {
            intersect_match = Some(m.id);
        }
    }
    intersect_match
}

fn classify_window_move(
    w: WindowSample,
    ctx: &MoveContext<'_>,
    unrec_pre_owner: Option<DisplayId>,
) -> WindowMoveAction {
    if unrec_pre_owner.is_some_and(|owner| owner != ctx.id) {
        return WindowMoveAction::Skip;
    }
    let belongs_before = match w.recorded_owner {
        Some(owner) => owner == ctx.id,
        None => unrec_pre_owner == Some(ctx.id),
    };
    let on_new_now = ctx.new.contains(w.bounds.mid()) && w.bounds.intersects(&ctx.new);
    // For a round-trip display move (`old -> mid -> old`), leave windows
    // already sitting on `new` untouched and only recover ones that bounced.
    let stayed_on_round_trip = ctx.round_trip
        && (on_new_now
            || (w.bounds.intersects(&ctx.new)
                && w.pre_move_bounds
                    .is_some_and(|pre| same_frame(&w.bounds, &pre))));
    if stayed_on_round_trip {
        return if belongs_before {
            WindowMoveAction::AlreadyLanded
        } else {
            WindowMoveAction::Skip
        };
    }
    // Skip windows macOS or the app already moved cleanly onto `new` (keeping
    // shifts when `old` and `new` overlap and the window stayed at `pre`).
    let moved_natively_to_new = belongs_before
        && on_new_now
        && (w
            .pre_move_bounds
            .is_some_and(|pre| !same_frame(&w.bounds, &pre))
            || (w.pre_move_bounds.is_none() && !w.bounds.intersects(&ctx.old)));
    if moved_natively_to_new {
        return WindowMoveAction::AlreadyLanded;
    }
    let moved_before_snap =
        origin_moved(ctx.old, ctx.pre_old) || size_changed(ctx.old, ctx.pre_old);
    let live_on_stationary = ctx.stationary.iter().any(|r| r.contains(w.bounds.mid()));
    if let Some(pre) = w.pre_move_bounds {
        let pre_ref = match w.recorded_owner {
            Some(owner) if owner == ctx.id => {
                let allowed = w.recover_if_bounced
                    || (!live_on_stationary
                        && (w.bounds.intersects(&ctx.pre_old) || w.bounds.intersects(&ctx.old)));
                allowed
                    .then(|| recorded_pre_ref(pre, ctx.old, ctx.pre_old))
                    .flatten()
            }
            Some(_) => None,
            None => unrecorded_pre_ref(pre, ctx.old, ctx.pre_old, ctx.pre_others),
        };
        if let Some(ref_rect) = pre_ref {
            let clamp = size_changed(ref_rect, ctx.new) || moved_before_snap;
            let dest = shift_frame(pre, ref_rect, ctx.new, clamp);
            if same_frame(&w.bounds, &dest) {
                return WindowMoveAction::AlreadyLanded;
            }
            return WindowMoveAction::Shift {
                old_rect: ref_rect,
                dest,
            };
        }
    }
    if !ctx.round_trip {
        let resized = size_changed(ctx.old, ctx.new);
        let live_belongs = match w.recorded_owner {
            Some(owner) => {
                owner == ctx.id
                    && w.bounds.intersects(&ctx.old)
                    && (w.recover_if_bounced || !live_on_stationary)
            }
            None => window_belongs_to_area(&w.bounds, &ctx.old, ctx.others),
        };
        if live_belongs {
            return WindowMoveAction::Shift {
                old_rect: ctx.old,
                dest: shift_frame(w.bounds, ctx.old, ctx.new, resized),
            };
        }
    }
    if w.recorded_owner == Some(ctx.id) && w.recover_if_bounced {
        return WindowMoveAction::Shift {
            old_rect: ctx.old,
            dest: w.bounds.kept_inside(&ctx.new),
        };
    }
    WindowMoveAction::Skip
}

pub(super) fn window_shifts_with_owner(
    moved: &[(DisplayId, Rect, Rect)],
    stationary_areas: &[Rect],
    pre_displays: &[(DisplayId, Rect)],
    windows: &[WindowSample],
) -> Vec<(WindowTarget, DisplayId, Rect, Rect, Rect)> {
    let active_moves: Vec<PlannedDisplayMove> = moved
        .iter()
        .copied()
        .filter_map(|(id, old, new)| {
            if new.width <= 0.0 || new.height <= 0.0 {
                return None;
            }
            let pre_old = pre_displays
                .iter()
                .find(|&&(did, _)| did == id)
                .map_or(old, |&(_, r)| r);
            let direct = origin_moved(old, new);
            let round_trip = !direct && origin_moved(pre_old, new);
            (direct || round_trip).then_some(PlannedDisplayMove {
                id,
                old,
                new,
                pre_old,
                round_trip,
            })
        })
        .collect();
    if active_moves.is_empty() {
        return Vec::new();
    }
    let all_old: Vec<(Option<DisplayId>, Rect)> = moved
        .iter()
        .map(|&(id, old, _)| (Some(id), old))
        .chain(stationary_areas.iter().map(|&r| (None, r)))
        .collect();

    let mut handled: Vec<WindowTarget> = Vec::new();
    let mut shifts: Vec<(WindowTarget, DisplayId, Rect, Rect, Rect)> = Vec::new();
    for m in &active_moves {
        let others: Vec<Rect> = all_old
            .iter()
            .filter(|&&(oid, _)| oid != Some(m.id))
            .map(|&(_, r)| r)
            .collect();
        let (_, pre_others) = pre_display_context(m.id, m.old, pre_displays, &others);
        let ctx = MoveContext {
            id: m.id,
            old: m.old,
            new: m.new,
            pre_old: m.pre_old,
            round_trip: m.round_trip,
            stationary: stationary_areas,
            others: &others,
            pre_others: &pre_others,
        };
        for &w in windows {
            if handled.contains(&w.target) {
                continue;
            }
            let unrec_pre_owner = w
                .recorded_owner
                .is_none()
                .then_some(w.pre_move_bounds)
                .flatten()
                .and_then(|pre| {
                    find_unrecorded_pre_owner(pre, &active_moves, &all_old, pre_displays)
                });
            match classify_window_move(w, &ctx, unrec_pre_owner) {
                WindowMoveAction::Skip => {}
                WindowMoveAction::AlreadyLanded => handled.push(w.target),
                WindowMoveAction::Shift { old_rect, dest } => {
                    handled.push(w.target);
                    shifts.push((w.target, m.id, old_rect, dest, m.new));
                }
            }
        }
    }
    shifts
}
