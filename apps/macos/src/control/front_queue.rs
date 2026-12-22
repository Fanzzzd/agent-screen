//! Actions that only the user's front app blocks wait in the Input Queue
//! (ADR 0013) instead of failing (#219). When the user's window of the
//! target's app has focus, a posted click or key would reach their window
//! or take its focus, and some actions have no accessibility route there:
//! a key with no accessibility equivalent, a double or right click, a press
//! on a page element that ignores it. Such an action, refused before
//! anything was sent (`ControlError::front_blocked`), becomes a front
//! request. It needs no approval and never takes the user's pointer: once
//! the app is no longer in front, it runs through the usual background
//! route, while the agent's call waits. A call that waits too long answers
//! `input_pending`; the same call again, or `input_queue wait`, waits on.

use super::agent::{Args, Drive, Step, display, own_windows, target, wire};
use super::off;
use super::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::ax;
use crate::model::DisplayId;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::input_queue::{Front, FrontMethod, Look};
use agent_screen_model::input_queue::{RequestId, Status, Stop};
use agent_screen_model::real_click;
use agent_screen_model::shared_app::bound_click_reaches;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

thread_local! {
    /// Front requests currently being probed (`look_kept`) before claiming
    /// `start_front`, so two concurrent drivers cannot race `look_kept` while
    /// keeping the request `Status::Queued` and withdrawable until replay.
    static PROBING: RefCell<HashSet<RequestId>> = RefCell::new(HashSet::new());
}

pub(in crate::control) struct ProbeGuard(RequestId);

impl ProbeGuard {
    pub(in crate::control) fn try_acquire(request: RequestId) -> Option<Self> {
        let inserted = PROBING.with(|p| p.borrow_mut().insert(request));
        inserted.then(|| Self(request))
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBING.with(|p| {
            p.borrow_mut().remove(&self.0);
        });
    }
}

/// How long one call waits for the user to leave the app before it
/// answers `input_pending`: well under the tool timeouts of the MCP
/// clients, of which Codex's 60 s default is the shortest.
const WAIT: Duration = Duration::from_secs(30);

/// Test hook (`debugFrontWait`): a shorter wait, in milliseconds, so
/// scripts reach `input_pending` fast. 0 means `WAIT`.
static WAIT_MS: AtomicU64 = AtomicU64::new(0);

pub(super) fn set_wait_for_tests(ms: u64) {
    WAIT_MS.store(ms, Ordering::Relaxed);
}

/// How long a front request may wait for its app to leave the front,
/// from its ask, before it lapses unsent.
pub(in crate::control) const MAX_AGE: Duration = Duration::from_secs(600);

fn wait_limit() -> Duration {
    match WAIT_MS.load(Ordering::Relaxed) {
        0 => WAIT,
        ms => Duration::from_millis(ms),
    }
}

/// Canonical operation identity for a front-queueable `click`, `key`, or `type`
/// call: strips Agent Screen's internal popup marker and structured negotiation
/// metadata so retries with or without intent fields rejoin the exact same
/// queued request instead of sending input twice.
pub(super) fn operation(method: ControlMethod, p: &Args<'_>) -> String {
    wire::front_queue_operation(method, p)
}

