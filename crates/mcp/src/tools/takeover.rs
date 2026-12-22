use super::args::parse_user_instruction;
use super::schema::input_queue::{
    ControlOwnerParam, RequestControlParams, RequestHelpParams, WaitForControlParams,
};
use super::{Output, reply_image};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    AnswerHelpRequest, CancelWaitForControlRequest, ControlMethod, DisplayOnlyRequest,
    RequestControlRequest, RequestHelpRequest, WaitForControlRequest,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub(super) async fn wait(
    p: WaitForControlParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let (out, shot) = wait_for_control(
        control,
        p.display_id.0,
        p.timeout_seconds.map(|t| t.0),
        cancel,
    )
    .await?;
    Ok(with_shot(out, shot))
}

pub(super) async fn request_help(
    p: RequestHelpParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let display = p.display_id.0;
    if let Some(words) = parse_user_instruction(p.user_instruction)? {
        control
            .call_cancellable(
                ControlMethod::AnswerHelp,
                &AnswerHelpRequest {
                    display_id: display,
                    user_instruction: words,
                },
                cancel,
            )
            .await?;
        return Ok(Output::Object(json!({
            "control": "agent",
            "answer": "continue",
            "answeredIn": "chat",
            "note": "The Help Request ended on the user's words as you relayed them; Agent Screen didn't check them against the chat. Take a screenshot before you go on."
        })));
    }
    if p.withdraw.unwrap_or(false) {
        let reply = control
            .call_cancellable(
                ControlMethod::WithdrawHelp,
                &DisplayOnlyRequest {
                    display_id: display,
                },
                cancel,
            )
            .await?;
        let withdrawn = reply.get("withdrawn") == Some(&Value::Bool(true));
        return Ok(Output::Object(json!({ "withdrawn": withdrawn })));
    }
    let reason = p
        .reason
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    // `answers`: this server tells the agent each answer, so the user
    // is offered Continue, Reply and Give a Window (ADR 0015).
    let asked = control
        .call_cancellable(
            ControlMethod::RequestHelp,
            &RequestHelpRequest {
                display_id: display,
                reason,
                steps: p.steps,
                answers: true,
            },
            cancel,
        )
        .await?;
    if cancel.is_cancelled() {
        return Err(ControlError::cancelled());
    }
    // The user answered the last Help Request after its wait ended:
    // that answer stands, and they aren't asked again.
    if let Some(Value::Object(answered)) = asked.get("answered") {
        let mut out = describe_wait(answered);
        let note = out.get("note").and_then(Value::as_str).unwrap_or_default();
        out["note"] = json!(format!(
            "The user answered your last Help Request after its wait ended, so they weren't asked again. {note}"
        ));
        out["answeredEarlier"] = json!(true);
        return Ok(Output::Object(out));
    }
    let (out, shot) =
        wait_for_control(control, display, p.timeout_seconds.map(|t| t.0), cancel).await?;
    Ok(with_shot(out, shot))
}

