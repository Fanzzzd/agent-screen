//! Help Request and Takeover handover handlers for Connected Phone Screens.

use crate::control::agent::{Args, wire};
use crate::control::server::ControlError;
use crate::core::Core;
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
    let wire::RequestHelpParams { reason, steps, .. } = wire::request_help_params(p)?;
    // As on a display, the Help Request opens without a Takeover: the
    // user takes over from the Help Card or the Viewer, or lets the agent
    // continue (ADR 0033).
    core.update(cx, |c, cx| {
        c.phones.request_help(&info.id, reason, steps);
        cx.notify();
    });
    Ok(json!({}))
}

pub(super) fn withdraw_help(core: &Entity<Core>, info: &PhoneInfo, cx: &mut AsyncApp) -> Value {
    // As for a display: the request goes, a Takeover stays.
    let withdrawn = core.update(cx, |c, cx| {
        let had = c.phones.clear_help(&info.id);
        if had {
            cx.notify();
        }
        had
    });
    json!({ "withdrawn": withdrawn })
}

pub(super) fn answer_help(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let words = wire::answer_help_params(p)?;
    tracing::info!(
        "phone {}: help answered on the user's words as the agent relayed them: {words:?}",
        info.id
    );
    core.update(cx, |c, cx| {
        c.continue_phone(&info.id, cx);
        if let Some(phone) = c.phones.get_mut(&info.id) {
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
    match wire::request_control_params(p)? {
        wire::RequestControlParams::Chat { words, to_user } => {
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
            tracing::info!(
                "phone {}: {} on the user's words as the agent relayed them: {words:?} (changed: {changed})",
                info.id,
                if to_user { "pause" } else { "handBack" }
            );
            Ok(json!({ "changed": changed }))
        }
        wire::RequestControlParams::Resume { .. } => {
            // A phone's Takeover has no Done Signals: only the user's hand-back
            // or their words end it.
            Ok(json!({ "resumed": false, "refused": "noSignal" }))
        }
        wire::RequestControlParams::Ask { reason } => {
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
    }
}

/// Wait until the user hands the phone back, in the reply shape
/// `waitForControl` gives for any display.
pub(super) async fn wait_for_control(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let timeout = wire::wait_for_control_params(p)
        .timeout_seconds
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
