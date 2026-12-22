//! Keeps a window on its Agent Display while other layouts settle, after a
//! placement or a real input gesture.

use super::gesture::{Gesture, Latest};
use super::{MoveAuth, ReopenCheck, held, place_once_for_lifetime};
use crate::control::agent::windows::reopen::{
    forget_reopened_for_pid, forget_reopened_if_token, keep_reopened_with_user,
    reopened_can_return, reopened_user_took_for,
};
use crate::control::off;
use crate::core::Core;
use crate::loan::Baseline;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::containment::{End, Policy, Sight, Step, Watch};
use gpui::{App, AsyncApp, Entity};
use std::time::{Duration, Instant};

/// Watch a window just placed for 3 s more, and place it again if it leaves
/// the display. AeroSpace files a window that opened on the user's screen in
/// their workspace, and a layout pass that began before the window moved
/// puts it back there, a second or more later when the pass is slow. Nothing
/// moves it again after that, so it would stay on the user's screen. Stops
/// once the user takes the window back.
pub(in crate::control::agent) fn guard_placed_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    move_auth: Option<MoveAuth>,
    request_seq: Option<u64>,
    reopen_token: Option<u64>,
    cx: &mut AsyncApp,
) {
    let Some((initial, expected_serial)) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .filter(|d| d.is_live())
            .map(|d| ((d.kind, d.lifetime), d.record_serial(target.window_id)))
    }) else {
        return;
    };
    let guard = Guard {
        core: core.clone(),
        target,
        id,
        move_auth,
        request_seq,
        reopen_token,
        initial,
        expected_serial,
        gesture: None,
    };
    cx.spawn(async move |cx: &mut AsyncApp| guard.watch(cx).await)
        .detach();
}

/// Watch the windows real input `request` went to for 3 s, and put back
/// one that leaves the display because of it, as when a click makes an app
/// resize its window onto the user's screen. The user's first touch of the
/// mouse or keyboard ends the watch, and the window stays where it is.
/// Without a `baseline`, no input went out or it was the user's own window.
pub(crate) fn guard_after_real_input(
    core: &Entity<Core>,
    request: u64,
    baseline: Option<Baseline>,
    cx: &mut App,
) {
    let Some(baseline) = baseline else {
        return;
    };
    let (id, still) = (baseline.display, baseline.still);
    for (target, before) in baseline.windows {
        let Some((initial, expected_serial, recorded)) = core
            .read(cx)
            .displays
            .get(id)
            .filter(|d| d.is_live())
            .map(|d| {
                let window = target.window_id;
                (
                    (d.kind, d.lifetime),
                    d.record_serial(window),
                    d.records.contains_key(&window),
                )
            })
        else {
            return;
        };
        let guard = Guard {
            core: core.clone(),
            target,
            id,
            move_auth: Some(MoveAuth::RealInput(still)),
            request_seq: None,
            reopen_token: None,
            initial,
            expected_serial,
            gesture: Some(Gesture {
                request,
                before,
                recorded,
                latest: Latest::begin(target.window_id, request),
                since: Instant::now(),
            }),
        };
        cx.spawn(async move |cx: &mut AsyncApp| guard.watch(cx).await)
            .detach();
    }
}

struct Guard {
    core: Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    move_auth: Option<MoveAuth>,
    request_seq: Option<u64>,
    reopen_token: Option<u64>,
    initial: (crate::model::DisplayKind, u64),
    expected_serial: Option<u64>,
    /// The real input this watch follows. None after a placement.
    gesture: Option<Gesture>,
}

