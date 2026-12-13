//! One window's turn in a regather pass (`Shell::schedule_regather`): what
//! each step of `agent_screen_model::regather` does to it.

use super::{RegatherRecord, Shell, main_screen_name, user_screens};
use crate::control::agent::{
    forget_reopened_for_pid, keep_reopened_with_user, reopened_can_return, reopened_token,
    reopened_user_took_for,
};
use crate::dismissal;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::regather::{self, Place, Regather};
use gpui::{App, AsyncApp, Context, WeakEntity};

/// Whether the pass goes on with the next window or ends.
pub(super) enum Flow {
    Next,
    Stop,
}

/// A window recorded on a live display, in the regather of one `generation`.
pub(super) struct Subject<'a> {
    pub(super) this: &'a WeakEntity<Shell>,
    pub(super) generation: u64,
    pub(super) id: DisplayId,
    pub(super) target: WindowTarget,
}

/// Where a window was found, read off the main thread.
pub(super) struct Look {
    pub(super) own: Rect,
    pub(super) users: Vec<Rect>,
    pub(super) frame: Option<Rect>,
    /// Absent from the frame lookup while alive on a Space its display
    /// doesn't show.
    pub(super) on_hidden_space: bool,
}

/// What the reopen record says before a window is put back.
#[derive(Clone, Copy)]
struct Reopen {
    token: Option<u64>,
    serial: Option<u64>,
    lifetime: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UsersReopenCheck {
    Proceed,
    KeepWithUser,
    Abort,
}

/// True when the user used the app of the reopened `target` since its
/// reopen `token`.
async fn user_took(cx: &AsyncApp, target: WindowTarget, token: u64) -> bool {
    cx.background_executor()
        .spawn(async move { reopened_user_took_for(target, Some(token)) })
        .await
}

impl Subject<'_> {
    fn window(&self) -> u32 {
        self.target.window_id
    }

    /// None once a newer regather started; else whether the window is still
    /// recorded on its display.
    pub(super) fn owns(&self, cx: &mut AsyncApp) -> Option<bool> {
        self.this
            .update(cx, |shell, cx| {
                shell.regather_owns(self.generation, self.id, self.target, cx)
            })
            .ok()
            .flatten()
    }

    /// The window is still recorded here, this regather is the latest, the
    /// reopen `token` still lets it return, and no hand-over or newer
    /// placement changed the record from `serial`.
    fn returnable(&self, shell: &Shell, token: u64, serial: Option<u64>, cx: &App) -> bool {
        let window = self.window();
        shell.regather_owns(self.generation, self.id, self.target, cx) == Some(true)
            && reopened_can_return(self.target, token)
            && shell
                .core
                .read(cx)
                .displays
                .get(self.id)
                .is_some_and(|d| !d.is_handing_over(window) && d.record_serial(window) == serial)
    }

    /// The window stays with the user: its record goes from the display.
    fn keep_with_user(&self, shell: &mut Shell, cx: &mut Context<Shell>) {
        let (id, target) = (self.id, self.target);
        shell.core.update(cx, |core, cx| {
            keep_reopened_with_user(core, id, target);
            cx.notify();
        });
    }

    /// Where the window is, and where the displays are.
    pub(super) async fn look(&self, cx: &AsyncApp) -> Look {
        let (id, target) = (self.id, self.target);
        cx.background_executor()
            .spawn(async move {
                // By owner too: a remote panel may miss a targeted lookup
                // while the full list has it.
                let own = cg::display_bounds(id);
                let users = user_screens();
                let frame = cg::routing_window_bounds(target);
                // A window on a hidden Space can be absent from the frame
                // lookup while still alive in SkyLight; never let regather
                // count it as vanished.
                let on_hidden_space = frame.is_none() && {
                    let (held, unshown) = cg::spaces(target.window_id);
                    held > 0 && unshown > 0
                };
                Look {
                    own,
                    users,
                    frame,
                    on_hidden_space,
                }
            })
            .await
    }

    /// This regather's view of the window's record, as the step is decided,
    /// with no wait between this and marking: a placement may have dropped
    /// the mark during the look. None once a newer regather started; Some
    /// None once the record went.
    pub(super) fn marked(&self, cx: &mut AsyncApp) -> RegatherRecord {
        self.this
            .update(cx, |shell, cx| {
                shell.regather_record(self.generation, self.id, self.target, cx)
            })
            .unwrap_or(RegatherRecord::Superseded)
    }

