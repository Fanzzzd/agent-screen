//! Numbered element tree and element actions for Connected Phone Screens.

use super::{SCREEN_WINDOW, capture_screenshot, ended, noted, owned_phone, perform};
use crate::control::agent::{Args, wire};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, EndReason};
use crate::phone::{self, PhoneAction};
use agent_screen_mcp::protocol::FindElementRequest;
use agent_screen_model::phone::{ElementError, PhoneInfo};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

/// Merge an optional screenshot outcome into `windowState`'s reply: propagate
/// any ownership/lifetime error while omitting only an ordinary image capture
/// failure on a still-attached phone.
pub(super) fn apply_optional_screenshot(
    out: &mut Value,
    shot: Result<Result<Value, String>, ControlError>,
) -> Result<(), ControlError> {
    if let Ok(shot) = shot? {
        for key in ["data", "mimeType"] {
            out[key] = shot[key].clone();
        }
    }
    Ok(())
}

fn screen_window(window_id: Option<i64>) -> Result<(), ControlError> {
    match window_id {
        Some(SCREEN_WINDOW) | None => Ok(()),
        Some(other) => Err(ControlError::not_found(format!(
            "window {other} is not on this phone; its screen is window 1"
        ))),
    }
}

/// The phone screen's numbered element tree, kept for `elementAction`.
pub(super) async fn window_state(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    attachment_id: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let wire::WindowStateParams {
        scope,
        want_image,
        window_id,
        find,
    } = wire::window_state_params(p)?;
    if find.is_some() {
        return Err(ControlError::invalid(FindElementRequest::UNSUPPORTED));
    }
    screen_window(window_id)?;
    let read = core
        .update(cx, |c, _| c.phones.begin_tree_read(&info.id))
        .ok_or_else(|| ended(handle, EndReason::Finished, true))?;
    let target = info.clone();
    let route_gen = phone::route_generation(&target.id);
    let tree = off(cx, move || phone::ui_tree_at_generation(&target, route_gen)).await;
    let (_, now_att) = owned_phone(core, connection, p, handle, &info.id, false, cx)?;
    if now_att != attachment_id {
        return Err(ended(handle, EndReason::Finished, true));
    }
    if let Err(reason) = &tree
        && want_image
        && scope.root.is_none()
    {
        let mut shot =
            super::screenshot(core, connection, handle, info, attachment_id, p, cx).await?;
        shot["window"] = json!(format!(
            "{} \"{}\"",
            info.platform.display_name_en(),
            info.name
        ));
        shot["treeError"] = json!(reason);
        return Ok(shot);
    }
    let tree = tree.map_err(ControlError::failed)?;
    let mut out = json!({
        "window": format!("{} \"{}\"", info.platform.display_name_en(), info.name),
        "elements": tree.total_numbered,
        "depthLimited": scope.max_depth.is_some(),
    });
    if want_image {
        let shot = capture_screenshot(core, connection, handle, info, attachment_id, p, cx).await;
        apply_optional_screenshot(&mut out, shot)?;
    }
    let formatted = core
        .update(cx, |c, _| c.phones.publish_tree(read, tree, scope))
        .map_err(|error| {
            let superseded = matches!(error, ElementError::Superseded);
            let error = element_error(error);
            if superseded {
                error
            } else {
                ControlError::with_code("tree_unavailable", error.message)
            }
        })?;
    out["truncated"] = json!(formatted.is_truncated());
    out["tree"] = Value::String(formatted.tree);
    let truncation_reasons = formatted.completeness.wire_tags();
    if !truncation_reasons.is_empty() {
        out["truncationReasons"] = json!(truncation_reasons);
    }
    if let Some(root) = scope.root {
        out["root"] = json!(root);
    }
    Ok(out)
}

pub(super) fn element_error(error: ElementError) -> ControlError {
    match error {
        ElementError::NoTree => ControlError::invalid(
            "no element tree for this phone yet; call get_window_state first"
        ),
        ElementError::InvalidRoot(root) => ControlError::invalid(format!(
            "element [{root}] not found in current phone UI tree"
        )),
        ElementError::Missing(number) => ControlError::not_found(format!(
            "element [{number}] is not in the last tree; call get_window_state again"
        )),
        ElementError::Stale(number) => ControlError::with_code("stale_element", format!(
            "element [{number}] may belong to an earlier phone view; call get_window_state again"
        )).with_sent(false),
        ElementError::Superseded => ControlError::failed(
            "this phone tree read expired; call get_window_state again"
        ),
    }
}

/// An element action on the last tree `windowState` read: `press`, `click`
/// and `focus` tap; `double_click` double-taps; `right_click` and `show_menu`
/// long-press; `set_value` and `insert_text` tap and type; `read_text` reads.
pub(super) async fn element_action(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    screen_window(wire::window_id_arg(p))?;
    let scope = wire::read_scope(p)?;
    let wire::ElementActionBody {
        element,
        action,
        value: input_value,
    } = wire::element_action_body(p)?;
    if action == "right_click" && wire::real_input_param(p, &action)? == Some(true) {
        return Err(ControlError::invalid(
            "real_input doesn't apply to a phone: input already goes straight to it",
        ));
    }
    let number = usize::try_from(element)
        .ok()
        .filter(|v| *v >= 1)
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    let (center, label, value) = core.read_with(cx, |c, _| {
        let node = c
            .phones
            .resolve_element(&info.id, scope.root, number)
            .map_err(element_error)?;
        Ok::<_, ControlError>((node.center(), node.label.clone(), node.value.clone()))
    })?;
    if action == "read_text" {
        return Ok(json!({ "text": value.or(label).unwrap_or_default() }));
    }
    let req = match action.as_str() {
        "press" | "click" | "focus" => PhoneAction::Tap(center),
        "double_click" => PhoneAction::DoubleTap(center),
        "right_click" | "show_menu" => PhoneAction::LongPress {
            at: center,
            duration_ms: None,
        },
        "set_value" | "insert_text" => {
            let text = input_value
                .ok_or_else(|| ControlError::invalid(format!("value is required for {action}")))?;
            let (_, tap) = perform(core, info, PhoneAction::Tap(center), cx).await?;
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            if !core.read_with(cx, |c, _| c.phones.can_continue_input(&tap)) {
                return Err(interrupted());
            }
            let (now_info, _) = owned_phone(core, connection, p, handle, &info.id, true, cx)
                .map_err(|_| interrupted())?;
            let req = PhoneAction::Type(text);
            return perform(core, &now_info, req, cx)
                .await
                .map(noted)
                .map_err(|err| {
                    ControlError::failed(format!(
                        "Tapped the field. Typing was not confirmed: {}. Check the phone before retrying.",
                        err.message
                    ))
                    .with_sent(true)
                });
        }
        other => {
            return Err(ControlError::invalid(format!(
                "{other} is not supported on a phone; use press, double_click, right_click, show_menu, focus, set_value, insert_text or read_text"
            )));
        }
    };
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) fn interrupted() -> ControlError {
    ControlError::failed(
        "Tapped the field, then phone control changed. No text was typed. Check the phone before retrying."
    ).with_sent(true)
}