pub(super) async fn request_control(
    p: RequestControlParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let display = p.display_id.0;
    let has_resume =
        p.resume.as_deref().is_some_and(|r| !r.trim().is_empty()) || p.signal_id.is_some();
    if let Some(words) = parse_user_instruction(p.user_instruction)? {
        if has_resume {
            return Err(ControlError::invalid(
                "user_instruction cannot be combined with resume or signal_id",
            ));
        }
        let to = p.control.unwrap_or(ControlOwnerParam::Agent);
        let reply = control
            .call_cancellable(
                ControlMethod::RequestControl,
                &RequestControlRequest {
                    display_id: display,
                    user_instruction: Some(words),
                    control: Some(to.as_ref().to_string()),
                    reason: None,
                    resume: None,
                    signal_id: None,
                },
                cancel,
            )
            .await?;
        return Ok(Output::Object(chat_control_output(&reply, to.as_ref())));
    }
    if p.control.is_some() {
        return Err(ControlError::invalid(
            "control needs user_instruction: the user's words from the chat",
        ));
    }
    if p.withdraw.unwrap_or(false) {
        let reply = control
            .call_cancellable(
                ControlMethod::WithdrawControlRequest,
                &DisplayOnlyRequest {
                    display_id: display,
                },
                cancel,
            )
            .await?;
        let withdrawn = reply.get("withdrawn") == Some(&Value::Bool(true));
        return Ok(Output::Object(json!({ "withdrawn": withdrawn })));
    }
    let resume = p.resume.filter(|r| !r.trim().is_empty());
    let reason = match (&resume, p.reason) {
        (Some(why), _) => why.clone(),
        (None, Some(reason)) => reason,
        (None, None) => return Err(ControlError::invalid("reason is required")),
    };
    // resume: the agent saw its step done after the user seemed done, and
    // ends the Takeover itself, on the signal it heard (ADR 0027). Refused,
    // it asks the user nothing.
    let (resume_reason, signal_id) = if resume.is_some() {
        let id = p.signal_id.ok_or_else(|| {
            ControlError::invalid(
                "signal_id is required with resume: pass the signal_id from the user_may_be_done reply",
            )
        })?;
        (Some(reason.clone()), Some(id))
    } else {
        (None, None)
    };
    let asked = control
        .call_cancellable(
            ControlMethod::RequestControl,
            &RequestControlRequest {
                display_id: display,
                user_instruction: None,
                control: None,
                reason: Some(reason),
                resume: resume_reason,
                signal_id,
            },
            cancel,
        )
        .await?;
    if cancel.is_cancelled() {
        return Err(ControlError::cancelled());
    }
    if resume.is_some() {
        return Ok(Output::Object(resumed_output(&asked)));
    }
    let (mut out, shot) =
        wait_for_control(control, display, p.timeout_seconds.map(|t| t.0), cancel).await?;
    if asked.get("alreadyAsked") == Some(&Value::Bool(true)) {
        out["alreadyAsked"] = json!(true);
    }
    Ok(with_shot(out, shot))
}

/// Wait for control, telling the app this server hears Done Signals
/// (ADR 0027). The app's wait is the whole of it: when the user may be
/// done it looks at the display itself, with its waiter still in place,
/// and answers `userMayBeDone` only if the signal still stands after the
/// look, within the one timeout. So nothing the user does meanwhile, a
/// hand-back, a Keep or coming back to the display, is lost between two
/// calls. The screenshot comes along for the agent to check its step.
pub(super) async fn wait_for_control(
    control: &Control,
    display: i64,
    timeout: Option<f64>,
    cancel: &CancellationToken,
) -> Result<(Value, Option<Value>), ControlError> {
    if cancel.is_cancelled() {
        return Err(ControlError::cancelled());
    }
    let wait = super::next_wait_id();
    let reply = control
        .call_with_cancel_method(
            ControlMethod::WaitForControl,
            &WaitForControlRequest {
                display_id: display,
                timeout_seconds: timeout,
                done_signals: true,
                wait_id: wait,
            },
            ControlMethod::CancelWaitForControl,
            &CancelWaitForControlRequest { wait_id: wait },
            cancel,
        )
        .await?;
    let out = describe_wait(&reply);
    // A look that failed still leaves the news.
    let shot = (out.get("state").and_then(Value::as_str) == Some("user_may_be_done"))
        .then(|| reply.get("screenshot").and_then(Value::as_object))
        .flatten()
        .and_then(reply_image);
    Ok((out, shot))
}

fn with_shot(out: Value, shot: Option<Value>) -> Output {
    match shot {
        Some(image) => Output::ObjectWithImage(out, image),
        None => Output::Object(out),
    }
}

