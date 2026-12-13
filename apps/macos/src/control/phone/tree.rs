//! The phone screen's element tree: `windowState` and `elementAction`.

use super::SCREEN_WINDOW;
use super::lookup::PhoneCall;
use super::ops::{noted, perform, request, screenshot};
use crate::control::agent::Args;
use crate::control::off;
use crate::control::server::ControlError;
use crate::phone::{self, ActionKind};
use agent_screen_model::phone::PhoneInfo;
use gpui::AsyncApp;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn screen_window(p: &Args<'_>) -> Result<(), ControlError> {
    match p.int("windowId") {
        Some(SCREEN_WINDOW) | None => Ok(()),
        Some(other) => Err(ControlError::not_found(format!(
            "window {other} is not on this phone; its screen is window 1"
        ))),
    }
}

/// The phone screen's numbered element tree, kept for `elementAction`.
pub(super) async fn window_state(
    call: &PhoneCall<'_>,
    info: &PhoneInfo,
    attachment_id: u64,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (core, p) = (call.core, call.p);
    let root = p.int("root").and_then(|v| usize::try_from(v).ok());
    let max_depth = p.int("maxDepth").and_then(|v| usize::try_from(v).ok());
    let target = info.clone();
    let tree = off(cx, move || phone::ui_tree(&target))
        .await
        .map_err(ControlError::failed)?;
    call.recheck(&info.id, attachment_id, false, cx)?;
    let formatted = tree
        .format(root, max_depth, 400)
        .map_err(ControlError::invalid)?;
    let total = tree.total_numbered;
    core.update(cx, |c, _| {
        c.phone_trees.insert(info.id.clone(), tree);
    });
    let mut out = json!({
        "window": format!("{} \"{}\"", info.platform.display_name_en(), info.name),
        "elements": total,
        "tree": formatted,
        "depthLimited": max_depth.is_some(),
    });
    if let Some(root) = root {
        out["root"] = json!(root);
    }
    if p.bool("image").unwrap_or(true) {
        match screenshot(call, info, attachment_id, cx).await {
            Ok(shot) => {
                for key in ["data", "mimeType"] {
                    out[key] = shot[key].clone();
                }
            }
            Err(err) if err.code == "display_ended" => return Err(err),
            Err(_) => {}
        }
    }
    Ok(out)
}

/// An element action on the last tree `windowState` read: press, click
/// and focus tap; `double_click` double-taps; `right_click` and `show_menu`
/// long-press; `set_value` and `insert_text` tap and type; `read_text` reads.
pub(super) async fn element_action(
    call: &PhoneCall<'_>,
    info: &PhoneInfo,
    attachment_id: u64,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (core, p) = (call.core, call.p);
    let number = p
        .int("element")
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| n >= 1)
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    let action = p.string("action").unwrap_or_else(|| "press".into());
    let (center, label, value) = core.read_with(cx, |c, _| {
        let tree = c.phone_trees.get(&info.id).ok_or_else(|| {
            ControlError::invalid("no element tree for this phone yet; call get_window_state first")
        })?;
        let node = tree.find(number).ok_or_else(|| {
            ControlError::not_found(format!(
                "element [{number}] is not in the last tree; call get_window_state again"
            ))
        })?;
        Ok::<_, ControlError>((node.center(), node.label.clone(), node.value.clone()))
    })?;
    if action == "read_text" {
        return Ok(json!({ "text": value.or(label).unwrap_or_default() }));
    }
    let kind = match action.as_str() {
        "press" | "click" | "focus" => ActionKind::Tap,
        "double_click" => ActionKind::DoubleTap,
        "right_click" | "show_menu" => ActionKind::LongPress,
        "set_value" | "insert_text" => {
            let text = p
                .string("value")
                .ok_or_else(|| ControlError::invalid(format!("value is required for {action}")))?;
            let mut tap = request(ActionKind::Tap);
            tap.coordinate = Some(center);
            perform(core, info, tap, cx).await?;
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let now_info = call.recheck(&info.id, attachment_id, true, cx)?;
            let mut req = request(ActionKind::Type);
            req.text = Some(text);
            return Ok(noted(perform(core, &now_info, req, cx).await?));
        }
        other => {
            return Err(ControlError::invalid(format!(
                "{other} is not supported on a phone; use press, double_click, right_click, show_menu, focus, set_value, insert_text or read_text"
            )));
        }
    };
    let mut req = request(kind);
    req.coordinate = Some(center);
    Ok(noted(perform(core, info, req, cx).await?))
}
