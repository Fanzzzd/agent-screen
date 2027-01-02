//! Shared pure decoders for ADR 0005 control-socket request parameters.
//!
//! [`Args`] is sealed inside this module: its raw JSON field readers are
//! private to `wire`, so every production handler under `control/agent`,
//! `control/phone`, `control/front_queue`, and `control/app_notes` must decode
//! parameters through these helpers. Cross-side wire contract tests exercise
//! the exact same decoders as live dispatch.

mod display;
mod input;
mod report;
mod takeover;
mod window;

#[cfg(test)]
mod tests;

use super::Params;
use super::int_gate;
use crate::control::server::{ControlError, cast};
use crate::model::DisplayId;
use agent_screen_model::window_turn::{self, Promise, Turn};
use serde_json::Value;

pub(in crate::control) use display::{
    CreateDisplayParams, UsePhoneParams, UseScreenParams, create_display_params, region_arg,
    saved_turns_params, screenshot_params, use_phone_params, use_screen_params,
};
pub(in crate::control) use input::{
    ClickParams, DragParams, HoldKeyParams, InputQueueParams, KeyParams, MouseButtonParams,
    ScrollParams, TypeParams, aimed_popup_value, click_params, drag_origin_hint, drag_params,
    front_queue_operation, front_queue_params, hold_key_params, input_queue_params, key_params,
    key_text, modifiers, mouse_button_params, phone_click_params, point_hint, point_xy,
    popup_click_or_drag_point, popup_hold_next, popup_point, scroll_params, type_params,
};
pub(in crate::control) use report::{file_report_params, report_context_session_key};
pub(in crate::control) use takeover::{
    RequestControlParams, RequestHelpParams, WaitForControlParams, agent_ready_client,
    answer_help_params, request_control_is_chat, request_control_params, request_help_params,
    reset_permissions_confirmed, wait_for_control_params,
};
#[cfg(test)]
use window::LaunchFields;
pub(in crate::control) use window::{
    ElementActionBody, FindParams, LaunchProcessParams, LaunchTargetParams, OwnWindow,
    PlaceConsentParams, PlaceTargetParams, SetDispositionParams, WaitForChangeParams,
    WindowAccessParams, WindowStateParams, cancel_wait_params, copy_element_click_context,
    disposition_arg, element_action_body, element_operation, has_disposition, launch_fields,
    launch_process_params, launch_target_params, list_windows_strays, own_window, own_windows,
    place_consent_params, place_target_params, read_scope, reads_element, real_input_param,
    set_disposition_params, wait_for_change_params, wait_id_arg, window_access_params,
    window_state_params,
};

/// Sealed wrapper over ADR 0005 JSON request parameters.
///
/// Outside `wire`, callers may only construct `Args::new(&params)` and pass it
/// to typed decoders here; raw field accessors remain module-private so no
/// handler can bypass the shared wire contract.
pub(in crate::control) struct Args<'a>(&'a Params);

impl<'a> Args<'a> {
    pub(in crate::control) fn new(params: &'a Params) -> Self {
        Self(params)
    }

    pub(in crate::control) fn raw(&self) -> &'a Params {
        self.0
    }

    fn string(&self, key: &str) -> Option<String> {
        self.0.get(key)?.as_str().map(String::from)
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.0.get(key)?.as_f64()
    }

    /// `None` when the key is absent or not a whole number; `handle`'s
    /// `int_gate` has refused a fractional one already.
    fn int(&self, key: &str) -> Option<i64> {
        int_gate::whole(self.0.get(key)?)
    }

    fn bool(&self, key: &str) -> Option<bool> {
        self.0.get(key)?.as_bool()
    }

    fn flag(&self, key: &str) -> bool {
        self.bool(key) == Some(true)
    }

    fn require(&self, key: &str) -> Result<f64, ControlError> {
        self.number(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }
}

pub(in crate::control) fn display_id_arg(p: &Args<'_>) -> Result<DisplayId, ControlError> {
    p.int("displayId")
        .ok_or_else(|| ControlError::invalid("displayId is required"))
        .map(cast::display_id)
}

