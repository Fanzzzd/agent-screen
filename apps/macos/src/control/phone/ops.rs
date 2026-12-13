//! Display methods on a phone handle: screenshots and touch, key, text and
//! app operations.

use super::lookup::PhoneCall;
use super::{
    SCREEN_WINDOW, capture_frame, prepares_on_capture, push_decoded_frame_to_ui, takeover,
};
use super::{tree, tree::screen_window};
use crate::control::agent::Args;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind};
use crate::phone::{self, ActionKind, ActionOutput, ActionRequest};
use agent_screen_model::display_policy::{ControlOp, admit};
use agent_screen_model::phone::{PhoneInfo, PhoneKey, ScrollDirection};
use base64::Engine;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

/// A display method on a phone handle (ADR 0033). The display policy
/// table decides which methods a phone takes; each maps onto the phone's
/// touch, key, tree, app and Takeover operations.
pub(crate) async fn on_display(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    handle: DisplayId,
    phone_id: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let op = ControlOp::from_method(method).ok_or_else(|| {
        ControlError::invalid(format!("{method} doesn't apply to a phone display"))
    })?;
    admit(DisplayKind::Phone, op).map_err(ControlError::invalid)?;
    let call = PhoneCall {
        core,
        connection,
        handle,
        p,
    };
    let (info, attachment_id) = call.owned(phone_id, is_input(op), cx)?;
    if !info.available && op_reaches_phone(op) && !prepares_on_capture(&info) {
        return Err(ControlError::failed(
            info.status_note
                .clone()
                .unwrap_or_else(|| format!("{} is not ready", info.name)),
        ));
    }
    match op {
        ControlOp::Screenshot => {
            if p.0.get("region").is_some_and(|r| !r.is_null()) {
                return Err(ControlError::invalid(
                    "zoom is not supported on a phone; take a screenshot, which is at full resolution",
                ));
            }
            if p.bool("settle").unwrap_or(false) {
                settle(&call, phone_id, attachment_id, cx).await?;
            }
            screenshot(&call, &info, attachment_id, cx).await
        }
        ControlOp::Settle => {
            settle(&call, phone_id, attachment_id, cx).await?;
            Ok(json!({}))
        }
        ControlOp::Click | ControlOp::Drag | ControlOp::Scroll | ControlOp::Type => {
            let req = input_request(op, p)?;
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::Key => {
            let req = key_request(&info, p)?;
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::LaunchApp => launch_app(core, &info, p, cx).await,
        ControlOp::ListWindows => {
            let output = perform(core, &info, request(ActionKind::ListApps), cx)
                .await
                .ok();
            Ok(json!({
                "windows": [{
                    "windowId": SCREEN_WINDOW,
                    "app": info.platform.display_name_en(),
                    "title": info.name,
                }],
                "apps": output.and_then(|o| o.apps).unwrap_or_default(),
                "note": "A phone's screen is its one window, window_id 1. apps lists the package or bundle ids launch_app takes.",
            }))
        }
        ControlOp::WindowState => {
            screen_window(p)?;
            tree::window_state(&call, &info, attachment_id, cx).await
        }
        ControlOp::ElementAction => {
            screen_window(p)?;
            tree::element_action(&call, &info, attachment_id, cx).await
        }
        ControlOp::EndDisplay => {
            core.update(cx, |c, cx| c.disconnect_phone(&info.id, false, cx));
            Ok(json!({
                "ended": true,
                "displayKind": DisplayKind::Phone.as_str(),
                "note": "Detached from the phone. Nothing on it was closed.",
            }))
        }
        ControlOp::RequestHelp => takeover::request_help(core, &info, p, cx),
        ControlOp::WithdrawHelp => Ok(takeover::withdraw_help(core, &info, cx)),
        ControlOp::AnswerHelp => takeover::answer_help(core, &info, p, cx),
        ControlOp::RequestControl => takeover::request_control(core, &info, p, cx),
        ControlOp::WaitForControl => takeover::wait_for_control(core, &info, p, cx).await,
        _ => Err(ControlError::invalid(format!(
            "{method} doesn't apply to a phone display"
        ))),
    }
}

/// Whether `op` sends input, so a Takeover refuses it.
fn is_input(op: ControlOp) -> bool {
    matches!(
        op,
        ControlOp::Click
            | ControlOp::Drag
            | ControlOp::Scroll
            | ControlOp::Type
            | ControlOp::Key
            | ControlOp::ElementAction
            | ControlOp::LaunchApp
    )
}

/// Whether `op` talks to the phone itself, so it waits for a ready phone.
/// Detaching and help or control requests work on an unreachable phone. A
/// `CoreDevice` iPhone takes every operation while not ready: its driver
/// reconnects on use, as after a replug, and says what the user must do
/// when it can't.
fn op_reaches_phone(op: ControlOp) -> bool {
    !matches!(
        op,
        ControlOp::EndDisplay
            | ControlOp::RequestHelp
            | ControlOp::WithdrawHelp
            | ControlOp::AnswerHelp
            | ControlOp::RequestControl
            | ControlOp::WaitForControl
    )
}

pub(super) fn request(kind: ActionKind) -> ActionRequest {
    ActionRequest::new(kind)
}

fn at(p: &Args<'_>, x: &str, y: &str) -> Result<(f64, f64), ControlError> {
    p.number(x)
        .zip(p.number(y))
        .ok_or_else(|| ControlError::invalid(format!("{x} and {y} are required")))
}

pub(super) async fn perform(
    core: &Entity<Core>,
    info: &PhoneInfo,
    req: ActionRequest,
    cx: &mut AsyncApp,
) -> Result<ActionOutput, ControlError> {
    if let Some((x, y)) = req.coordinate
        && matches!(
            req.kind,
            ActionKind::Tap | ActionKind::DoubleTap | ActionKind::LongPress | ActionKind::Swipe
        )
    {
        core.update(cx, |c, cx| {
            c.phones.note_pointer(&info.id, x, y, true);
            cx.notify();
        });
    }
    let info = info.clone();
    off(cx, move || phone::perform(&info, &req))
        .await
        .map_err(ControlError::failed)
}

pub(super) fn noted(output: ActionOutput) -> Value {
    let mut out = json!({});
    if let Some(note) = output.note {
        out["note"] = json!(note);
    }
    out
}

/// Wait 300 ms for the screen to settle, then check the phone is still
/// the caller's.
async fn settle(
    call: &PhoneCall<'_>,
    phone_id: &str,
    attachment_id: u64,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    cx.background_executor()
        .timer(Duration::from_millis(300))
        .await;
    call.recheck(phone_id, attachment_id, false, cx)?;
    Ok(())
}

pub(super) async fn screenshot(
    call: &PhoneCall<'_>,
    info: &PhoneInfo,
    attachment_id: u64,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let target = info.clone();
    let (shot, decoded) = off(cx, move || capture_frame(&target))
        .await
        .map_err(ControlError::failed)?;
    call.recheck(&info.id, attachment_id, false, cx)?;
    call.core.update(cx, |c, cx| {
        c.phones
            .update_screen_size(&info.id, (shot.width, shot.height));
        cx.notify();
    });
    let data = base64::engine::general_purpose::STANDARD.encode(&shot.png);
    let (width, height) = (shot.width, shot.height);
    if let Some(pb) = decoded {
        push_decoded_frame_to_ui(info.id.clone(), pb, cx);
    }
    Ok(json!({
        "data": data,
        "mimeType": "image/png",
        "width": width,
        "height": height,
    }))
}

/// The touch or text request for a click, drag, scroll or type.
fn input_request(op: ControlOp, p: &Args<'_>) -> Result<ActionRequest, ControlError> {
    if matches!(op, ControlOp::Click | ControlOp::Drag) && p.bool("realInput").unwrap_or(false) {
        return Err(ControlError::invalid(
            "real_input doesn't apply to a phone: input already goes straight to it",
        ));
    }
    match op {
        ControlOp::Click => click_request(p),
        ControlOp::Drag => {
            let mut req = request(ActionKind::Swipe);
            req.start_coordinate = Some(at(p, "fromX", "fromY")?);
            req.coordinate = Some(at(p, "toX", "toY")?);
            Ok(req)
        }
        ControlOp::Scroll => scroll_request(p),
        _ => {
            if p.bool("viaInputMethod").unwrap_or(false)
                || p.string("inputSource").is_some_and(|s| !s.is_empty())
            {
                return Err(ControlError::invalid(
                    "via_input_method and input_source don't apply to a phone",
                ));
            }
            let mut req = request(ActionKind::Type);
            req.text = Some(
                p.string("text")
                    .ok_or_else(|| ControlError::invalid("text is required"))?,
            );
            Ok(req)
        }
    }
}

fn click_request(p: &Args<'_>) -> Result<ActionRequest, ControlError> {
    if p.0
        .get("modifiers")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty())
    {
        return Err(ControlError::invalid("a tap on a phone takes no modifiers"));
    }
    let button = p.string("button").unwrap_or_else(|| "left".into());
    let count = p.int("count").unwrap_or(1);
    let kind = match (button.as_str(), count) {
        ("left", 1) => ActionKind::Tap,
        ("left", 2) => ActionKind::DoubleTap,
        ("right", 1) => ActionKind::LongPress,
        ("middle", _) => {
            return Err(ControlError::invalid("a phone has no middle click"));
        }
        _ => {
            return Err(ControlError::invalid(
                "a phone takes left_click (tap), double_click (double tap) and right_click (long press)",
            ));
        }
    };
    let mut req = request(kind);
    req.coordinate = Some(at(p, "x", "y")?);
    Ok(req)
}

fn scroll_request(p: &Args<'_>) -> Result<ActionRequest, ControlError> {
    let (dx, dy) = (
        p.number("deltaX").unwrap_or(0.0),
        p.number("deltaY").unwrap_or(0.0),
    );
    // Wheel deltas as computer sends them: negative deltaY shows
    // what is below.
    let (direction, amount) = if dy.abs() >= dx.abs() {
        let d = if dy < 0.0 {
            ScrollDirection::Down
        } else {
            ScrollDirection::Up
        };
        (d, dy.abs())
    } else {
        let d = if dx < 0.0 {
            ScrollDirection::Right
        } else {
            ScrollDirection::Left
        };
        (d, dx.abs())
    };
    let mut req = request(ActionKind::Scroll);
    req.coordinate = Some(at(p, "x", "y")?);
    req.scroll_direction = Some(direction);
    req.scroll_amount = Some(scroll_steps(amount));
    Ok(req)
}

/// A wheel delta as swipe steps, 1 to 20.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "amount is a non-negative magnitude, clamped to 1..=20 after rounding"
)]
fn scroll_steps(amount: f64) -> u32 {
    (amount.round() as u32).clamp(1, 20)
}

