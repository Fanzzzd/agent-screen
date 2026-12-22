//! Help requests, Takeover and waiting for control.

use super::dispatch::{obj, require_display};
use super::wire::Args;
use super::{ControlError, Reply};
use crate::core::Core;
use crate::core::display::LinuxDisplay;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::model::DisplayId;
use serde_json::json;
use std::fmt::Write as _;
use std::sync::Arc;

pub(super) async fn handle_takeover(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Args<'_>,
) -> Reply {
    let id = args.req_display_id()?;
    let display = require_display(core, connection, args, id, false)?;
    match method {
        ControlMethod::RequestHelp => {
            let mut reason = args.req_str("reason")?.to_string();
            for (index, step) in args.string_list("steps").iter().take(5).enumerate() {
                write!(reason, "\n{}. {step}", index + 1).expect("writing a String cannot fail");
            }
            display.request_help(reason);
            #[cfg(target_os = "linux")]
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::WithdrawHelp => {
            let had = display.withdraw_help();
            if had {
                #[cfg(target_os = "linux")]
                core.persist_display_ownership();
            }
            Ok(obj(json!({ "withdrawn": had })))
        }
        ControlMethod::AnswerHelp => {
            let instruction = args.req_str("userInstruction")?;
            agent_screen_model::access::user_instruction(instruction)
                .map_err(ControlError::invalid)?;
            display.answer_help().map_err(ControlError::invalid)?;
            #[cfg(target_os = "linux")]
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::RequestControl => {
            if args.raw().get("resume").is_some_and(|v| !v.is_null())
                || args.raw().get("signalId").is_some_and(|v| !v.is_null())
            {
                return Err(ControlError::invalid(
                    "Resuming from Takeover via Done Signal is not yet supported on Linux; wait for the user to return control or withdraw the help request.",
                ));
            }
            if let Some(raw_instruction) =
                args.raw().get("userInstruction").filter(|v| !v.is_null())
            {
                let instruction = raw_instruction
                    .as_str()
                    .ok_or_else(|| ControlError::invalid("userInstruction must be a string"))?;
                agent_screen_model::access::user_instruction(instruction)
                    .map_err(ControlError::invalid)?;
                let to_user = match args.raw().get("control").filter(|v| !v.is_null()) {
                    None => false,
                    Some(v) => match v.as_str() {
                        Some("agent") => false,
                        Some("user") => true,
                        _ => {
                            return Err(ControlError::invalid(
                                "control must be \"agent\" or \"user\"",
                            ));
                        }
                    },
                };
                display.set_user_control(to_user);
                #[cfg(target_os = "linux")]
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
            handle_wait_for_control(core, connection, id, &display, args).await
        }
        _ => Err(ControlError::invalid("unexpected takeover method")),
    }
}

async fn handle_wait_for_control(
    core: &Arc<Core>,
    connection: u64,
    id: DisplayId,
    display: &LinuxDisplay,
    args: &Args<'_>,
) -> Reply {
    if !display.is_in_takeover() {
        return Ok(obj(json!({ "resolution": "handedBack" })));
    }
    let wait_secs = args
        .opt_f64("timeoutSeconds")
        .filter(|t| t.is_finite())
        .unwrap_or(agent_screen_model::takeover_end::WAIT_SECONDS)
        .clamp(
            agent_screen_model::takeover_end::WAIT_SECONDS_MIN,
            agent_screen_model::takeover_end::WAIT_SECONDS_MAX,
        );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(wait_secs);
    let reg = args
        .opt_u64("waitId")
        .map(|wait_id| (wait_id, core.register_wait(connection, wait_id)));
    let outcome = loop {
        let notified = display.takeover_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if core.get_display(id).is_none() || display.is_closing() {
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
        let cancelled = async {
            if let Some((_, (_, tok))) = &reg {
                tok.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = cancelled => break Err(ControlError::failed("the wait was cancelled")),
            () = &mut notified => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    };
    if let Some((wait_id, (seq, _))) = reg {
        core.finish_wait(connection, wait_id, seq);
    }
    outcome
}
