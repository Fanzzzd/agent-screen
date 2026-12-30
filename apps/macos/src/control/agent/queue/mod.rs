//! Input Queue requests, waits, and intent.

pub(super) mod front_drive;
pub(super) mod gestures;

use super::Args;
use super::displays::lifetime::{display, still_live_in};
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::autonomy;
use agent_screen_model::input_queue::{Action, InputQueue, Owner, Plan, RequestId, Seat};
use gpui::{AsyncApp, Context, Entity, WeakEntity};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Attach the call's `purpose` / `expect_secs` to a request, falling back to
/// the intent declared on `use_display` (#412).
pub(in crate::control) fn set_intent(
    c: &mut Core,
    owner: &Owner,
    request: RequestId,
    (purpose, expect_secs): Intent,
) {
    let display = c.displays.get(owner.display);
    let purpose = purpose.or_else(|| display.and_then(|d| d.purpose.clone()));
    let expect_secs = expect_secs.or_else(|| display.and_then(|d| d.expect_secs));
    if purpose.is_some() || expect_secs.is_some() {
        c.input_queue
            .set_intent(owner, request, purpose.as_deref(), expect_secs);
    }
}

/// A call's `purpose` and `expect_secs`.
pub(in crate::control) type Intent = (Option<String>, Option<u64>);

/// A real-input request: its operation, its reason and what it does.
pub(super) type Ask = (String, String, Option<Plan>);

/// Submit a request for the display's owner on this connection.
pub(super) fn submit(
    c: &mut Core,
    id: DisplayId,
    connection: u64,
    (operation, reason, plan): Ask,
    intent: Intent,
    cx: &mut Context<Core>,
) -> Result<(Owner, RequestId), ControlError> {
    let owner = c
        .input_queue
        .owner(id, connection)
        .map_err(ControlError::invalid)?;
    let request = c
        .input_queue
        .submit(owner.clone(), operation, reason, plan)
        .map_err(ControlError::invalid)?;
    set_intent(c, &owner, request, intent);
    cx.notify();
    Ok((owner, request))
}

/// Submit a plan for the call's session and wait for the user's answer.
pub(super) async fn submit_and_wait(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &Args<'_>,
    ask: Ask,
    cx: &mut AsyncApp,
) -> Result<(RequestId, Value), ControlError> {
    let intent = super::wire::turn_intent_arg(p)?;
    let (owner, request) = core.update(cx, |c, cx| submit(c, id, connection, ask, intent, cx))?;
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
            let intent = (params.purpose.clone(), params.expect_secs);
            let ask = (operation, reason, None);
            let (_, request) =
                core.update(cx, |c, cx| submit(c, id, owner.connection, ask, intent, cx))?;
            Some(request)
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
            still_live_in(c, id, initial)?;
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

/// Whether a request ran to its end or stopped partway, as `stopped_why`
/// says. The error while it waits, with the text for whether the user
/// declined it, or when it never had its turn.
pub(super) fn ran(
    state: &Value,
    what: &str,
    nothing_sent: &str,
    waiting: impl FnOnce(bool) -> String,
) -> Result<bool, ControlError> {
    let r = &state["requests"][0];
    match r["state"].as_str() {
        Some("completed") => Ok(true),
        _ if stopped_midway(r) => Ok(false),
        Some("stopped") => Err(ended_unrun(r, what, nothing_sent)),
        now => Err(ControlError::input_pending(
            waiting(now == Some("declined")),
            state.get("queue").and_then(Value::as_array).cloned(),
        )),
    }
}

pub(super) fn stopped_why(r: &Value) -> String {
    let reason = r["stopReason"].as_str().unwrap_or("stopped");
    match r["failure"].as_str() {
        Some(failure) => format!("{reason}: {failure}"),
        None => reason.into(),
    }
}

/// Whether a request ended after its turn came: it failed, or it was
/// stopped once input had gone out. One replaced or withdrawn before that
/// sent nothing.
fn stopped_midway(r: &Value) -> bool {
    r["state"] == "stopped"
        && (r["sent"] == true || (r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn"))
}

/// The error for a request that was replaced or withdrawn before its turn
/// came. It is over, so the reply never says that it waits.
fn ended_unrun(r: &Value, what: &str, nothing_sent: &str) -> ControlError {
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

const NO_USER_SCREEN: &str = autonomy::Blocker::NoUserScreen.waiting_on();
const GLOW_UNPROVEN: &str = autonomy::Blocker::GlowUnproven.waiting_on();

/// In Auto or YOLO, what an `input_pending` adds: the request asks no
/// card and runs once the user's hands rest, while a call waits on it.
pub(super) fn mode_note(state: &Value) -> String {
    let mode = crate::autonomy::mode();
    let request = &state["requests"][0];
    let last = request["lastWaitingOn"].as_str();
    match request["waitingOn"].as_str() {
        Some("approval") | None => String::new(),
        Some("detached") if mode.acts() && last == Some(NO_USER_SCREEN) => format!(
            "No screen can show the red glow now, as while the user's displays sleep ({NO_USER_SCREEN}). It needs one of the user's screens on or, with none of theirs connected, as with the lid closed, every connected Agent Display on: a user's screen that sleeps, or one dark Agent Display, rules it out. Real input runs only while the glow shows, so nothing runs this now, and a retry or input_queue wait answers the same until then: use a background action instead, or withdraw it and tell the user. "
        ),
        Some("detached") if mode.acts() && last == Some(GLOW_UNPROVEN) => format!(
            "Nothing proves that the red glow would show on every screen now, as while a display connects or the lid closes ({GLOW_UNPROVEN}), and real input runs only while it does. Your call stopped waiting, so nothing runs this later by itself. Take a screenshot: if you still need it, make the same action again; if it answers the same, use a background action or tell the user. "
        ),
        // The call that waited on it timed out: nothing runs it now.
        Some(on @ "detached") if mode.acts() => format!(
            "The user's Autonomy Mode is {}: no card asks them, but your call stopped waiting (waitingOn: {on}, lastWaitingOn: {}), and the request runs only while a call waits on it: retry the same action or call input_queue wait. ",
            mode.as_str(),
            last.unwrap_or("pending"),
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