pub(in crate::control) fn opt_display_id(p: &Args<'_>) -> Option<DisplayId> {
    p.int("displayId").map(cast::display_id)
}

pub(in crate::control) fn session_key_arg(p: &Args<'_>) -> Option<String> {
    p.string("sessionKey").filter(|k| !k.is_empty())
}

const SAW_SHOTS: &str = "sawShots";

/// The `shotId`s of the pictures of the display the call was made with. None
/// from a client that never names them.
pub(in crate::control) fn saw_shots_arg(p: &Args<'_>) -> Option<Vec<u64>> {
    let saw = p.raw().get(SAW_SHOTS)?.as_array()?;
    Some(saw.iter().filter_map(Value::as_u64).collect())
}

pub(in crate::control) fn window_id_arg(p: &Args<'_>) -> Option<i64> {
    p.int("windowId")
}

/// Where a pointer action starts, in screenshot pixels: a drag at its from
/// point.
pub(in crate::control) fn pointer_start(p: &Args<'_>) -> Option<(f64, f64)> {
    let number = |key| p.raw().get(key).and_then(Value::as_f64);
    number("x")
        .zip(number("y"))
        .or_else(|| number("fromX").zip(number("fromY")))
}

pub(in crate::control) fn has_phone_arg(p: &Args<'_>) -> bool {
    p.string("phone").is_some()
}

pub(in crate::control) fn turn_arg(p: &Args<'_>) -> Result<Option<Turn>, ControlError> {
    match p.raw().get("turn") {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_str()
            .and_then(Turn::parse)
            .map(Some)
            .ok_or_else(|| ControlError::invalid("turn must be use, free or done")),
    }
}

pub(in crate::control) fn purpose_arg(p: &Args<'_>) -> Result<Option<String>, ControlError> {
    let Some(raw) = p.raw().get("purpose") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let text = raw
        .as_str()
        .ok_or_else(|| ControlError::invalid("purpose must be a string"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > window_turn::PURPOSE_MAX {
        return Err(ControlError::invalid(format!(
            "purpose must be at most {} characters",
            window_turn::PURPOSE_MAX
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn negotiation_secs(p: &Args<'_>, key: &str) -> Result<Option<u64>, ControlError> {
    match p.raw().get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => {
            let secs = int_gate::whole(raw)
                .and_then(|secs| u64::try_from(secs).ok())
                .ok_or_else(|| {
                    ControlError::invalid(format!("{key} must be a positive integer"))
                })?;
            window_turn::clean_expect_secs(secs)
                .map(Some)
                .ok_or_else(|| {
                    ControlError::invalid(format!(
                        "{key} must be between 1 and {}",
                        window_turn::MAX_NEGOTIATION_SECS
                    ))
                })
        }
    }
}

pub(in crate::control) fn expect_seconds_arg(p: &Args<'_>) -> Result<Option<u64>, ControlError> {
    negotiation_secs(p, "expectSeconds")
}

pub(in crate::control) fn promise_arg(
    p: &Args<'_>,
    turn: Option<Turn>,
) -> Result<Promise, ControlError> {
    let in_seconds = negotiation_secs(p, "inSeconds")?;
    let at_step_end = match p.raw().get("atStepEnd") {
        None | Some(Value::Null) => false,
        Some(raw) => raw
            .as_bool()
            .ok_or_else(|| ControlError::invalid("atStepEnd must be a boolean"))?,
    };
    if (in_seconds.is_some() || at_step_end) && turn != Some(Turn::Free) {
        return Err(ControlError::invalid(
            "inSeconds and atStepEnd require turn free",
        ));
    }
    Ok(Promise {
        in_seconds,
        at_step_end,
    })
}

pub(in crate::control) fn turn_intent_arg(
    p: &Args<'_>,
) -> Result<(Option<String>, Option<u64>), ControlError> {
    Ok((purpose_arg(p)?, expect_seconds_arg(p)?))
}
