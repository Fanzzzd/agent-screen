//! Settles a Placement while following the requested window or its replacement.

use super::super::access::request::same_lifetime_in;
use super::super::displays::lifetime::{ended_during, takes_windows};
use super::super::place;
use super::opened::same_action;
use super::place_lifecycle::{
    REOPEN_USER_TAKEN_MSG, ReopenCheck, claim, guard_placed_with, held, place_once_for_lifetime,
    replacement,
};
use super::reopen::{
    forget_reopened_for_pid, forget_reopened_if_token, keep_reopened_with_user,
    release_reopen_claim, release_user_took_claim, reopened_can_return, reopened_user_took_for,
};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, windows};
use crate::model::{DisplayId, Origin, WindowTarget};
use agent_screen_model::new_window;
use agent_screen_model::new_window::{Follow, Next};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// Place a new window and wait until it is really on the display. A window
/// manager may not know about a window for a moment after it appears.
pub(in crate::control::agent) async fn settle(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    settle_following(core, target, id, Follow::App, None, None, &[], cx).await
}

/// `settle` for this window only, adopted after the action that started
/// at `acted`: if it closes, no other window of its app is placed instead,
/// and once a newer action supersedes that one, nothing is claimed or
/// moved (#342).
pub(in crate::control::agent) async fn settle_exact(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    acted: Instant,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    settle_following(core, target, id, Follow::Exact, Some(acted), None, &[], cx).await
}

