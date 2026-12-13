//! Input Queue requests, waits, and intent.

pub(super) mod front_drive;
pub(super) mod gestures;

use super::Args;
use super::displays::lifetime::{display, ended_during_lifetime_in};
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::autonomy;
use agent_screen_model::input_queue::Action;
use gpui::{AsyncApp, Entity, WeakEntity};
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

pub(super) async fn input_queue_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    input_queue_action_as(core, connection, p, false, cx).await
}

/// What an `input_queue` action does to the session's requests; the
/// request it then waits on or reports, if any.
fn apply_action(
    core: &Entity<Core>,
    id: DisplayId,
    owner: &agent_screen_model::input_queue::Owner,
    action: Action,
    p: &Args<'_>,
    (purpose, expect_secs): (Option<&str>, Option<u64>),
    cx: &mut AsyncApp,
) -> Result<Option<u64>, ControlError> {
    Ok(match action {
        Action::Request => {
            let operation = p
                .string("operation")
                .ok_or_else(|| ControlError::invalid("operation is required"))?;
            let reason = p
                .string("reason")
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
            let after = p
                .string("after")
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("after peer label is required for defer"))?;
            core.update(cx, |c, cx| {
                let result = c
                    .input_queue
                    .defer_after(&c.displays, owner, request, &after);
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

/// `input_queue_action` for a call that already counts as one of its
/// request's waiters (`counted`): the `real_input` call that submitted it.
/// An agent's `input_queue wait` adds a waiter, and its timeout takes only
/// that one away (#342).
pub(super) async fn input_queue_action_as(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    counted: bool,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = p
        .int("requestId")
        .map(|id| {
            u64::try_from(id)
                .ok()
                .filter(|id| *id != 0)
                .ok_or_else(|| ControlError::invalid("requestId must be a positive integer"))
        })
        .transpose()?;
    // Checked before any change: done forgets results, so a request id
    // with it would fail after the session's requests were already gone.
    let action = Action::parse(
        &p.string("action").unwrap_or_else(|| "status".into()),
        request,
    )
    .map_err(ControlError::invalid)?;
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let wait_for = apply_action(
        core,
        id,
        &owner,
        action,
        p,
        (purpose.as_deref(), expect_secs),
        cx,
    )?;
    if let Some(request) = wait_for {
        core.read_with(cx, |c, _| c.input_queue.request_for(&owner, request))
            .map_err(ControlError::invalid)?;
        if matches!(action, Action::Wait(_)) && (purpose.is_some() || expect_secs.is_some()) {
            core.update(cx, |c, cx| {
                if c.input_queue
                    .set_intent(&owner, request, purpose.as_deref(), expect_secs)
                {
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
        return crate::control::front_queue::wait(core, connection, id, request, cx).await;
    }
    // A wait on a drag makes it runnable again: its result comes back here.
    // The call is one of the request's waiters until it leaves, however it
    // leaves (#342).
    let registered = match action {
        Action::Wait(request) if !counted => core.update(cx, |c, _| c.input_queue.attach(request)),
        // An internal caller's own submit counted it.
        Action::Wait(request) => core.read_with(cx, |c, _| c.input_queue.counts_submitter(request)),
        Action::Request => {
            wait_for.is_some_and(|r| core.read_with(cx, |c, _| c.input_queue.counts_submitter(r)))
        }
        _ => false,
    };
    let mut waiter = Waiter {
        core: core.downgrade(),
        cx: cx.clone(),
        request: wait_for.filter(|_| registered),
    };
    let waits = matches!(action, Action::Request | Action::Wait(_));
    let timeout = if waits {
        p.number("timeout").unwrap_or(60.0).clamp(0.0, 60.0)
    } else {
        0.0
    };
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    loop {
        let state = core.update(cx, |c, cx| -> Result<(Value, bool), ControlError> {
            if !initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime)) {
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            if !c
                .input_queue
                .owner(id, connection)
                .is_ok_and(|current| current == owner)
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
            let mut registered = waiter.request.is_some();
            let keep = c
                .input_queue
                .wait_look(wait_for, waits, &mut registered, expired, paused);
            if !registered {
                waiter.request = None;
            }
            // After a detach, so a call that leaves reads what it left.
            let state = c
                .input_queue
                .status_with_queue(&c.displays, &owner, wait_for, paused);
            if changed {
                cx.notify();
            }
            Ok((state, keep))
        })?;
        let (state, waiting) = state;
        if !waiting {
            return Ok(state);
        }
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
    }
}

/// A call registered as one of an input request's waiters. Dropped before
/// it left, as when its connection closes or an error ends it, it gives up
/// its place on the next turn, so the request can't run after the call is
/// gone (#342).
struct Waiter {
    core: WeakEntity<Core>,
    cx: AsyncApp,
    request: Option<agent_screen_model::input_queue::RequestId>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        let core = self.core.clone();
        self.cx
            .spawn(async move |cx| {
                // The app is shutting down when the context is gone.
                core.update(cx, |c, cx| {
                    c.input_queue.detach(request);
                    cx.notify();
                })
                .ok();
            })
            .detach();
    }
}

/// In Auto or YOLO, what an `input_pending` adds: the request asks no
/// card and runs once the user's hands rest, while a call waits on it.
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