/// `first`, the reply of a click, key or type call: unless the user's
/// front app refused it before anything was sent, as it is. Else the
/// action is queued, and this waits for it to run. `operation` names the
/// call a retry repeats, when it isn't `method` with `p`, as for an
/// element action that waits as a click (`rejoin`), and its element, which
/// the click looks at again as it goes out.
pub(super) async fn queue_if_blocked(
    core: &Entity<Core>,
    connection: u64,
    method: FrontMethod,
    p: &Args<'_>,
    first: Reply,
    asked: Option<(String, ax::Named)>,
    cx: &mut AsyncApp,
) -> Reply {
    let control = ControlMethod::from_front_method(method);
    let why = match &first {
        Err(e) if e.code == "front_blocked" => e.message.clone(),
        _ => {
            // Whatever it queued before no longer applies.
            if let Ok(id) = display(core, p, true, cx) {
                replaced_by(core, connection, id, cx);
            }
            return first;
        }
    };
    let refused = || ControlError::failed(why.clone());
    let Some((pid, app)) = first
        .as_ref()
        .err()
        .and_then(|e| e.blocked.as_deref().cloned())
    else {
        return Err(refused());
    };
    let id = display(core, p, true, cx).map_err(|_| refused())?;
    let Ok(owner) = core.read_with(cx, |c, _| c.input_queue.owner(id, connection)) else {
        return Err(refused());
    };
    // A click runs later only if what is under its point is still there:
    // without a first look, nothing can tell, so it isn't queued.
    let look = match method {
        FrontMethod::Click => match look_at(core, p, cx).await {
            Some(look) => Some(look),
            None => {
                return Err(ControlError::failed(format!(
                    "{}. The click can't wait for the user to leave {app}: Agent Screen couldn't capture what is under its point to compare before it runs, or the window there isn't the element's own. Take a screenshot and try again.",
                    why.trim_end_matches('.')
                )));
            }
        },
        FrontMethod::Type | FrontMethod::Key => None,
    };
    let params = wire::front_queue_params(p);
    let (call_purpose, call_expect) = wire::turn_intent_arg(p)?;
    let (operation, named) = match asked {
        Some((operation, named)) => (operation, Some(named)),
        None => (operation(control, p), None),
    };
    let reason = format!(
        "{} in {app} once the user's window there no longer has focus",
        control.front_queue_verb()
    );
    let element = named.map(crate::loan::stash_direct_element);
    let front = Front {
        method,
        params,
        pid,
        app,
        look,
        element,
    };
    let request = core
        .update(cx, |c, cx| {
            let result = c
                .input_queue
                .submit_front(owner.clone(), operation, reason, front);
            if let Ok(req_id) = result {
                let (purpose, expect_secs) =
                    super::agent::resolve_queue_intent(c, id, call_purpose.as_deref(), call_expect);
                if purpose.is_some() || expect_secs.is_some() {
                    c.input_queue
                        .set_intent(&owner, req_id, purpose.as_deref(), expect_secs);
                }
            }
            let unsent = element.filter(|_| result.is_err());
            let retired = c.input_queue.drain_retired_element_tokens();
            for token in retired.into_iter().chain(unsent) {
                crate::loan::release_direct_element(token);
            }
            cx.notify();
            result
        })
        .map_err(ControlError::failed)?;
    run(core, connection, id, request, &why, cx).await
}

/// The same call as one that waits in the Input Queue, or ran from it
/// after the call answered `input_pending`: wait on that request or read
/// what came of it, so the action never goes out twice. None when no such
/// request is kept: the call runs as new.
pub(super) async fn rejoin(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    operation: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Reply> {
    let (call_purpose, call_expect) = wire::turn_intent_arg(p).unwrap_or((None, None));
    let (owner, request) = core.read_with(cx, |c, _| {
        let owner = c.input_queue.owner(id, connection).ok()?;
        let req = c.input_queue.retry_front(&owner, operation)?;
        Some((owner, req))
    })?;
    core.update(cx, |c, cx| {
        c.input_queue.attach(request);
        if call_purpose.is_some() || call_expect.is_some() {
            let (purpose, expect_secs) =
                super::agent::resolve_queue_intent(c, id, call_purpose.as_deref(), call_expect);
            if c.input_queue
                .set_intent(&owner, request, purpose.as_deref(), expect_secs)
            {
                cx.notify();
            }
        }
    });
    Some(
        run(
            core,
            connection,
            id,
            request,
            "The action waits for the user's window of its app to lose focus",
            cx,
        )
        .await,
    )
}

/// The agent acted on display `id` another way: its waiting front request
/// no longer applies.
pub(super) fn replaced_by(core: &Entity<Core>, connection: u64, id: DisplayId, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        if let Ok(owner) = c.input_queue.owner(id, connection) {
            c.input_queue.replace_fronts(&owner);
            cx.notify();
        }
    });
}

