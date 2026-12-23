//! Input Queue requests, waits, and intent.

pub(super) mod front_drive;
pub(super) mod gestures;

use super::Args;
use super::displays::lifetime::{display, ended_during_lifetime_in};
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::autonomy;
use agent_screen_model::input_queue::{Action, InputQueue, Owner, Plan, RequestId, Seat};
use gpui::{AsyncApp, Context, Entity, WeakEntity};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Resolve queue intent for an action on display `id`: per-call `purpose` /
/// `expect_secs` win, falling back to the intent declared on `use_display` (#412).
pub(in crate::control) fn resolve_queue_intent(
    c: &Core,
    id: DisplayId,
    purpose: Option<&str>,
    expect_secs: Option<u64>,
) -> (Option<String>, Option<u64>) {
    let display = c.displays.get(id);
    let resolved_purpose = purpose
        .map(String::from)
        .or_else(|| display.and_then(|d| d.purpose.clone()));
    let resolved_expect = expect_secs.or_else(|| display.and_then(|d| d.expect_secs));
    (resolved_purpose, resolved_expect)
}

/// Submit a real-input plan and attach any per-call or display-level intent.
#[expect(
    clippy::too_many_arguments,
    reason = "submits an Input Queue request with explicit owner, plan, and optional intent"
)]
pub(super) fn submit_with_intent(
    c: &mut Core,
    id: DisplayId,
    owner: &Owner,
    operation: String,
    reason: String,
    plan: Option<Plan>,
    purpose: Option<&str>,
    expect_secs: Option<u64>,
    cx: &mut Context<Core>,
) -> Result<RequestId, String> {
    let req = c
        .input_queue
        .submit(owner.clone(), operation, reason, plan)?;
    let (eff_purpose, eff_expect) = resolve_queue_intent(c, id, purpose, expect_secs);
    if eff_purpose.is_some() || eff_expect.is_some() {
        c.input_queue
            .set_intent(owner, req, eff_purpose.as_deref(), eff_expect);
    }
    cx.notify();
    Ok(req)
}

/// Submit a plan for the call's session and wait for the user's answer.
pub(super) async fn submit_and_wait(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &Args<'_>,
    (operation, reason): (String, String),
    plan: Option<Plan>,
    cx: &mut AsyncApp,
) -> Result<(RequestId, Value), ControlError> {
    let (purpose, expect_secs) = super::wire::turn_intent_arg(p)?;
    let (owner, request) = core
        .update(cx, |c, cx| {
            let owner = c.input_queue.owner(id, connection)?;
            let purpose = purpose.as_deref();
            submit_with_intent(
                c,
                id,
                &owner,
                operation,
                reason,
                plan,
                purpose,
                expect_secs,
                cx,
            )
            .map(|request| (owner, request))
        })
        .map_err(ControlError::invalid)?;
    let submission = wait_submitted_request(core, connection, id, &owner, request, cx).await?;
    Ok((request, submission.state))
}

pub(super) struct Submission {
    pub(super) state: Value,
    popup: Option<(agent_screen_model::popup_hold::Transient, bool)>,
}

/// Wait on an already-submitted request whose own submit counted it as a waiter.
pub(super) async fn wait_submitted_request(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    owner: &Owner,
    request: RequestId,
    cx: &mut AsyncApp,
) -> Result<Submission, ControlError> {
    let seat = core.read_with(cx, |c, _| c.input_queue.submitter_seat(request));
    let state = wait_for_queue_request(
        core,
        connection,
        id,
        owner,
        Some(request),
        QueueCall::Submit,
        seat,
        60.0,
        cx,
    )
    .await?;
    let popup = core.update(cx, |c, cx| {
        let popup = c.input_queue.read_submission(request);
        cx.notify();
        popup
    });
    Ok(Submission { state, popup })
}

