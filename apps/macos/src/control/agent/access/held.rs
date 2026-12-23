//! Acquires windows held by another Agent Session or a Review Display.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::windows::frame_window;
use super::super::windows::strays::{AppIds, is_named};
use super::ask::Asked;
use super::current_window::{Now, where_now};
use super::request::{card_note, request_window, request_window_with};
use super::transfer::Transfer;
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{DisplayId, FrameRequest, WindowTarget};
use agent_screen_model::access::{ChatAction, Instruction};
use agent_screen_model::held::Held;
use agent_screen_model::placement::NamedApp;
use agent_screen_model::{autonomy, held, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};

/// The window `place_window` names that another Agent Session holds on its
/// display, or that waits on a Review Display, with its holder: the first
/// match, display by display.
pub(in crate::control::agent) async fn held_window(
    core: &Entity<Core>,
    id: DisplayId,
    wanted: Option<i64>,
    matcher: Option<NamedApp>,
    cx: &mut AsyncApp,
) -> Option<(windows::Window, Held)> {
    let holders: Vec<DisplayId> = core.read_with(cx, |c, _| {
        let probe = WindowTarget {
            pid: 0,
            window_id: 0,
        };
        c.displays
            .virtual_displays()
            .filter(|d| c.displays.held_by(id, probe, Some(d.id)).is_some())
            .map(|d| d.id)
            .collect()
    });
    if holders.is_empty() {
        return None;
    }
    let found = off(cx, move || {
        let hosted_panels = windows::hosted_panel_ids();
        let mut ids = AppIds::default();
        let mut found = Vec::new();
        for o in holders {
            for w in windows::on_display(o) {
                if (wanted.is_some() || w.layer == 0)
                    && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                {
                    found.push((o, w));
                }
            }
        }
        let (movable, skipped) = super::super::windows::hosted_panel::filter_movable(
            wanted,
            found,
            |(_, w)| w.target.window_id,
            &hosted_panels,
        );
        if !skipped.is_empty() {
            tracing::info!(
                "display {id}: held_window skipped out-of-process hosted panel(s) {skipped:?}"
            );
        }
        movable
    })
    .await;
    core.read_with(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        found.into_iter().find_map(|(on, w)| {
            let held = c.displays.held_by_at(id, w.target, Some(on), now_ms)?;
            Some((w, held))
        })
    })
}

/// `place_window` for a window another session holds. A live session's
/// moves by Window Turn, with no card, in every Autonomy Mode (ADR 0030),
/// except a Protected App's, which the user gives on the Window Request
/// card. A Review Display's window is the user's to give (ADR 0017): YOLO
/// moves it, and else the card asks. The user's words relayed from the
/// conversation move either at once when they name the window or its app.
#[expect(
    clippy::too_many_arguments,
    reason = "held-window lookup threads display, session, target, and placement context"
)]
pub(in crate::control::agent) async fn take_held(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Held,
    words: Option<String>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Reply {
    let target = window.target;
    let app = window.app.clone();
    let named = match words.clone() {
        Some(text) => {
            let owner = window.app.clone();
            off(cx, move || {
                let name = app::name(target.pid).unwrap_or_default();
                let bundle = app::bundle_id(target.pid).unwrap_or_default();
                held::names_window(&text, &[&owner, &name, &bundle])
            })
            .await
        }
        None => false,
    };
    let review = held.place == held::Place::Review;
    let (protected, mut hands) = off(cx, move || {
        (app::bundle_id(target.pid), crate::mac::activity::hands())
    })
    .await;
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    let subject = core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(autonomy::Subject {
            kept: c.autonomy.kept.contains(target.window_id),
            protected: c.autonomy.protected(protected.as_deref()),
            ..autonomy::Subject::default()
        })
    })?;
    let yolo = review
        && autonomy::decide(mode, autonomy::Crossing::ReviewWindow, subject, &hands)
            == autonomy::Decision::Go;
    let mut reply = match words {
        Some(text) if named => {
            core.update(cx, |c, _| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                if let Some(access) = c.displays.access_mut(id) {
                    access.last = Some(Instruction {
                        action: ChatAction::Place,
                        text: text.clone(),
                    });
                }
                Ok(())
            })?;
            tracing::info!(
                "display {id}: window {} ({app}) taken from {} on the user's words {text:?}",
                target.window_id,
                held.label
            );
            let mut reply =
                crate::control::turn::user_move(core, id, initial, &window, &held, cx).await?;
            reply.insert("by".into(), json!("chat"));
            reply
        }
        _ if yolo => {
            take_review_by_mode(
                core,
                id,
                initial,
                window.target,
                &window.app,
                &held,
                mode,
                None,
                cx,
            )
            .await?
        }
        _ if review || subject.protected => {
            let note = if review {
                card_note(
                    mode,
                    autonomy::Crossing::ReviewWindow,
                    subject,
                    &hands,
                    &app,
                )
            } else {
                Some(crate::autonomy::CardNote::Protected(app.clone()))
            };
            request_window(
                core,
                id,
                initial,
                window,
                Some(held),
                note,
                None,
                timeout,
                intent,
                cx,
            )
            .await?
        }
        _ => {
            let (reply, finished) =
                via_window_turn(core, id, initial, window, held, timeout, intent, cx).await?;
            if finished {
                return Ok(reply);
            }
            reply
        }
    };
    core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(())
    })?;
    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
    Ok(reply)
}

