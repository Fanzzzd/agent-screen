use super::Core;
use crate::mac::{ax, display, windows};
use crate::model::DisplayId;
use crate::num::mono_ms;
use agent_screen_model::arrangement::{Bounced, Seen};
use gpui::{App, AsyncApp, Context, Entity, Task};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How often a pass looks for windows their apps moved off as the displays
/// changed (`windows::apps_may_answer`).
const BOUNCE_LOOK_EVERY: Duration = Duration::from_millis(200);

enum Parking {
    Asleep,
    Busy,
    Done(Vec<DisplayId>, Vec<DisplayId>),
}

impl Core {
    /// The displays changed: their windows may have left them, whenever the
    /// next pass can look.
    pub(crate) fn displays_changed(&mut self, cx: &mut Context<Self>) {
        self.bounce_look_due = true;
        self.repark(cx);
    }

    /// Park any display of ours that left its verified
    /// arrangement immediately without waiting for in-flight Accessibility
    /// window writes (`M3`), then run a serialized window-shift pass (`H1`, `L2`).
    pub(crate) fn repark(&mut self, cx: &mut Context<Self>) {
        if self.input_queue.holds_geometry() {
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
                        park_fillers(&virtual_ids);
                        let mut connected = display::arrangement_connected(&virtual_ids);
                        let mut tucked_ok = Vec::new();
                        let mut retried = Vec::new();
                        for &(id, due) in &candidates {
                            if display::is_tucked(id, &virtual_ids) && connected {
                                tucked_ok.push(id);
                            } else if due {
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
                        Parking::Done(tucked_ok, retried)
                    })
                    .await
                })
                .await;
            this.update(cx, |core, cx| {
                let (tucked_ok, retried) = match outcome {
                    // Wake/unlock handlers call `repark` once the screen is back; do not re-arm here.
                    Parking::Asleep => return,
                    Parking::Busy => return core.retry_in(true, 1000, cx),
                    Parking::Done(ok, retried) => (ok, retried),
                };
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
            self.retry_in(true, 1000, cx);
            return;
        }
        let adopted = self.displays.parkable_ids();
        let has_retries = self.repark_state.has_pending_retries(&adopted);
        let Some((generation, recorded)) = self.repark_state.begin(&adopted) else {
            return;
        };
        let answering = windows::apps_may_answer();
        let bounces =
            !adopted.is_empty() && (std::mem::take(&mut self.bounce_look_due) || answering);
        let look = has_retries || bounces;
        let virtual_ids = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let (settled_rects, stationary, raw_windows) = cx
                .background_executor()
                .spawn(sample_for_shifts(recorded, virtual_ids, look))
                .await;
            let Ok(Some((change, (shifts, shift_guards, put_back)))) = this.update(cx, |core, cx| {
                let Some(change) = core.input_queue.display_geometry().begin_change() else {
                    core.repark_state.finish_with_failures(generation, &[]);
                    core.bounce_look_due |= bounces;
                    core.retry_in(true, 1000, cx);
                    return None;
                };
                Some((change, core.plan_shift_pass(generation, &settled_rects, &stationary, &raw_windows, bounces)))
            }) else {
                return;
            };
            let failed = if shifts.is_empty() {
                Vec::new()
            } else {
                cx.background_executor()
                    .spawn(async move {
                        let _change = change;
                        let start = Instant::now();
                        execute_repark_writes(
                            &shifts,
                            Duration::from_millis(1000),
                            || start.elapsed(),
                            |target, next| {
                                let Some(guard) = shift_guards.get(&target.window_id).copied()
                                else {
                                    return Ok(());
                                };
                                shift_window(target, next, guard)
                            },
                        )
                    })
                    .await
            };
            this.update(cx, |core, cx| {
                let (rerun, first_failures) =
                    core.repark_state.finish_with_failures(generation, &failed);
                for target in first_failures {
                    tracing::warn!(
                        "repark: window {} (pid {}) failed to shift to its moved display; queued for retry",
                        target.window_id,
                        target.pid
                    );
                }
                // A window put back may have kept the smaller size.
                if answering || put_back {
                    core.look_for_bounced(cx);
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

    /// Look again soon for windows their apps moved off as the displays
    /// changed, or shrank as they were put back (#785).
    fn look_for_bounced(&mut self, cx: &mut Context<Self>) {
        if self.displays.parkable_ids().is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BOUNCE_LOOK_EVERY).await;
            this.update(cx, |core, cx| {
                core.bounce_look_due = true;
                core.run_repark_shifts(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `raw_windows` with what their records say.
    fn seen(
        &self,
        raw_windows: &[windows::Window],
        owners: &BTreeMap<u32, DisplayId>,
    ) -> Vec<Seen> {
        let left = |window: u32| {
            owners
                .get(&window)
                .and_then(|&id| self.displays.get(id)?.records.get(&window))
                .is_some_and(|r| r.left)
        };
        raw_windows
            .iter()
            .map(|w| Seen {
                target: w.target,
                frame: w.bounds,
                owner: owners.get(&w.target.window_id).copied(),
                stays_away: windows::is_users(w.target.window_id) || left(w.target.window_id),
            })
            .collect()
    }

    /// The moves, what each needs to still hold, and whether one puts back a
    /// window its app moved off.
    fn plan_shift_pass(
        &mut self,
        generation: u64,
        settled_rects: &[(DisplayId, crate::model::Rect)],
        stationary: &[crate::model::Rect],
        raw_windows: &[windows::Window],
        bounces: bool,
    ) -> (
        Vec<agent_screen_model::arrangement::WindowShift>,
        FxHashMap<u32, ShiftGuard>,
        bool,
    ) {
        let live_adopted = self.displays.parkable_ids();
        let owners = self.displays.recorded_owners();
        // `raw_windows` was sampled before `owners`: a Take Back or
        // Keep in between cleared the record but left stale
        // geometry. A window that is the user's never shifts, and a
        // pending retry for it drops (its window is missing below).
        // An unrecorded window already on a User Display stays
        // there (#413), unless its app moved it there as the
        // displays changed (`bounced`).
        let seen = self.seen(raw_windows, &owners);
        let touched = windows::user_touched();
        let bounced: Vec<Bounced> = bounces
            .then(|| {
                windows::before_change(|before| {
                    before.bounced(settled_rects, stationary, seen.iter().copied(), touched)
                })
            })
            .flatten()
            .unwrap_or_default();
        let on_users =
            |frame: &crate::model::Rect| stationary.iter().any(|r| r.contains(frame.mid()));
        let annotated: Vec<_> = seen
            .iter()
            .filter(|w| !windows::is_users(w.target.window_id))
            .filter(|w| !bounced.iter().any(|b| b.target == w.target))
            .filter(|w| {
                w.follows_display(
                    on_users(&w.frame),
                    self.repark_state.is_pending(w.target.window_id),
                    windows::may_be_users_move(w.target, Some(&w.frame)),
                )
            })
            .map(|w| (w.target, w.frame, w.owner))
            .collect();
        let (mut shifts, active_moves) = self.repark_state.plan_shifts(
            generation,
            &live_adopted,
            settled_rects,
            stationary,
            &annotated,
        );
        shifts.extend(self.repark_state.plan_put_backs(generation, &bounced));
        for b in &bounced {
            tracing::info!(
                "repark: window {} (pid {}) left display {} for the user's screen as the displays changed; putting it back",
                b.target.window_id,
                b.target.pid,
                b.display
            );
        }
        let shift_guards: FxHashMap<u32, ShiftGuard> = shifts
            .iter()
            .map(|(target, _)| {
                let wid = target.window_id;
                let owner = owners.get(&wid).copied().and_then(|owner_id| {
                    let d = self.displays.get(owner_id)?;
                    let ser = d.record_serial(wid)?;
                    Some((owner_id, d.lifetime, ser, d.handing_over_serial(wid)))
                });
                let reopen_token = super::hooks::reopened_token(*target);
                let from = raw_windows
                    .iter()
                    .find(|w| w.target == *target)
                    .map(|w| w.bounds);
                (
                    wid,
                    ShiftGuard {
                        owner,
                        reopen_token,
                        from,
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
        (shifts, shift_guards, !bounced.is_empty())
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
            let result = display::configure(move || display::arrange(&tiles, &virtual_ids)).await;
            this.update(cx, Self::repark).ok();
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

#[derive(Clone, Copy)]
struct ShiftGuard {
    owner: Option<(DisplayId, u64, u64, Option<u64>)>,
    reopen_token: Option<u64>,
    /// Where the window was when this pass sampled it.
    from: Option<crate::model::Rect>,
}

async fn sample_for_shifts(
    recorded: Vec<(DisplayId, crate::model::Rect)>,
    virtual_ids: Vec<DisplayId>,
    look: bool,
) -> (
    Vec<(DisplayId, crate::model::Rect)>,
    Vec<crate::model::Rect>,
    Vec<windows::Window>,
) {
    let (settled_rects, stationary, any_moved) = display::configure(move || {
        let online = crate::mac::cg::active_displays();
        let mut settled_rects = Vec::new();
        let mut any_moved = false;
        for &(id, old) in &recorded {
            if display::is_tucked(id, &virtual_ids) {
                let now = crate::mac::cg::display_bounds(id);
                if now.width > 0.0 && ((now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5) {
                    any_moved = true;
                }
                settled_rects.push((id, now));
            }
        }
        let stationary: Vec<crate::model::Rect> = online
            .into_iter()
            .filter(|d| !recorded.iter().any(|(rid, _)| rid == d))
            .map(crate::mac::cg::display_bounds)
            .collect();
        (settled_rects, stationary, any_moved)
    })
    .await;
    let raw_windows = if any_moved || look {
        windows::all()
    } else {
        Vec::new()
    };
    (settled_rects, stationary, raw_windows)
}

/// Move one window to `next` in its move lane, after rechecking that the
/// move still stands: a Keep commit or Take Back is never undone (#413). A
/// skipped write counts as done, and its pending retry drops.
fn shift_window(
    target: crate::model::WindowTarget,
    next: crate::model::Rect,
    guard: ShiftGuard,
) -> Result<(), ax::ReparkMoveError> {
    // Serialize repark writes in the per-window move lane and revalidate
    // before every AX write, retries included.
    windows::in_window_lane(target.window_id, || {
        let still_valid = || {
            !windows::is_users(target.window_id)
                && guard.owner.is_none_or(|(owner_id, lt, ser, ho)| {
                    windows::has_record_serial(owner_id, lt, target.window_id, ser, ho)
                })
                && guard
                    .reopen_token
                    .is_none_or(|t| super::hooks::reopened_can_return(target, t))
                && !windows::may_be_users_by_now(target)
        };
        if !still_valid() {
            return Ok(());
        }
        // The window must still be where this pass saw it: one that left
        // meanwhile, such as going home, isn't brought back.
        let Some(live) = windows::find(target.window_id) else {
            return Ok(());
        };
        let moved_since = guard
            .from
            .is_none_or(|from| !agent_screen_model::arrangement::same_frame(&live.bounds, &from));
        if moved_since || !still_valid() {
            return Ok(());
        }
        ax::set_frame_repark_if(target, next, 0.25, still_valid)
    })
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

/// Execute planned repark window shifts under a total pass time budget (`M3`,
/// `L2`). Stops sending further AX writes to a `pid` in this pass after its
/// first `ReparkMoveError::TimedOut`, and returns every unshifted target so
/// `ReparkState` retries it on a later pass.
pub(super) fn execute_repark_writes(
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