/// What `request_control` with resume did: the Takeover ended, or why not.
pub(super) fn resumed_output(reply: &Object) -> Value {
    match (
        reply.get("resumed").and_then(Value::as_bool),
        reply.get("refused").and_then(Value::as_str),
    ) {
        (Some(true), _) => json!({
            "control": "agent",
            "resumed": true,
            "signal": reply.get("signal").cloned().unwrap_or(Value::Null),
            "note": "You ended the Takeover on your own check that the user's step is done. They see a notice with Take Over: if a tool fails with a takeover error, call wait_for_control. Take a screenshot before you continue."
        }),
        (_, Some("stale")) => json!({
            "control": "user",
            "resumed": false,
            "refused": "stale",
            "note": "The user came back to the display after that signal, so the Takeover goes on. Call wait_for_control; it tells you when they may be done again, with a new signal_id."
        }),
        (_, Some("kept")) => json!({
            "control": "user",
            "resumed": false,
            "refused": "kept",
            "kept": true,
            "note": "The user chose Keep Control, so the Takeover goes on. Don't ask again right away; call wait_for_control to wait until they hand it back, or until it says they may be done again, with a new signal_id."
        }),
        (_, Some("noSignal")) => json!({
            "control": "user",
            "resumed": false,
            "refused": "no_signal",
            "note": "There is no sign the user is done, so the Takeover goes on and nobody was asked. Call wait_for_control, or request_control with reason to ask them."
        }),
        (_, Some("recentInput")) => {
            let ago = reply
                .get("inputSecondsAgo")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            json!({
                "control": "user",
                "resumed": false,
                "refused": "recent_input",
                "note": format!("The user touched the display {ago:.0} s ago, so they may still be at it; the Takeover goes on. Call wait_for_control, and check again when it says they may be done.")
            })
        }
        (_, Some("notInTakeover") | None) => {
            json!({ "control": "agent", "resumed": false, "note": "You had control already; nothing changed." })
        }
        // A refusal a newer app gives: the Takeover goes on.
        (_, Some(other)) => json!({
            "control": "user",
            "resumed": false,
            "refused": other,
            "note": "Agent Screen refused to end the Takeover, so it goes on. Call wait_for_control."
        }),
    }
}

/// What `request_control` on the user's word did: the app answers with who
/// has control now and whether that changed.
pub(super) fn chat_control_output(reply: &Object, to: &str) -> Value {
    let changed = reply.get("changed") == Some(&Value::Bool(true));
    match (to, changed) {
        ("user", _) => json!({
            "control": "user",
            "paused": true,
            "note": if changed {
                "Done: the user is in control and your input is refused, as in any Takeover; window access is paused. Agent Screen acted on the words you relayed and didn't check them against the chat. Call wait_for_control, or request_control with user_instruction once they tell you to continue."
            } else {
                "The user was in control already; nothing changed."
            }
        }),
        (_, true) => json!({
            "control": "agent",
            "handedBack": "chat",
            "note": "The Takeover ended on the user's words as you relayed them; Agent Screen didn't check them against the chat. Take a screenshot before you continue: the user may have changed things."
        }),
        _ => json!({ "control": "agent", "note": "You had control already; nothing changed." }),
    }
}

/// Seconds of the user's quiet, during a Takeover, after which a wait that
/// timed out says they may be done.
const IDLE_HINT_SECONDS: u64 = 15;

/// What a wait for control came to, from the app's resolution: how the
/// request it waited on ended, or which one still waits after a timeout.
pub(super) fn describe_wait(reply: &Object) -> Value {
    let (resolution, request) = resolution(reply);
    let mut out = wait_outcome(reply, resolution, request);
    let idle = reply.get("userIdleSeconds").and_then(Value::as_u64);
    if resolution == "timedOut"
        && let Some(idle) = idle
    {
        if idle >= IDLE_HINT_SECONDS {
            let quiet = format!(
                "The user still has control, but hasn't touched the mouse or keyboard for {idle} s, so they may be done and only missed the hand-back. Ask them in the chat to click Let ... Continue at the top of the Viewer, or to tell you to continue; then call request_control with their words as user_instruction."
            );
            // The plain note says the user is still operating the display,
            // which their quiet contradicts: it goes. A note about an open
            // request says how to withdraw it: it stays.
            let asked = request.is_some();
            let base = out.get("note").and_then(Value::as_str).unwrap_or_default();
            out["note"] = json!(if asked {
                format!("{base} {quiet}")
            } else {
                quiet
            });
        }
        out["userIdleSeconds"] = json!(idle);
    }
    out
}

/// The reply's resolution and the request it names.
fn resolution(reply: &Object) -> (&str, Option<&str>) {
    (
        reply
            .get("resolution")
            .and_then(Value::as_str)
            .unwrap_or("ended"),
        reply.get("request").and_then(Value::as_str),
    )
}

