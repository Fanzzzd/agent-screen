//! The loop behind a front request: each pass reads the request and runs it
//! through the background route once the user's window leaves the front.

use crate::control::agent::{Args, replay};
use crate::control::front_queue::{
    MAX_AGE, ProbeGuard, detach, drive, forget, look_kept, settle, stopped,
};
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::input_queue::{Front, RequestId, Status, Stop};
use agent_screen_model::real_click;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// What a front request's loop knows about the call it serves.
#[derive(Clone, Copy)]
pub(in crate::control) struct Drive<'a> {
    pub(in crate::control) core: &'a Entity<Core>,
    pub(in crate::control) connection: u64,
    pub(in crate::control) id: DisplayId,
    pub(in crate::control) request: RequestId,
    /// The loop of a background run: no call waits for its answer.
    pub(in crate::control) background: bool,
    pub(in crate::control) started: Instant,
    pub(in crate::control) initial: Option<(crate::model::DisplayKind, u64)>,
}

/// What a pass of the loop does next.
pub(in crate::control) enum Step {
    /// The loop ends with this answer.
    Done(Reply),
    /// Look again at once.
    Again,
    /// Wait a tick.
    Wait,
}

impl Drive<'_> {
    fn is_live_in(&self, c: &Core) -> bool {
        self.initial
            .is_some_and(|(_, lt)| c.displays.is_same_live_display(self.id, lt))
    }

    fn ensure_live(&self, cx: &AsyncApp) -> Result<(), ControlError> {
        if self.core.read_with(cx, |c, _| self.is_live_in(c)) {
            Ok(())
        } else {
            Err(crate::control::agent::ended_during_lifetime(
                self.core,
                self.id,
                self.initial,
                cx,
            ))
        }
    }

    /// The request is over, or was never queued: what came of it.
    pub(in crate::control) fn on_ended(
        &self,
        ended: Status,
        same_live: bool,
        action: &str,
        cx: &mut AsyncApp,
    ) -> Reply {
        if self.background {
            return Err(ControlError::failed("ended"));
        }
        let kept = self
            .core
            .update(cx, |c, _| c.input_queue.take_outcome(self.request));
        forget(self.core, self.request, cx);
        if let Some(outcome) = kept {
            return outcome.map_err(|(code, message)| ControlError::with_code(code, message));
        }
        if matches!(ended, Status::Stopped(Stop::DisplayEnded)) || !same_live {
            return Err(crate::control::agent::ended_during_lifetime(
                self.core,
                self.id,
                self.initial,
                cx,
            ));
        }
        let how = match ended {
            Status::Stopped(why) => stopped(why),
            Status::Completed => "already ran",
            _ => "is running in another call",
        };
        Err(ControlError::failed(format!(
            "the queued {action} (input request {}) {how}; nothing more was sent. Take a screenshot before you act again.",
            self.request
        )))
    }

    /// A call that waited long enough leaves the request to a background
    /// run, and answers `input_pending`.
    pub(in crate::control) fn leave_pending(
        &self,
        why: &str,
        front: &Front,
        cx: &mut AsyncApp,
    ) -> Reply {
        self.ensure_live(cx)?;
        detach(self.core, self.request, cx);
        let first = self
            .core
            .update(cx, |c, _| c.input_queue.drive(self.request));
        if first {
            let core = self.core.clone();
            let (connection, id, request) = (self.connection, self.id, self.request);
            cx.spawn(async move |cx: &mut AsyncApp| {
                if let Err(e) = drive(&core, connection, id, request, None, cx).await {
                    tracing::debug!(
                        "front queue: background request {request} ended: {}",
                        e.message
                    );
                }
            })
            .detach();
        }
        let entries = self
            .core
            .read_with(cx, |c, _| c.input_queue.queue_summary(&c.displays));
        let queue_note = if entries.is_empty() {
            String::new()
        } else {
            format!(" Input queue: {}.", json!(entries))
        };
        let why = why.trim_end_matches('.');
        Err(ControlError::input_pending(
            format!(
                "{why}. It waits as input request {} and runs by itself, through the background route, once the user's window of {app} no longer has focus, for up to {minutes} minutes from now; repeat the same call, or call input_queue wait with request_id {}, to wait for it and read its result. Meanwhile reads still work. It also runs at once if the user presses Let the agent continue in Agent Screen. Any other action of yours on this display replaces it, and input_queue withdraw cancels it. Agent Screen won't switch apps for the user.{queue_note}",
                self.request,
                self.request,
                app = front.app,
                minutes = MAX_AGE.as_secs() / 60,
            ),
            Some(entries),
        ))
    }

    /// The background run's request has waited past `MAX_AGE`: its answer.
    pub(in crate::control) fn lapse(
        &self,
        front: &Front,
        (paused, age): (bool, u64),
        action: &str,
        cx: &mut AsyncApp,
    ) -> Option<Reply> {
        let age_now = self.core.read_with(cx, |c, _| {
            c.input_queue
                .queue
                .request(self.request)
                .map_or(age, |r| c.input_queue.now().saturating_sub(r.times.asked))
        });
        if Duration::from_millis(age_now) >= MAX_AGE {
            let minutes = MAX_AGE.as_secs() / 60;
            let why = if paused {
                format!(
                    "the user still had display {} in a Takeover after {minutes} minutes",
                    self.id
                )
            } else {
                format!(
                    "the user's window of {} kept focus for {minutes} minutes",
                    front.app
                )
            };
            let lapsed = ControlError::failed(format!(
                "the queued {action} (input request {}) was not sent: {why}. Take a screenshot before you act again.",
                self.request
            ));
            return Some(settle(self.core, self.request, true, Err(lapsed), cx));
        }
        None
    }

    /// Runs the request through the background route once its app has left
    /// the front, as far as this pass can. The request stays `Queued` during
    /// the look, so `input_queue withdraw` and `replaced_by` still cancel it
    /// before any input is sent; `ProbeGuard` keeps a concurrent retry or
    /// driver from racing the look.
    pub(in crate::control) async fn start_when_free(
        &self,
        front: &Front,
        age: u64,
        cx: &mut AsyncApp,
    ) -> Step {
        if crate::mac::input::front() == Some(front.pid) {
            return Step::Wait;
        }
        let Some(epoch_before) = self.core.read_with(cx, |c, _| {
            (!c.displays.turns.moving_involving(self.id)
                && c.input_queue.may_start(self.id, front.pid))
            .then(|| c.displays.turns.move_epoch(self.id))
        }) else {
            return Step::Wait;
        };
        let Some(_probe) = ProbeGuard::try_acquire(self.request) else {
            return Step::Wait;
        };
        let probe_valid = match self.probe_look(front, epoch_before, cx).await {
            Ok(valid) => valid,
            Err(step) => return step,
        };
        match self.claim(front, epoch_before, probe_valid, cx) {
            Ok(Some(claimed)) => self.run_claimed(front, claimed, age, cx).await,
            Ok(None) => Step::Wait,
            Err(error) => Step::Done(Err(error)),
        }
    }

    async fn probe_look(
        &self,
        front: &Front,
        epoch_before: u64,
        cx: &mut AsyncApp,
    ) -> Result<bool, Step> {
        // Keep the request `Queued` during `look_kept` so `input_queue withdraw`
        // and `replaced_by` still cancel it before any input is sent, while
        // `ProbeGuard` prevents a concurrent retry/driver from racing `look_kept`.
        let mut probe_valid = true;
        if let Some(look) = &front.look {
            let kept = look_kept(look, cx).await;
            let (still_live, still_queued, epoch_same) = self.core.read_with(cx, |c, _| {
                let queued = c
                    .input_queue
                    .queue
                    .request(self.request)
                    .is_some_and(|r| r.status == Status::Queued);
                (
                    self.is_live_in(c),
                    queued,
                    c.displays.turns.move_epoch(self.id) == epoch_before,
                )
            });
            if !still_live {
                return Err(Step::Done(Err(
                    crate::control::agent::ended_during_lifetime(
                        self.core,
                        self.id,
                        self.initial,
                        cx,
                    ),
                )));
            }
            if !still_queued {
                return Err(Step::Again);
            }
            if !epoch_same {
                // Fall through to the foreground wait-limit and background
                // expiry checks instead of bypassing deadlines with `continue`.
                probe_valid = false;
            } else if !kept {
                let refused = ControlError::failed(format!(
                    "The click (input request {}) waited until the user's window of {} lost focus, but {}, so it was not sent. Take a screenshot and click again.",
                    self.request,
                    front.app,
                    real_click::CONTENT_CHANGED
                ));
                return Err(Step::Done(settle(
                    self.core,
                    self.request,
                    self.background,
                    Err(refused),
                    cx,
                )));
            }
        }
        Ok(probe_valid)
    }

    fn claim(
        &self,
        front: &Front,
        epoch_before: u64,
        probe_valid: bool,
        cx: &mut AsyncApp,
    ) -> Result<Option<(crate::control::turn::CallTurn, bool)>, ControlError> {
        // Atomically recheck liveness, verify no Window Turn involving `id`
        // started or completed during `look_kept` (which would invalidate
        // the probed target), verify no Window Turn is moving off or onto
        // `id`, verify expiry and queue eligibility, claim `start_front`
        // (Queued -> Running), and start `CallTurn` in the same synchronous
        // step (#412).
        if !probe_valid || crate::mac::input::front() == Some(front.pid) {
            return Ok(None);
        }
        self.core.update(cx, |c, cx| {
            if !self.is_live_in(c) {
                return Err(crate::control::agent::ended_during_lifetime_in(
                    c,
                    self.id,
                    self.initial,
                ));
            }
            let expired = self.background
                && c.input_queue.queue.request(self.request).is_some_and(|r| {
                    Duration::from_millis(c.input_queue.now().saturating_sub(r.times.asked))
                        >= MAX_AGE
                });
            if expired
                || c.displays.turns.move_epoch(self.id) != epoch_before
                || c.displays.turns.moving_involving(self.id)
                || !c.input_queue.may_start(self.id, front.pid)
                || !c.input_queue.start_front(self.request)
            {
                return Ok(None);
            }
            let call_turn = crate::control::turn::CallTurn::start_in(
                c,
                self.id,
                None,
                agent_screen_model::window_turn::Call::Input,
            );
            cx.notify();
            let held = c
                .input_queue
                .hold()
                .is_some_and(|h| h.app == front.pid && h.display == self.id);
            Ok(Some((call_turn, held)))
        })
    }

    async fn run_claimed(
        &self,
        front: &Front,
        (call_turn, held): (crate::control::turn::CallTurn, bool),
        age: u64,
        cx: &mut AsyncApp,
    ) -> Step {
        let named = match front.element.map(crate::loan::stashed_element) {
            Some(None) => {
                call_turn.end(self.core, cx);
                let expired = ControlError::failed(crate::loan::EXPIRED_ELEMENT).with_sent(false);
                return Step::Done(settle(
                    self.core,
                    self.request,
                    self.background,
                    Err(expired),
                    cx,
                ));
            }
            named => named.flatten(),
        };
        let params = front.params.as_object().cloned().unwrap_or_default();
        // A posted click or key makes the agent's window the app's
        // key window. The user's window gets that back after, with
        // a focus record that doesn't bring the app forward, so
        // switching back to the app lands them in their window.
        let forwarder = self.core.update(cx, |c, _| c.forwarder(self.id));
        forwarder.remember_user_window(front.pid).await;
        if let Err(err) = self.ensure_live(cx) {
            return Step::Done(Err(err));
        }
        let result = replay(
            self.core,
            self.connection,
            front.method,
            &Args::new(&params),
            named,
            cx,
        )
        .await;
        forwarder.keys_done().await;
        call_turn.end(self.core, cx);
        if let Err(err) = self.ensure_live(cx) {
            return Step::Done(Err(err));
        }
        match result {
            // The app came back to the front first: wait on.
            Err(e) if e.code == "front_blocked" => {
                self.core
                    .update(cx, |c, _| c.input_queue.requeue_front(self.request));
            }
            Err(e) => {
                return Step::Done(settle(self.core, self.request, self.background, Err(e), cx));
            }
            Ok(mut answer) => {
                let waited = Duration::from_millis(age).as_secs_f64();
                let after = if self.background {
                    ", after your call had returned input_pending,"
                } else {
                    ""
                };
                let note = if held {
                    format!(
                        "It waited {waited:.1} s in the Input Queue (input request {}){after} until the user pressed Let the agent continue: Agent Screen held the front for a moment, it went in through the background route, and {} got the front back with the user's window key.",
                        self.request, front.app
                    )
                } else {
                    format!(
                        "It waited {waited:.1} s in the Input Queue (input request {}){after} until the user's window of {} no longer had focus, then went in through the background route.",
                        self.request, front.app
                    )
                };
                let said = answer
                    .get("note")
                    .and_then(Value::as_str)
                    .map(|n| format!("{n} {note}"))
                    .unwrap_or(note);
                answer.insert("note".into(), json!(said));
                answer.insert("requestId".into(), json!(self.request));
                answer.insert(
                    "waitedSeconds".into(),
                    json!((waited * 10.0).round() / 10.0),
                );
                return Step::Done(settle(
                    self.core,
                    self.request,
                    self.background,
                    Ok(answer),
                    cx,
                ));
            }
        }
        Step::Wait
    }
}
