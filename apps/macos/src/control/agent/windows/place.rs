//! Routes a Placement to an owned window, a stray, recovery, or a Window Request.

use super::super::Args;
use super::super::access::handover::hand_over;
use super::super::access::held::{held_window, take_held};
use super::super::access::request::{ByMode, by_mode, request_window, same_lifetime_in};
use super::super::displays::lifetime::{
    ended_during_lifetime, ended_during_lifetime_in, input_display,
};
use super::super::displays::sync_user_made;
use super::place_lifecycle::{ReopenCheck, place_and_hold_for_lifetime_with};
use super::recovery::{
    Recovery, closed_app, no_app_window, no_such_window, put_away_candidates, recover_onto,
    reopen_for_place,
};
use super::reopen::reopened_token;
use super::strays::{AppIds, Holders, is_named, strays};
use super::{frame_window, move_between_own};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, FrameRequest, Origin, WindowTarget};
use agent_screen_model::access::{Authority, Refusal};
use agent_screen_model::placement::{NamedApp, frame_in_place};
use agent_screen_model::{access, window_turn};
use gpui::{AsyncApp, Entity};

pub(in crate::control::agent) async fn place_window_action(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    let id = input_display(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let ensure_same_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    };
    let wanted = p.int("windowId");
    let app = p.string("app").filter(|a| !a.is_empty());
    if wanted.is_none() && app.is_none() {
        return Err(ControlError::invalid("window_id or app is required"));
    }
    let asked = FrameRequest {
        x: p.number("x"),
        y: p.number("y"),
        width: p.number("width"),
        height: p.number("height"),
    };
    if asked.width.is_some_and(|w| w <= 0.0) || asked.height.is_some_and(|h| h <= 0.0) {
        return Err(ControlError::invalid("width and height must be above 0"));
    }
    // Why the display's own window didn't come back, should nothing else.
    let mut own_err: Option<ControlError> = None;
    // A window already on the display only takes its new frame.
    if let Some(wanted) = wanted {
        let here = off(cx, move || {
            let on = windows::on_display(id);
            let framed = frame_in_place(Some(wanted), on.iter().map(|w| w.target.window_id))?;
            on.into_iter().find(|w| w.target.window_id == framed)
        })
        .await;
        if let Some(window) = here {
            ensure_same_live(cx)?;
            return frame_window(core, id, initial, window.target, asked, cx).await;
        }
        // The display's own window, out of sight: minimized, its app hidden,
        // or on another Space. It comes back with its record, and nobody is
        // asked (#413).
        let own_away = off(cx, move || {
            let window = u32::try_from(wanted).ok()?;
            (windows::recorded_owner(window) == Some(id) && !cg::on_screen_ids().contains(&window))
                .then(|| windows::find_any(window))
                .flatten()
        })
        .await;
        if let Some(window) = own_away {
            ensure_same_live(cx)?;
            let target = window.target;
            let wid = target.window_id;
            // Still this display's, not taken back, and no Takeover: read
            // with the Take Back count, so a Take Back after this wins.
            let checked = core.update(cx, |c, _| {
                let flag = initial.and_then(|(_, lt)| c.live_flag(id, lt))?;
                let own = c.displays.get(id).is_some_and(|d| {
                    !d.takeover && d.records.contains_key(&wid) && !d.returned.contains(&wid)
                });
                // A Takeover the user starts meanwhile stops it at once.
                let forwarder = c.forwarder(id);
                Some((flag, own, windows::times_returned(wid), forwarder))
            });
            let Some((flag, own, seen, forwarder)) = checked else {
                return Err(ended_during_lifetime(core, id, initial, cx));
            };
            if !own {
                return Err(ControlError::failed(format!(
                    "window {wanted} ({}) is the user's now: they took it back",
                    window.app
                )));
            }
            log::info!(
                "display {id}: its window {wanted} ({}) is out of sight; bringing it back",
                window.app
            );
            let recovered = off(cx, move || {
                windows::recover_own_if(target, id, seen, || {
                    flag.load(std::sync::atomic::Ordering::Acquire)
                        && windows::recorded_owner(wid) == Some(id)
                        && !forwarder.agent_stopped()
                })
            })
            .await;
            match recovered {
                Ok(_) => {
                    ensure_same_live(cx)?;
                    return frame_window(core, id, initial, target, asked, cx).await;
                }
                // Taken back or Kept meanwhile: it stays with the user.
                Err(e) if windows::is_users(wid) => {
                    return Err(ControlError::failed(format!(
                        "window {wanted} ({}) stays with the user: {e}",
                        window.app
                    )));
                }
                // A closed window is in no Space: its app reopens it below.
                Err(e) => {
                    log::info!("display {id}: window {wanted} didn't come back ({e}); reopening");
                    own_err = Some(ControlError::failed(format!(
                        "could not bring window {wanted} ({}) back onto the display: {e}",
                        window.app
                    )));
                }
            }
        }
    }
    // The app the agent named, resolved once: by a running app's
    // name or bundle id, an installed app's name, or an .app path.
    let named: Option<(NamedApp, Option<access::AppId>)> = match app.clone() {
        Some(text) => Some(
            off(cx, move || {
                let found = app::identify(&text);
                let named = NamedApp::new(&text, found.as_ref().map(|f| f.bundle_id.clone()));
                (named, found)
            })
            .await,
        ),
        None => None,
    };
    let matcher = named.as_ref().map(|(n, _)| n.clone());
    // A window on another of the session's displays moves over as a
    // Placement, with no Window Request (ADR 0016).
    let others: Vec<DisplayId> = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.session())
            .map(|key| c.displays.of_session(key))
            .unwrap_or_default()
            .into_iter()
            .filter(|&o| o != id)
            .collect()
    });
    if !others.is_empty() {
        let found = off(cx, {
            let matcher = matcher.clone();
            move || {
                let mut ids = AppIds::default();
                // The app has a window here already: that one is
                // what the agent means, as before ADR 0016.
                if wanted.is_none()
                    && windows::on_display(id)
                        .iter()
                        .any(|w| w.layer == 0 && is_named(w, None, matcher.as_ref(), &mut ids))
                {
                    return Vec::new();
                }
                let mut found = Vec::new();
                for o in others {
                    for w in windows::on_display(o) {
                        if (wanted.is_some() || w.layer == 0)
                            && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                        {
                            found.push((o, w.target));
                        }
                    }
                }
                found
            }
        })
        .await;
        // A window_id names one window: move_between_own says why
        // it can't move. By app name, a window the user took back
        // or made, or one on a display they operate, is skipped for
        // the next (ADR 0016).
        let pick = match (wanted, found.first()) {
            (Some(_), first) => first.copied(),
            (None, _) => core.update(cx, |c, _| {
                for &(from, _) in &found {
                    sync_user_made(c, from);
                }
                c.displays.first_movable(id, &found)
            }),
        };
        if let Some((from, target)) = pick {
            ensure_same_live(cx)?;
            return move_between_own(core, from, id, initial, target, asked, cx).await;
        }
    }
    let words = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let timeout = p.number("timeoutSeconds");
    let intent = window_turn::Intent {
        purpose: crate::control::turn::purpose_arg(p.0)?,
        expect_secs: crate::control::turn::expect_seconds_arg(p.0)?,
    };
    // A window of an app the agent started is its own to place.
    let mut ids = AppIds::default();
    let stray = strays(core, id, cx)
        .await
        .into_iter()
        .find(|w| is_named(w, wanted, matcher.as_ref(), &mut ids));
    let Some(window) = stray else {
        // Any other window is the user's until they hand it over.
        // The user's windows that match, front to back, with their
        // apps' bundle ids, which Window Access goes by.
        // A window stuck on a spare is the user's, and so is one waiting on
        // the Transit Display (ADR 0031) and one on an Agent Display no
        // session holds, such as one the user made with Peek's + (ADR 0017).
        let (spares, unheld) = core.read_with(cx, |c, _| {
            let mut ids = c.spare_ids();
            ids.extend(c.displays.transit.display);
            let unheld = c.displays.unheld_ids();
            ids.extend(unheld.iter().copied());
            (ids, unheld)
        });
        let mut candidates: Vec<(windows::Window, Option<String>)> = off(cx, {
            let matcher = matcher.clone();
            move || {
                let mut ids = AppIds::default();
                let mut candidates = Vec::new();
                for w in windows::all() {
                    if w.layer == 0
                        && (windows::display_role(&w).accepts_window_request()
                            || windows::on_any(&w.bounds, &spares))
                        && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                    {
                        let bundle = ids.of(w.target.pid).1.clone();
                        candidates.push((w, bundle));
                    }
                }
                candidates
            }
        })
        .await;
        for (w, _) in &candidates {
            if windows::on_any(&w.bounds, &unheld) {
                log::info!(
                    "display {id}: place_window found window {} ({}) on a display no session holds; it goes as the user's window, by the Autonomy Mode or the card",
                    w.target.window_id,
                    w.app
                );
            }
        }
        let mut recovering = false;
        if candidates.is_empty() {
            // Another session's window, or one on a Review Display:
            // only the user gives it (ADR 0017).
            if let Some((theirs, held)) = held_window(core, id, wanted, matcher.clone(), cx).await {
                ensure_same_live(cx)?;
                return take_held(
                    core, id, initial, theirs, held, words, timeout, intent, asked, cx,
                )
                .await;
            }
            // One the user minimized, whose app they hid, or on another
            // Space: it comes onto the display with no Window Request, since
            // the user can't see it where it is (#221, #413).
            let away = off(cx, {
                let matcher = matcher.clone();
                move || put_away_candidates(wanted, matcher.as_ref())
            })
            .await;
            candidates = match away {
                Ok(away) => {
                    recovering = !away.is_empty();
                    away
                }
                Err(refusal) => {
                    let name = app.clone().unwrap_or_else(|| "the".into());
                    return Err(ControlError::not_found(format!(
                        "could not bring the {name} window onto the display: {}",
                        refusal.reason()
                    )));
                }
            };
        }
        let mut recover_err = own_err.take();
        if recovering && words.is_none() {
            ensure_same_live(cx)?;
            match recover_onto(core, id, initial, &candidates, cx).await? {
                Recovery::Placed(mut reply, target) => {
                    ensure_same_live(cx)?;
                    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
                    return Ok(reply);
                }
                // The rest go through the consent flow below.
                Recovery::NeedsConsent(keep, err) => {
                    recover_err = err;
                    candidates = keep.into_iter().map(|i| candidates[i].clone()).collect();
                }
                Recovery::Failed(err) => {
                    recover_err = err;
                    candidates.clear();
                }
            }
        }
        if candidates.is_empty() {
            // A running app with no window on screen: its window is closed,
            // or its put-away ones didn't come. It reopens onto the display,
            // as a click on its Dock icon would show it (#413).
            let reopen = off(cx, {
                let named = named.clone();
                move || closed_app(wanted, named.as_ref())
            })
            .await;
            if let Some((pid, bundle, name)) = reopen {
                ensure_same_live(cx)?;
                return reopen_for_place(
                    core,
                    id,
                    initial,
                    pid,
                    bundle,
                    name,
                    wanted,
                    asked,
                    recover_err,
                    cx,
                )
                .await;
            }
            if let Some(err) = recover_err {
                return Err(err);
            }
            let text = app.clone().unwrap_or_default();
            let holders = core.read_with(cx, |c, _| Holders::of(c, id));
            let (message, lock_why) = off(cx, move || {
                let message = match (wanted, named) {
                    (Some(window), _) => no_such_window(window, &holders),
                    (None, Some((named, found))) => {
                        no_app_window(id, &text, &named, found, &holders)
                    }
                    (None, None) => unreachable!("window_id or app is required"),
                };
                (message, ax::lock_shield_error_message())
            })
            .await;
            log::info!("display {id}: place_window offered nothing: {message}");
            if let Some(why) = lock_why {
                return Err(ControlError::failed(format!("{message}: {why}")));
            }
            return Err(ControlError::not_found(message));
        }
        ensure_same_live(cx)?;
        // The user's word names its window: the front one. A grant
        // takes the first window it covers, past one the user just
        // took back; with none, the Autonomy Mode decides, and else the
        // user is asked for the front one.
        let granted = if words.is_some() {
            None
        } else {
            let keys: Vec<(WindowTarget, Option<String>)> = candidates
                .iter()
                .map(|(w, b)| (w.target, b.clone()))
                .collect();
            core.read_with(cx, |c, _| c.displays.grantable(id, &keys))
        };
        let mut pick = granted.unwrap_or(0);
        let mut note = None;
        let mut held_after_wait = None;
        let mut wait_seq = None;
        let mode = crate::autonomy::mode();
        if words.is_none() && granted.is_none() && mode.acts() {
            match by_mode(core, id, initial, &candidates, timeout, intent.clone(), cx).await? {
                ByMode::Took(mut reply, target) => {
                    ensure_same_live(cx)?;
                    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
                    return Ok(reply);
                }
                ByMode::Ask {
                    index,
                    why,
                    held,
                    seq,
                } => {
                    pick = index;
                    note = why;
                    held_after_wait = held;
                    wait_seq = seq;
                }
            }
        }
        ensure_same_live(cx)?;
        let (theirs, bundle_id) = candidates.into_iter().nth(pick).expect("a candidate");
        let target = theirs.target;
        if let Some(other) = held_after_wait {
            let mut reply = request_window(
                core,
                id,
                initial,
                theirs,
                Some(other),
                note,
                wait_seq,
                timeout,
                intent.clone(),
                cx,
            )
            .await?;
            ensure_same_live(cx)?;
            reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
            return Ok(reply);
        }
        let authority = match &words {
            Some(_) => Authority::Once,
            None => Authority::Grant { bundle_id },
        };
        let allowed = core.read_with(cx, |c, _| c.displays.may_hand_over(id, target, &authority));
        let mut reply = match allowed {
            Ok(()) => hand_over(core, id, initial, theirs, authority, words, None, cx).await?,
            // Not covered by the grant: the user answers on a card.
            Err(Refusal::NotGranted | Refusal::Excluded) if words.is_none() => {
                request_window(
                    core,
                    id,
                    initial,
                    theirs,
                    None,
                    note,
                    wait_seq,
                    timeout,
                    intent.clone(),
                    cx,
                )
                .await?
            }
            // A stray another session's display records, on the
            // user's screen: the user decides (ADR 0017).
            Err(Refusal::Elsewhere) => {
                let held = core.read_with(cx, |c, _| {
                    c.displays.held_by_at(id, target, None, c.elapsed_ms())
                });
                return match held {
                    Some(held) => {
                        take_held(
                            core, id, initial, theirs, held, words, timeout, intent, asked, cx,
                        )
                        .await
                    }
                    None => Err(ControlError::failed(
                        Refusal::Elsewhere.message(&theirs.app),
                    )),
                };
            }
            Err(Refusal::Takeover) => {
                return Err(ControlError::takeover(
                    Refusal::Takeover.message(&theirs.app),
                ));
            }
            Err(refusal) => {
                return Err(ControlError::failed(refusal.message(&theirs.app)));
            }
        };
        ensure_same_live(cx)?;
        reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
        return Ok(reply);
    };
    ensure_same_live(cx)?;
    // A window this display recorded before keeps that record if
    // it can't be placed: it stays a stray either way.
    let before = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.records.get(&window.target.window_id).cloned())
    });
    // A stray the session's other display recorded goes over with
    // that record, so a Handover stays one (ADR 0016).
    let recorded_by = core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .find(|d| {
                d.id != id
                    && c.displays.same_session(id, d.id)
                    && d.records.contains_key(&window.target.window_id)
            })
            .map(|d| d.id)
    });
    let (moved, claim_serial) = match recorded_by {
        Some(from) => (
            Some(core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                cx.notify();
                c.displays
                    .move_between(from, id, window.target, false)
                    .map_err(ControlError::failed)
            })?),
            None,
        ),
        None => {
            let serial = core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                let serial = c.displays.claim_on(id, window.target, Origin::Placed, None);
                cx.notify();
                Ok(serial)
            })?;
            (None, serial)
        }
    };
    let expected_serial = moved.as_ref().map(|m| m.to_serial).or(claim_serial);
    let place_reopen = match moved.as_ref() {
        Some(m) => reopened_token(window.target)
            .map(|token| ReopenCheck::TokenFrom {
                token,
                from: m.from,
                allow_from_source: true,
            })
            .unwrap_or(ReopenCheck::None),
        None => ReopenCheck::IfReopened.resolve_initial(window.target),
    };
    if let Err(e) = place_and_hold_for_lifetime_with(
        core,
        window.target,
        id,
        initial,
        None,
        None,
        None,
        expected_serial,
        None,
        place_reopen,
        cx,
    )
    .await
    {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, id, initial));
        let physically_on_id = same_lt_now
            && off(cx, move || {
                windows::physically_on_display(id, window.target)
            })
            .await;
        // Still a stray, so the agent can try again — unless the window is
        // physically sitting on `id` (e.g. AXPosition landed before AXSize
        // cancelled and returning it failed) or a newer Hand Over replaced the
        // record (#413).
        let ended_err = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, id, initial);
            let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
            if let Some(moved) = moved.as_ref() {
                c.displays.placed(moved);
            }
            if same_lt && !physically_on_id {
                match moved {
                    Some(moved) => c.displays.undo_move(moved),
                    None => c.displays.restore_record_on_if(
                        id,
                        window.target.window_id,
                        claim_serial,
                        before,
                    ),
                }
                cx.notify();
            }
            (!same_live).then(|| ended_during_lifetime_in(c, id, initial))
        });
        if let Some(err) = ended_err {
            return Err(err);
        }
        return Err(ControlError::failed(format!(
            "could not move the window: {e}"
        )));
    }
    if let Some(moved) = moved.as_ref() {
        core.update(cx, |c, _| c.displays.placed(moved));
    }
    ensure_same_live(cx)?;
    frame_window(core, id, initial, window.target, asked, cx).await
}
