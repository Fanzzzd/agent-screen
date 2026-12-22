//! The passes of a call that waits for a front request: each looks at the
//! request and runs it through the background route once the user's window
//! leaves the front. Only a call that waits does so (`Waiter`).

use super::Waiter;
use crate::control::agent::{Args, RunStop, replay};
use crate::control::front_queue::{MAX_AGE, ProbeGuard, look_kept, settle, stopped};
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::ax::Named;
use crate::model::DisplayId;
use agent_screen_mcp::protocol::ControlMethod;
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
    pub(in crate::control) initial: Option<(crate::model::DisplayKind, u64)>,
    /// When the call stops waiting for the request to start.
    pub(in crate::control) until: Instant,
}

/// What `claim` hands to the run: its hold of the display's windows,
/// whether a front hold lets it go, and what stops its input.
struct Claimed {
    call_turn: crate::control::turn::CallTurn,
    held: bool,
    stop: RunStop,
}

/// What a pass finds. The call has left the request's waiters when it ends
/// the loop.
pub(in crate::control) enum Pass {
    /// Queued: run it if its app has left the front.
    Start(Front),
    /// Another call's loop sends it.
    Running,
    /// The call's time is up, and the request waits detached.
    Pending(Front),
    /// The call ends with this answer.
    Done(Reply),
}

/// What a try to run the request came to.
pub(in crate::control) enum Step {
    /// The call ends with this answer.
    Done(Reply),
    /// The call's time ran out during the look, and the request waits
    /// detached.
    Pending,
    /// Look again after a tick.
    Wait,
}

fn verb(front: &Front) -> String {
    ControlMethod::from_front_method(front.method)
        .front_queue_verb()
        .to_lowercase()
}

