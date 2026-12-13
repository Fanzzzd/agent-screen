//! Keeps a placed window on its Agent Display while other layouts settle.

use super::{MoveAuth, ReopenCheck, held, place_once_for_lifetime};
use crate::control::agent::windows::reopen::{
    forget_reopened_for_pid, forget_reopened_if_token, keep_reopened_with_user,
    reopened_can_return, reopened_user_took_for,
};
use crate::control::off;
use crate::core::Core;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, WindowTarget};
use gpui::{AsyncApp, Entity};
use std::time::Duration;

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
    };
    cx.spawn(async move |cx: &mut AsyncApp| guard.watch(cx).await)
        .detach();
}

/// What one look at the guarded window found.
enum Look {
    /// No longer ours, or gone: the watch ends.
    Over,
    /// Where it should be, or not ours to move now.
    Fine,
    /// On the user's screen.
    Left,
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
}

impl Guard {
    fn still_ours(&self, c: &Core) -> bool {
        let (target, id) = (self.target, self.id);
        self.request_seq
            .is_none_or(|s| c.is_current_window_request(id, s))
            && c.displays.get(id).is_some_and(|d| {
                (d.kind, d.lifetime) == self.initial
                    && d.is_live()
                    && !d.takeover
                    && !d.is_handing_over(target.window_id)
                    && d.records.contains_key(&target.window_id)
                    && d.record_serial(target.window_id) == self.expected_serial
                    && !d.returned.contains(&target.window_id)
            })
            && self
                .reopen_token
                .is_none_or(|tok| reopened_can_return(target, tok))
    }

    async fn watch(&self, cx: &mut AsyncApp) {
        // 3 s of looking, not counting while displays change, up to 10 s.
        let mut looks = 0;
        for _ in 0..40 {
            if looks == 12 {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            // While another display comes or goes, this one moves and its
            // windows follow a moment apart: the window only seems to have
            // left. Putting it back then would put it on another display.
            if cg::displays_changed_within(Duration::from_millis(1000)) {
                continue;
            }
            looks += 1;
            match self.look(cx).await {
                Look::Over => return,
                Look::Fine => continue,
                Look::Left => {}
            }
            if !held(self.target, self.id, cx).await && self.put_back(cx).await {
                return;
            }
        }
    }

    /// Whether the window is still the display's and still on it.
    async fn look(&self, cx: &mut AsyncApp) -> Look {
        let (target, id) = (self.target, self.id);
        let (request_seq, reopen_token) = (self.request_seq, self.reopen_token);
        let (initial, expected_serial) = (self.initial, self.expected_serial);
        // Ended, replaced, taken back by the user, superseded by a newer
        // placement/Hand Over, or closed: no longer ours to keep. Check
        // display record ownership FIRST before touching reopen state (#413).
        let (same_live_recorded, in_takeover) = self.core.read_with(cx, |c, _| {
            if request_seq.is_some_and(|s| !c.is_current_window_request(id, s)) {
                return (false, false);
            }
            c.displays.get(id).map_or((false, false), |d| {
                let live = (d.kind, d.lifetime) == initial
                    && d.is_live()
                    && !d.is_handing_over(target.window_id)
                    && d.records.contains_key(&target.window_id)
                    && d.record_serial(target.window_id) == expected_serial
                    && !d.returned.contains(&target.window_id);
                let live = live && reopen_token.is_none_or(|tok| reopened_can_return(target, tok));
                (live, d.takeover)
            })
        });
        if !same_live_recorded {
            return Look::Over;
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
            return Look::Over;
        }
        if in_takeover || crate::mac::input::viewer_watching_window(target.window_id) {
            return Look::Fine;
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
        if on_virtual && !aerospace_tiles {
            Look::Fine
        } else {
            Look::Left
        }
    }

    /// Places the window that left the display again. True when the watch
    /// ends.
    async fn put_back(&self, cx: &mut AsyncApp) -> bool {
        let (target, id) = (self.target, self.id);
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return false;
        }
        let Some(now) = off(cx, move || {
            windows::find(target.window_id)
                .filter(|w| w.target == target)
                .map(|w| (w.app, w.bounds))
        })
        .await
        else {
            return true;
        };
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return false;
        }
        if let Some(auth) = self.move_auth.clone() {
            let allowed = off(cx, move || auth.allowed_now(target.window_id)).await;
            if !allowed {
                return true;
            }
            if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
                return false;
            }
        }
        // A reopened window the user has since activated or used stays
        // with them, and stops being this display's.
        if let Some(tok) = self.reopen_token
            && off(cx, move || reopened_user_took_for(target, Some(tok))).await
        {
            return self.keep_with_user(cx);
        }
        log::info!(
            "window {} left display {id} after placing, for {now:?}; placing again",
            target.window_id,
        );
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
        if placed.is_err()
            && let Some(tok) = self.reopen_token
        {
            return off(cx, move || {
                !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
            })
            .await;
        }
        false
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
            log::info!(
                "window {} left display {id} after placing; the user has used its app since the reopen, so it stays with them",
                target.window_id,
            );
        }
        committed
    }
}
