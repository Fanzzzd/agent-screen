//! Pointer, keyboard, popup, and Input Queue parameter decoders.

use super::Args;
use crate::control::agent::AIMED_POPUP;
use crate::control::server::ControlError;
use crate::keychord::{KeyChord, Modifiers};
use crate::mac::input::Button;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::input_queue::Action;
use agent_screen_model::popup_hold;
use serde_json::Value;

pub(in crate::control) fn point_xy(p: &Args<'_>) -> Result<(f64, f64), ControlError> {
    Ok((p.require("x")?, p.require("y")?))
}

pub(in crate::control) fn point_hint(p: &Args<'_>) -> (f64, f64) {
    (p.number("x").unwrap_or(0.0), p.number("y").unwrap_or(0.0))
}

pub(in crate::control) fn drag_origin_hint(p: &Args<'_>) -> (f64, f64) {
    (
        p.number("fromX").unwrap_or(0.0),
        p.number("fromY").unwrap_or(0.0),
    )
}

pub(in crate::control) fn modifiers(p: &Args<'_>) -> Result<Modifiers, ControlError> {
    let names: Vec<String> = match p.raw().get("modifiers") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    };
    KeyChord::parse_modifiers(&names).map_err(|e| ControlError::invalid(e.to_string()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control) struct ClickParams {
    pub(in crate::control) button: Button,
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) count: i64,
    pub(in crate::control) real_input: bool,
}

fn parse_button(p: &Args<'_>) -> Result<Button, ControlError> {
    match p.raw().get("button") {
        None | Some(Value::Null) => Ok(Button::Left),
        Some(Value::String(name)) => Button::parse(name)
            .ok_or_else(|| ControlError::invalid(format!("unknown button {name}"))),
        Some(other) => Err(ControlError::invalid(format!("unknown button {other}"))),
    }
}

pub(in crate::control) fn click_params(p: &Args<'_>) -> Result<ClickParams, ControlError> {
    Ok(ClickParams {
        button: parse_button(p)?,
        modifiers: modifiers(p)?,
        count: p.int("count").unwrap_or(1),
        real_input: p.flag("realInput"),
    })
}

/// Phone `click` decoder: refuses `realInput` first and any non-empty
/// `modifiers` array (including whitespace or non-string entries) second,
/// before decoding button and click count.
pub(in crate::control) fn phone_click_params(p: &Args<'_>) -> Result<ClickParams, ControlError> {
    if p.flag("realInput") {
        return Err(ControlError::invalid(
            "real_input doesn't apply to a phone: input already goes straight to it",
        ));
    }
    if p.raw()
        .get("modifiers")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty())
    {
        return Err(ControlError::invalid("a tap on a phone takes no modifiers"));
    }
    click_params(p)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct DragParams {
    pub(in crate::control) from: (f64, f64),
    pub(in crate::control) to: (f64, f64),
    pub(in crate::control) button: Button,
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) real_input: bool,
}