/// Reconcile a window that settled or rolled back onto an already-ended
/// display: return `true` when Window Turn still owes a move off `holder`,
/// or schedule its one-shot deferred return when no turn remains (#414).
/// `newly_landed` is true only when the window arrived on ended `to` (never yet
/// attempted to return home); rollback onto `from` returns only if `from`'s
/// end-of-display return had actually been deferred by Window Turn.
pub(in crate::control::agent) fn settle_ended_holder(
    c: &mut Core,
    holder: DisplayId,
    window: u32,
    newly_landed: bool,
    cx: &mut gpui::Context<Core>,
) -> bool {
    if !c
        .displays
        .get(holder)
        .is_some_and(agent_screen_model::model::Display::is_ended)
    {
        return false;
    }
    if newly_landed {
        c.defer_end_handover(holder, window);
    }
    if c.displays.turn_leaving(holder).contains(&window) {
        return true;
    }
    c.return_deferred_end_handover(holder, window, cx);
    false
}

/// A held window with no card to answer: queue in Window Turn, and fall
/// back to the card only when the turn says it must. `true` when the
/// window was already here, so the reply is final.
#[expect(
    clippy::too_many_arguments,
    reason = "the Window Turn path threads display, session, window, holder and timing"
)]
async fn via_window_turn(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Held,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<(Map<String, Value>, bool), ControlError> {
    let target = window.target;
    let app = window.app.clone();
    let reply = {
        let seq = core.update(cx, |c, cx| {
            if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            let seq = c.begin_window_request(id);
            cx.notify();
            Ok(seq)
        })?;
        let started = std::time::Instant::now();
        match crate::control::turn::take_turn(
            core,
            id,
            initial,
            window.clone(),
            held.clone(),
            Some(seq),
            timeout,
            intent.clone(),
            cx,
        )
        .await
        {
            Ok(mut reply) => {
                reply.insert("by".into(), json!("turn"));
                reply.insert("windowId".into(), json!(target.window_id));
                reply
            }
            Err(e) if e.code == crate::control::turn::PROTECTED => {
                // `No restrictions` turned off while queued in Window
                // Turn: fall back to the Protected App card only if this
                // request still owns the display's sequence (#414).
                let current = match where_now(core, id, target, cx).await {
                    Now::Here => {
                        let mut r = Map::new();
                        r.insert("windowId".into(), json!(target.window_id));
                        return Ok((r, true));
                    }
                    Now::Held(h) => Some(h),
                    Now::Users(_) => None,
                    Now::Unheld => {
                        return Err(ControlError::failed(format!(
                            "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
                        )));
                    }
                    Now::Gone => {
                        return Err(ControlError::failed(format!(
                            "the {app} window closed while waiting"
                        )));
                    }
                };
                // The card waits only what the call has left: the timeout
                // does not start again, and past it the call answers as any
                // timeout does (#509).
                let Some(left) =
                    window_turn::wait::left_secs(timeout, started.elapsed().as_secs_f64())
                else {
                    return Err(expired(core, id, initial, seq, &app, target.window_id, cx));
                };
                request_window(
                    core,
                    id,
                    initial,
                    window,
                    current,
                    Some(crate::autonomy::CardNote::Protected(app.clone())),
                    Some(seq),
                    Some(left),
                    intent,
                    cx,
                )
                .await?
            }
            Err(e) if e.code == crate::control::turn::HOLDER_ENDED => {
                // The holder ended or lost the window before waiter
                // registration: re-resolve through `Asked::TakeTurn` so an
                // ended source goes through the Review Display decision
                // (card in Ask/Auto, direct in YOLO) (#414).
                let rem = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
                request_window_with(
                    core,
                    id,
                    initial,
                    window,
                    None,
                    None,
                    Some(seq),
                    timeout,
                    intent,
                    Some(Asked::TakeTurn { remaining: rem }),
                    cx,
                )
                .await?
            }
            Err(e) => return Err(e),
        }
    };
    Ok((reply, false))
}

/// What a call answers whose time ran out before the Protected App card
/// could open (#509): a display that ended or asked for another window
/// meanwhile says that, in `wake`'s order as the turn loop's; otherwise
/// `window_pending`.
fn expired(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    seq: u64,
    app: &str,
    w: u32,
    cx: &mut AsyncApp,
) -> ControlError {
    use window_turn::wait::{Seen, Wake, wake};
    let seen = core.read_with(cx, |c, _| Seen {
        live: initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)),
        superseded: !c.is_current_window_request(id, seq),
        known: true,
        due: true,
        ..Seen::default()
    });
    match wake(seen) {
        Wake::Ended => core.read_with(cx, |c, _| ended_during_lifetime_in(c, id, initial)),
        Wake::Replaced => super::withdrawn_error(app),
        _ => crate::control::turn::pending(core, app, w, id, true, cx),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "mode-granted review transfer threads display, holder, window, and optional request seq"
)]
pub(super) async fn take_review_by_mode(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    held: &Held,
    mode: autonomy::Mode,
    seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Reply {
    let mut reply = Transfer {
        core,
        from: held.display,
        label: &held.label,
        to: id,
        to_initial: initial,
        target,
        app,
        why: window_turn::Why::User,
        due: None,
        auto_review: true,
        request_seq: seq,
    }
    .run(cx)
    .await?;
    let line = format!(
        "autonomy: took {app} window {} from {} for display {id} ({}, review)",
        target.window_id,
        held.label,
        mode.as_str()
    );
    tracing::info!("{line}");
    crate::lifecycle::line(&line);
    crate::mac::recording::note(
        id,
        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": mode.as_str(), "windowId": target.window_id }),
    );
    reply.insert("by".into(), json!("mode"));
    reply.insert("authority".into(), json!("mode"));
    reply.insert("autonomyMode".into(), json!(mode.as_str()));
    Ok(reply)
}
