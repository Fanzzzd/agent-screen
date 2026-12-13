//! Revalidates a Window Request after the Autonomy Mode grants it.

use super::super::displays::lifetime::ended_during_lifetime;
use super::ask::Asked;
use super::current_window::{Now, where_now, window_autonomy_state};
use super::request::{card_note, take_by_mode};
use super::transfer::transfer_window_inner;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::windows;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::held::Held;
use agent_screen_model::user_activity::Hands;
use agent_screen_model::{autonomy, held, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, json};
use std::time::Instant;

/// What stays fixed while a mode grant re-resolves a request.
struct Grant<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &'a str,
    seq: u64,
    until: Instant,
}

impl Grant<'_> {
    fn same_live(&self, cx: &AsyncApp) -> bool {
        self.core.read_with(cx, |c, _| {
            self.initial
                .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(self.id, lifetime))
        })
    }

    fn still_current(&self, cx: &AsyncApp) -> bool {
        self.core
            .read_with(cx, |c, _| c.is_current_window_request(self.id, self.seq))
    }

    fn replaced(&self) -> ControlError {
        ControlError::failed(format!(
            "your request for the {} window was withdrawn: you asked for another window",
            self.app
        ))
    }

    fn ended(&self, cx: &mut AsyncApp) -> ControlError {
        ended_during_lifetime(self.core, self.id, self.initial, cx)
    }

    /// The request goes on, waiting its turn for the holder.
    fn take_turn(&self) -> Asked {
        Asked::TakeTurn {
            remaining: self.remaining(),
        }
    }

    fn wait_in_auto(&self) -> Asked {
        Asked::WaitInAuto {
            remaining: self.remaining(),
        }
    }

    fn remaining(&self) -> f64 {
        self.until
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
            .max(1.0)
    }

    fn reask(
        &self,
        held: Option<Held>,
        mode: autonomy::Mode,
        crossing: autonomy::Crossing,
        subject: autonomy::Subject,
        hands: &Hands,
    ) -> Asked {
        Asked::Reask {
            held,
            why: card_note(mode, crossing, subject, hands, self.app),
        }
    }

    /// A user's window the mode now lets the agent take, or not.
    async fn users_window(
        &self,
        window: windows::Window,
        cx: &mut AsyncApp,
    ) -> Result<Asked, ControlError> {
        let (core, id, initial, target, seq) =
            (self.core, self.id, self.initial, self.target, self.seq);
        let (live_mode, subject, hands) = window_autonomy_state(core, target, true, cx).await;
        if !self.still_current(cx) {
            return Err(self.replaced());
        }
        match autonomy::decide(live_mode, autonomy::Crossing::UserWindow, subject, &hands) {
            autonomy::Decision::Go => {
                match take_by_mode(core, id, initial, window, live_mode, Some(seq), cx).await {
                    Ok(reply) => Ok(Asked::Done(reply)),
                    Err(err) => self.users_window_failed(err, cx).await,
                }
            }
            autonomy::Decision::WaitWindow => Ok(self.wait_in_auto()),
            autonomy::Decision::AskPath | autonomy::Decision::WaitHands(_) => Ok(self.reask(
                None,
                live_mode,
                autonomy::Crossing::UserWindow,
                subject,
                &hands,
            )),
        }
    }

    /// The take failed: the request ends with `err`, unless the mode or the
    /// window changed meanwhile and asking again is right.
    async fn users_window_failed(
        &self,
        err: ControlError,
        cx: &mut AsyncApp,
    ) -> Result<Asked, ControlError> {
        if !self.same_live(cx) {
            return Err(self.ended(cx));
        }
        if !self.still_current(cx) {
            return Err(self.replaced());
        }
        let (after_mode, after_subject, after_hands) =
            window_autonomy_state(self.core, self.target, true, cx).await;
        let after_decision = autonomy::decide(
            after_mode,
            autonomy::Crossing::UserWindow,
            after_subject,
            &after_hands,
        );
        if after_decision == autonomy::Decision::Go {
            return Err(err);
        }
        match where_now(self.core, self.id, self.target, cx).await {
            Now::Here => Ok(Asked::Done(Map::new())),
            Now::Users(_) => Ok(match after_decision {
                autonomy::Decision::WaitWindow => self.wait_in_auto(),
                _ => self.reask(
                    None,
                    after_mode,
                    autonomy::Crossing::UserWindow,
                    after_subject,
                    &after_hands,
                ),
            }),
            Now::Held(h) if h.place == held::Place::Review => Ok(self.reask(
                Some(h),
                after_mode,
                autonomy::Crossing::ReviewWindow,
                after_subject,
                &after_hands,
            )),
            Now::Held(_) => Ok(self.take_turn()),
            Now::Unheld | Now::Gone => Err(err),
        }
    }

    /// A window a Review Display holds, which YOLO may take.
    async fn review_holder(&self, holder: Held, cx: &mut AsyncApp) -> Result<Asked, ControlError> {
        let (core, id, initial, target, app) =
            (self.core, self.id, self.initial, self.target, self.app);
        let (live_mode, subject, hands) = window_autonomy_state(core, target, false, cx).await;
        if !self.still_current(cx) {
            return Err(self.replaced());
        }
        if autonomy::decide(live_mode, autonomy::Crossing::ReviewWindow, subject, &hands)
            != autonomy::Decision::Go
        {
            return Ok(self.reask(
                Some(holder),
                live_mode,
                autonomy::Crossing::ReviewWindow,
                subject,
                &hands,
            ));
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
            Some(self.seq),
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
            Err(err) => self.review_take_failed(err, cx).await,
        }
    }

    async fn review_take_failed(
        &self,
        err: ControlError,
        cx: &mut AsyncApp,
    ) -> Result<Asked, ControlError> {
        if !self.same_live(cx) {
            return Err(self.ended(cx));
        }
        if !self.still_current(cx) {
            return Err(self.replaced());
        }
        let (after_mode, after_subject, after_hands) =
            window_autonomy_state(self.core, self.target, false, cx).await;
        if autonomy::decide(
            after_mode,
            autonomy::Crossing::ReviewWindow,
            after_subject,
            &after_hands,
        ) == autonomy::Decision::Go
        {
            return Err(err);
        }
        match where_now(self.core, self.id, self.target, cx).await {
            Now::Here => Ok(Asked::Done(Map::new())),
            Now::Held(h) if h.place == held::Place::Review => Ok(self.reask(
                Some(h),
                after_mode,
                autonomy::Crossing::ReviewWindow,
                after_subject,
                &after_hands,
            )),
            Now::Held(_) => Ok(self.take_turn()),
            Now::Users(_) => {
                let (u_mode, u_subject, u_hands) =
                    window_autonomy_state(self.core, self.target, true, cx).await;
                Ok(
                    match autonomy::decide(
                        u_mode,
                        autonomy::Crossing::UserWindow,
                        u_subject,
                        &u_hands,
                    ) {
                        autonomy::Decision::WaitWindow => self.wait_in_auto(),
                        _ => self.reask(
                            None,
                            u_mode,
                            autonomy::Crossing::UserWindow,
                            u_subject,
                            &u_hands,
                        ),
                    },
                )
            }
            Now::Unheld | Now::Gone => Err(err),
        }
    }
}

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
    let grant = Grant {
        core,
        id,
        initial,
        target,
        app,
        seq,
        until,
    };
    if !grant.same_live(cx) {
        return Err(grant.ended(cx));
    }
    if !grant.still_current(cx) {
        return Err(grant.replaced());
    }
    let now = where_now(core, id, target, cx).await;
    if !grant.same_live(cx) {
        return Err(grant.ended(cx));
    }
    if !grant.still_current(cx) {
        return Err(grant.replaced());
    }
    let result = match now {
        Now::Here => Ok(Asked::Done(Map::new())),
        Now::Users(window) => grant.users_window(window, cx).await,
        Now::Held(holder) if holder.place == held::Place::Review => {
            grant.review_holder(holder, cx).await
        }
        Now::Held(_) => Ok(grant.take_turn()),
        Now::Unheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        Now::Gone => Err(ControlError::failed(format!(
            "the {app} window closed while the user decided"
        ))),
    };
    if !grant.same_live(cx) {
        return Err(grant.ended(cx));
    }
    result
}
