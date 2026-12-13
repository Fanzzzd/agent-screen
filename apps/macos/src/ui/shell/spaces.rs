use super::Shell;
use crate::control::agent::{
    keep_reopened_with_user, reopened_can_return, reopened_token, reopened_user_took_for,
};
use crate::mac::{cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::spaces::{self, Candidate};
use gpui::{App, AsyncApp, Context, WeakEntity};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
    #[expect(
        clippy::unused_self,
        reason = "the hook in main.rs calls it on the Shell it looked up"
    )]
    pub(crate) fn put_back_stranded(&mut self, id: DisplayId, cx: &mut Context<Self>) {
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
    pub(crate) fn gather_stray_spaces(&mut self, cx: &mut Context<Self>) {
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
                    stray_moves(cx, windows).await
                };
                if let Some(moves) = moves {
                    let Ok(wanted) = this.update(cx, |shell, _| shell.space_moves.wanted(&moves))
                    else {
                        return;
                    };
                    for idx in 0..wanted.len() {
                        match next_stray(&this, cx, &wanted[idx..], epoch, &uuids) {
                            Pick::Ended => return,
                            // A newer Space/screen change arrived: abandon stale moves and rescan.
                            Pick::Rescan => break,
                            Pick::Skip => {}
                            Pick::Stray(stray) => stray.gather(cx, &space_epoch, epoch).await,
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

/// Which windows sit on a Space their display doesn't show, and the display
/// UUIDs it read to tell (off the main thread). `None` moves when the
/// Spaces can't be read.
async fn stray_moves(
    cx: &AsyncApp,
    windows: std::collections::BTreeMap<u32, (DisplayId, i32)>,
) -> (HashMap<DisplayId, String>, Option<Vec<(u32, u64)>>) {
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
}

/// What to do with the next window of a gather.
enum Pick<'a> {
    /// The Shell is gone: the gather ends.
    Ended,
    /// A newer Space or screen change arrived: the rest is stale.
    Rescan,
    /// This window has no owner on a display any more.
    Skip,
    Stray(Stray<'a>),
}

/// The record of a window on a Space its display doesn't show: the
/// window, the Space to move it to, and what was read when it was picked.
struct Stray<'a> {
    this: &'a WeakEntity<Shell>,
    window: u32,
    space: u64,
    id: DisplayId,
    pid: i32,
    uuid: String,
    seen: u64,
}

/// What the reopen record says before a stray window moves.
#[derive(Clone, Copy)]
struct Reopen {
    token: Option<u64>,
    serial: Option<u64>,
    lifetime: Option<u64>,
}

/// Pick `wanted[0]` for a move, after its window is seen still recorded on
/// a display: a newer change in between, or a window with no owner, forgets
/// the moves still asked of the tracker.
fn next_stray<'a>(
    this: &'a WeakEntity<Shell>,
    cx: &mut AsyncApp,
    wanted: &[(u32, u64)],
    epoch: u64,
    uuids: &HashMap<DisplayId, String>,
) -> Pick<'a> {
    let (window, space) = wanted[0];
    let check = this
        .update(cx, |shell, cx| {
            if shell.space_gather_again || shell.space_epoch.load(Ordering::SeqCst) != epoch {
                for &(w, s) in wanted {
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
    match check {
        None => Pick::Ended,
        Some(None) => Pick::Rescan,
        Some(Some(None)) => Pick::Skip,
        Some(Some(Some((id, pid, uuid, seen)))) => Pick::Stray(Stray {
            this,
            window,
            space,
            id,
            pid,
            uuid,
            seen,
        }),
    }
}

impl Stray<'_> {
    fn target(&self) -> WindowTarget {
        WindowTarget {
            pid: self.pid,
            window_id: self.window,
        }
    }

    /// Move the window to the Space its display shows, unless the user used
    /// the reopened window's app since the reopen.
    async fn gather(&self, cx: &mut AsyncApp, space_epoch: &Arc<AtomicU64>, epoch: u64) {
        let (window, space, id) = (self.window, self.space, self.id);
        let reopen = self.reopen(cx);
        if let Some(tok) = reopen.token
            && self.user_took(cx, tok).await
            && self.keep_with_user_if_stray(cx, tok, reopen.serial)
        {
            log::info!(
                "spaces: window {window} stays on its Space; the user used its app since the reopen"
            );
            return;
        }
        match self.move_to_space(cx, space_epoch, epoch, reopen).await {
            windows::SpaceMove::Moved => {
                log::info!("spaces: moved window {window} of display {id} to Space {space}");
            }
            windows::SpaceMove::Skipped => self.after_skipped(cx, reopen).await,
            windows::SpaceMove::Unavailable => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    log::warn!(
                        "spaces: this macOS can't move window {window} of display {id} to Space {space}: SkyLight lacks the bridged Space move"
                    );
                });
            }
        }
    }

    fn reopen(&self, cx: &mut AsyncApp) -> Reopen {
        let (id, window, target) = (self.id, self.window, self.target());
        self.this
            .update(cx, |shell, cx| {
                let d = shell.core.read(cx).displays.get(id);
                Reopen {
                    token: reopened_token(target),
                    serial: d.and_then(|d| d.record_serial(window)),
                    lifetime: d.map(|d| d.lifetime),
                }
            })
            .unwrap_or(Reopen {
                token: None,
                serial: None,
                lifetime: None,
            })
    }

    async fn user_took(&self, cx: &AsyncApp, token: u64) -> bool {
        let target = self.target();
        cx.background_executor()
            .spawn(async move { reopened_user_took_for(target, Some(token)) })
            .await
    }

    /// The window is still the display's, the reopen `token` still lets it
    /// return, and the record is as it was at `serial`.
    fn returnable(&self, shell: &Shell, token: u64, serial: Option<u64>, cx: &App) -> bool {
        let (id, window) = (self.id, self.window);
        reopened_can_return(self.target(), token)
            && shell.core.read(cx).displays.space_eligible().get(&window) == Some(&(id, self.pid))
            && shell
                .core
                .read(cx)
                .displays
                .get(id)
                .is_some_and(|d| !d.is_handing_over(window) && d.record_serial(window) == serial)
    }

    /// While holding both `Core` and the window's lane lock: when the window
    /// still strays and may return, it stays with the user. True when kept.
    fn keep_with_user_if_stray(&self, cx: &mut AsyncApp, token: u64, serial: Option<u64>) -> bool {
        let (id, window, space, target) = (self.id, self.window, self.space, self.target());
        self.this
            .update(cx, |shell, cx| {
                windows::try_in_window_lane(window, || {
                    if !self.returnable(shell, token, serial, cx) {
                        return false;
                    }
                    let still_stray = windows::physical_display_of(target).is_none()
                        && windows::still_stray_on_space(window, self.pid, &self.uuid, space);
                    if still_stray && reopened_can_return(target, token) {
                        shell.space_moves.forget(window, space);
                        shell.core.update(cx, |core, cx| {
                            keep_reopened_with_user(core, id, target);
                            cx.notify();
                        });
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    async fn move_to_space(
        &self,
        cx: &AsyncApp,
        space_epoch: &Arc<AtomicU64>,
        epoch: u64,
        reopen: Reopen,
    ) -> windows::SpaceMove {
        let (window, space, id, pid, seen) =
            (self.window, self.space, self.id, self.pid, self.seen);
        let target = self.target();
        let (epoch_ref, uuid) = (space_epoch.clone(), self.uuid.clone());
        cx.background_executor()
            .spawn(async move {
                windows::move_to_space_unless_returned_if(
                    window,
                    id,
                    pid,
                    &uuid,
                    space,
                    seen,
                    &epoch_ref,
                    epoch,
                    move || may_move(id, target, window, reopen),
                )
            })
            .await
    }

    /// A move was skipped: when the user used the reopened window's app, it
    /// stays on the Space it is on.
    async fn after_skipped(&self, cx: &mut AsyncApp, reopen: Reopen) {
        let (id, window, space, target) = (self.id, self.window, self.space, self.target());
        let user_took = match reopen.token {
            Some(tok) => self.user_took(cx, tok).await,
            None => false,
        };
        self.this
            .update(cx, |shell, cx| {
                shell.space_moves.forget(window, space);
                if user_took && let Some(tok) = reopen.token {
                    windows::try_in_window_lane(window, || {
                        if self.returnable(shell, tok, reopen.serial, cx)
                            && windows::physical_display_of(target).is_none()
                            && windows::still_stray_on_space(window, self.pid, &self.uuid, space)
                            && reopened_can_return(target, tok)
                        {
                            shell.core.update(cx, |core, cx| {
                                keep_reopened_with_user(core, id, target);
                                cx.notify();
                            });
                        }
                    });
                }
            })
            .ok();
    }
}

/// Whether the move may go on inside the move lane: the record is as it
/// was, and a reopened window the user took stays where it is.
fn may_move(id: DisplayId, target: WindowTarget, window: u32, reopen: Reopen) -> bool {
    let (Some(ser), Some(lt)) = (reopen.serial, reopen.lifetime) else {
        return false;
    };
    if !windows::has_record_serial(id, lt, window, ser, None) {
        return false;
    }
    let Some(tok) = reopen.token else {
        return true;
    };
    if !reopened_can_return(target, tok) {
        return false;
    }
    let user_took = reopened_user_took_for(target, Some(tok));
    !user_took
        && reopened_can_return(target, tok)
        && windows::has_record_serial(id, lt, window, ser, None)
}