pub(super) async fn input_queue_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let params = super::wire::input_queue_params(p)?;
    let action = params.action;
    let wait_for = apply_action(core, id, &owner, &params, cx)?;
    if let Some(request) = wait_for {
        core.read_with(cx, |c, _| c.input_queue.request_for(&owner, request))
            .map_err(ControlError::invalid)?;
        if matches!(action, Action::Wait(_))
            && (params.purpose.is_some() || params.expect_secs.is_some())
        {
            core.update(cx, |c, cx| {
                if c.input_queue.set_intent(
                    &owner,
                    request,
                    params.purpose.as_deref(),
                    params.expect_secs,
                ) {
                    cx.notify();
                }
            });
        }
    }
    // A front request runs once its app leaves the front, while a call
    // waits for it: this one.
    if let Action::Wait(request) = action
        && core.read_with(cx, |c, _| c.input_queue.front(request).is_some())
    {
        let limit = Duration::from_secs_f64(params.timeout);
        return crate::control::front_queue::wait(core, connection, id, request, limit, cx).await;
    }
    // A withdrawn front request may be going in right now, in another call:
    // this one waits until that is over, so its answer is final (#698).
    let withdrawn = match action {
        Action::Withdraw(request) => core
            .read_with(cx, |c, _| c.input_queue.front(request).is_some())
            .then_some(request),
        _ => None,
    };
    // A wait on a drag makes it runnable again: its result comes back here.
    // The call is one of the request's waiters until it leaves, however it
    // leaves (#342).
    let seat = match action {
        Action::Wait(request) => core.update(cx, |c, _| c.input_queue.attach(request)),
        Action::Withdraw(_) => {
            withdrawn.and_then(|r| core.update(cx, |c, _| c.input_queue.attach(r)))
        }
        Action::Request => {
            wait_for.and_then(|r| core.read_with(cx, |c, _| c.input_queue.submitter_seat(r)))
        }
        _ => None,
    };
    let call = if matches!(action, Action::Request | Action::Wait(_)) || withdrawn.is_some() {
        QueueCall::Observe
    } else {
        QueueCall::Inspect
    };
    let state = wait_for_queue_request(
        core,
        connection,
        id,
        &owner,
        wait_for,
        call,
        seat,
        params.timeout,
        cx,
    )
    .await;
    if let Some(request) = withdrawn {
        // The agent knows now how it ended: the same action again is new.
        core.update(cx, |c, _| c.input_queue.queue.read_front(request));
    }
    state
}

fn apply_action(
    core: &Entity<Core>,
    id: DisplayId,
    owner: &Owner,
    params: &super::wire::InputQueueParams,
    cx: &mut AsyncApp,
) -> Result<Option<u64>, ControlError> {
    let (purpose, expect_secs) = (params.purpose.as_deref(), params.expect_secs);
    Ok(match params.action {
        Action::Request => {
            let operation = params
                .operation
                .clone()
                .ok_or_else(|| ControlError::invalid("operation is required"))?;
            let reason = params
                .reason
                .clone()
                .ok_or_else(|| ControlError::invalid("reason is required"))?;
            Some(
                core.update(cx, |c, cx| {
                    let req = c
                        .input_queue
                        .submit(owner.clone(), operation, reason, None)?;
                    let (eff_purpose, eff_expect) =
                        resolve_queue_intent(c, id, purpose, expect_secs);
                    if eff_purpose.is_some() || eff_expect.is_some() {
                        c.input_queue
                            .set_intent(owner, req, eff_purpose.as_deref(), eff_expect);
                    }
                    cx.notify();
                    Ok::<_, String>(req)
                })
                .map_err(ControlError::invalid)?,
            )
        }
        Action::Withdraw(request) => {
            core.update(cx, |c, cx| {
                let result = c.input_queue.withdraw(owner, request);
                cx.notify();
                result
            })
            .map_err(ControlError::invalid)?;
            Some(request)
        }
        Action::Defer(request) => {
            let after = params
                .after
                .as_deref()
                .ok_or_else(|| ControlError::invalid("after peer label is required for defer"))?;
            core.update(cx, |c, cx| {
                let result = c
                    .input_queue
                    .defer_after(&c.displays, owner, request, after);
                cx.notify();
                result
            })
            .map_err(ControlError::invalid)?;
            Some(request)
        }
        Action::Done => {
            core.update(cx, |c, cx| {
                c.input_queue.done(owner);
                cx.notify();
            });
            None
        }
        Action::Wait(request) => Some(request),
        Action::Status(request) => request,
    })
}