/// What is under a click's point as it is queued: the window there, the
/// region around the point and its pixels, to compare before it runs.
async fn look_at(core: &Entity<Core>, p: &Args<'_>, cx: &mut AsyncApp) -> Option<Look> {
    let (id, at) = target(core, p, cx).await.ok()?;
    let own = own_windows(p);
    off(cx, move || {
        // An element action's click: the window kept, and later compared,
        // is the one that hosts what is at the point, by the rule the
        // click's mouse-down checks, and must be the element's own, or the
        // click doesn't wait.
        let (window, frame) = match &own {
            Some(own) => crate::mac::input::host_at(at)
                .filter(|(w, _)| bound_click_reaches(Some(w.window_id), own))?,
            None => crate::mac::input::window_at(at)?,
        };
        let area = crate::mac::cg::display_bounds(id);
        let region = real_click::look_region(at, area, frame, None);
        let samples = crate::mac::screenshot::samples(id, region).ok()?;
        Some(Look {
            display: id,
            at,
            window,
            by_host: own.is_some(),
            region,
            samples,
        })
    })
    .await
}

/// Whether what was under the click's point when it was queued is still
/// there.
pub(in crate::control) async fn look_kept(look: &Look, cx: &mut AsyncApp) -> bool {
    let look = look.clone();
    off(cx, move || {
        let now = if look.by_host {
            crate::mac::input::host_at(look.at)
        } else {
            crate::mac::input::window_at(look.at)
        };
        now.is_some_and(|(window, _)| window == look.window)
            && crate::mac::screenshot::samples(look.display, look.region)
                .is_ok_and(|now| real_click::looks_same(&look.samples, &now))
    })
    .await
}

/// Why a front request stopped, in words for the agent.
pub(in crate::control) fn stopped(why: Stop) -> &'static str {
    match why {
        Stop::Withdrawn => "was withdrawn",
        Stop::Replaced => "was replaced by a newer action of yours",
        Stop::DisplayEnded => "stopped because its display ended",
        Stop::Disconnected => "stopped because your session disconnected",
        Stop::Takeover => "stopped because the user took over the display",
        Stop::User => "was stopped by the user",
        Stop::Failed => "could not run",
    }
}

/// `input_queue wait` on front request `request`: wait for it to run, as
/// the call that queued it did.
pub(super) async fn wait(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    request: RequestId,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    core.update(cx, |c, _| c.input_queue.attach(request));
    let result = run(
        core,
        connection,
        id,
        request,
        "The action waits for the user's window of its app to lose focus",
        cx,
    )
    .await?;
    let queue = core.read_with(cx, |c, _| c.input_queue.queue_summary(&c.displays));
    Ok(json!({
        "requests": [{ "requestId": request, "state": "completed" }],
        "result": result,
        "queue": queue,
    }))
}

/// Wait up to `WAIT` for front request `request`'s app to leave the front,
/// then run it. `why` says what blocked it. Past `WAIT` the call answers
/// `input_pending`, and a background run carries the request on.
async fn run(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    request: RequestId,
    why: &str,
    cx: &mut AsyncApp,
) -> Reply {
    drive(core, connection, id, request, Some(why), cx).await
}

