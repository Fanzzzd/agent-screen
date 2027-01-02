//! Help requests, Takeover and waiting for control.

use super::dispatch::{filled, obj, shown_display};
use super::{ControlError, Params, Reply, parse};
use crate::core::Core;
use crate::core::display::LinuxDisplay;
use agent_screen_mcp::protocol::{
    AnswerHelpRequest, ControlMethod, RequestControlRequest, RequestHelpRequest,
    WaitForControlRequest,
};
use serde_json::json;
use std::fmt::Write as _;
use std::sync::Arc;

pub(super) async fn handle_takeover(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Params,
) -> Reply {
    let display = shown_display(core, connection, args, false)?;
    match method {
        ControlMethod::RequestHelp => {
            let request: RequestHelpRequest = parse(args)?;
            let mut reason = filled("reason", request.reason)?;
            for (index, step) in request.steps.unwrap_or_default().iter().take(5).enumerate() {
                write!(reason, "\n{}. {step}", index + 1).expect("writing a String cannot fail");
            }
            display.request_help(reason);
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::WithdrawHelp => {
            let had = display.withdraw_help();
            if had {
                core.persist_display_ownership();
            }
            Ok(obj(json!({ "withdrawn": had })))
        }
        ControlMethod::AnswerHelp => {
            let request: AnswerHelpRequest = parse(args)?;
            agent_screen_model::access::user_instruction(&request.user_instruction)
                .map_err(ControlError::invalid)?;
            display.answer_help().map_err(ControlError::invalid)?;
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::RequestControl => {
            let request: RequestControlRequest = parse(args)?;
            if request.resume.is_some() || request.signal_id.is_some() {
                return Err(ControlError::invalid(
                    "Resuming from Takeover via Done Signal is not yet supported on Linux; wait for the user to return control or withdraw the help request.",
                ));
            }
            if let Some(instruction) = request.user_instruction {
                agent_screen_model::access::user_instruction(&instruction)
                    .map_err(ControlError::invalid)?;
                let to_user = match request.control.as_deref() {
                    None | Some("agent") => false,
                    Some("user") => true,
                    Some(_) => {
                        return Err(ControlError::invalid(
                            "control must be \"agent\" or \"user\"",
                        ));
                    }
                };
                display.set_user_control(to_user);
                core.persist_display_ownership();
                return Ok(obj(json!({
                    "control": if to_user { "user" } else { "agent" },
                    "changed": true,
                })));
            }
            Err(ControlError::invalid(
                "Requesting user control without userInstruction is not yet supported on Linux; pass userInstruction or use request_help.",
            ))
        }
        ControlMethod::WithdrawControlRequest => Ok(obj(json!({ "withdrawn": false }))),
        ControlMethod::WaitForControl => {
            handle_wait_for_control(core, connection, &display, args).await
        }
        _ => Err(ControlError::invalid("unexpected takeover method")),
    }
}

async fn handle_wait_for_control(
    core: &Arc<Core>,
    connection: u64,
    display: &LinuxDisplay,
    args: &Params,
) -> Reply {
    if !display.is_in_takeover() {
        return Ok(obj(json!({ "resolution": "handedBack" })));
    }
    let request: WaitForControlRequest = parse(args)?;
    let wait_secs = request
        .timeout_seconds
        .filter(|t| t.is_finite())
        .unwrap_or(agent_screen_model::takeover_end::WAIT_SECONDS)
        .clamp(
            agent_screen_model::takeover_end::WAIT_SECONDS_MIN,
            agent_screen_model::takeover_end::WAIT_SECONDS_MAX,
        );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(wait_secs);
    let wait_id = request.wait_id;
    let (wait_seq, wait_token) = core.register_wait(connection, wait_id);
    let outcome = loop {
        let notified = display.takeover_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if core.get_display(display.id).is_none() || display.is_closing() {
            break Ok(obj(json!({ "resolution": "ended" })));
        }
        let (in_takeover, has_help, last_resolution) = display.takeover_snapshot();
        if !in_takeover {
            let resolution = last_resolution.unwrap_or("handedBack");
            break Ok(obj(json!({ "resolution": resolution })));
        }
        if tokio::time::Instant::now() >= deadline {
            let mut out = obj(json!({ "resolution": "timedOut" }));
            if has_help {
                out.insert("request".into(), json!("help"));
            }
            break Ok(out);
        }
        tokio::select! {
            biased;
            () = wait_token.cancelled() => break Err(ControlError::failed("the wait was cancelled")),
            () = &mut notified => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    };
    core.finish_wait(connection, wait_id, wait_seq);
    outcome
}
