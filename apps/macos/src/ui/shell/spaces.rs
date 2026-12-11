use super::Shell;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use gpui::{App, Context};
use std::collections::HashMap;
use std::time::Duration;

impl Shell {
    /// The user handed display `id` back (#319). The agents' Chrome window
    /// was seen to leave its display during a Takeover for a spot above the
    /// user's screen, on no display, where neither the user nor the agent
    /// sees it. Each window still recorded there that shows too little on
    /// the online displays to use goes back (`regather::stranded`); one the
    /// user dragged onto any display, or parked at an edge with a good part
    /// showing, stays where they put it. A few looks, since the move may
    /// come late.
    pub fn put_back_stranded(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        use agent_screen_model::regather::{HAND_BACK_PASSES_MS, stranded};
        cx.spawn(async move |this, cx| {
            for wait in HAND_BACK_PASSES_MS {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                // Live and handed back still; with the times each window
                // went home so far, read here as the move is decided: a
                // Take Back meanwhile cancels the move.
                let Ok(Some(windows)) = this.update(cx, |shell, cx| {
                    let display = shell
                        .core
                        .read(cx)
                        .displays
                        .get(id)
                        .filter(|d| !d.is_ended() && !d.takeover)?;
                    Some(
                        display
                            .records
                            .values()
                            .map(|r| (r.target, windows::times_returned(r.target.window_id)))
                            .collect::<Vec<_>>(),
                    )
                }) else {
                    return;
                };
                for (target, seen) in windows {
                    let moved = cx
                        .background_executor()
                        .spawn(async move {
                            let screens: Vec<Rect> = cg::active_displays()
                                .into_iter()
                                .map(cg::display_bounds)
                                .collect();
                            let frame = cg::routing_window_bounds(target)
                                .filter(|f| stranded(*f, &screens))?;
                            let moved = windows::put_back_unless_returned(
                                target,
                                cg::display_bounds(id),
                                seen,
                            );
                            Some((frame, moved))
                        })
                        .await;
                    if let Some((frame, moved)) = moved {
                        log::info!(
                            "window {} of display {id} showed too little on any display after the hand-back, at {frame:?}; put back: {moved:?}",
                            target.window_id
                        );
                    }
                }
            }
        })
        .detach();
    }

