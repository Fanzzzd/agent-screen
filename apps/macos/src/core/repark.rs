use super::Core;
use crate::mac::{ax, display, windows};
use crate::model::DisplayId;
use gpui::{App, AsyncApp, Context, Entity, Task};
use std::collections::HashSet;
use std::time::{Duration, Instant};

impl Core {
    /// The displays changed. Park any display of ours that left its verified
    /// arrangement immediately without waiting for in-flight Accessibility
    /// window writes (`M3`), then run a serialized window-shift pass (`H1`, `L2`).
    pub fn repark(&mut self, cx: &mut Context<Self>) {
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
                        return None;
                    }
                    Self::probe_strays(&scope);
                    display::configure(move || {
                        // With the user's displays asleep or the screen locked,
                        // no spot can be verified out of their way and
                        // reconfiguring displays can stall CoreDisplay (#286, #423).
                        if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                            return None;
                        }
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
                                log::debug!("display {id} was moved; parked again: {parked}");
                                if parked && connected {
                                    tucked_ok.push(id);
                                } else {
                                    retried.push(id);
                                }
                            }
                        }
                        Some((tucked_ok, retried))
                    })
                    .await
                })
                .await;
            let Some((tucked_ok, retried)) = outcome else {
                // Parking was deferred while asleep or locked: do not re-arm
                // the retry timer in a 50 ms loop; wake/unlock handlers call
                // `repark` once the screen is back (#423).
                return;
            };
            let _ = this.update(cx, |core, cx| {
                for id in tucked_ok {
                    core.reparks.succeeded(&id);
                }
                let now = mono_ms();
                for id in retried {
                    core.reparks.failed(id, now);
                    log::info!(
                        "display {id}: parking again failed {} times in a row; tries again in {} ms",
                        core.reparks.failures(&id),
                        core.reparks.next_in(now).unwrap_or(0)
                    );
                }
                core.retry_later(true, cx);
                core.run_repark_shifts(cx);
            });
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
        let set = if parking {
            &mut self.retry_set.0
        } else {
            &mut self.retry_set.1
        };
        let Some(wait) = backoff.next_in(mono_ms()) else {
            return;
        };
        if *set {
            return;
        }
        *set = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait.max(50)))
                .await;
            let _ = this.update(cx, |core, cx| {
                if parking {
                    core.retry_set.0 = false;
                    core.repark(cx);
                } else {
                    core.retry_set.1 = false;
                    core.hold_modes(cx);
                }
            });
        })
        .detach();
    }

    /// Run one serialized pass of window-shift planning and bounded AX writes
    /// (`M3`, `L2`). Overlapping requests coalesce into `rerun`, slow/hung PIDs
    /// skip after their first AX timeout, total write time per pass is capped,
    /// and failed moves retry on subsequent passes.
    fn run_repark_shifts(&mut self, cx: &mut Context<Self>) {
        let adopted = self.displays.parkable_ids();
        let has_retries = self.repark_state.has_pending_retries(&adopted);
        let Some((generation, recorded)) = self.repark_state.begin(&adopted) else {
            return;
        };
        let virtual_ids = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let (settled_rects, stationary, raw_windows) = cx
                .background_executor()
                .spawn(async move {
                    let (settled_rects, stationary, any_moved) = display::configure(move || {
                        let online = crate::mac::cg::active_displays();
                        let mut settled_rects = Vec::new();
                        let mut any_moved = false;
                        for &(id, old) in &recorded {
                            if display::is_tucked(id, &virtual_ids) {
                                let now = crate::mac::cg::display_bounds(id);
                                if now.width > 0.0
                                    && ((now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5)
                                {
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
                    let raw_windows = if any_moved || has_retries {
                        windows::all()
                    } else {
                        Vec::new()
                    };
                    (settled_rects, stationary, raw_windows)
                })
                .await;
            #[derive(Clone, Copy)]
            struct ShiftGuard {
                owner: Option<(DisplayId, u64, u64, Option<u64>)>,
                reopen_token: Option<u64>,
                /// Where the window was when this pass sampled it.
                from: Option<crate::model::Rect>,
            }
            let user_areas = stationary.clone();
            let Ok((shifts, shift_guards)) = this.update(cx, |core, _| {
                let live_adopted = core.displays.parkable_ids();
                let owners = core.displays.recorded_owners();
                // `raw_windows` was sampled before `owners`: a Take Back or
                // Keep in between cleared the record but left stale
                // geometry. A window that is the user's never shifts, and a
                // pending retry for it drops (its window is missing below).
                // An unrecorded window already on a User Display stays
                // there (#413).
                let annotated: Vec<_> = raw_windows
                    .iter()
                    .filter(|w| !windows::is_users(w.target.window_id))
                    .filter(|w| {
                        owners.contains_key(&w.target.window_id)
                            || !stationary.iter().any(|r| r.contains(w.bounds.mid()))
                    })
                    .map(|w| {
                        (
                            w.target,
                            w.bounds,
                            owners.get(&w.target.window_id).copied(),
                        )
                    })
                    .collect();
                let (shifts, active_moves) = core.repark_state.plan_shifts(
                    generation,
                    &live_adopted,
                    &settled_rects,
                    &stationary,
                    &annotated,
                );
                let shift_guards: std::collections::HashMap<u32, ShiftGuard> = shifts
                    .iter()
                    .map(|(target, _)| {
                        let wid = target.window_id;
                        let owner = owners.get(&wid).copied().and_then(|owner_id| {
                            let d = core.displays.get(owner_id)?;
                            let ser = d.record_serial(wid)?;
                            Some((owner_id, d.lifetime, ser, d.handing_over_serial(wid)))
                        });
                        let reopen_token = crate::control::agent::reopened_token(*target);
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
                    log::info!(
                        "display {id}: parked origin moved ({:.0},{:.0}) -> ({:.0},{:.0}); windows centered on old={on_old}, new={on_now}, planned shifts={}",
                        old.x,
                        old.y,
                        now.x,
                        now.y,
                        shifts.len()
                    );
                }
                (shifts, shift_guards)
            }) else {
                return;
            };
            let failed = if shifts.is_empty() {
                Vec::new()
            } else {
                cx.background_executor()
                    .spawn(async move {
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
                                // Serialize repark writes in the per-window
                                // move lane and revalidate before every AX
                                // write, retries included, so a Keep commit
                                // or Take Back is never undone (#413). A
                                // skipped write counts as done: its pending
                                // retry drops.
                                windows::in_window_lane(target.window_id, || {
                                    let still_valid = || {
                                        !windows::is_users(target.window_id)
                                            && guard.owner.is_none_or(|(owner_id, lt, ser, ho)| {
                                                windows::has_record_serial(
                                                    owner_id,
                                                    lt,
                                                    target.window_id,
                                                    ser,
                                                    ho,
                                                )
                                            })
                                            && guard.reopen_token.is_none_or(|t| {
                                                crate::control::agent::reopened_can_return(
                                                    target, t,
                                                )
                                            })
                                    };
                                    if !still_valid() {
                                        return Ok(());
                                    }
                                    // The window must still be where this pass
                                    // saw it: one that left meanwhile, such as
                                    // going home, isn't brought back. An
                                    // unrecorded one now on a User Display
                                    // stays there.
                                    let Some(live) = windows::find(target.window_id) else {
                                        return Ok(());
                                    };
                                    let moved_since = guard.from.is_none_or(|from| {
                                        !agent_screen_model::arrangement::same_frame(
                                            &live.bounds,
                                            &from,
                                        )
                                    });
                                    let on_users = guard.owner.is_none()
                                        && user_areas.iter().any(|r| r.contains(live.bounds.mid()));
                                    if moved_since || on_users || !still_valid() {
                                        return Ok(());
                                    }
                                    ax::set_frame_repark_if(target, next, 0.25, still_valid)
                                })
                            },
                        )
                    })
                    .await
            };
            let _ = this.update(cx, |core, cx| {
                let (rerun, first_failures) =
                    core.repark_state.finish_with_failures(generation, &failed);
                for target in first_failures {
                    log::warn!(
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
                            let _ = this.update(cx, |core, cx| core.run_repark_shifts(cx));
                        })
                        .detach();
                    }
                }
            });
        })
        .detach();
    }

    /// Give each display and spare its size back if it runs at another (issue
    /// #33). WindowServer can switch a virtual display to another of the modes
    /// macOS lists for it, or recall an old mode stored for its serial, such
    /// as 800×500; screenshots and windows on it then no longer fit.
    pub fn hold_modes(&mut self, cx: &mut Context<Self>) {
        let candidates: Vec<(DisplayId, u32, u32)> = self
            .displays
            .virtual_displays()
            .map(|d| (d.id, d.width as u32, d.height as u32))
            .chain(
                self.spares
                    .iter()
                    .map(|s| (s.handle.id, s.size.0 as u32, s.size.1 as u32)),
            )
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
                        if (now.width as u32, now.height as u32) == (width, height) {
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
    pub fn arrange(
        &mut self,
        tiles: Vec<agent_screen_model::display_drag::Tile>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), display::ArrangeError>> {
        let virtual_ids = self.virtual_ids();
        self.note_in_use();
        cx.spawn(async move |this, cx| {
            let result = display::configure(move || display::arrange(&tiles, &virtual_ids)).await;
            let _ = this.update(cx, |core, cx| core.repark(cx));
            result
        })
    }

    /// The side setting as Settings and the Displays window show it.
    pub fn park_setting(&self) -> agent_screen_model::arrangement::ParkSetting {
        self.park
    }

    /// The user picked Auto, Left or Right (ADR 0026). Left and Right are
    /// kept as the user's pick; Auto takes the side away from Universal
    /// Control's peer, or keeps the side in effect when no link gives
    /// one. True when the setting changed.
    pub fn choose_park(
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
            log::info!(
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
    pub fn read_uc(&mut self, cx: &mut Context<Self>) {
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
            let _ = this.update(cx, |core, cx| {
                let again = core.uc_reading.1;
                core.uc_reading = (false, false);
                core.follow_uc(recommended, cx);
                if again {
                    core.read_uc(cx);
                }
            });
        })
        .detach();
    }

    /// What a read of Universal Control's links found. In Auto, the side
    /// moves away from the peer, and the file is written the first time a
    /// peer side is known, so AeroSpace's closet follows. Manual stays;
    /// the Displays window and Settings offer the other side instead.
    pub fn follow_uc(
        &mut self,
        recommended: Option<agent_screen_model::arrangement::Side>,
        cx: &mut Context<Self>,
    ) {
        if self.uc_recommended != recommended {
            self.uc_recommended = recommended;
            cx.notify();
        }
        if let Some(side) = self.park.follow(recommended) {
            log::info!(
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
pub fn watch_uc(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            core.update(cx, |core, cx| core.read_uc(cx));
            cx.background_executor().timer(UC_EVERY).await;
        }
    })
    .detach();
}

/// Milliseconds on a clock that only goes forward, for retry waits.
fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Park the kept twins out of the way like any display of Agent Screen's.
pub fn park_fillers(virtual_ids: &[DisplayId]) {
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
    let mut timed_out_pids = HashSet::new();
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