impl Guard {
    /// Whether this window is still recorded on the same live display for this
    /// placement, and whether the display is currently in Takeover. Checks
    /// display record ownership before touching reopen state (#413).
    fn ownership(&self, c: &Core) -> (bool, bool) {
        let (target, id) = (self.target, self.id);
        if self
            .request_seq
            .is_some_and(|s| !c.is_current_window_request(id, s))
        {
            return (false, false);
        }
        let recorded = self.gesture.as_ref().is_none_or(|g| g.recorded);
        if self.gesture.as_ref().is_some_and(|g| !g.latest.holds()) {
            return (false, false);
        }
        c.displays.get(id).map_or((false, false), |d| {
            let live = (d.kind, d.lifetime) == self.initial
                && d.is_live()
                && !d.is_handing_over(target.window_id)
                && d.records.contains_key(&target.window_id) == recorded
                && d.record_serial(target.window_id) == self.expected_serial
                && !d.returned.contains(&target.window_id)
                && self
                    .reopen_token
                    .is_none_or(|tok| reopened_can_return(target, tok));
            (live, d.takeover)
        })
    }

    fn still_ours(&self, c: &Core) -> bool {
        matches!(self.ownership(c), (true, false))
    }

    async fn watch(&self, cx: &mut AsyncApp) {
        let mut watch = Watch::new(if self.gesture.is_some() {
            Policy::RealInput
        } else {
            Policy::Placement
        });
        while let Some(wait) = watch.next_look() {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let sight = self.look(cx).await;
            let end = match watch.step(sight, self.user_still(cx).await) {
                Step::Wait => continue,
                Step::PutBack => {
                    if let Some(gesture) = &self.gesture {
                        if !gesture.recorded {
                            gesture.log_escape(self.target, "unrecorded", cx).await;
                            return;
                        }
                        let action = format!("put_back_{}", watch.put_backs());
                        gesture.log_escape(self.target, &action, cx).await;
                    }
                    match self.put_back(cx).await {
                        Some(end) => end,
                        None => continue,
                    }
                }
                Step::End(end) => end,
            };
            if sight == Sight::Away {
                self.leave_with_user(end, cx).await;
            }
            return;
        }
    }

    async fn user_still(&self, cx: &AsyncApp) -> bool {
        let Some(MoveAuth::RealInput(_)) = &self.move_auth else {
            return true;
        };
        self.may_move(cx).await
    }

    async fn may_move(&self, cx: &AsyncApp) -> bool {
        let Some(auth) = self.move_auth.clone() else {
            return true;
        };
        let window = self.target.window_id;
        off(cx, move || auth.allowed_now(window)).await
    }

    /// Real input's window is off its display for good: it stays there as a
    /// stray, so a later regather doesn't pull it from under the user.
    async fn leave_with_user(&self, end: End, cx: &mut AsyncApp) {
        let action = match end {
            End::UserActed => "left_user_acted",
            End::KeepsLeaving => "left_keeps_leaving",
            End::Settled | End::NotOurs | End::Takeover => return,
        };
        let Some(gesture) = &self.gesture else {
            return;
        };
        let (id, window) = (self.id, self.target.window_id);
        let ours = self.core.update(cx, |c, cx| {
            let ours = self.still_ours(c);
            if ours {
                c.displays.mark_left_on(id, window, true);
                cx.notify();
            }
            ours
        });
        if ours {
            gesture.log_escape(self.target, action, cx).await;
        }
    }

