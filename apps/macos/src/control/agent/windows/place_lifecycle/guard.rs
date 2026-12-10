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
#[allow(clippy::too_many_arguments)]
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
    let core = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let still_ours = |c: &Core| {
            request_seq.is_none_or(|s| c.is_current_window_request(id, s))
                && c.displays.get(id).is_some_and(|d| {
                    (d.kind, d.lifetime) == initial
                        && d.is_live()
                        && !d.takeover
                        && !d.is_handing_over(target.window_id)
                        && d.records.contains_key(&target.window_id)
                        && d.record_serial(target.window_id) == expected_serial
                        && !d.returned.contains(&target.window_id)
                })
                && reopen_token.is_none_or(|tok| reopened_can_return(target, tok))
        };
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
            // Ended, replaced, taken back by the user, superseded by a newer
            // placement/Hand Over, or closed: no longer ours to keep. Check
            // display record ownership FIRST before touching reopen state (#413).
            let (same_live_recorded, in_takeover) = core.read_with(cx, |c, _| {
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
                    let live =
                        live && reopen_token.is_none_or(|tok| reopened_can_return(target, tok));
                    (live, d.takeover)
                })
            });
            if !same_live_recorded {
                return;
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
                return;
            }
            if in_takeover || crate::mac::input::viewer_watching_window(target.window_id) {
                continue;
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
                continue;
            }
            if !held(target, id, cx).await {
                if !core.read_with(cx, |c, _| still_ours(c)) {
                    continue;
                }
                let Some(now) = off(cx, move || {
                    windows::find(target.window_id)
                        .filter(|w| w.target == target)
                        .map(|w| (w.app, w.bounds))
                })
                .await
                else {
                    return;
                };
                if !core.read_with(cx, |c, _| still_ours(c)) {
                    continue;
                }
                if let Some(ref auth) = move_auth {
                    let auth = auth.clone();
                    let allowed = off(cx, move || auth.allowed_now(target.window_id)).await;
                    if !allowed {
                        return;
                    }
                    if !core.read_with(cx, |c, _| still_ours(c)) {
                        continue;
                    }
                }
                // A reopened window the user has since activated or used stays
                // with them, and stops being this display's — checking live
                // location and committing `keep_reopened_with_user` atomically
                // while holding both `Core` and the per-window lane lock (#413).
                if let Some(tok) = reopen_token
                    && off(cx, move || reopened_user_took_for(target, Some(tok))).await
                {
                    let committed = core.update(cx, |c, cx| {
                        windows::try_in_window_lane(target.window_id, || {
                            if still_ours(c)
                                && windows::confirmed_on_user_display(target)
                                && still_ours(c)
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
                        return;
                    }
                    continue;
                }
                log::info!(
                    "window {} left display {id} after placing, for {now:?}; placing again",
                    target.window_id,
                );
                let placed = place_once_for_lifetime(
                    &core,
                    target,
                    id,
                    Some(initial),
                    move_auth.clone(),
                    None,
                    request_seq,
                    expected_serial,
                    None,
                    reopen_token
                        .map(ReopenCheck::Token)
                        .unwrap_or(ReopenCheck::None),
                    cx,
                )
                .await;
                if placed.is_err()
                    && let Some(tok) = reopen_token
                    && off(cx, move || {
                        !reopened_can_return(target, tok)
                            || reopened_user_took_for(target, Some(tok))
                    })
                    .await
                {
                    return;
                }
            }
        }
    })
    .detach();
}