impl Drive<'_> {
    fn is_live_in(&self, c: &Core) -> bool {
        self.initial
            .is_some_and(|(_, lt)| c.displays.is_same_live_display(self.id, lt))
    }

    fn ended_in(&self, c: &Core) -> ControlError {
        crate::control::agent::ended_during_lifetime_in(c, self.id, self.initial)
    }

    /// One pass's decision, in one step with its effect on the queue: a
    /// call that leaves gives up its place among the request's waiters
    /// here, so nothing can send the request after the call answered.
    /// It never leaves while the request is being sent.
    pub(in crate::control) fn look(&self, c: &mut Core, waiter: &mut Waiter) -> Pass {
        let request = self.request;
        let status = c.input_queue.queue.request(request).map(|r| r.status);
        let (Some(status), Some(front)) = (status, c.input_queue.front(request).cloned()) else {
            if !self.is_live_in(c) {
                return Pass::Done(Err(self.ended_in(c)));
            }
            return Pass::Done(Err(ControlError::not_found(format!(
                "input request {request} was replaced by a newer action of yours, or its display ended, so it was not sent. Take a screenshot before you act again."
            ))));
        };
        if status.terminal() {
            return Pass::Done(self.on_ended(c, waiter, status, &front));
        }
        let paused = c.displays.get(self.id).is_some_and(|d| d.takeover);
        let queued = status == Status::Queued;
        // The user had the display since this call came: it leaves, and
        // only a call that comes now may send the request.
        let outdated = waiter.look(c, |queue, seat| queue.outdated(request, seat.as_ref()));
        if queued && !paused && !outdated && self.lapsed(c) {
            let lapsed = Err(ControlError::failed(format!(
                "the queued {} (input request {request}) was not sent: you asked for it more than {} minutes ago. Take a screenshot before you act again.",
                verb(&front),
                MAX_AGE.as_secs() / 60,
            )));
            settle(c, request, waiter, &lapsed);
            return Pass::Done(lapsed);
        }
        let live = self.is_live_in(c);
        let stays = waiter.look(c, |queue, seat| {
            let ends = self.expired() || !live;
            queue.wait_look(Some(request), true, seat, ends, paused)
        });
        if stays {
            return if queued {
                Pass::Start(front)
            } else {
                Pass::Running
            };
        }
        if !live {
            return Pass::Done(Err(self.ended_in(c)));
        }
        if paused || outdated {
            return Pass::Done(Err(self.taken_over(&front)));
        }
        Pass::Pending(front)
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.until
    }

    fn taken_over(&self, front: &Front) -> ControlError {
        ControlError::takeover(format!(
            "the user took over display {}, so your queued {} (input request {}) waits. Call wait_for_control, then take a screenshot before you act again.",
            self.id,
            verb(front),
            self.request,
        ))
    }

    fn lapsed(&self, c: &Core) -> bool {
        c.input_queue
            .age(self.request)
            .is_some_and(|age| Duration::from_millis(age) >= MAX_AGE)
    }

    /// The request is over: this call reads what came of it and leaves.
    fn on_ended(&self, c: &mut Core, waiter: &mut Waiter, ended: Status, front: &Front) -> Reply {
        let live = self.is_live_in(c);
        let sent = c
            .input_queue
            .queue
            .request(self.request)
            .and_then(|r| r.sent);
        let kept = waiter.look(c, |queue, seat| queue.read_front(self.request, seat));
        if let Some(outcome) = kept {
            return outcome.map_err(|(code, message)| ControlError::with_code(code, message));
        }
        if matches!(ended, Status::Stopped(Stop::DisplayEnded)) || !live {
            return Err(self.ended_in(c));
        }
        let how = match ended {
            Status::Stopped(why) => stopped(why),
            _ => "already ran",
        };
        let mut over = ControlError::failed(format!(
            "the queued {} (input request {}) {how}; nothing more was sent. Take a screenshot before you act again.",
            verb(front),
            self.request
        ));
        over.sent = sent;
        Err(over)
    }

    /// The answer of a call that waited long enough and left the request
    /// detached: nothing sends it until a call waits for it again.
    pub(in crate::control) fn pending(
        &self,
        why: &str,
        front: &Front,
        cx: &AsyncApp,
    ) -> ControlError {
        let entries = self
            .core
            .read_with(cx, |c, _| c.input_queue.queue_summary(&c.displays));
        let queue_note = if entries.is_empty() {
            String::new()
        } else {
            format!(" Input queue: {}.", json!(entries))
        };
        let why = why.trim_end_matches('.');
        ControlError::input_pending(
            format!(
                "{why}. Nothing was sent. It is input request {request}, and it runs only while a call of yours waits for it: repeat the same call, or call input_queue wait with request_id {request}. While you wait, it goes in through the background route once the user's window of {app} no longer has focus, or at once if the user presses Let the agent continue in Agent Screen. It lapses {minutes} minutes after you first asked. Meanwhile reads still work. Any other action of yours on this display replaces it, and input_queue withdraw cancels it. Agent Screen won't switch apps for the user.{queue_note}",
                request = self.request,
                app = front.app,
                minutes = MAX_AGE.as_secs() / 60,
            ),
            Some(entries),
        )
    }

    /// Runs the request through the background route once its app has left
    /// the front, as far as this pass can. The request stays `Queued` during
    /// the look, so `input_queue withdraw` and `replaced_by` still cancel it
    /// before any input is sent; `ProbeGuard` keeps another call waiting for
    /// it from racing the look.
    pub(in crate::control) async fn start_when_free(
        &self,
        front: &Front,
        waiter: &mut Waiter,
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
        let probe_valid = match self.probe_look(front, epoch_before, waiter, cx).await {
            Ok(valid) => valid,
            Err(step) => return step,
        };
        if let Err(error) = waiter.check_cancelled() {
            return Step::Done(Err(error));
        }
        match self.claim(front, epoch_before, probe_valid, waiter, cx) {
            Ok(claimed) => self.run_claimed(front, claimed, waiter, cx).await,
            Err(step) => step,
        }
    }

    /// `outcome`, noted for the other calls that wait for the request.
    fn settled(&self, outcome: Reply, waiter: &mut Waiter, cx: &mut AsyncApp) -> Reply {
        self.core.update(cx, |c, cx| {
            settle(c, self.request, waiter, &outcome);
            cx.notify();
        });
        outcome
    }

    async fn probe_look(
        &self,
        front: &Front,
        epoch_before: u64,
        waiter: &mut Waiter,
        cx: &mut AsyncApp,
    ) -> Result<bool, Step> {
        // Keep the request `Queued` during `look_kept` so `input_queue withdraw`
        // and `replaced_by` still cancel it before any input is sent, while
        // `ProbeGuard` prevents another waiting call from racing `look_kept`.
        let mut probe_valid = true;
        if let Some(look) = &front.look {
            let kept = waiter
                .until(look_kept(look, cx))
                .await
                .map_err(|e| Step::Done(Err(e)))?;
            let after = self.core.update(cx, |c, _| {
                let live = self.is_live_in(c);
                let moved = c.displays.turns.move_epoch(self.id) != epoch_before;
                waiter.look(c, |queue, seat| {
                    let decides = live && queue.may_decide(self.request, seat.as_ref());
                    after_probe(decides, moved, kept)
                })
            });
            match after {
                // The next look says how the request ended, or that the
                // user took the display over since this call came.
                Probed::NotOurs => return Err(Step::Wait),
                Probed::Moved => probe_valid = false,
                Probed::Changed => {
                    let refused = Err(ControlError::failed(format!(
                        "The click (input request {}) waited until the user's window of {} lost focus, but {}, so it was not sent. Take a screenshot and click again.",
                        self.request,
                        front.app,
                        real_click::CONTENT_CHANGED
                    )));
                    return Err(Step::Done(self.settled(refused, waiter, cx)));
                }
                Probed::Kept => {}
            }
        }
        Ok(probe_valid)
    }

    fn claim(
        &self,
        front: &Front,
        epoch_before: u64,
        probe_valid: bool,
        waiter: &mut Waiter,
        cx: &mut AsyncApp,
    ) -> Result<Claimed, Step> {
        // Atomically recheck liveness, verify no Window Turn involving `id`
        // started or completed during `look_kept` (which would invalidate
        // the probed target), verify no Window Turn is moving off or onto
        // `id`, verify the call's deadline, the request's age and queue
        // eligibility, claim it (Queued -> Running), and start `CallTurn`
        // in the same synchronous step (#412).
        if !probe_valid || crate::mac::input::front() == Some(front.pid) {
            return Err(Step::Wait);
        }
        self.core.update(cx, |c, cx| {
            if !self.is_live_in(c)
                || self.lapsed(c)
                || c.displays.turns.move_epoch(self.id) != epoch_before
                || c.displays.turns.moving_involving(self.id)
                || !c.input_queue.may_start(self.id, front.pid)
            {
                return Err(Step::Wait);
            }
            let expired = self.expired();
            let claimed = waiter.look(c, |queue, seat| {
                queue.claim_front(self.request, expired, seat)
            });
            let Some(ended) = claimed else {
                cx.notify();
                return Err(self.look_again(c, waiter));
            };
            let stop = c
                .forwarder(self.id)
                .run_stop(ended)
                .with_cancellation(waiter.cancellation());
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
            Ok(Claimed {
                call_turn,
                held,
                stop,
            })
        })
    }

    /// The next look, at once: a call whose time is up or whose display the
    /// user took over leaves in the same step.
    fn look_again(&self, c: &mut Core, waiter: &mut Waiter) -> Step {
        match self.look(c, waiter) {
            Pass::Done(reply) => Step::Done(reply),
            Pass::Pending(_) => Step::Pending,
            Pass::Start(_) | Pass::Running => Step::Wait,
        }
    }

    async fn run_claimed(
        &self,
        front: &Front,
        claimed: Claimed,
        waiter: &mut Waiter,
        cx: &mut AsyncApp,
    ) -> Step {
        let Claimed {
            call_turn,
            held,
            stop,
        } = claimed;
        let params = front.params.as_object().cloned().unwrap_or_default();
        // A posted click or key makes the agent's window the app's
        // key window. The user's window gets that back after, with
        // a focus record that doesn't bring the app forward, so
        // switching back to the app lands them in their window.
        let forwarder = self
            .core
            .update(cx, |c, _| c.forwarder(self.id))
            .for_run(Some(&stop));
        let prepared = prepare_replay(&forwarder, forwarder.remember_user_window(front.pid)).await;
        // The agent may have withdrawn it, or the user taken the display
        // over, since the claim: nothing goes out then (#698). `stop` keeps
        // watching for both while the action finds its window.
        let (waited, may_send) = self.core.read_with(cx, |c, _| {
            (
                c.input_queue.age(self.request).unwrap_or_default(),
                prepared && self.is_live_in(c) && c.input_queue.queue.front_may_send(self.request),
            )
        });
        let result = if may_send {
            let args = Args::new(&params);
            Some(match asked_element(front) {
                Ok(named) => {
                    replay(
                        self.core,
                        self.connection,
                        front.method,
                        &args,
                        named,
                        &stop,
                        cx,
                    )
                    .await
                }
                Err(expired) => Err(expired),
            })
        } else {
            None
        };
        forwarder.keys_done().await;
        call_turn.end(self.core, cx);
        let outcome = match result {
            Some(result) if !unsent(&result) => {
                result.map(|answer| self.with_note(front, answer, held, waited))
            }
            // It is queued again, or over. After a Takeover, even one handed
            // back by now, the look at it ends this call.
            _ => {
                return self.core.update(cx, |c, cx| {
                    cx.notify();
                    c.input_queue.requeue_front(self.request);
                    self.look_again(c, waiter)
                });
            }
        };
        let outcome = self.reworded(front, outcome, cx);
        let outcome = self.settled(outcome, waiter, cx);
        let ended = self
            .core
            .read_with(cx, |c, _| (!self.is_live_in(c)).then(|| self.ended_in(c)));
        Step::Done(ended.map_or(outcome, Err))
    }

    /// `outcome`, naming what stopped the run when that wasn't a Takeover:
    /// the input it goes through stops the same way for both.
    fn reworded(&self, front: &Front, outcome: Reply, cx: &AsyncApp) -> Reply {
        let status = self.core.read_with(cx, |c, _| {
            Some(c.input_queue.queue.request(self.request)?.status)
        });
        let (Some(Status::Stopping(why) | Status::Stopped(why)), Err(e)) = (status, &outcome)
        else {
            return outcome;
        };
        if e.code != "takeover" || why == Stop::Takeover {
            return outcome;
        }
        let mut stopped = ControlError::failed(format!(
            "the queued {} (input request {}) {} while it ran: {}. Take a screenshot before you act again.",
            verb(front),
            self.request,
            stopped(why),
            match e.sent {
                Some(true) => "part of its input went out, and the rest was not sent",
                _ => "some of its input may have gone out, and nothing more was sent",
            },
        ));
        stopped.sent = e.sent;
        Err(stopped)
    }

    /// The reply of the action that ran, saying how it went in.
    fn with_note(
        &self,
        front: &Front,
        mut answer: serde_json::Map<String, Value>,
        held: bool,
        waited_ms: u64,
    ) -> serde_json::Map<String, Value> {
        let waited = Duration::from_millis(waited_ms).as_secs_f64();
        let note = if held {
            format!(
                "It waited {waited:.1} s in the Input Queue (input request {}) until the user pressed Let the agent continue: Agent Screen held the front for a moment, it went in through the background route, and {} got the front back with the user's window key.",
                self.request, front.app
            )
        } else {
            format!(
                "It waited {waited:.1} s in the Input Queue (input request {}) until the user's window of {} no longer had focus, then went in through the background route.",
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
        answer
    }
}

async fn prepare_replay(
    forwarder: &crate::mac::input::Forwarder,
    remember: impl Future<Output = ()>,
) -> bool {
    remember.await;
    !forwarder.agent_stopped()
}

/// The element an element's click was asked with, as the agent saw it then.
/// Every run of the request looks at that one again.
fn asked_element(front: &Front) -> Result<Option<Named>, ControlError> {
    let Some(token) = front.element else {
        return Ok(None);
    };
    crate::loan::stashed_element(token)
        .map(Some)
        .ok_or_else(|| ControlError::failed(crate::loan::EXPIRED_ELEMENT).with_sent(false))
}

/// What a call may do after the look at its click's target, which other
/// calls and the user can act during.
#[derive(Debug, PartialEq, Eq)]
enum Probed {
    /// The request isn't this call's to start or fail any more.
    NotOurs,
    /// A window moved on the display meanwhile: look at the target again.
    Moved,
    /// Something else is under the point now.
    Changed,
    Kept,
}

/// `decides`: `InputQueue::may_decide` of the call, on a live display.
fn after_probe(decides: bool, moved: bool, kept: bool) -> Probed {
    match (decides, moved, kept) {
        (false, ..) => Probed::NotOurs,
        (true, true, _) => Probed::Moved,
        (true, false, false) => Probed::Changed,
        (true, false, true) => Probed::Kept,
    }
}

/// Whether a run sent nothing because the app came back to the front first,
/// or the user took the display over: the request waits again.
pub(in crate::control::agent) fn unsent(result: &Reply) -> bool {
    result.as_ref().is_err_and(|e| {
        e.code == "front_blocked" || (e.code == "takeover" && e.sent == Some(false))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_during_focus_preparation_blocks_replay_but_allows_cleanup() {
        let display = crate::mac::input::Forwarder::for_display(74);
        let cancel = tokio_util::sync::CancellationToken::new();
        let stop = display
            .run_stop(std::sync::Arc::default())
            .with_cancellation(cancel.clone());
        let run = display.clone().for_run(Some(&stop));
        let prepared = futures::executor::block_on(prepare_replay(&run, async {
            assert!(!run.agent_stopped());
            cancel.cancel();
        }));
        assert!(!prepared);
        assert!(display.for_run(Some(&stop)).agent_stopped());
        assert!(!run.once_sent().agent_stopped());
    }

    #[test]
    fn only_a_run_that_sent_nothing_waits_again() {
        let failed = |e: ControlError| unsent(&Err(e));
        assert!(failed(ControlError::front_blocked("in front")));
        assert!(failed(ControlError::takeover("taken over").before_input()));
        // Some of it went out, or its run can't tell: never sent twice.
        assert!(!failed(
            ControlError::takeover("2 of 5 keys").with_sent(true)
        ));
        assert!(!failed(ControlError::takeover("taken over")));
        assert!(!failed(ControlError::failed("no window").before_input()));
        assert!(!unsent(&Ok(serde_json::Map::new())));
    }

    #[test]
    fn each_run_of_an_elements_click_looks_at_the_element_it_was_asked_with() {
        use agent_screen_model::input_queue::FrontMethod;
        let traffic = crate::numbers::Traffic::default();
        let (_numbers, named) = crate::mac::ax::chat_field(&traffic);
        let number = named.number();
        let token = crate::loan::stash_direct_element(named);
        let click = |element| Front {
            method: FrontMethod::Click,
            params: json!({}),
            pid: 42,
            app: "Dia".into(),
            look: None,
            element,
        };
        let asked = |element| asked_element(&click(element)).map(|n| n.map(|n| n.number()));
        assert_eq!(asked(None).unwrap(), None);
        // The app may come back to the front before a run sends anything.
        for _ in 0..2 {
            assert_eq!(asked(Some(token)).unwrap(), Some(number));
        }
        crate::loan::release_direct_element(token);
        let expired = asked(Some(token)).unwrap_err();
        assert_eq!(expired.sent, Some(false));
        // It is over: no later run finds the element again.
        assert!(!unsent(&Err(expired)));
    }

    #[test]
    fn a_takeover_during_the_look_leaves_the_click_to_a_call_that_comes_after() {
        use agent_screen_model::input_queue::{FrontMethod, Gate, InputQueue};
        let mut queue = InputQueue::new(Gate::ASK);
        let session = crate::model::Owner {
            session_key: "s1".into(),
            client: "Claude".into(),
            title: "Work".into(),
            connection: 1,
        };
        queue.register(7, &session);
        let owner = queue.owner(7, 1).unwrap();
        let click = Front {
            method: FrontMethod::Click,
            params: json!({ "displayId": 7 }),
            pid: 42,
            app: "Dia".into(),
            look: None,
            element: None,
        };
        let id = queue
            .submit_front(owner, "click".into(), "Click in Dia".into(), click)
            .unwrap();
        let looks = queue.submitter_seat(id);
        let decided = |queue: &InputQueue, seat: &Option<_>, kept| {
            after_probe(queue.may_decide(id, seat.as_ref()), false, kept)
        };
        assert_eq!(decided(&queue, &looks, false), Probed::Changed);
        // The user changed what is under the point, and handed the display
        // back before the look was done.
        queue.takeover(7, true);
        assert_eq!(decided(&queue, &looks, false), Probed::NotOurs);
        queue.takeover(7, false);
        assert_eq!(decided(&queue, &looks, false), Probed::NotOurs);
        assert_eq!(decided(&queue, &looks, true), Probed::NotOurs);

        let comes = queue.attach(id);
        assert_eq!(decided(&queue, &looks, false), Probed::NotOurs);
        assert_eq!(decided(&queue, &comes, true), Probed::Kept);
        assert_eq!(decided(&queue, &comes, false), Probed::Changed);
        assert_eq!(after_probe(true, true, false), Probed::Moved);
    }
}
