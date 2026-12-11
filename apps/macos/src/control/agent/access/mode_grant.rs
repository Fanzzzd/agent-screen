//! Revalidates a Window Request after the Autonomy Mode grants it.

use super::super::displays::lifetime::ended_during_lifetime;
use super::ask::Asked;
use super::current_window::{Now, where_now, window_autonomy_state};
use super::request::{card_note, take_by_mode};
use super::transfer::transfer_window_inner;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::{autonomy, held, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, json};
use std::time::Instant;

/// After an Autonomy Mode change (or turning on `unrestricted`) withdrew an
/// open Window Request card: resolve the window from its current location
/// without bypassing another live session's Window Turn (#414).
#[expect(
    clippy::too_many_arguments,
    reason = "post-grant handover threads display, session, window, and grant context"
)]
pub(in crate::control::agent) async fn after_mode_grant(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    seq: u64,
    until: Instant,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let still_current =
        |cx: &AsyncApp| core.read_with(cx, |c, _| c.is_current_window_request(id, seq));
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let now = where_now(core, id, target, cx).await;
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let result = match now {
        Now::Here => Ok(Asked::Done(Map::new())),
        Now::Users(window) => {
            let (live_mode, subject, hands) = window_autonomy_state(core, target, true, cx).await;
            if !still_current(cx) {
                return Err(replaced_err());
            }
            match autonomy::decide(live_mode, autonomy::Crossing::UserWindow, subject, &hands) {
                autonomy::Decision::Go => {
                    match take_by_mode(core, id, initial, window, live_mode, Some(seq), cx).await {
                        Ok(reply) => Ok(Asked::Done(reply)),
                        Err(err) => {
                            if !same_live(cx) {
                                return Err(ended_during_lifetime(core, id, initial, cx));
                            }
                            if !still_current(cx) {
                                return Err(replaced_err());
                            }
                            let (after_mode, after_subject, after_hands) =
                                window_autonomy_state(core, target, true, cx).await;
                            let after_decision = autonomy::decide(
                                after_mode,
                                autonomy::Crossing::UserWindow,
                                after_subject,
                                &after_hands,
                            );
                            if after_decision == autonomy::Decision::Go {
                                return Err(err);
                            }
                            match where_now(core, id, target, cx).await {
                                Now::Here => Ok(Asked::Done(Map::new())),
                                Now::Users(_) => match after_decision {
                                    autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                                        remaining: until
                                            .saturating_duration_since(Instant::now())
                                            .as_secs_f64()
                                            .max(1.0),
                                    }),
                                    _ => Ok(Asked::Reask {
                                        held: None,
                                        why: card_note(
                                            after_mode,
                                            autonomy::Crossing::UserWindow,
                                            after_subject,
                                            &after_hands,
                                            app,
                                        ),
                                    }),
                                },
                                Now::Held(h) if h.place == held::Place::Review => {
                                    Ok(Asked::Reask {
                                        held: Some(h),
                                        why: card_note(
                                            after_mode,
                                            autonomy::Crossing::ReviewWindow,
                                            after_subject,
                                            &after_hands,
                                            app,
                                        ),
                                    })
                                }
                                Now::Held(_) => Ok(Asked::TakeTurn {
                                    remaining: until
                                        .saturating_duration_since(Instant::now())
                                        .as_secs_f64()
                                        .max(1.0),
                                }),
                                Now::Unheld | Now::Gone => Err(err),
                            }
                        }
                    }
                }
                autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                    remaining: until
                        .saturating_duration_since(Instant::now())
                        .as_secs_f64()
                        .max(1.0),
                }),
                autonomy::Decision::AskPath | autonomy::Decision::WaitHands(_) => {
                    Ok(Asked::Reask {
                        held: None,
                        why: card_note(
                            live_mode,
                            autonomy::Crossing::UserWindow,
                            subject,
                            &hands,
                            app,
                        ),
                    })
                }
            }
        }
        Now::Held(holder) if holder.place == held::Place::Review => {
            let (live_mode, subject, hands) = window_autonomy_state(core, target, false, cx).await;
            if !still_current(cx) {
                return Err(replaced_err());
            }
            if autonomy::decide(live_mode, autonomy::Crossing::ReviewWindow, subject, &hands)
                != autonomy::Decision::Go
            {
                return Ok(Asked::Reask {
                    held: Some(holder),
                    why: card_note(
                        live_mode,
                        autonomy::Crossing::ReviewWindow,
                        subject,
                        &hands,
                        app,
                    ),
                });
            }
            match transfer_window_inner(
                core,
                holder.display,
                &holder.label,
                id,
                initial,
                target,
                app,
                window_turn::Why::User,
                None,
                true,
                Some(seq),
                cx,
            )
            .await
            {
                Ok(mut reply) => {
                    let line = format!(
                        "autonomy: took {app} window {} from {} for display {id} ({}, review)",
                        target.window_id,
                        holder.label,
                        live_mode.as_str()
                    );
                    log::info!("{line}");
                    crate::lifecycle::line(&line);
                    crate::mac::recording::note(
                        id,
                        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": live_mode.as_str(), "windowId": target.window_id }),
                    );
                    reply.insert("by".into(), json!("mode"));
                    reply.insert("authority".into(), json!("mode"));
                    reply.insert("autonomyMode".into(), json!(live_mode.as_str()));
                    Ok(Asked::Done(reply))
                }
                Err(err) => {
                    if !same_live(cx) {
                        return Err(ended_during_lifetime(core, id, initial, cx));
                    }
                    if !still_current(cx) {
                        return Err(replaced_err());
                    }
                    let (after_mode, after_subject, after_hands) =
                        window_autonomy_state(core, target, false, cx).await;
                    if autonomy::decide(
                        after_mode,
                        autonomy::Crossing::ReviewWindow,
                        after_subject,
                        &after_hands,
                    ) == autonomy::Decision::Go
                    {
                        return Err(err);
                    }
                    match where_now(core, id, target, cx).await {
                        Now::Here => Ok(Asked::Done(Map::new())),
                        Now::Held(h) if h.place == held::Place::Review => Ok(Asked::Reask {
                            held: Some(h),
                            why: card_note(
                                after_mode,
                                autonomy::Crossing::ReviewWindow,
                                after_subject,
                                &after_hands,
                                app,
                            ),
                        }),
                        Now::Held(_) => Ok(Asked::TakeTurn {
                            remaining: until
                                .saturating_duration_since(Instant::now())
                                .as_secs_f64()
                                .max(1.0),
                        }),
                        Now::Users(_) => {
                            let (u_mode, u_subject, u_hands) =
                                window_autonomy_state(core, target, true, cx).await;
                            match autonomy::decide(
                                u_mode,
                                autonomy::Crossing::UserWindow,
                                u_subject,
                                &u_hands,
                            ) {
                                autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                                    remaining: until
                                        .saturating_duration_since(Instant::now())
                                        .as_secs_f64()
                                        .max(1.0),
                                }),
                                _ => Ok(Asked::Reask {
                                    held: None,
                                    why: card_note(
                                        u_mode,
                                        autonomy::Crossing::UserWindow,
                                        u_subject,
                                        &u_hands,
                                        app,
                                    ),
                                }),
                            }
                        }
                        Now::Unheld | Now::Gone => Err(err),
                    }
                }
            }
        }
        Now::Held(_) => Ok(Asked::TakeTurn {
            remaining: until
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .max(1.0),
        }),
        Now::Unheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        Now::Gone => Err(ControlError::failed(format!(
            "the {app} window closed while the user decided"
        ))),
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    result
}
