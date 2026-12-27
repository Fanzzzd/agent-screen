//! Help Request, Takeover handover, and readiness parameter decoders.

use super::Args;
use crate::control::server::ControlError;
use agent_screen_model::access;
use serde_json::Value;

/// Required non-blank `reason` shared by `requestHelp` and `requestControl`.
pub(in crate::control) fn reason_arg(p: &Args<'_>) -> Result<String, ControlError> {
    p.string("reason")
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct RequestHelpParams {
    pub(in crate::control) reason: String,
    pub(in crate::control) steps: Vec<String>,
    pub(in crate::control) answers: bool,
}

pub(in crate::control) fn request_help_params(
    p: &Args<'_>,
) -> Result<RequestHelpParams, ControlError> {
    let reason = reason_arg(p)?;
    let steps = match p.raw().get("steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| ControlError::invalid("steps are strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(ControlError::invalid("steps is a list of strings")),
    };
    let steps = agent_screen_model::model::help_steps(steps).map_err(ControlError::invalid)?;
    Ok(RequestHelpParams {
        reason,
        steps,
        answers: p.flag("answers"),
    })
}

pub(in crate::control) fn answer_help_params(p: &Args<'_>) -> Result<String, ControlError> {
    let raw = p
        .string("userInstruction")
        .ok_or_else(|| ControlError::invalid("userInstruction is required"))?;
    access::user_instruction(&raw).map_err(ControlError::invalid)
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) enum RequestControlParams {
    Chat { words: String, to_user: bool },
    Resume { signal: u64, reason: String },
    Ask { reason: String },
}

pub(in crate::control) fn request_control_is_chat(p: &Args<'_>) -> bool {
    p.string("userInstruction").is_some()
}

pub(in crate::control) fn request_control_params(
    p: &Args<'_>,
) -> Result<RequestControlParams, ControlError> {
    if let Some(words) = p.string("userInstruction") {
        let words = access::user_instruction(&words).map_err(ControlError::invalid)?;
        let to_user = match p.string("control").as_deref() {
            None | Some("agent") => false,
            Some("user") => true,
            Some(_) => return Err(ControlError::invalid("control must be agent or user")),
        };
        return Ok(RequestControlParams::Chat { words, to_user });
    }
    if let Some(reason) = p.string("resume").filter(|r| !r.trim().is_empty()) {
        let signal = p
            .int("signalId")
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| ControlError::invalid("signalId is required with resume"))?;
        return Ok(RequestControlParams::Resume { signal, reason });
    }
    Ok(RequestControlParams::Ask {
        reason: reason_arg(p)?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct WaitForControlParams {
    pub(in crate::control) timeout_seconds: Option<f64>,
    pub(in crate::control) done_signals: bool,
    pub(in crate::control) wait_id: Option<u64>,
}

pub(in crate::control) fn wait_for_control_params(p: &Args<'_>) -> WaitForControlParams {
    WaitForControlParams {
        timeout_seconds: p.number("timeoutSeconds"),
        done_signals: p.flag("doneSignals"),
        wait_id: super::wait_id_arg(p),
    }
}

pub(in crate::control) fn reset_permissions_confirmed(p: &Args<'_>) -> bool {
    p.flag("confirmed")
}

pub(in crate::control) fn agent_ready_client(p: &Args<'_>) -> String {
    p.string("client")
        .unwrap_or_else(|| crate::control::ui_bridge::UNNAMED_CLIENT.into())
}