fn key_request(info: &PhoneInfo, p: &Args<'_>) -> Result<ActionRequest, ControlError> {
    if p.bool("viaInputMethod").unwrap_or(false) {
        return Err(ControlError::invalid(
            "via_input_method doesn't apply to a phone",
        ));
    }
    let keys = p
        .string("keys")
        .ok_or_else(|| ControlError::invalid("keys is required"))?;
    let key = PhoneKey::parse(&keys).ok_or_else(|| {
        ControlError::invalid(format!(
            "{keys} is not a phone key; use home, back, recents, power, lock, unlock, volume_up, volume_down, mute, enter, backspace, tab, escape or an arrow"
        ))
    })?;
    let caps = phone::caps(info);
    if !caps.keys.contains(key) {
        let supported = caps.keys.names();
        return Err(ControlError::invalid(if supported.is_empty() {
            format!(
                "{} has no {} key over this connection",
                info.name,
                key.as_str()
            )
        } else {
            format!(
                "{} has no {} key over this connection (supported: {})",
                info.name,
                key.as_str(),
                supported.join(", ")
            )
        }));
    }
    let mut req = request(ActionKind::Key);
    req.key = Some(key.as_str().into());
    Ok(req)
}

async fn launch_app(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let app = p.string("app").filter(|s| !s.is_empty());
    let url = p.string("open").filter(|s| !s.is_empty());
    let mut req = match (&app, &url) {
        (_, Some(url)) => {
            let mut req = request(ActionKind::OpenUrl);
            req.url = Some(url.clone());
            req.app.clone_from(&app);
            req
        }
        (Some(app), None) => {
            let mut req = request(ActionKind::LaunchApp);
            req.app = Some(app.clone());
            req
        }
        (None, None) => {
            return Err(ControlError::invalid(
                "app (a package or bundle id) or open (a URL) is required",
            ));
        }
    };
    req.screenshot = false;
    let output = perform(core, info, req, cx).await?;
    let mut out = json!({
        "window": { "windowId": SCREEN_WINDOW, "app": app, "title": info.name },
        "wasRunning": false,
    });
    if let Some(note) = output.note {
        out["note"] = json!(note);
    }
    Ok(out)
}