    /// The window is on a Space its display doesn't show: it keeps its
    /// record, unless the user used its app since the reopen.
    pub(super) async fn on_hidden_space(&self, cx: &mut AsyncApp) {
        let window = self.window();
        let (reopen_tok, expected_serial) = self
            .this
            .update(cx, |shell, cx| {
                let serial = shell
                    .core
                    .read(cx)
                    .displays
                    .get(self.id)
                    .and_then(|d| d.record_serial(window));
                (reopened_token(self.target), serial)
            })
            .unwrap_or((None, None));
        if let Some(tok) = reopen_tok
            && user_took(cx, self.target, tok).await
        {
            // Verify live hidden-Space status and commit
            // `keep_reopened_with_user` atomically while holding both `Core`
            // and the per-window lane lock so a returning window is never
            // dropped (#413).
            let kept = self
                .this
                .update(cx, |shell, cx| {
                    windows::try_in_window_lane(window, || {
                        if !self.returnable(shell, tok, expected_serial, cx) {
                            return false;
                        }
                        let frame = cg::routing_window_bounds(self.target);
                        let (held, unshown) = cg::spaces(window);
                        let still_hidden = frame.is_none()
                            && held > 0
                            && unshown > 0
                            && windows::physical_display_of(self.target).is_none();
                        if still_hidden && reopened_can_return(self.target, tok) {
                            self.keep_with_user(shell, cx);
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
                return;
            }
        }
        log::debug!(
            "regather: window {window} of display {} is still on a hidden Space; keeping record",
            self.id
        );
        self.this.update(cx, Shell::gather_stray_spaces).ok();
    }

    /// The window fell off its display: put it back, up to a few tries.
    pub(super) async fn put_back(
        &self,
        cx: &mut AsyncApp,
        state: &mut Regather,
        look: &Look,
        place: Place,
    ) -> Flow {
        let (id, target, window) = (self.id, self.target, self.window());
        let reopen = self
            .this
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
            });
        if place == Place::Users
            && let Some(tok) = reopen.token
            && user_took(cx, target, tok).await
        {
            match self.users_reopen_check(cx, tok, reopen.serial) {
                UsersReopenCheck::KeepWithUser => {
                    log::info!(
                        "regather: window {window} fell onto the user's screen; the user has used its app since the reopen, so it stays with them"
                    );
                    return Flow::Next;
                }
                UsersReopenCheck::Abort => return Flow::Next,
                UsersReopenCheck::Proceed => {}
            }
        }
        // Decided with the times it went home so far: a Take Back in its
        // lane meanwhile cancels the move, and one after it sends the window
        // home.
        let seen = self
            .this
            .update(cx, |shell, cx| {
                shell
                    .regather_owns(self.generation, id, target, cx)
                    .map(|owns| owns.then(|| windows::times_returned(window)))
            })
            .ok()
            .flatten();
        let Some(seen) = seen else {
            return Flow::Stop;
        };
        let Some(seen) = seen else {
            return Flow::Next;
        };
        let (moved, after) = self.move_back(cx, look, seen, reopen).await;
        if moved.is_err() && self.keep_if_user_took(cx, reopen).await {
            return Flow::Next;
        }
        state.after_put_back(window, id, after);
        log::info!(
            "window {window} fell off display {id} as the displays changed, now at {:?}; put back (try {}): {moved:?}",
            look.frame,
            state.tries(window, id)
        );
        Flow::Next
    }

    /// Check the live user-display location and commit
    /// `keep_reopened_with_user` atomically while holding both `Core` and
    /// the per-window lane lock (#413).
    fn users_reopen_check(
        &self,
        cx: &mut AsyncApp,
        tok: u64,
        expected_serial: Option<u64>,
    ) -> UsersReopenCheck {
        let (window, target) = (self.window(), self.target);
        self.this
            .update(cx, |shell, cx| {
                windows::try_in_window_lane(window, || {
                    if !self.returnable(shell, tok, expected_serial, cx) {
                        return UsersReopenCheck::Abort;
                    }
                    if windows::confirmed_on_user_display(target)
                        && reopened_can_return(target, tok)
                    {
                        self.keep_with_user(shell, cx);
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
            .unwrap_or(UsersReopenCheck::Abort)
    }

    /// Move the window home unless a Take Back came in its lane, and read
    /// where the move left it at once: home now and on the user's screen at
    /// a later pass, its app moved it away.
    async fn move_back(
        &self,
        cx: &AsyncApp,
        look: &Look,
        seen: u64,
        reopen: Reopen,
    ) -> (Result<(), String>, Place) {
        let (id, target, window, own) = (self.id, self.target, self.window(), look.own);
        let users = look.users.clone();
        let users_for_lane = look.users.clone();
        cx.background_executor()
            .spawn(async move {
                let moved = windows::put_back_unless_returned_if(target, own, seen, move || {
                    may_put_back(id, target, window, reopen, &users_for_lane)
                });
                let after = regather::place(
                    cg::routing_window_bounds(target),
                    cg::display_bounds(id),
                    &users,
                );
                (moved, after)
            })
            .await
    }

    /// A move failed: when the user used the reopened window's app, take it
    /// off the display. True when the window stayed with the user.
    async fn keep_if_user_took(&self, cx: &mut AsyncApp, reopen: Reopen) -> bool {
        let (id, target, window) = (self.id, self.target, self.window());
        let (Some(tok), Some(ser), Some(lt)) = (reopen.token, reopen.serial, reopen.lifetime)
        else {
            return false;
        };
        if !user_took(cx, target, tok).await {
            return false;
        }
        let off_id = cx
            .background_executor()
            .spawn(async move {
                windows::return_reopened_if(target, id, || {
                    reopened_can_return(target, tok)
                        && windows::has_record_serial(id, lt, window, ser, None)
                })
            })
            .await;
        if !off_id {
            return false;
        }
        let committed = self
            .this
            .update(cx, |shell, cx| {
                windows::try_in_window_lane(window, || {
                    if self.returnable(shell, tok, reopen.serial, cx)
                        && windows::confirmed_on_user_display(target)
                        && reopened_can_return(target, tok)
                    {
                        self.keep_with_user(shell, cx);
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
        }
        committed
    }

    /// The window is in no window list twice: its app closed it.
    pub(super) fn vanished(&self, cx: &mut AsyncApp) {
        let (id, window) = (self.id, self.window());
        log::warn!(
            "window {window} of display {id} is gone after the displays changed, in no window list twice: its app closed it"
        );
        forget_reopened_for_pid(self.target);
        if self.owns(cx) == Some(true) {
            self.this
                .update(cx, |shell, cx| shell.regather_forget(id, window, cx))
                .ok();
        }
    }

    /// The window left its display on its own. Marked only while this
    /// regather is the latest: a newer display change may have moved it.
    pub(super) fn left(&self, cx: &mut AsyncApp, frame: Option<Rect>) {
        let (id, window) = (self.id, self.window());
        if self.owns(cx) == Some(true) {
            log::info!(
                "window {window} left display {id} on its own after the displays changed, now at {frame:?}: its app or the user moved it, and it stays there as a stray"
            );
            self.this
                .update(cx, |shell, cx| shell.regather_mark(id, window, true, cx))
                .ok();
        }
    }

    /// The window that left its display on its own is home again.
    pub(super) fn returned(&self, cx: &mut AsyncApp) {
        let (id, window) = (self.id, self.window());
        log::info!("window {window}, which had left display {id} on its own, is home again");
        if self.owns(cx) == Some(true) {
            self.this
                .update(cx, |shell, cx| shell.regather_mark(id, window, false, cx))
                .ok();
        }
    }

    /// The window stayed off its display after every try: give it back to
    /// the user's screen.
    pub(super) async fn hand_to_user(&self, cx: &mut AsyncApp, state: &mut Regather) -> Flow {
        let (id, target, window) = (self.id, self.target, self.window());
        // None once superseded; Some(None) once the record went meanwhile.
        let found = self
            .this
            .update(cx, |shell, cx| {
                shell
                    .regather_owns(self.generation, id, target, cx)
                    .map(|owns| {
                        owns.then(|| (shell.record_home(id, window, cx), main_screen_name()))
                    })
            })
            .ok()
            .flatten();
        let Some(found) = found else {
            return Flow::Stop;
        };
        let Some((home, main_name)) = found else {
            return Flow::Next;
        };
        let returned = cx
            .background_executor()
            .spawn(async move { dismissal::give_back(target, home.as_ref(), main_name.as_deref()) })
            .await;
        let forget = state.handed(window, id, returned);
        log::warn!(
            "window {window} stayed off display {id} after {} tries to put it back; returned to the user's screen: {returned}{}",
            regather::MAX_TRIES,
            if forget { "" } else { "; it keeps its record" }
        );
        if forget && self.owns(cx) == Some(true) {
            self.this
                .update(cx, |shell, cx| shell.regather_forget(id, window, cx))
                .ok();
        }
        Flow::Next
    }
}

/// Whether the put-back may still go on inside the move lane: the record is
/// as it was, and a reopened window the user took stays where it is.
fn may_put_back(
    id: DisplayId,
    target: WindowTarget,
    window: u32,
    reopen: Reopen,
    users: &[Rect],
) -> bool {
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
    if !reopened_can_return(target, tok) || !windows::has_record_serial(id, lt, window, ser, None) {
        return false;
    }
    if !user_took {
        return true;
    }
    // Live location check inside the move lane so a window that moved onto
    // the user's screen while waiting is never pulled away (#413).
    let live_place = regather::place(
        cg::routing_window_bounds(target),
        cg::display_bounds(id),
        users,
    );
    live_place != Place::Users
        && reopened_can_return(target, tok)
        && windows::has_record_serial(id, lt, window, ser, None)
}
