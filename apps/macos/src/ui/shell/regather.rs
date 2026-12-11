use super::{Shell, main_screen_name, user_screens};
use crate::dismissal;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, WindowTarget};
use gpui::{App, AsyncApp, Context, WeakEntity};
use std::time::Duration;

impl Shell {
    /// Stock AeroSpace manages every display, virtual ones included, and may
    /// show one of the user's workspaces on a new Agent Display. After a
    /// display change, move such a workspace back to the monitor it was on,
    /// then show and focus what the user had before. Workspaces
    /// force-assigned to a monitor number cannot move; those become
    /// conflicts the menu explains. While nothing needs fixing, note where
    /// the user's workspaces are, for the next time.
    /// The displays changed. When one comes or goes, macOS moves the others
    /// and may drop their windows on the user's screen, where AeroSpace
    /// tiles them in the user's workspace, or on a spare, a unit twin or
    /// another session's display. Put each window of a live Agent Display
    /// back on the display it is recorded on (#291).
    ///
    /// `agent_screen_model::regather` decides each pass. Before each move,
    /// return and record dropped, the window must still be recorded there
    /// and this regather still the latest: a Take Back or a newer display
    /// change meanwhile wins. A window that doesn't leave on its return
    /// keeps its record.
    ///
    /// A window its app or the user moves to the user's screen meanwhile is
    /// left there and its record marked. Each look reads the mark from the
    /// record, so this regather and the next leave the window there, and a
    /// placement that drops the mark meanwhile is heeded at the next look.
    pub(super) fn schedule_regather(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::regather::{self, Regather, Step};
        self.regather_generation += 1;
        let generation = self.regather_generation;
        self.regather_running = Some(generation);
        self.gather_stray_spaces(cx);
        cx.spawn(async move |this, cx| {
            let mut state = Regather::new();
            let mut pass = 0;
            while state.runs(pass) {
                cx.background_executor()
                    .timer(Duration::from_millis(regather::wait_before(pass)))
                    .await;
                pass += 1;
                let Ok(Some(windows)) = this.update(cx, |shell, cx| {
                    let latest = shell.regather_generation == generation;
                    if latest {
                        // A window on a Space its display doesn't show is in
                        // no list of what shows: move it back first.
                        shell.gather_stray_spaces(cx);
                    }
                    latest.then(|| shell.recorded_live(cx))
                }) else {
                    return;
                };
                let keys: Vec<regather::Key> =
                    windows.iter().map(|&(id, t)| (t.window_id, id)).collect();
                state.retain(&keys);
                for (id, target) in windows {
                    let window = target.window_id;
                    let owns = |this: &WeakEntity<Shell>, cx: &mut AsyncApp| {
                        this.update(cx, |shell, cx| shell.regather_owns(generation, id, target, cx))
                            .ok()
                            .flatten()
                    };
                    match owns(&this, cx) {
                        None => return,
                        Some(false) => continue,
                        Some(true) => {}
                    }
                    let (own, users, frame, on_hidden_space) = cx
                        .background_executor()
                        .spawn(async move {
                            // By owner too: a remote panel may miss a
                            // targeted lookup while the full list has it.
                            let own = cg::display_bounds(id);
                            let users = user_screens();
                            let frame = cg::routing_window_bounds(target);
                            // A window on a hidden Space can be absent from
                            // the frame lookup while still alive in SkyLight;
                            // never let regather count it as vanished.
                            let on_hidden_space = frame.is_none() && {
                                let (held, unshown) = cg::spaces(target.window_id);
                                held > 0 && unshown > 0
                            };
                            (own, users, frame, on_hidden_space)
                        })
                        .await;
                    if on_hidden_space {
                        let (reopen_tok, expected_serial) = this
                            .update(cx, |shell, cx| {
                                let serial = shell
                                    .core
                                    .read(cx)
                                    .displays
                                    .get(id)
                                    .and_then(|d| d.record_serial(window));
                                (crate::control::agent::reopened_token(target), serial)
                            })
                            .unwrap_or((None, None));
                        if let Some(tok) = reopen_tok
                            && cx
                                .background_executor()
                                .spawn(async move {
                                    crate::control::agent::reopened_user_took_for(target, Some(tok))
                                })
                                .await
                        {
                            // Verify live hidden-Space status and commit
                            // `keep_reopened_with_user` atomically while
                            // holding both `Core` and the per-window lane lock
                            // so a returning window is never dropped (#413).
                            let kept = this
                                .update(cx, |shell, cx| {
                                    windows::try_in_window_lane(window, || {
                                        let owns = shell.regather_owns(generation, id, target, cx)
                                            == Some(true)
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                            && shell.core.read(cx).displays.get(id).is_some_and(
                                                |d| {
                                                    !d.is_handing_over(window)
                                                        && d.record_serial(window)
                                                            == expected_serial
                                                },
                                            );
                                        if !owns {
                                            return false;
                                        }
                                        let frame = cg::routing_window_bounds(target);
                                        let (held, unshown) = cg::spaces(window);
                                        let still_hidden = frame.is_none()
                                            && held > 0
                                            && unshown > 0
                                            && windows::physical_display_of(target).is_none();
                                        if still_hidden
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                        {
                                            shell.core.update(cx, |core, cx| {
                                                crate::control::agent::keep_reopened_with_user(
                                                    core, id, target,
                                                );
                                                cx.notify();
                                            });
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false)
                                })
                                .unwrap_or(false);
                            if kept {
                                log::info!(
                                    "regather: window {window} is on a hidden Space; the user used its app since the reopen, so it stays with them"
                                );
                                continue;
                            }
                        }
                        log::debug!(
                            "regather: window {window} of display {id} is still on a hidden Space; keeping record"
                        );
                        let _ = this.update(cx, |shell, cx| shell.gather_stray_spaces(cx));
                        continue;
                    }
                    // The mark as the step is decided, with no wait between
                    // this and marking: a placement may have dropped it
                    // during the look.
                    let marked = this
                        .update(cx, |shell, cx| shell.regather_record(generation, id, target, cx))
                        .ok()
                        .flatten();
                    let Some(marked) = marked else {
                        return;
                    };
                    let Some(marked) = marked else {
                        continue;
                    };
                    let place = regather::place(frame, own, &users);
                    match state.step(window, id, place, marked) {
                        Step::Stay => {}
                        Step::Back => log::info!(
                            "window {window} is back on display {id} after the displays changed"
                        ),
                        Step::PutBack => {
                            let (reopen_tok, expected_serial, display_lifetime) = this
                                .update(cx, |shell, cx| {
                                    let d = shell.core.read(cx).displays.get(id);
                                    let serial = d.and_then(|d| d.record_serial(window));
                                    let lifetime = d.map(|d| d.lifetime);
                                    (crate::control::agent::reopened_token(target), serial, lifetime)
                                })
                                .unwrap_or((None, None, None));
                            #[derive(Clone, Copy, PartialEq, Eq)]
                            enum UsersReopenCheck {
                                Proceed,
                                KeepWithUser,
                                Abort,
                            }
                            if place == regather::Place::Users
                                && let Some(tok) = reopen_tok
                                && cx
                                    .background_executor()
                                    .spawn(async move {
                                        crate::control::agent::reopened_user_took_for(
                                            target,
                                            Some(tok),
                                        )
                                    })
                                    .await
                            {
                                // Check live user-display location and commit
                                // `keep_reopened_with_user` atomically while
                                // holding both `Core` and the per-window lane
                                // lock (#413).
                                let decision = this
                                    .update(cx, |shell, cx| {
                                        windows::try_in_window_lane(window, || {
                                            let owns = shell.regather_owns(
                                                generation, id, target, cx,
                                            ) == Some(true)
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                                && shell.core.read(cx).displays.get(id).is_some_and(
                                                    |d| {
                                                        !d.is_handing_over(window)
                                                            && d.record_serial(window)
                                                                == expected_serial
                                                    },
                                                );
                                            if !owns {
                                                return UsersReopenCheck::Abort;
                                            }
                                            if windows::confirmed_on_user_display(target)
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                            {
                                                shell.core.update(cx, |core, cx| {
                                                    crate::control::agent::keep_reopened_with_user(
                                                        core, id, target,
                                                    );
                                                    cx.notify();
                                                });
                                                return UsersReopenCheck::KeepWithUser;
                                            }
                                            if windows::physical_display_of(target).is_some() {
                                                UsersReopenCheck::Abort
                                            } else {
                                                UsersReopenCheck::Proceed
                                            }
                                        })
                                        .unwrap_or(UsersReopenCheck::Abort)
                                    })
                                    .unwrap_or(UsersReopenCheck::Abort);
                                match decision {
                                    UsersReopenCheck::KeepWithUser => {
                                        log::info!(
                                            "regather: window {window} fell onto the user's screen; the user has used its app since the reopen, so it stays with them"
                                        );
                                        continue;
                                    }
                                    UsersReopenCheck::Abort => continue,
                                    UsersReopenCheck::Proceed => {}
                                }
                            }
                            // Decided with the times it went home so far: a
                            // Take Back in its lane meanwhile cancels the
                            // move, and one after it sends the window home.
                            let seen = this
                                .update(cx, |shell, cx| {
                                    shell
                                        .regather_owns(generation, id, target, cx)
                                        .map(|owns| owns.then(|| windows::times_returned(window)))
                                })
                                .ok()
                                .flatten();
                            let Some(seen) = seen else {
                                return;
                            };
                            let Some(seen) = seen else {
                                continue;
                            };
                            // Where the move left it, read at once: home
                            // now and on the user's screen at a later pass,
                            // its app moved it away.
                            let users_for_lane = users.clone();
                            let (moved, after) = cx
                                .background_executor()
                                .spawn(async move {
                                    let moved = windows::put_back_unless_returned_if(
                                        target,
                                        own,
                                        seen,
                                        move || {
                                            let (Some(ser), Some(lt)) =
                                                (expected_serial, display_lifetime)
                                            else {
                                                return false;
                                            };
                                            if !windows::has_record_serial(id, lt, window, ser, None)
                                            {
                                                return false;
                                            }
                                            let Some(tok) = reopen_tok else {
                                                return true;
                                            };
                                            if !crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) {
                                                return false;
                                            }
                                            let user_took =
                                                crate::control::agent::reopened_user_took_for(
                                                    target,
                                                    Some(tok),
                                                );
                                            if !crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) || !windows::has_record_serial(
                                                id, lt, window, ser, None,
                                            ) {
                                                return false;
                                            }
                                            if !user_took {
                                                return true;
                                            }
                                            // Live location check inside the
                                            // move lane so a window that moved
                                            // onto the user's screen while
                                            // waiting is never pulled away (#413).
                                            let live_place = regather::place(
                                                cg::routing_window_bounds(target),
                                                cg::display_bounds(id),
                                                &users_for_lane,
                                            );
                                            live_place != regather::Place::Users
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                                && windows::has_record_serial(
                                                    id, lt, window, ser, None,
                                                )
                                        },
                                    );
                                    let after = regather::place(
                                        cg::routing_window_bounds(target),
                                        cg::display_bounds(id),
                                        &users,
                                    );
                                    (moved, after)
                                })
                                .await;
                            if moved.is_err()
                                && let (Some(tok), Some(ser), Some(lt)) =
                                    (reopen_tok, expected_serial, display_lifetime)
                                && cx
                                    .background_executor()
                                    .spawn(async move {
                                        crate::control::agent::reopened_user_took_for(
                                            target,
                                            Some(tok),
                                        )
                                    })
                                    .await
                            {
                                let off_id = cx
                                    .background_executor()
                                    .spawn(async move {
                                        windows::return_reopened_if(target, id, || {
                                            crate::control::agent::reopened_can_return(target, tok)
                                                && windows::has_record_serial(
                                                    id, lt, window, ser, None,
                                                )
                                        })
                                    })
                                    .await;
                                if off_id {
                                    let committed = this
                                        .update(cx, |shell, cx| {
                                            windows::try_in_window_lane(window, || {
                                                if shell.regather_owns(generation, id, target, cx)
                                                    == Some(true)
                                                    && crate::control::agent::reopened_can_return(
                                                        target, tok,
                                                    )
                                                    && shell
                                                        .core
                                                        .read(cx)
                                                        .displays
                                                        .get(id)
                                                        .is_some_and(|d| {
                                                            !d.is_handing_over(window)
                                                                && d.record_serial(window)
                                                                    == expected_serial
                                                        })
                                                    && windows::confirmed_on_user_display(target)
                                                    && crate::control::agent::reopened_can_return(
                                                        target, tok,
                                                    )
                                                {
                                                    shell.core.update(cx, |core, cx| {
                                                        crate::control::agent::keep_reopened_with_user(
                                                            core, id, target,
                                                        );
                                                        cx.notify();
                                                    });
                                                    true
                                                } else {
                                                    false
                                                }
                                            })
                                            .unwrap_or(false)
                                        })
                                        .unwrap_or(false);
                                    if committed {
                                        log::info!(
                                            "regather: window {window} stayed with the user; the user used its app since the reopen"
                                        );
                                        continue;
                                    }
                                }
                            }
                            state.after_put_back(window, id, after);
                            log::info!(
                                "window {window} fell off display {id} as the displays changed, now at {frame:?}; put back (try {}): {moved:?}",
                                state.tries(window, id)
                            );
                        }
                        Step::Vanished => {
                            log::warn!(
                                "window {window} of display {id} is gone after the displays changed, in no window list twice: its app closed it"
                            );
                            crate::control::agent::forget_reopened_for_pid(target);
                            if owns(&this, cx) == Some(true) {
                                let _ = this.update(cx, |shell, cx| shell.regather_forget(id, window, cx));
                            }
                        }
                        // Marked only while this regather is the latest:
                        // a newer display change may have moved it.
                        Step::Left => {
                            if owns(&this, cx) == Some(true) {
                                log::info!(
                                    "window {window} left display {id} on its own after the displays changed, now at {frame:?}: its app or the user moved it, and it stays there as a stray"
                                );
                                let _ = this
                                    .update(cx, |shell, cx| shell.regather_mark(id, window, true, cx));
                            }
                        }
                        Step::Returned => {
                            log::info!(
                                "window {window}, which had left display {id} on its own, is home again"
                            );
                            if owns(&this, cx) == Some(true) {
                                let _ = this
                                    .update(cx, |shell, cx| shell.regather_mark(id, window, false, cx));
                            }
                        }
                        Step::HandToUser => {
                            // None once superseded; Some(None) once the
                            // record went meanwhile.
                            let found = this
                                .update(cx, |shell, cx| {
                                    shell.regather_owns(generation, id, target, cx).map(|owns| {
                                        owns.then(|| {
                                            (shell.record_home(id, window, cx), main_screen_name())
                                        })
                                    })
                                })
                                .ok()
                                .flatten();
                            let Some(found) = found else {
                                return;
                            };
                            let Some((home, main_name)) = found else {
                                continue;
                            };
                            let returned = cx
                                .background_executor()
                                .spawn(async move {
                                    dismissal::give_back(target, home.as_ref(), main_name.as_deref())
                                })
                                .await;
                            let forget = state.handed(window, id, returned);
                            log::warn!(
                                "window {window} stayed off display {id} after {} tries to put it back; returned to the user's screen: {returned}{}",
                                regather::MAX_TRIES,
                                if forget { "" } else { "; it keeps its record" }
                            );
                            if forget && owns(&this, cx) == Some(true) {
                                let _ = this.update(cx, |shell, cx| shell.regather_forget(id, window, cx));
                            }
                        }
                    }
                }
            }
            let _ = this.update(cx, |shell, _| {
                if shell.regather_running == Some(generation) {
                    shell.regather_running = None;
                }
            });
        })
        .detach();
    }