/// Claim and place `target` on display `id`, following its app to another
/// window per `follow`. A reopened window (`reopen_token`) is claimed only
/// while no display has it but by a record in `stale`, those a reopen found
/// of its closed windows: that record moves here with its Origin and Home,
/// so a Handover stays one. None is touched unless the claim goes ahead,
/// and one put back if the window can't be placed.
#[expect(
    clippy::too_many_arguments,
    reason = "follow-up window settle threads core, display, session, and placement context"
)]
pub(in crate::control::agent) async fn settle_following(
    core: &Entity<Core>,
    mut target: WindowTarget,
    id: DisplayId,
    follow: Follow,
    action: Option<Instant>,
    reopen_token: Option<u64>,
    stale: &[(DisplayId, u32)],
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let Some(initial) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .filter(|d| d.is_live() && !d.takeover)
            .map(|d| (d.kind, d.lifetime))
    }) else {
        return Err(ended_during(core, id, cx));
    };
    let superseded = |window: u32| {
        ControlError::failed(format!(
            "a newer action on display {id} came before window {window} moved"
        ))
    };
    let current = |action: Option<Instant>| action.is_none_or(|at| same_action(id, at));
    if !current(action) {
        return Err(superseded(target.window_id));
    }
    if let Some(tok) = reopen_token
        && off(cx, move || {
            !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
        })
        .await
    {
        forget_reopened_if_token(target, tok);
        return Err(ControlError::failed(
            "the user activated or interacted with the app before its window reached the display; it stays with them",
        ));
    }
    let origin = core.read_with(cx, |c, _| c.displays.adopted_origin(id, target.pid));
    // The stale records the reopen's claim took over, to put back if the
    // window can't be placed.
    let mut moved_stale: Vec<(DisplayId, crate::model::Record)> = Vec::new();
    let mut claimed_serial = if let Some(tok) = reopen_token {
        let bundle = off(cx, move || app::bundle_id(target.pid)).await;
        let unrestricted = crate::autonomy::unrestricted();
        let wid = target.window_id;
        // Atomically verify no other display claimed or started handing over
        // this window in the gap after `find_ours`, and that it is no Kept
        // Window, none the user took back, and no Protected App's while No
        // restrictions is off (#413).
        let claimed = core.update(cx, |c, cx| {
            let live_and_ready = same_lifetime_in(c, id, Some(initial))
                && c.displays
                    .get(id)
                    .is_some_and(|d| d.is_live() && !d.takeover);
            let consented = !c.autonomy.kept.contains(wid)
                && !c.displays.get(id).is_some_and(|d| d.returned.contains(&wid))
                && !windows::is_users(wid)
                && (unrestricted || !c.autonomy.protected(bundle.as_deref()));
            let handing = c.displays.list.iter().any(|d| d.is_handing_over(wid));
            // Every record of it is one the reopen found stale.
            let records: Vec<(DisplayId, crate::model::Record)> = c
                .displays
                .list
                .iter()
                .filter_map(|d| d.records.get(&wid).map(|r| (d.id, r.clone())))
                .collect();
            let only_stale = records
                .iter()
                .all(|(d, r)| r.target == target && stale.contains(&(*d, wid)));
            if !live_and_ready
                || !consented
                || handing
                || !only_stale
                || !reopened_can_return(target, tok)
            {
                return None;
            }
            // A Handover stays one, with its way home; otherwise the stale
            // record's Origin, or the display's for the app.
            let (origin, home) = records
                .iter()
                .find(|(_, r)| r.origin == Origin::HandedOver)
                .or(records.first())
                .map_or((origin, None), |(_, r)| (r.origin, r.home.clone()));
            for (d, _) in &records {
                log::info!(
                    "launch: display {d}'s stale record of window {wid} moves to display {id} with the reopen"
                );
                c.displays.forget_on(*d, wid);
            }
            let serial = c.displays.claim_on(id, target, origin, home);
            if serial.is_some() {
                cx.notify();
            }
            Some((serial, records))
        });
        let Some((serial @ Some(_), records)) = claimed else {
            forget_reopened_if_token(target, tok);
            return Err(ControlError::failed(
                "the window was claimed or handed over to another display, or became the user's, before reopen settled",
            ));
        };
        moved_stale = records;
        serial
    } else {
        claim(core, id, target, origin, cx)
    };
    // AeroSpace may take a placed window back to its own layout a moment
    // later; then look again a while after, and `guard_placed` keeps
    // looking for 3 s past the answer. Even one that ignores Agent Displays
    // does: it files a new window that opened on the user's screen in their
    // workspace, and a layout pass begun before the window moved puts it
    // back there. Without AeroSpace a window placed is a window held.
    let aerospace_takes = cx
        .background_executor()
        .spawn(async { crate::mac::aerospace::AeroSpace::current().is_some() })
        .await;
    let look = if aerospace_takes { 200 } else { 30 };
    let mut last_error = None;
    for _ in 0..12 {
        if !takes_windows(core, id, cx) {
            if !moved_stale.is_empty() && !held(target, id, cx).await {
                core.update(cx, |c, cx| {
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
            }
            return Err(ended_during(core, id, cx));
        }
        // An app given a file may close the window it opened first and show
        // the document in another, as Pages does importing text: follow the
        // app to that one.
        let (closed, other) = replacement(core, target, follow, cx).await;
        match new_window::next(follow, closed, other) {
            Next::Keep => {}
            Next::Switch(other) => {
                log::info!(
                    "window {} closed while placing; following {} of the same app",
                    target.window_id,
                    other.window_id
                );
                target = other;
                claimed_serial = claim(core, id, target, origin, cx);
            }
            Next::Stop => {
                if let Some(tok) = reopen_token {
                    forget_reopened_if_token(target, tok);
                } else {
                    forget_reopened_for_pid(target);
                }
                core.update(cx, |c, cx| {
                    if same_lifetime_in(c, id, Some(initial)) {
                        c.displays
                            .forget_on_if(id, target.window_id, claimed_serial);
                    }
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
                return Err(ControlError::failed(format!(
                    "window {} closed before it reached the display",
                    target.window_id
                )));
            }
        }
        if !current(action) {
            // Claimed but not on the display: not the agent's after all.
            if !held(target, id, cx).await {
                core.update(cx, |c, cx| {
                    if same_lifetime_in(c, id, Some(initial)) {
                        c.displays
                            .forget_on_if(id, target.window_id, claimed_serial);
                    }
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
            }
            return Err(superseded(target.window_id));
        }
        if let Some(tok) = reopen_token {
            if claimed_serial.is_some_and(|ser| {
                !windows::has_record_serial(id, initial.1, target.window_id, ser, None)
            }) {
                return Err(ControlError::failed(
                    "the window's ownership changed before reopen settled",
                ));
            }
            if !reopened_can_return(target, tok) {
                return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
            }
            if off(cx, move || reopened_user_took_for(target, Some(tok))).await
                && !held(target, id, cx).await
            {
                let off_id = off(cx, move || {
                    windows::return_reopened_if(target, id, || {
                        reopened_can_return(target, tok)
                            && claimed_serial.is_none_or(|ser| {
                                windows::has_record_serial(
                                    id,
                                    initial.1,
                                    target.window_id,
                                    ser,
                                    None,
                                )
                            })
                    })
                })
                .await;
                let kept = off_id
                    && core.update(cx, |c, cx| {
                        windows::try_in_window_lane(target.window_id, || {
                            if same_lifetime_in(c, id, Some(initial))
                                && reopened_can_return(target, tok)
                                && c.displays.get(id).is_some_and(|d| {
                                    !d.is_handing_over(target.window_id)
                                        && d.record_serial(target.window_id) == claimed_serial
                                })
                                && windows::confirmed_on_user_display(target)
                                && reopened_can_return(target, tok)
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
                if !kept {
                    release_user_took_claim(
                        core,
                        id,
                        initial,
                        target,
                        tok,
                        claimed_serial,
                        &moved_stale,
                        cx,
                    )
                    .await;
                }
                return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
            }
        }
        let place_res = if let Some(tok) = reopen_token {
            place_once_for_lifetime(
                core,
                target,
                id,
                Some(initial),
                None,
                None,
                None,
                claimed_serial,
                None,
                ReopenCheck::Token(tok),
                cx,
            )
            .await
        } else {
            place(target, id, cx).await
        };
        if let Err(e) = place_res {
            if reopen_token.is_some() && e == REOPEN_USER_TAKEN_MSG {
                return Err(ControlError::failed(e));
            }
            last_error = Some(e);
        }
        cx.background_executor()
            .timer(Duration::from_millis(look))
            .await;
        if !held(target, id, cx).await {
            continue;
        }
        let on_display = move || {
            windows::on_display(id)
                .into_iter()
                .find(|w| w.target == target)
        };
        if let Some(placed) = off(cx, on_display).await {
            let still_owned = move || {
                claimed_serial.is_none_or(|ser| {
                    windows::has_record_serial(id, initial.1, target.window_id, ser, None)
                }) && reopen_token.is_none_or(|tok| reopened_can_return(target, tok))
            };
            if !still_owned() {
                if reopen_token.is_some() {
                    return Err(ControlError::failed(
                        "the window's ownership changed before reopen settled",
                    ));
                }
                return Ok(placed);
            }
            if aerospace_takes {
                guard_placed_with(core, target, id, None, None, reopen_token, cx);
            }
            // The new app's window takes the keys, not the last one clicked,
            // only while this display still owns the window (rechecked inside
            // the input worker after App Turn acquisition) (#413).
            if still_owned() {
                let forwarder = core.update(cx, |c, _| c.forwarder(id));
                forwarder.focus_if(target, still_owned).await;
            }
            // A window bigger than the display gets pulled inside only while
            // this display still owns it, gated inside the move lane (#413).
            let moved = if still_owned() {
                cx.background_executor()
                    .spawn(async move { windows::keep_inside_window_if(id, target, still_owned) })
                    .await
            } else {
                false
            };
            let settled = if moved && let Some(kept) = off(cx, on_display).await {
                kept
            } else {
                placed
            };
            // Ownership may change while focus or the resize awaited: the
            // worker then cancels them, and a reopen must not report
            // success for a window that is no longer this display's (#413).
            if reopen_token.is_some() && !still_owned() {
                return Err(ControlError::failed(
                    "the window's ownership changed before reopen settled",
                ));
            }
            return Ok(settled);
        }
    }
    if let Some(tok) = reopen_token {
        let user_took = off(cx, move || reopened_user_took_for(target, Some(tok))).await;
        let physically_on_id = off(cx, move || windows::physically_on_display(id, target)).await;
        if user_took {
            let off_id = off(cx, move || {
                windows::return_reopened_if(target, id, || {
                    reopened_can_return(target, tok)
                        && claimed_serial.is_none_or(|ser| {
                            windows::has_record_serial(id, initial.1, target.window_id, ser, None)
                        })
                })
            })
            .await;
            let kept = off_id
                && core.update(cx, |c, cx| {
                    windows::try_in_window_lane(target.window_id, || {
                        if same_lifetime_in(c, id, Some(initial))
                            && reopened_can_return(target, tok)
                            && c.displays.get(id).is_some_and(|d| {
                                !d.is_handing_over(target.window_id)
                                    && d.record_serial(target.window_id) == claimed_serial
                            })
                            && windows::confirmed_on_user_display(target)
                            && reopened_can_return(target, tok)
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
            if !kept {
                release_user_took_claim(
                    core,
                    id,
                    initial,
                    target,
                    tok,
                    claimed_serial,
                    &moved_stale,
                    cx,
                )
                .await;
            }
            return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
        }
        if !physically_on_id {
            core.update(cx, |c, cx| {
                // The records the claim took over go back as they were.
                release_reopen_claim(
                    c,
                    id,
                    initial,
                    target.window_id,
                    claimed_serial,
                    &moved_stale,
                );
                cx.notify();
            });
        }
        return Err(ControlError::failed(format!(
            "the window opened but could not be placed on the display; {}",
            last_error.unwrap_or_else(|| "the app or window manager kept it elsewhere".into())
        )));
    }
    // Left where it opened, it would sit on the user's screen.
    let minimized = cx
        .background_executor()
        .spawn(async move { ax::minimize(target) })
        .await;
    Err(ControlError::failed(format!(
        "the window opened but could not be placed on the display{}; {}",
        last_error.map(|e| format!(": {e}")).unwrap_or_default(),
        if minimized {
            "it was minimized so it stays off the user's screen"
        } else {
            "it may be on the user's screen"
        }
    )))
}