    async fn look(&self, cx: &mut AsyncApp) -> Sight {
        // While another display comes or goes, this one moves and its
        // windows follow a moment apart: the window only seems to have
        // left. Putting it back then would put it on another display.
        if cg::displays_changed_within(Duration::from_millis(1000)) {
            return Sight::DisplaysChanging;
        }
        let (target, reopen_token) = (self.target, self.reopen_token);
        // Ended, replaced, taken back by the user, superseded by a newer
        // placement/Hand Over, or closed: no longer ours to keep.
        let (same_live_recorded, in_takeover) = self.core.read_with(cx, |c, _| self.ownership(c));
        if !same_live_recorded {
            return Sight::Gone;
        }
        // Match both numeric window ID AND PID so a recycled window ID
        // belonging to another process is never mistaken for `target` (#413).
        let (on_screen_found, exists_anywhere) = off(cx, move || {
            let found = windows::find(target.window_id).is_some_and(|w| w.target == target);
            let anywhere = found
                || cg::listed(target.window_id).is_some_and(|w| w.pid == target.pid)
                || cg::all_windows().iter().any(|w| w.target == target);
            (found, anywhere)
        })
        .await;
        if !on_screen_found {
            if !exists_anywhere {
                if let Some(tok) = reopen_token {
                    forget_reopened_if_token(target, tok);
                } else {
                    forget_reopened_for_pid(target);
                }
            }
            return Sight::Gone;
        }
        if in_takeover {
            return Sight::Takeover;
        }
        // Displays move as others come and go, and their windows a
        // moment apart, so a window may seem to sit on the display next
        // door. Only one on the user's screen has really left.
        // AeroSpace that tiles agent displays may still hide it there.
        let (on_virtual, aerospace_tiles) = off(cx, move || {
            (
                windows::physical_display_of(target).is_some(),
                !crate::mac::aerospace::ignores_now()
                    && crate::mac::aerospace::AeroSpace::current().is_some(),
            )
        })
        .await;
        // After real input only the frame counts: asking AeroSpace at every
        // look costs a process, and a failed answer would read as an escape.
        if (on_virtual && (!aerospace_tiles || self.gesture.is_some()))
            || held(target, self.id, cx).await
        {
            Sight::Home
        } else {
            Sight::Away
        }
    }

    /// Put the window back. Some when the watch is over instead.
    async fn put_back(&self, cx: &mut AsyncApp) -> Option<End> {
        let (target, id) = (self.target, self.id);
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        let Some(now) = off(cx, move || {
            windows::find(target.window_id)
                .filter(|w| w.target == target)
                .map(|w| (w.app, w.bounds))
        })
        .await
        else {
            return Some(End::NotOurs);
        };
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        if !self.may_move(cx).await {
            return Some(End::UserActed);
        }
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        // A reopened window the user has since activated or used stays
        // with them, and stops being this display's.
        if let Some(tok) = self.reopen_token
            && off(cx, move || reopened_user_took_for(target, Some(tok))).await
        {
            return self.keep_with_user(cx).then_some(End::NotOurs);
        }
        if self.gesture.is_none() {
            tracing::info!(
                "window {} left display {id} after placing, for {now:?}; placing again",
                target.window_id,
            );
        }
        let w = target.window_id;
        let token = self.core.update(cx, |c, _| c.displays.turns.placing(w));
        let placed = place_once_for_lifetime(
            &self.core,
            target,
            id,
            Some(self.initial),
            self.move_auth.clone(),
            None,
            self.request_seq,
            self.expected_serial,
            None,
            self.reopen_token
                .map(ReopenCheck::Token)
                .unwrap_or(ReopenCheck::None),
            cx,
        )
        .await;
        self.core
            .update(cx, |c, _| c.displays.turns.placed(w, token));
        if let Err(why) = &placed
            && self.gesture.is_some()
        {
            tracing::info!("window {w} could not go back to display {id} after real input: {why}");
        }
        if placed.is_err()
            && let Some(tok) = self.reopen_token
            && off(cx, move || {
                !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
            })
            .await
        {
            return Some(End::NotOurs);
        }
        None
    }

    /// Checks the live location and commits `keep_reopened_with_user`
    /// atomically while holding both `Core` and the per-window lane lock
    /// (#413). True when the window stays with the user.
    fn keep_with_user(&self, cx: &mut AsyncApp) -> bool {
        let (target, id) = (self.target, self.id);
        let committed = self.core.update(cx, |c, cx| {
            windows::try_in_window_lane(target.window_id, || {
                if self.still_ours(c)
                    && windows::confirmed_on_user_display(target)
                    && self.still_ours(c)
                {
                    keep_reopened_with_user(c, id, target);
                    cx.notify();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
        });
        if committed {
            tracing::info!(
                "window {} left display {id} after placing; the user has used its app since the reopen, so it stays with them",
                target.window_id,
            );
        }
        committed
    }
}