    /// The windows recorded on live Agent Displays.
    fn recorded_live(&self, cx: &App) -> Vec<(DisplayId, WindowTarget)> {
        self.core
            .read(cx)
            .displays
            .virtual_displays()
            .filter(|d| !d.is_ended())
            .flat_map(|d| d.records.values().map(move |r| (d.id, r.target)))
            .collect()
    }

    /// None once a newer regather started; else whether `target` is still
    /// recorded on live display `id`.
    fn regather_owns(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> Option<bool> {
        self.regather_record(generation, id, target, cx)
            .map(|record| record.is_some())
    }

    /// None once a newer regather started; else `target`'s record on live
    /// display `id`, if it is still there: whether it is marked as having
    /// left on its own.
    fn regather_record(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> Option<Option<bool>> {
        if self.regather_generation != generation {
            return None;
        }
        Some(
            self.core
                .read(cx)
                .displays
                .get(id)
                .filter(|d| !d.is_ended())
                .and_then(|d| d.records.get(&target.window_id))
                .filter(|r| r.target == target)
                .map(|r| r.left),
        )
    }

    /// Where `window`, recorded on `id`, came from.
    fn record_home(&self, id: DisplayId, window: u32, cx: &App) -> Option<crate::model::Home> {
        self.core
            .read(cx)
            .displays
            .get(id)
            .and_then(|d| d.records.get(&window))
            .and_then(|r| r.home.clone())
    }

    fn regather_forget(&mut self, id: DisplayId, window: u32, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.displays.forget_on(id, window);
            cx.notify();
        });
    }

    /// A regather saw `window` leave display `id` on its own (`left`), or
    /// come home again.
    fn regather_mark(&mut self, id: DisplayId, window: u32, left: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, _| core.displays.mark_left_on(id, window, left));
    }

    /// For `debugRegather`: the latest display change's regather and
    /// whether it still runs.
    pub fn regather_status(&self) -> (u64, bool) {
        (self.regather_generation, self.regather_running.is_some())
    }
}