/// The loop behind `run`, and behind a request's background run when
/// `why` is None: that one never answers a call. It runs the request once
/// the user's window leaves the front, within `MAX_AGE` of its ask, and
/// keeps what came of it for the agent's next call.
pub(in crate::control) async fn drive(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    request: RequestId,
    why: Option<&str>,
    cx: &mut AsyncApp,
) -> Reply {
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let run = Drive {
        core,
        connection,
        id,
        request,
        background: why.is_none(),
        started: Instant::now(),
        initial,
    };
    loop {
        let (status, front, paused, age, same_live) = core.read_with(cx, |c, _| {
            let same_live =
                initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime));
            (
                c.input_queue.queue.request(request).map(|r| r.status),
                c.input_queue.front(request).cloned(),
                c.displays.get(id).is_some_and(|d| d.takeover),
                c.input_queue.age(request).unwrap_or_default(),
                same_live,
            )
        });
        let (Some(status), Some(front)) = (status, front) else {
            if !same_live {
                return Err(super::agent::ended_during_lifetime(core, id, initial, cx));
            }
            return Err(ControlError::not_found(format!(
                "input request {request} was replaced by a newer action of yours, or its display ended, so it was not sent. Take a screenshot before you act again."
            )));
        };
        let action = ControlMethod::from_front_method(front.method)
            .front_queue_verb()
            .to_lowercase();
        match status {
            Status::Queued => {}
            // The other loop on it, a call's or the background run, is
            // sending it: wait for what comes of it.
            Status::Running => {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                continue;
            }
            ended => return run.on_ended(ended, same_live, &action, cx),
        }
        if paused {
            if !run.background {
                detach(core, request, cx);
                return Err(ControlError::takeover(format!(
                    "the user took over display {id}, so your queued {action} (input request {request}) waits. Call wait_for_control, then take a screenshot before you act again."
                )));
            }
        } else {
            match run.start_when_free(&front, age, cx).await {
                Step::Done(reply) => return reply,
                Step::Again => continue,
                Step::Wait => {}
            }
        }
        if let Some(why) = why
            && run.started.elapsed() >= wait_limit()
        {
            return run.leave_pending(why, &front, cx);
        }
        if run.background
            && let Some(lapsed) = run.lapse(&front, (paused, age), &action, cx)
        {
            return lapsed;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

/// What came of front request `request`: a call reads it now, so it goes;
/// a background run keeps it for the agent's next call.
pub(in crate::control) fn settle(
    core: &Entity<Core>,
    request: RequestId,
    background: bool,
    outcome: Reply,
    cx: &mut AsyncApp,
) -> Reply {
    let (failure, sent) = receipt(&outcome);
    if background {
        core.update(cx, |c, cx| {
            c.input_queue.finish_front(request, failure, sent);
            let kept = outcome.clone().map_err(|e| (e.code, e.message));
            c.input_queue.keep_outcome(request, kept);
            cx.notify();
        });
    } else {
        // Its call reads the result now, so it goes, and the same action
        // again is a new request.
        core.update(cx, |c, cx| {
            c.input_queue.finish_front(request, failure, sent);
            cx.notify();
        });
        forget(core, request, cx);
    }
    outcome
}

/// Why a front request's run failed, if it did, and whether any of its
/// input went out.
fn receipt(outcome: &Reply) -> (Option<String>, Option<bool>) {
    match outcome {
        Ok(_) => (None, Some(true)),
        Err(e) => (Some(e.message.clone()), e.sent),
    }
}

pub(in crate::control) fn detach(core: &Entity<Core>, request: RequestId, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        c.input_queue.detach(request);
        cx.notify();
    });
}

pub(in crate::control) fn forget(core: &Entity<Core>, request: RequestId, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        c.input_queue.forget(request);
        cx.notify();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_run_reports_what_it_sent_and_not_that_it_failed() {
        let failed = |e: ControlError| receipt(&Err(e));
        let why = || ControlError::failed("typed 3 of 5 characters");
        let message = Some("typed 3 of 5 characters".to_string());
        assert_eq!(failed(why().with_sent(true)), (message.clone(), Some(true)));
        assert_eq!(failed(why().before_input()), (message.clone(), Some(false)));
        assert_eq!(failed(why()), (message, None));
        assert_eq!(failed(ControlError::app_busy("busy")).1, Some(false));
        assert_eq!(receipt(&Ok(serde_json::Map::new())), (None, Some(true)));
    }

    #[test]
    fn probe_guard_contention_returns_none_without_panicking_or_releasing_winner() {
        let first = ProbeGuard::try_acquire(42).expect("first acquires");
        // Second contender must NOT panic on RefCell borrow and must NOT drop
        // the winner's reservation.
        assert!(ProbeGuard::try_acquire(42).is_none());
        assert!(ProbeGuard::try_acquire(42).is_none());
        // Unrelated request IDs remain independent.
        let other = ProbeGuard::try_acquire(43).expect("other acquires");
        drop(other);
        drop(first);
        // Once the winner drops, the ID can be acquired again.
        let reacquired = ProbeGuard::try_acquire(42).expect("reacquires after drop");
        drop(reacquired);
    }
}
