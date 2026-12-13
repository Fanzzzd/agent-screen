//! Help Requests and Takeover on a phone: `requestHelp`, `requestControl`
//! and `waitForControl` (ADR 0033).

use crate::control::agent::Args;
use crate::control::server::ControlError;
use crate::core::Core;
use agent_screen_model::access;
use agent_screen_model::phone::PhoneInfo;
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn request_help(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let reason = p
        .string("reason")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let steps: Vec<String> =
        p.0.get("steps")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
    // As on a display, the Help Request opens without a Takeover: the
    // user takes over from the Help Card or the Viewer, or lets the agent
    // continue (ADR 0033).
    core.update(cx, |c, cx| {
        c.phones.request_help(&info.id, reason, steps);
        cx.notify();
    });
    Ok(json!({}))
}

/// As for a display: the request goes, a Takeover stays.
pub(super) fn withdraw_help(core: &Entity<Core>, info: &PhoneInfo, cx: &mut AsyncApp) -> Value {
    let withdrawn = core.update(cx, |c, cx| {
        let had = c.phones.clear_help(&info.id);
        if had {
            cx.notify();
        }
        had
    });
    json!({ "withdrawn": withdrawn })
}

/// The agent continues on the user's relayed words, ending the Help Request.
pub(super) fn answer_help(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let words = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    if let Some(words) = &words {
        log::info!(
            "phone {}: help answered on the user's words as the agent relayed them: {words:?}",
            info.id
        );
    }
    core.update(cx, |c, cx| {
        c.continue_phone(&info.id, cx);
        if let (Some(words), Some(phone)) = (words, c.phones.get_mut(&info.id)) {
            phone.user_instruction = Some(words);
        }
        cx.notify();
    });
    Ok(json!({}))
}

pub(super) fn request_control(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if let Some(words) = p.string("userInstruction") {
        let words = access::user_instruction(&words).map_err(ControlError::invalid)?;
        let to_user = match p.string("control").as_deref() {
            None | Some("agent") => false,
            Some("user") => true,
            Some(_) => return Err(ControlError::invalid("control must be agent or user")),
        };
        let changed = core.update(cx, |c, cx| {
            let changed = if to_user {
                c.take_over_phone(&info.id, cx)
            } else {
                c.hand_back_phone(&info.id, cx)
            };
            if let Some(phone) = c.phones.get_mut(&info.id) {
                phone.user_instruction = Some(words.clone());
            }
            cx.notify();
            changed
        });
        log::info!(
            "phone {}: {} on the user's words as the agent relayed them: {words:?} (changed: {changed})",
            info.id,
            if to_user { "pause" } else { "handBack" }
        );
        return Ok(json!({ "changed": changed }));
    }
    if p.string("resume").is_some() {
        // A phone's Takeover has no Done Signals: only the user's hand-back
        // or their words end it.
        return Ok(json!({ "resumed": false, "refused": "noSignal" }));
    }
    let reason = p
        .string("reason")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let (in_takeover, asked) = core.update(cx, |c, cx| {
        let in_takeover = c.phones.get(&info.id).is_some_and(|p| p.takeover);
        let already = c
            .phones
            .get(&info.id)
            .is_some_and(|p| p.control_request.is_some());
        let asked = c.phones.request_control(&info.id, reason);
        if asked {
            cx.notify();
        }
        (in_takeover, already)
    });
    let mut out = json!({});
    if in_takeover && asked {
        out["alreadyAsked"] = json!(true);
    }
    Ok(out)
}

/// Wait until the user hands the phone back, in the reply shape
/// `waitForControl` gives for any display.
pub(super) async fn wait_for_control(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let timeout = p
        .number("timeoutSeconds")
        .unwrap_or(100.0)
        .clamp(0.0, 600.0);
    let (in_takeover, help, asked) = core.read_with(cx, |c, _| {
        c.phones
            .get(&info.id)
            .map(|p| {
                (
                    p.takeover,
                    p.help_reason.is_some(),
                    p.control_request.is_some(),
                )
            })
            .unwrap_or((false, false, false))
    });
    if !in_takeover && !help {
        return Ok(json!({ "resolution": "handedBack" }));
    }
    let request = if help {
        Some("help")
    } else if asked {
        Some("control")
    } else {
        None
    };
    let rx = core.update(cx, |c, _| c.wait_for_phone_control(info.id.clone()));
    let deadline = cx
        .background_executor()
        .timer(Duration::from_secs_f64(timeout));
    futures::select! {
        event = rx.fuse() => {
            let event = event.unwrap_or_else(|_| json!({ "event": "disconnected" }));
            Ok(match event.get("event").and_then(Value::as_str).unwrap_or("handedBack") {
                "handedBack" => json!({ "resolution": "handedBack" }),
                "disconnectedByUser" => json!({
                    "resolution": "closedByUser",
                    "endedMessage": format!("the user disconnected {} from this session", info.name),
                }),
                _ => json!({
                    "resolution": "ended",
                    "endedMessage": format!("{} was disconnected", info.name),
                }),
            })
        }
        () = deadline.fuse() => Ok(json!({ "resolution": "timedOut", "request": request })),
    }
}