    /// Move each window of a live Agent Display that sits on a Space its
    /// display doesn't show to the Space it shows, as a Space switch
    /// leaves them while the displays share one Space, or a display change
    /// when macOS moves a gone display's Spaces (`spaces::stray_moves`).
    /// Never a window on a Space any display shows, nor one that left on
    /// its own, nor onto a fullscreen Space; no Space switches and nothing
    /// is focused or raised (ADR 0001). Each move is asked once per target
    /// Space, after the window is seen still recorded there: a Take Back
    /// or the display ending meanwhile wins. One look at a time; a request
    /// meanwhile runs one more after it.
    pub fn gather_stray_spaces(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::spaces::{self, Candidate};
        use std::sync::atomic::Ordering;
        if self.space_gathering {
            self.space_gather_again = true;
            return;
        }
        self.space_gathering = true;
        let space_epoch = self.space_epoch.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((epoch, windows)) = this.update(cx, |shell, cx| {
                    shell.space_gather_again = false;
                    (
                        shell.space_epoch.load(Ordering::SeqCst),
                        shell.recorded_on_spaces(cx),
                    )
                }) else {
                    return;
                };
                let (uuids, moves) = if windows.is_empty() {
                    (HashMap::new(), Some(Vec::new()))
                } else {
                    cx.background_executor()
                        .spawn(async move {
                            let Some(displays) = cg::display_spaces() else {
                                return (HashMap::new(), None);
                            };
                            let mut uuids: HashMap<DisplayId, Option<String>> = HashMap::new();
                            let candidates: Vec<Candidate> = windows
                                .iter()
                                .filter_map(|(&window, &(id, _pid))| {
                                    let uuid = uuids
                                        .entry(id)
                                        .or_insert_with(|| cg::display_uuid(id))
                                        .clone()?;
                                    Some(Candidate {
                                        window,
                                        display_uuid: uuid,
                                        window_spaces: cg::window_spaces(window)?,
                                    })
                                })
                                .collect();
                            let moves = spaces::stray_moves(&displays, &candidates);
                            let resolved: HashMap<DisplayId, String> = uuids
                                .into_iter()
                                .filter_map(|(id, u)| u.map(|u| (id, u)))
                                .collect();
                            (resolved, Some(moves))
                        })
                        .await
                };
                if let Some(moves) = moves {
                    let Ok(wanted) = this.update(cx, |shell, _| shell.space_moves.wanted(&moves))
                    else {
                        return;
                    };
                    for (idx, &(window, space)) in wanted.iter().enumerate() {
                        let check = this
                            .update(cx, |shell, cx| {
                                if shell.space_gather_again
                                    || shell.space_epoch.load(Ordering::SeqCst) != epoch
                                {
                                    for &(w, s) in &wanted[idx..] {
                                        shell.space_moves.forget(w, s);
                                    }
                                    return None;
                                }
                                let owner = shell
                                    .core
                                    .read(cx)
                                    .displays
                                    .space_eligible()
                                    .get(&window)
                                    .copied();
                                let Some((id, pid)) = owner else {
                                    shell.space_moves.forget(window, space);
                                    return Some(None);
                                };
                                let Some(uuid) = uuids.get(&id).cloned() else {
                                    shell.space_moves.forget(window, space);
                                    return Some(None);
                                };
                                Some(Some((id, pid, uuid, windows::times_returned(window))))
                            })
                            .ok();
                        let Some(step) = check else {
                            return;
                        };
                        let Some(entry) = step else {
                            // A newer Space/screen change arrived: abandon stale moves and rescan.
                            break;
                        };
                        let Some((id, pid, uuid, seen)) = entry else {
                            continue;
                        };
                        let target = WindowTarget {
                            pid,
                            window_id: window,
                        };
                        let (reopen_tok, expected_serial, display_lifetime) = this
                            .update(cx, |shell, cx| {
                                let d = shell.core.read(cx).displays.get(id);
                                let serial = d.and_then(|d| d.record_serial(window));
                                let lifetime = d.map(|d| d.lifetime);
                                (crate::control::agent::reopened_token(target), serial, lifetime)
                            })
                            .unwrap_or((None, None, None));
                        if let Some(tok) = reopen_tok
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
                            let uuid_check = uuid.clone();
                            let kept = this
                                .update(cx, |shell, cx| {
                                    windows::try_in_window_lane(window, || {
                                        let owns = crate::control::agent::reopened_can_return(
                                            target, tok,
                                        ) && shell
                                            .core
                                            .read(cx)
                                            .displays
                                            .space_eligible()
                                            .get(&window)
                                            == Some(&(id, pid))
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
                                        let still_stray = windows::physical_display_of(target)
                                            .is_none()
                                            && windows::still_stray_on_space(
                                                window,
                                                pid,
                                                &uuid_check,
                                                space,
                                            );
                                        if still_stray
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                        {
                                            shell.space_moves.forget(window, space);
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
                                    "spaces: window {window} stays on its Space; the user used its app since the reopen"
                                );
                                continue;
                            }
                        }
                        let epoch_ref = space_epoch.clone();
                        let uuid_move = uuid.clone();
                        let outcome = cx
                            .background_executor()
                            .spawn(async move {
                                windows::move_to_space_unless_returned_if(
                                    window,
                                    id,
                                    pid,
                                    &uuid_move,
                                    space,
                                    seen,
                                    &epoch_ref,
                                    epoch,
                                    move || {
                                        let (Some(ser), Some(lt)) =
                                            (expected_serial, display_lifetime)
                                        else {
                                            return false;
                                        };
                                        if !windows::has_record_serial(id, lt, window, ser, None) {
                                            return false;
                                        }
                                        let Some(tok) = reopen_tok else {
                                            return true;
                                        };
                                        if !crate::control::agent::reopened_can_return(target, tok)
                                        {
                                            return false;
                                        }
                                        let user_took =
                                            crate::control::agent::reopened_user_took_for(
                                                target,
                                                Some(tok),
                                            );
                                        !user_took
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                            && windows::has_record_serial(id, lt, window, ser, None)
                                    },
                                )
                            })
                            .await;
                        match outcome {
                            windows::SpaceMove::Moved => {
                                log::info!(
                                    "spaces: moved window {window} of display {id} to Space {space}"
                                );
                            }
                            windows::SpaceMove::Skipped => {
                                let user_took = if let Some(tok) = reopen_tok {
                                    cx.background_executor()
                                        .spawn(async move {
                                            crate::control::agent::reopened_user_took_for(
                                                target,
                                                Some(tok),
                                            )
                                        })
                                        .await
                                } else {
                                    false
                                };
                                let uuid_skip = uuid.clone();
                                let _ = this.update(cx, |shell, cx| {
                                    shell.space_moves.forget(window, space);
                                    if user_took && let Some(tok) = reopen_tok {
                                        windows::try_in_window_lane(window, || {
                                            let owns = crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) && shell
                                                .core
                                                .read(cx)
                                                .displays
                                                .space_eligible()
                                                .get(&window)
                                                == Some(&(id, pid))
                                                && shell
                                                    .core
                                                    .read(cx)
                                                    .displays
                                                    .get(id)
                                                    .is_some_and(|d| {
                                                        !d.is_handing_over(window)
                                                            && d.record_serial(window)
                                                                == expected_serial
                                                    });
                                            if owns
                                                && windows::physical_display_of(target).is_none()
                                                && windows::still_stray_on_space(
                                                    window, pid, &uuid_skip, space,
                                                )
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
                                            }
                                        });
                                    }
                                });
                            }
                            windows::SpaceMove::Unavailable => {
                                static SAID: std::sync::Once = std::sync::Once::new();
                                SAID.call_once(|| {
                                    log::warn!(
                                        "spaces: this macOS can't move window {window} of display {id} to Space {space}: SkyLight lacks the bridged Space move"
                                    )
                                });
                            }
                        }
                    }
                }
                let again = this
                    .update(cx, |shell, _| {
                        let again = shell.space_gather_again
                            || shell.space_epoch.load(Ordering::SeqCst) != epoch;
                        if !again {
                            shell.space_gathering = false;
                        }
                        again
                    })
                    .unwrap_or(false);
                if !again {
                    return;
                }
            }
        })
        .detach();
    }

    /// Canonical owners of windows on live, session-owned Agent Displays not
    /// in Takeover and not marked as having left on their own.
    fn recorded_on_spaces(
        &self,
        cx: &App,
    ) -> std::collections::BTreeMap<agent_screen_model::model::WindowId, (DisplayId, i32)> {
        self.core.read(cx).displays.space_eligible()
    }
}
