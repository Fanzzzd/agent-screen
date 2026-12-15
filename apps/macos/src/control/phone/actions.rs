//! Pointer, keyboard, and app-launch handlers for Connected Phone Screens.

use super::{SCREEN_WINDOW, noted, perform, request};
use crate::control::agent::{Args, wire};
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::input::Button;
use crate::phone::ActionKind;
use agent_screen_model::phone::{PhoneInfo, PhoneKey, ScrollDirection};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

pub(super) async fn click(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let click = wire::click_params(p)?;
    if click.real_input {
        return Err(ControlError::invalid(
            "real_input doesn't apply to a phone: input already goes straight to it",
        ));
    }
    if click.modifiers != crate::keychord::Modifiers::default() {
        return Err(ControlError::invalid("a tap on a phone takes no modifiers"));
    }
    let kind = match (click.button, click.count) {
        (Button::Left, 1) => ActionKind::Tap,
        (Button::Left, 2) => ActionKind::DoubleTap,
        (Button::Right, 1) => ActionKind::LongPress,
        (Button::Middle, _) => {
            return Err(ControlError::invalid("a phone has no middle click"));
        }
        _ => {
            return Err(ControlError::invalid(
                "a phone takes left_click (tap), double_click (double tap) and right_click (long press)",
            ));
        }
    };
    let mut req = request(kind);
    req.coordinate = Some(wire::point_xy(p)?);
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) async fn drag(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let drag = wire::drag_params(p)?;
    if drag.real_input {
        return Err(ControlError::invalid(
            "real_input doesn't apply to a phone: input already goes straight to it",
        ));
    }
    let mut req = request(ActionKind::Swipe);
    req.start_coordinate = Some(drag.from);
    req.coordinate = Some(drag.to);
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) async fn scroll(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let scroll = wire::scroll_params(p)?;
    let (dx, dy) = scroll.delta;
    // Wheel deltas as computer sends them: negative deltaY shows what is below.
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
    req.coordinate = Some(wire::point_xy(p)?);
    req.scroll_direction = Some(direction);
    req.scroll_amount = Some(crate::num::round_u32(amount).clamp(1, 20));
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) async fn type_text(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let typed = wire::type_params(p)?;
    if typed.via_input_method || typed.input_source.as_deref().is_some_and(|s| !s.is_empty()) {
        return Err(ControlError::invalid(
            "via_input_method and input_source don't apply to a phone",
        ));
    }
    let mut req = request(ActionKind::Type);
    req.text = Some(typed.text);
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) async fn key(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (keys, via_input_method) = wire::key_text(p)?;
    if via_input_method {
        return Err(ControlError::invalid(
            "via_input_method doesn't apply to a phone",
        ));
    }
    let key = PhoneKey::parse(&keys).ok_or_else(|| {
        ControlError::invalid(format!(
            "{keys} is not a phone key; use home, back, recents, power, lock, unlock, volume_up, volume_down, mute, enter, backspace, tab, escape or an arrow"
        ))
    })?;
    if !key.supported_on(info.platform) {
        return Err(ControlError::invalid(format!(
            "{} has no {} key over this connection",
            info.name,
            key.as_str()
        )));
    }
    let mut req = request(ActionKind::Key);
    req.key = Some(key.as_str().into());
    Ok(noted(perform(core, info, req, cx).await?))
}

pub(super) async fn launch_app(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let fields = wire::launch_fields(p);
    let app = fields.app;
    let url = fields.open.filter(|s| !s.is_empty());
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

pub(super) async fn list_windows(
    core: &Entity<Core>,
    info: &PhoneInfo,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let output = perform(core, info, request(ActionKind::ListApps), cx)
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