#[derive(Clone, Copy)]
enum QueueCall {
    Submit,
    Observe,
    Inspect,
}

#[expect(
    clippy::too_many_arguments,
    reason = "polls one Input Queue request until terminal or deadline"
)]
async fn wait_for_queue_request(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    owner: &Owner,
    wait_for: Option<RequestId>,
    call: QueueCall,
    seat: Option<Seat>,
    timeout: f64,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let observer = matches!(call, QueueCall::Observe) && seat.is_some();
    let waits = !matches!(call, QueueCall::Inspect);
    let mut waiter = Waiter::new(core, wait_for.zip(seat), cx);
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    loop {
        waiter.check_cancelled()?;
        let state = core.update(cx, |c, cx| -> Result<(Value, bool), ControlError> {
            if !initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime)) {
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            if !c
                .input_queue
                .owner(id, connection)
                .is_ok_and(|current| &current == owner)
            {
                return Err(ControlError::failed(
                    "the input request's display lifetime ended; any running drag is stopping. Inspect its result before retrying",
                ));
            }
            let changed = c.input_queue.tick();
            let paused = c.displays.get(id).is_some_and(|d| d.takeover);
            // One deadline decision, for leaving and for detaching. A
            // started loan must release its inputs before this call
            // returns, even if the deadline has passed.
            let expired = Instant::now() >= until;
            let keep = waiter.look(c, |queue, seat| {
                queue.wait_look(wait_for, waits, seat, expired, paused)
            });
            // After a detach, so a call that leaves reads what it left.
            if observer && !keep && let Some(request) = wait_for {
                let state = c.input_queue.read_wait_result(&c.displays, owner, request, paused);
                cx.notify();
                return Ok((state, false));
            }
            let state = c
                .input_queue
                .status_with_queue(&c.displays, owner, wait_for, paused);
            if changed {
                cx.notify();
            }
            Ok((state, keep))
        })?;
        let (state, waiting) = state;
        if !waiting {
            return Ok(state);
        }
        waiter
            .until(cx.background_executor().timer(Duration::from_millis(250)))
            .await?;
    }
}

/// A call registered as one of an input request's waiters. Dropped before
/// it left, as when its connection closes or an error ends it, it gives up
/// its place on the next turn, so the request can't run after the call is
/// gone (#342).
pub(in crate::control) struct Waiter {
    core: WeakEntity<Core>,
    cx: AsyncApp,
    place: Option<(RequestId, Seat)>,
    cancel: tokio_util::sync::CancellationToken,
}

impl Waiter {
    /// `place`: the request the call waits for, and its place there.
    pub(in crate::control) fn new(
        core: &Entity<Core>,
        place: Option<(RequestId, Seat)>,
        cx: &AsyncApp,
    ) -> Self {
        Self {
            core: core.downgrade(),
            cx: cx.clone(),
            place,
            cancel: crate::control::server::INPUT_WAIT
                .try_with(Clone::clone)
                .unwrap_or_default(),
        }
    }

    pub(super) fn cancellation(&self) -> tokio_util::sync::CancellationToken {
        self.cancel.clone()
    }

    pub(in crate::control) fn check_cancelled(&mut self) -> Result<(), ControlError> {
        if self.cancel.is_cancelled() {
            if let Some((request, seat)) = self.place.take() {
                self.core
                    .update(&mut self.cx, |c, cx| {
                        c.input_queue.cancel_wait(request, seat);
                        cx.notify();
                    })
                    .ok();
            }
            return Err(ControlError::failed("the input wait was cancelled"));
        }
        Ok(())
    }