fn wait_outcome(reply: &Object, resolution: &str, request: Option<&str>) -> Value {
    match (resolution, request) {
        ("continue", _) => {
            json!({ "control": "agent", "answer": "continue", "note": "The user let you continue without taking over. They may have done the step themselves: take a screenshot before you go on." })
        }
        ("instructions", _) => {
            let text = reply
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            json!({
                "control": "agent",
                "answer": "instructions",
                "user_reply": text,
                "note": format!("The user replied instead of taking over. Their words, exactly as typed: \"{text}\". Follow them as the user's instruction for this step, and take a screenshot before you go on.")
            })
        }
        ("handedOver", _) => {
            let window = reply.get("window").cloned().unwrap_or(Value::Null);
            let app = window
                .get("app")
                .and_then(Value::as_str)
                .filter(|a| !a.is_empty())
                .unwrap_or("a");
            let title = window
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = window.get("windowId").cloned().unwrap_or(Value::Null);
            let named = if title.is_empty() {
                format!("their {app} window")
            } else {
                format!("their {app} window \"{title}\"")
            };
            json!({
                "control": "agent",
                "answer": "handedOver",
                "window": { "window_id": id, "app": app, "title": title },
                "note": format!("The user handed over {named} instead of taking over; it is on your display as window {id}. Work in it, and take a screenshot first.")
            })
        }
        ("tookOver", _) => {
            let mut out = json!({ "control": "agent", "answer": "tookOver", "note": "The user took over and handed the display back. Take a screenshot before you continue: they may have changed things." });
            // An answer the agent hadn't heard when the user took over:
            // their words or window still count.
            if let Some(text) = reply.get("text").and_then(Value::as_str) {
                out["user_reply"] = json!(text);
                out["note"] = json!(format!(
                    "The user replied, then took over and handed the display back. Their words, exactly as typed: \"{text}\". Follow them as the user's instruction, and take a screenshot before you continue: they may have changed things."
                ));
            } else if let Some(window) = reply.get("window") {
                let app = window.get("app").and_then(Value::as_str).unwrap_or("a");
                let id = window.get("windowId").cloned().unwrap_or(Value::Null);
                out["window"] = json!({ "window_id": id, "app": app, "title": window.get("title").cloned().unwrap_or(Value::Null) });
                out["note"] = json!(format!(
                    "The user handed over their {app} window, window {id}, then took over and handed the display back. Take a screenshot before you continue: they may have changed things."
                ));
            }
            out
        }
        ("handedBack", _) => {
            json!({ "control": "agent", "note": "You have control. Take a screenshot before you continue." })
        }
        ("userMayBeDone", _) => {
            let why = reply
                .get("signalReason")
                .and_then(Value::as_str)
                .unwrap_or("the user may have finished");
            json!({
                "control": "user",
                "state": "user_may_be_done",
                "signal": reply.get("signal").cloned().unwrap_or(Value::Null),
                "signal_id": reply.get("signalId").cloned().unwrap_or(Value::Null),
                "note": format!("The user may be done: {why}. They still have control. Check the screenshot below, or get_window_state, for whether your step is done. If it is, call request_control with resume set to what you saw and signal_id set to this signal_id: the Takeover ends and the user sees a notice with Take Over. If it isn't, call wait_for_control to keep waiting. Never resume on a guess.")
            })
        }
        ("withdrawn", _) => {
            json!({ "control": "agent", "withdrawn": true, "note": "Your Help Request was withdrawn before the user answered it; nobody stepped in. Carry on yourself, or call request_help again if you still need them." })
        }
        ("kept", _) => {
            json!({ "control": "user", "kept": true, "note": "The user chose to keep control of the display. Don't ask again right away; call wait_for_control to wait until they hand it back." })
        }
        ("timedOut", Some("control")) => {
            json!({ "control": "user", "note": "The user hasn't answered your request to hand the display back; it stays open. Call wait_for_control to keep waiting, or request_control with withdraw: true if you no longer need the display." })
        }
        ("timedOut", Some("help")) => {
            json!({ "control": "user", "note": "The user hasn't answered your Help Request yet; it stays open. Call wait_for_control to keep waiting, or request_help with withdraw: true if you no longer need them." })
        }
        ("timedOut", _) => {
            json!({ "control": "user", "note": "The user is still operating the display. Wait again or do something else." })
        }
        ("closedByUser", _) => {
            json!({ "control": "none", "note": "The user closed the display, so stop working on screen. Ask the user before you call create_display again." })
        }
        _ => {
            // Why, from an app that says (#326).
            let note = match reply.get("endedMessage").and_then(Value::as_str) {
                Some(why) => format!("{why}."),
                None => "The display has ended.".into(),
            };
            json!({ "control": "none", "note": note })
        }
    }
}