pub(in crate::control) fn drag_params(p: &Args<'_>) -> Result<DragParams, ControlError> {
    Ok(DragParams {
        from: (p.require("fromX")?, p.require("fromY")?),
        to: (p.require("toX")?, p.require("toY")?),
        button: parse_button(p)?,
        modifiers: modifiers(p)?,
        real_input: p.flag("realInput"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct MouseButtonParams {
    pub(in crate::control) point: Option<(f64, f64)>,
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) real_input: bool,
}

pub(in crate::control) fn mouse_button_params(
    p: &Args<'_>,
) -> Result<MouseButtonParams, ControlError> {
    let point = match (p.number("x"), p.number("y")) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    Ok(MouseButtonParams {
        point,
        modifiers: modifiers(p)?,
        real_input: p.flag("realInput"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct ScrollParams {
    pub(in crate::control) delta: (f64, f64),
    pub(in crate::control) modifiers: Modifiers,
}

pub(in crate::control) fn scroll_params(p: &Args<'_>) -> Result<ScrollParams, ControlError> {
    Ok(ScrollParams {
        delta: (
            p.number("deltaX").unwrap_or(0.0),
            p.number("deltaY").unwrap_or(0.0),
        ),
        modifiers: modifiers(p)?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct TypeParams {
    pub(in crate::control) text: String,
    pub(in crate::control) via_input_method: bool,
    pub(in crate::control) input_source: Option<String>,
}

pub(in crate::control) fn type_params(p: &Args<'_>) -> Result<TypeParams, ControlError> {
    let text = p
        .string("text")
        .ok_or_else(|| ControlError::invalid("text is required"))?;
    Ok(TypeParams {
        text,
        via_input_method: p.flag("viaInputMethod"),
        input_source: p.string("inputSource"),
    })
}

/// Required `keys` string for both desktop key chords and phone key names.
pub(in crate::control) fn key_text(p: &Args<'_>) -> Result<(String, bool), ControlError> {
    let keys = p
        .string("keys")
        .ok_or_else(|| ControlError::invalid("keys is required"))?;
    Ok((keys, p.flag("viaInputMethod")))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct KeyParams {
    pub(in crate::control) keys: String,
    pub(in crate::control) chords: Vec<KeyChord>,
    pub(in crate::control) via_input_method: bool,
    pub(in crate::control) input_source: Option<String>,
    pub(in crate::control) repeat: i64,
}

pub(in crate::control) fn key_params(p: &Args<'_>) -> Result<KeyParams, ControlError> {
    let (keys, via_input_method) = key_text(p)?;
    let chords =
        KeyChord::parse_sequence(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
    Ok(KeyParams {
        keys,
        chords,
        via_input_method,
        input_source: p.string("inputSource"),
        repeat: p.int("repeat").unwrap_or(1),
    })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct HoldKeyParams {
    pub(in crate::control) keys: String,
    pub(in crate::control) chord: KeyChord,
    pub(in crate::control) seconds: f64,
}

pub(in crate::control) fn hold_key_params(p: &Args<'_>) -> Result<HoldKeyParams, ControlError> {
    let (keys, _) = key_text(p)?;
    let chord = KeyChord::parse(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
    Ok(HoldKeyParams {
        keys,
        chord,
        seconds: p.number("seconds").unwrap_or(1.0),
    })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct InputQueueParams {
    pub(in crate::control) action: Action,
    pub(in crate::control) operation: Option<String>,
    pub(in crate::control) reason: Option<String>,
    pub(in crate::control) after: Option<String>,
    pub(in crate::control) timeout: f64,
    pub(in crate::control) purpose: Option<String>,
    pub(in crate::control) expect_secs: Option<u64>,
}

pub(in crate::control) fn input_queue_params(
    p: &Args<'_>,
) -> Result<InputQueueParams, ControlError> {
    let request = p
        .int("requestId")
        .map(|id| {
            u64::try_from(id)
                .ok()
                .filter(|id| *id != 0)
                .ok_or_else(|| ControlError::invalid("requestId must be a positive integer"))
        })
        .transpose()?;
    let action = Action::parse(
        &p.string("action").unwrap_or_else(|| "status".into()),
        request,
    )
    .map_err(ControlError::invalid)?;
    let (purpose, expect_secs) = super::turn_intent_arg(p)?;
    let operation = match action {
        Action::Request => Some(
            p.string("operation")
                .ok_or_else(|| ControlError::invalid("operation is required"))?,
        ),
        _ => p.string("operation"),
    };
    let reason = match action {
        Action::Request => Some(
            p.string("reason")
                .ok_or_else(|| ControlError::invalid("reason is required"))?,
        ),
        _ => p.string("reason"),
    };
    let after = match action {
        Action::Defer(_) => Some(
            p.string("after")
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("after peer label is required for defer"))?,
        ),
        _ => p.string("after").filter(|s| !s.trim().is_empty()),
    };
    let waits = matches!(action, Action::Request | Action::Wait(_));
    let timeout = if waits {
        p.number("timeout").unwrap_or(60.0).clamp(0.0, 60.0)
    } else {
        0.0
    };
    Ok(InputQueueParams {
        action,
        operation,
        reason,
        after,
        timeout,
        purpose,
        expect_secs,
    })
}

pub(in crate::control) fn popup_hold_next(
    method: Option<ControlMethod>,
    p: &Args<'_>,
) -> popup_hold::Next {
    popup_hold::Next::of(
        method,
        p.raw().get("keys").and_then(Value::as_str),
        p.raw().get("text").and_then(Value::as_str),
    )
}

pub(in crate::control) fn aimed_popup_value<'a>(p: &Args<'a>) -> Option<&'a Value> {
    p.raw().get(AIMED_POPUP)
}

pub(in crate::control) fn popup_point(method: ControlMethod, p: &Args<'_>) -> Option<(f64, f64)> {
    match method {
        ControlMethod::Drag => p.number("fromX").zip(p.number("fromY")),
        _ => p.number("x").zip(p.number("y")),
    }
}

pub(in crate::control) fn popup_click_or_drag_point(
    p: &Args<'_>,
) -> (&'static str, Option<(f64, f64)>) {
    match (p.number("fromX"), p.number("fromY")) {
        (Some(x), Some(y)) => ("drag", Some((x, y))),
        _ => ("click", p.number("x").zip(p.number("y"))),
    }
}

/// Canonical operation identity for a front-queueable `click`, `key`, or `type`
/// call: strips Agent Screen's internal popup marker, the pictures the caller
/// had, which a retry can name anew, and structured negotiation metadata so retries rejoin the exact same queued request.
pub(in crate::control) fn front_queue_operation(method: ControlMethod, p: &Args<'_>) -> String {
    let mut sent = p.raw().clone();
    sent.remove(AIMED_POPUP);
    sent.remove(super::SAW_SHOTS);
    sent.remove("purpose");
    sent.remove("expectSeconds");
    sent.remove("turn");
    sent.remove("inSeconds");
    sent.remove("atStepEnd");
    format!("{} {}", method.as_ref(), Value::Object(sent))
}

/// Owned JSON copy of the request parameters stored on a queued `Front` item
/// for later replay.
pub(in crate::control) fn front_queue_params(p: &Args<'_>) -> Value {
    Value::Object(p.raw().clone())
}