    pub(in crate::control) async fn until<F: Future>(
        &mut self,
        work: F,
    ) -> Result<F::Output, ControlError> {
        let result = self.cancel.run_until_cancelled(work).await;
        self.check_cancelled()?;
        result.ok_or_else(|| ControlError::failed("the input wait was cancelled"))
    }

    /// One step on the queue that may take the call off the request's
    /// waiters: it takes the seat it is given when it does.
    pub(in crate::control) fn look<R>(
        &mut self,
        c: &mut Core,
        step: impl FnOnce(&mut InputQueue, &mut Option<Seat>) -> R,
    ) -> R {
        let (request, mut seat) = self.place.take().unzip();
        let result = step(&mut c.input_queue, &mut seat);
        self.place = request.zip(seat);
        result
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let Some((request, seat)) = self.place.take() else {
            return;
        };
        let core = self.core.clone();
        self.cx
            .spawn(async move |cx| {
                // The app is shutting down when the context is gone.
                core.update(cx, |c, cx| {
                    c.input_queue.cancel_wait(request, seat);
                    cx.notify();
                })
                .ok();
            })
            .detach();
    }
}

/// In Auto or YOLO, what an `input_pending` adds: the request asks no
/// card and runs once the user's hands rest, while a call waits on it.
/// Whether a request ended after its turn came: it failed, or it was
/// stopped once input had gone out. One replaced or withdrawn before that
/// sent nothing.
pub(super) fn stopped_midway(r: &Value) -> bool {
    r["state"] == "stopped"
        && (r["sent"] == true || (r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn"))
}

/// The error for a request that was replaced or withdrawn before its turn
/// came. It is over, so the reply never says that it waits.
pub(super) fn ended_unrun(r: &Value, what: &str, nothing_sent: &str) -> ControlError {
    let how = match r["stopReason"].as_str() {
        Some("Withdrawn") => "was withdrawn",
        Some("Replaced") => "was replaced by a newer one",
        _ => "stopped",
    };
    let sent = if r["sent"] == false {
        nothing_sent
    } else {
        "Whether any of it was sent is not known: take a screenshot before retrying."
    };
    ControlError::failed(format!(
        "{what} is over: its input request {how} and won't run. {sent} Ask again only if you still need it."
    ))
}

/// What a reply may say about input of a request that has not ended yet:
/// `nothing_sent`, unless it runs now.
pub(super) fn sent_note<'a>(r: &Value, nothing_sent: &'a str) -> &'a str {
    if r["state"] == "running" || r["state"] == "stopping" {
        "It is running now, so its input may already have been sent."
    } else {
        nothing_sent
    }
}

pub(super) fn mode_note(state: &Value) -> String {
    let mode = crate::autonomy::mode();
    let waiting = state["requests"][0]["waitingOn"].as_str();
    match waiting {
        Some("approval") | None => String::new(),
        // The call that waited on it timed out: nothing runs it now.
        Some(on @ "detached") if mode.acts() => format!(
            "The user's Autonomy Mode is {}: no card asks them, but your call stopped waiting (waitingOn: {on}), and the request runs only while a call waits on it: retry the same action or call input_queue wait. ",
            mode.as_str()
        ),
        Some(on) if mode.acts() => format!(
            "The user's Autonomy Mode is {}: no card asks them; the request runs once their hands rest (waitingOn: {on}), while the same call or input_queue wait waits. ",
            mode.as_str()
        ),
        _ => String::new(),
    }
}

/// A loan the user stopped in Auto: the next grant waits longer.
pub(super) fn interrupted_note(state: &Value) -> &'static str {
    let stopped_by_user = state["requests"][0]["stopReason"].as_str() == Some("User");
    if stopped_by_user && crate::autonomy::mode() == autonomy::Mode::Auto {
        " The next attempt needs the user's hands at rest for 30 s."
    } else {
        ""
    }
}
