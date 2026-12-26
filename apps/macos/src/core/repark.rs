mod shifts;

use super::Core;
use crate::mac::{display, windows};
use crate::model::DisplayId;
use crate::num::mono_ms;
use gpui::{App, AsyncApp, Context, Entity, Task};
use rustc_hash::FxHashMap;
use shifts::{PRE_MOVE_MAX_AGE, ShiftGuard, sample_for_shifts, shift_window, snapshot_before_move};
pub(super) use shifts::{PreMoveSnapshot, execute_repark_writes};
use std::time::{Duration, Instant};

enum Parking {
    Asleep,
    Busy,
    Done(Vec<DisplayId>, Vec<DisplayId>, Option<PreMoveSnapshot>),
}

impl Core {
    /// The displays changed. Park any display of ours that left its verified
    /// arrangement immediately without waiting for in-flight Accessibility
    /// window writes (`M3`), then run a serialized window-shift pass (`H1`, `L2`).
    pub(crate) fn repark(&mut self, cx: &mut Context<Self>) {
        if self.input_queue.holds_geometry() {
            self.pending_pre_move = None;
            self.retry_in(true, 1000, cx);
            return;
        }
        let geometry = self.input_queue.display_geometry();
        let virtual_ids = self.virtual_ids();
        // After a change of side, the old side stays frozen while a display
        // there has a session or windows (`arrangement::OldSide`).
        let scope = self.park_scope();
        let now = mono_ms();
        // Every display of ours that was parked: spares and retiring ones
        // too, which no session uses but which still take the pointer if
        // macOS reattaches them next to the user's screen (#286). One whose
        // last try failed waits its turn.
        let parked: Vec<DisplayId> = self
            .displays
            .parkable_ids()
            .into_iter()
            .filter(|id| self.tucked.contains(id))
            .chain(self.spares.iter().map(|s| s.handle.id))
            .chain(self.retiring.iter().map(|d| d.id))
            .collect();
        self.reparks.retain(|id| parked.contains(id));
        let candidates: Vec<(DisplayId, bool)> = parked
            .into_iter()
            .map(|id| (id, self.reparks.due(&id, now)))
            .collect();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return Parking::Asleep;
                    }
                    Self::probe_strays(&scope);
                    display::configure(move || {
                        // With the user's displays asleep or the screen locked,
                        // no spot can be verified out of their way and
                        // reconfiguring displays can stall CoreDisplay (#286, #423).
                        if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                            return Parking::Asleep;
                        }
                        let Some(_change) = geometry.begin_change() else {
                            return Parking::Busy;
                        };
                        // Check arrangement once, and snapshot window frames
                        // only when a filler release or `tuck_away` will
                        // actually reconfigure displays (#785).
                        let mut connected = display::arrangement_connected(&virtual_ids);
                        let has_twinning_fillers = display::has_fillers_twinning_ours(&virtual_ids);
                        let untucked_filler = display::filler_ids()
                            .into_iter()
                            .any(|id| !display::is_tucked(id, &virtual_ids));
                        let mut tucked_ok = Vec::new();
                        let mut to_park = Vec::new();
                        let mut retried = Vec::new();
                        let fillers_clean = !has_twinning_fillers && !untucked_filler;
                        for &(id, due) in &candidates {
                            if fillers_clean && connected && display::is_tucked(id, &virtual_ids) {
                                tucked_ok.push(id);
                            } else if due {
                                to_park.push(id);
                            }
                        }
                        let needs_move = !fillers_clean || !to_park.is_empty();
                        let pre_move = needs_move.then(|| snapshot_before_move(&virtual_ids));
                        if !fillers_clean {
                            park_fillers(&virtual_ids);
                            connected = display::arrangement_connected(&virtual_ids);
                        }
                        for id in to_park {
                            if display::is_tucked(id, &virtual_ids) && connected {
                                tucked_ok.push(id);
                            } else {
                                let parked = display::tuck_away(id, &virtual_ids);
                                connected = display::arrangement_connected(&virtual_ids);
                                tracing::debug!("display {id} was moved; parked again: {parked}");
                                if parked && connected {
                                    tucked_ok.push(id);
                                } else {
                                    retried.push(id);
                                }
                            }
                        }
                        Parking::Done(tucked_ok, retried, pre_move)
                    })
                    .await
                })
                .await;
            this.update(cx, |core, cx| {
                let (tucked_ok, retried, pre_move) = match outcome {
                    // Wake/unlock handlers call `repark` once the screen is back; do not re-arm here.
                    Parking::Asleep => {
                        core.pending_pre_move = None;
                        return;
                    }
                    Parking::Busy => {
                        core.pending_pre_move = None;
                        return core.retry_in(true, 1000, cx);
                    }
                    Parking::Done(ok, retried, pre_move) => (ok, retried, pre_move),
                };
                if let Some(snapshot) = pre_move {
                    core.record_pre_move(snapshot);
                }
                for id in tucked_ok {
                    core.reparks.succeeded(&id);
                }
                let now = mono_ms();
                for id in retried {
                    core.reparks.failed(id, now);
                    tracing::info!(
                        "display {id}: parking again failed {} times in a row; tries again in {} ms",
                        core.reparks.failures(&id),
                        core.reparks.next_in(now).unwrap_or(0)
                    );
                }
                core.retry_later(true, cx);
                core.run_repark_shifts(cx);
            }).ok();
        })
        .detach();
    }

    /// Keep the earliest unexpired pre-move snapshot so coalesced reparks retain
    /// window coordinates from before the first display move (#785).
    fn record_pre_move(&mut self, mut snapshot: PreMoveSnapshot) {
        let keep_existing = self
            .pending_pre_move
            .as_ref()
            .is_some_and(|existing| existing.recorded_at.elapsed() < PRE_MOVE_MAX_AGE);
        if !keep_existing {
            snapshot.recorded_at = Instant::now();
            self.pending_pre_move = Some(snapshot);
        }
    }

    fn active_pre_move(&mut self) -> Option<&PreMoveSnapshot> {
        if self
            .pending_pre_move
            .as_ref()
            .is_some_and(|snap| snap.recorded_at.elapsed() >= PRE_MOVE_MAX_AGE)
        {
            self.pending_pre_move = None;
        }
        self.pending_pre_move.as_ref()
    }

    /// Run `repark` (`parking`) or `hold_modes` again once the soonest retry
    /// that waits is due: a failure is retried without waiting for the next
    /// display change.
    fn retry_later(&mut self, parking: bool, cx: &mut Context<Self>) {
        let backoff = if parking {
            &self.reparks
        } else {
            &self.remodes
        };
        if let Some(wait) = backoff.next_in(mono_ms()) {
            self.retry_in(parking, wait, cx);
        }
    }

    fn retry_in(&mut self, parking: bool, wait: u64, cx: &mut Context<Self>) {
        let set = if parking {
            &mut self.retry_set.0
        } else {
            &mut self.retry_set.1
        };
        if *set {
            return;
        }
        *set = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait.max(50)))
                .await;
            this.update(cx, |core, cx| {
                if parking {
                    core.retry_set.0 = false;
                    core.repark(cx);
                } else {
                    core.retry_set.1 = false;
                    core.hold_modes(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Run one serialized pass of window-shift planning and bounded AX writes
    /// (`M3`, `L2`). Overlapping requests coalesce into `rerun`, slow/hung PIDs
    /// skip after their first AX timeout, total write time per pass is capped,
    /// and failed moves retry on subsequent passes.
    fn run_repark_shifts(&mut self, cx: &mut Context<Self>) {
        if self.input_queue.holds_geometry() {
            self.pending_pre_move = None;
            self.retry_in(true, 1000, cx);
            return;
        }
        let adopted = self.displays.parkable_ids();
        let has_retries = self.repark_state.has_pending_retries(&adopted);
        let Some((generation, recorded)) = self.repark_state.begin(&adopted) else {
            return;
        };
        let virtual_ids = self.virtual_ids();
        let pre_displays: Vec<(DisplayId, crate::model::Rect)> = self
            .active_pre_move()
            .map_or_else(Vec::new, |snap| snap.displays.clone());
        cx.spawn(async move |this, cx| {
            let (settled_rects, stationary, user_areas, raw_windows) = cx
                .background_executor()
                .spawn(sample_for_shifts(
                    recorded,
                    pre_displays,
                    virtual_ids,
                    has_retries,
                ))
                .await;
            let Ok(Some((change, (shifts, shift_guards)))) = this.update(cx, |core, cx| {
                let Some(change) = core.input_queue.display_geometry().begin_change() else {
                    core.pending_pre_move = None;
                    core.repark_state.finish_with_failures(generation, &[]);
                    core.retry_in(true, 1000, cx);
                    return None;
                };
                Some((change, core.plan_shift_pass(generation, &settled_rects, &stationary, &raw_windows)))
            }) else {
                return;
            };
            let failed = if shifts.is_empty() {
                Vec::new()
            } else {
                let targets: Vec<_> = shifts.iter().map(|s| (s.target, s.next)).collect();
                cx.background_executor()
                    .spawn(async move {
                        let _change = change;
                        let start = Instant::now();
                        let mut failed_frames = FxHashMap::default();
                        let failed = execute_repark_writes(
                            &targets,
                            Duration::from_millis(1000),
                            || start.elapsed(),
                            |target, next| {
                                let Some(guard) = shift_guards.get(&target.window_id).copied()
                                else {
                                    return Ok(());
                                };
                                shift_window(target, next, guard, &user_areas, &mut failed_frames)
                            },
                        );
                        let needs_refresh = failed.iter().any(|t| {
                            !failed_frames.contains_key(&t.window_id)
                                && shift_guards
                                    .get(&t.window_id)
                                    .is_some_and(|g| g.allow_bounce)
                        });
                        let refreshed: FxHashMap<u32, crate::model::Rect> = if needs_refresh {
                            windows::all()
                                .into_iter()
                                .map(|w| (w.target.window_id, w.bounds))
                                .collect()
                        } else {
                            FxHashMap::default()
                        };
                        failed
                            .into_iter()
                            .map(|t| {
                                let frame =
                                    failed_frames.get(&t.window_id).copied().or_else(|| {
                                        shift_guards
                                            .get(&t.window_id)
                                            .filter(|g| g.allow_bounce)
                                            .and_then(|_| refreshed.get(&t.window_id).copied())
                                    });
                                (t, frame)
                            })
                            .collect()
                    })
                    .await
            };
            this.update(cx, |core, cx| {
                let (rerun, first_failures) =
                    core.repark_state.finish_with_failures(generation, &failed);
                core.retry_captured_at
                    .retain(|&wid, _| core.repark_state.is_pending_retry(wid));
                for target in first_failures {
                    tracing::warn!(
                        "repark: window {} (pid {}) failed to shift to its moved display; queued for retry",
                        target.window_id,
                        target.pid
                    );
                }
                let live_adopted = core.displays.parkable_ids();
                if rerun {
                    core.run_repark_shifts(cx);
                } else if core.repark_state.has_pending_retries(&live_adopted) {
                    let max_f = core.repark_state.max_pending_failures(&live_adopted);
                    if max_f < agent_screen_model::arrangement::MAX_PENDING_SHIFT_FAILURES {
                        let secs = 2u64.saturating_pow(max_f.saturating_sub(1).min(4)).min(30);
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_secs(secs))
                                .await;
                            this.update(cx, Self::run_repark_shifts).ok();
                        })
                        .detach();
                    }
                }
            }).ok();
        })
        .detach();
    }

    fn plan_shift_pass(
        &mut self,
        generation: u64,
        settled_rects: &[(DisplayId, crate::model::Rect)],
        stationary: &[crate::model::Rect],
        raw_windows: &[windows::Window],
    ) -> (
        Vec<agent_screen_model::arrangement::WindowShift>,
        FxHashMap<u32, ShiftGuard>,
    ) {
        let live_adopted = self.displays.parkable_ids();
        let owners = self.displays.recorded_owners();
        let pre_captured_at = self.active_pre_move().map(|snap| snap.captured_at);
        let pre_displays: Vec<(DisplayId, crate::model::Rect)> = self
            .pending_pre_move
            .as_ref()
            .map_or_else(Vec::new, |snap| snap.displays.clone());
        let pre_stationary: Vec<crate::model::Rect> = self
            .pending_pre_move
            .as_ref()
            .map_or_else(Vec::new, |snap| snap.stationary.clone());
        // `raw_windows` was sampled before `owners`: a Take Back or
        // Keep in between cleared the record but left stale
        // geometry. A window that is the user's never shifts, and a
        // pending retry for it drops (its window is missing below).
        // An unrecorded window already on a User Display before the
        // display move stays there (#413); one confirmed off User
        // Displays right before `tuck_away` / `arrange` or waiting on
        // a retry still passes through (#785).
        let annotated: Vec<_> = raw_windows
            .iter()
            .filter(|w| !windows::is_users(w.target.window_id))
            .filter_map(|w| {
                let wid = w.target.window_id;
                let recorded_owner = owners.get(&wid).copied();
                let pre_move_bounds = self
                    .pending_pre_move
                    .as_ref()
                    .and_then(|snap| snap.windows.get(&wid).copied())
                    .filter(|&(pid, _)| pid == w.target.pid)
                    .map(|(_, bounds)| bounds);
                let on_user_now = stationary.iter().any(|r| r.contains(w.bounds.mid()));
                let off_user_before = pre_move_bounds
                    .is_some_and(|pre| !pre_stationary.iter().any(|r| r.contains(pre.mid())));
                let keep = recorded_owner.is_some()
                    || !on_user_now
                    || off_user_before
                    || self.repark_state.is_pending_retry(wid);
                if !keep {
                    return None;
                }
                // Only live (non-ended) displays whose record isn't marked
                // `left` recover a bounced window without a pre-move frame.
                let recover_if_bounced = recorded_owner.is_some_and(|owner_id| {
                    self.displays
                        .get(owner_id)
                        .filter(|d| !d.is_ended())
                        .and_then(|d| d.records.get(&wid))
                        .is_some_and(|r| !r.left)
                });
                Some(agent_screen_model::arrangement::WindowSample {
                    target: w.target,
                    bounds: w.bounds,
                    recorded_owner,
                    recover_if_bounced,
                    pre_move_bounds,
                })
            })
            .collect();
        let (shifts, active_moves) = self.repark_state.plan_shifts(
            generation,
            &live_adopted,
            settled_rects,
            stationary,
            &pre_displays,
            &annotated,
        );
        // Consume the pre-move snapshot once every adopted parked display has
        // settled; if a display failed its first `tuck_away` verification, keep
        // the snapshot (within its TTL, guarded by `user_acted_since`) for the
        // backoff retry.
        let all_settled = live_adopted.iter().all(|&id| {
            !self.repark_state.has_parked_rect(id)
                || settled_rects.iter().any(|&(sid, _)| sid == id)
        });
        if all_settled {
            self.pending_pre_move = None;
        }
        let pass_captured_at = pre_captured_at.unwrap_or_else(Instant::now);
        let shift_guards: FxHashMap<u32, ShiftGuard> = shifts
            .iter()
            .map(|shift| {
                let target = shift.target;
                let wid = target.window_id;
                let owner = owners.get(&wid).copied().and_then(|owner_id| {
                    let d = self.displays.get(owner_id)?;
                    let ser = d.record_serial(wid)?;
                    Some((owner_id, d.lifetime, ser, d.handing_over_serial(wid)))
                });
                let reopen_token = super::hooks::reopened_token(target);
                let from = raw_windows
                    .iter()
                    .find(|w| w.target == target)
                    .map(|w| w.bounds);
                let captured_at = if shift.allow_bounce {
                    self.retry_captured_at.insert(wid, pass_captured_at);
                    Some(pass_captured_at)
                } else {
                    self.retry_captured_at.get(&wid).copied()
                };
                (
                    wid,
                    ShiftGuard {
                        owner,
                        reopen_token,
                        from,
                        old_rect: shift.old_rect,
                        display_rect: shift.display_rect,
                        allow_bounce: shift.allow_bounce,
                        captured_at,
                    },
                )
            })
            .collect();
        for (id, old, now) in active_moves {
            let on_old = raw_windows
                .iter()
                .filter(|w| old.contains(w.bounds.mid()))
                .count();
            let on_now = raw_windows
                .iter()
                .filter(|w| now.contains(w.bounds.mid()))
                .count();
            tracing::info!(
                "display {id}: parked origin moved ({:.0},{:.0}) -> ({:.0},{:.0}); windows centered on old={on_old}, new={on_now}, planned shifts={}",
                old.x,
                old.y,
                now.x,
                now.y,
                shifts.len()
            );
        }
        (shifts, shift_guards)
    }

    /// Give each display and spare its size back if it runs at another (issue
    /// #33). WindowServer can switch a virtual display to another of the modes
    /// macOS lists for it, or recall an old mode stored for its serial, such
    /// as 800×500; screenshots and windows on it then no longer fit.
    pub(crate) fn hold_modes(&mut self, cx: &mut Context<Self>) {
        let geometry = self.input_queue.display_geometry();
        let candidates: Vec<(DisplayId, u32, u32)> = self
            .displays
            .virtual_displays()
            .map(|d| {
                (
                    d.id,
                    crate::num::trunc_u32(d.width),
                    crate::num::trunc_u32(d.height),
                )
            })
            .chain(self.spares.iter().map(|s| {
                (
                    s.handle.id,
                    crate::num::trunc_u32(s.size.0),
                    crate::num::trunc_u32(s.size.1),
                )
            }))
            .collect();
        let live: Vec<DisplayId> = candidates.iter().map(|c| c.0).collect();
        self.remodes.retain(|id| live.contains(id));
        if candidates.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (matched, wrong) = cx
                .background_executor()
                .spawn(async move {
                    let mut matched = Vec::new();
                    let mut wrong = Vec::new();
                    for (id, width, height) in candidates {
                        let now = crate::mac::cg::display_bounds(id);
                        if (
                            crate::num::trunc_u32(now.width),
                            crate::num::trunc_u32(now.height),
                        ) == (width, height)
                        {
                            matched.push(id);
                        } else {
                            wrong.push((id, width, height));
                        }
                    }
                    (matched, wrong)
                })
                .await;
            let restore: Vec<(DisplayId, u32, u32)> = this
                .update(cx, |core, cx| {
                    for id in matched {
                        core.remodes.succeeded(&id);
                    }
                    if !wrong.is_empty() && core.input_queue.holds_geometry() {
                        core.retry_in(false, 1000, cx);
                        return Vec::new();
                    }
                    // A wrong mode is tried again after a wait, however
                    // often it came back, until the display runs at its size.
                    let now = mono_ms();
                    let mut out = Vec::new();
                    for (id, width, height) in wrong {
                        if !core.remodes.due(&id, now) {
                            continue;
                        }
                        core.remodes.failed(id, now);
                        out.push((id, width, height));
                    }
                    // Look again once the next try is due, to see whether
                    // this one held.
                    core.retry_later(false, cx);
                    out
                })
                .unwrap_or_default();
            if restore.is_empty() {
                return;
            }
            cx.background_executor()
                .spawn(display::configure(move || {
                    let Some(_change) = geometry.begin_change() else {
                        return;
                    };
                    for (id, width, height) in restore {
                        let was = crate::mac::cg::display_bounds(id);
                        let back = display::restore_mode(id, width, height);
                        crate::lifecycle::note(
                            "mode",
                            id,
                            &format!(
                                "ran at {}x{}, wants {width}x{height}, back: {back}",
                                was.width, was.height
                            ),
                        );
                    }
                }))
                .await;
        })
        .detach();
    }

    /// Move the user's displays to `origins` in one display change from
    /// the Displays window, this instance's displays parked off the new
    /// arrangement in the same change (`display::arrange`). Windows on a
    /// display of ours that moved follow it, as after any display change.
    pub(crate) fn arrange(
        &mut self,
        tiles: Vec<agent_screen_model::display_drag::Tile>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), display::ArrangeError>> {
        let virtual_ids = self.virtual_ids();
        self.note_in_use();
        cx.spawn(async move |this, cx| {
            let (pre_move, result) = display::configure(move || {
                let pre_move = snapshot_before_move(&virtual_ids);
                let result = display::arrange(&tiles, &virtual_ids);
                (pre_move, result)
            })
            .await;
            this.update(cx, |core, cx| {
                if matches!(result, Ok(()) | Err(display::ArrangeError::Moved(_))) {
                    core.record_pre_move(pre_move);
                }
                core.repark(cx);
            })
            .ok();
            result
        })
    }

    /// The side setting as Settings and the Displays window show it.
    pub(crate) fn park_setting(&self) -> agent_screen_model::arrangement::ParkSetting {
        self.park
    }

    /// The user picked Auto, Left or Right (ADR 0026). Left and Right are
    /// kept as the user's pick; Auto takes the side away from Universal
    /// Control's peer, or keeps the side in effect when no link gives
    /// one. True when the setting changed.
    pub(crate) fn choose_park(
        &mut self,
        choice: agent_screen_model::arrangement::ParkChoice,
        cx: &mut Context<Self>,
    ) -> bool {
        let next = self.park.chosen(choice, self.uc_recommended);
        if next == self.park {
            return false;
        }
        self.set_park(next, cx);
        if choice == agent_screen_model::arrangement::ParkChoice::Auto {
            self.read_uc(cx);
        }
        true
    }

    /// Keep `next` and park on its side. New displays go there at once,
    /// and the old side's displays too unless one of them has a session
    /// or windows: then the old side stays as it is until none has
    /// (`arrangement::OldSide`).
    fn set_park(
        &mut self,
        next: agent_screen_model::arrangement::ParkSetting,
        cx: &mut Context<Self>,
    ) {
        let moved = next.side != display::side();
        self.park = next;
        crate::park_side::save(next);
        if moved {
            display::switch_side(next.side);
            tracing::info!(
                "Agent Displays park on the {} now ({})",
                next.side.as_str(),
                next.mode.as_str()
            );
            self.side_switched = true;
            self.repark(cx);
        }
        cx.notify();
    }

    /// Read Universal Control's stored links off the main thread and, in
    /// Auto, follow them: at launch, after a display change, and every
    /// `UC_EVERY`, since a link is stored with no display change. Reads
    /// asked for during one merge into one after it.
    pub(crate) fn read_uc(&mut self, cx: &mut Context<Self>) {
        if self.uc_reading.0 {
            self.uc_reading.1 = true;
            return;
        }
        self.uc_reading = (true, false);
        cx.spawn(async move |this, cx| {
            let recommended = cx
                .background_executor()
                .spawn(async move { crate::park_side::recommended() })
                .await;
            this.update(cx, |core, cx| {
                let again = core.uc_reading.1;
                core.uc_reading = (false, false);
                core.follow_uc(recommended, cx);
                if again {
                    core.read_uc(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// What a read of Universal Control's links found. In Auto, the side
    /// moves away from the peer, and the file is written the first time a
    /// peer side is known, so AeroSpace's closet follows. Manual stays;
    /// the Displays window and Settings offer the other side instead.
    pub(crate) fn follow_uc(
        &mut self,
        recommended: Option<agent_screen_model::arrangement::Side>,
        cx: &mut Context<Self>,
    ) {
        if self.uc_recommended != recommended {
            self.uc_recommended = recommended;
            cx.notify();
        }
        if let Some(side) = self.park.follow(recommended) {
            tracing::info!(
                "Universal Control links another Mac on the {}: Agent Displays park on the {}",
                side.other().as_str(),
                side.as_str()
            );
            self.set_park(
                agent_screen_model::arrangement::ParkSetting { side, ..self.park },
                cx,
            );
        } else if recommended.is_some()
            && self.park.mode == agent_screen_model::arrangement::ParkMode::Auto
            && !crate::park_side::saved()
        {
            crate::park_side::save(self.park);
        }
    }
}

/// How often Universal Control's stored links are read again: a link is
/// stored when the user first moves the pointer to the other Mac, which
/// changes no display here.
const UC_EVERY: Duration = Duration::from_secs(30);

/// Read Universal Control's links now and every `UC_EVERY` (`read_uc`).
pub(crate) fn watch_uc(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            core.update(cx, Core::read_uc);
            cx.background_executor().timer(UC_EVERY).await;
        }
    })
    .detach();
}

/// Park the kept twins out of the way like any display of Agent Screen's.
pub(crate) fn park_fillers(virtual_ids: &[DisplayId]) {
    display::release_fillers_twinning_ours(virtual_ids);
    for id in display::filler_ids() {
        if !display::is_tucked(id, virtual_ids) {
            display::tuck_away(id, virtual_ids);
        }
    }
}
