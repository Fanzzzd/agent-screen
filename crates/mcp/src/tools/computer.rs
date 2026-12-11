use super::args::{
    Args, duration, parse_expect_seconds, parse_purpose, require_coordinate, require_text,
};
use super::windows::strayed_note;
use super::{image, text};
use crate::control::{Control, ControlError};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn computer(a: &Args<'_>, control: &Control) -> Result<Vec<Value>, ControlError> {
    let display = a.require_int("display_id")?;
    let action = a
        .one_of(
            "action",
            &[
                "screenshot",
                "left_click",
                "right_click",
                "middle_click",
                "double_click",
                "triple_click",
                "mouse_move",
                "left_click_drag",
                "left_mouse_down",
                "left_mouse_up",
                "scroll",
                "type",
                "key",
                "hold_key",
                "cursor_position",
                "zoom",
                "wait",
            ],
        )?
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let real_input = a.bool("real_input")?.unwrap_or(false);
    if real_input && matches!(action.as_str(), "right_click" | "middle_click") {
        return Err(ControlError::invalid(
            agent_screen_model::real_click::NO_MENU_CLICK,
        ));
    }
    if real_input && !agent_screen_model::real_click::takes_real_input(&action) {
        return Err(ControlError::invalid(
            "real_input applies to left_click, double_click, triple_click, left_click_drag and left_mouse_down only",
        ));
    }
    // Parsed before the action runs: a bad argument must fail first.
    let settle = action != "screenshot";
    let want_shot = !settle || a.bool("screenshot")?.unwrap_or(true);
    let mut waited = None;
    let mut route = None;
    let coordinate = a.coordinate("coordinate")?;
    let text_arg = a.string("text")?;
    let via_input_method = a.flag("via_input_method");
    let input_source = a.string("input_source")?;
    let purpose = parse_purpose(a)?;
    let expect_seconds = parse_expect_seconds(a)?;
    let with_intent = |mut params: Value| {
        if let Some(p) = &purpose {
            params["purpose"] = json!(p);
        }
        if let Some(s) = expect_seconds {
            params["expectSeconds"] = json!(s);
        }
        params
    };
    let modifiers: Vec<String> = text_arg
        .as_deref()
        .unwrap_or_default()
        .split('+')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();

    // What the app said about how an action went in, as beside the user's
    // window in their front app (#110).
    let mut note = None;
    match action.as_str() {
        "screenshot" => {}
        "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
            let (x, y) = require_coordinate(coordinate, &action)?;
            let button = match action.as_str() {
                "right_click" => "right",
                "middle_click" => "middle",
                _ => "left",
            };
            let count = match action.as_str() {
                "double_click" => 2,
                "triple_click" => 3,
                _ => 1,
            };
            let result = control
                .call(
                    "click",
                    with_intent(json!({ "displayId": display, "x": x, "y": y, "button": button, "count": count, "modifiers": modifiers, "realInput": real_input })),
                )
                .await?;
            note = result.get("note").cloned();
            route = result
                .get("route")
                .and_then(Value::as_str)
                .map(String::from);
            waited = result.get("waitedSeconds").and_then(Value::as_f64);
        }
        "mouse_move" => {
            let (x, y) = require_coordinate(coordinate, &action)?;
            control
                .call(
                    "move",
                    with_intent(json!({ "displayId": display, "x": x, "y": y })),
                )
                .await?;
        }
        "left_click_drag" => {
            let (from_x, from_y) =
                require_coordinate(a.coordinate("start_coordinate")?, "left_click_drag start")?;
            let (to_x, to_y) = require_coordinate(coordinate, &action)?;
            let result = control
                .call(
                    "drag",
                    with_intent(json!({ "displayId": display, "fromX": from_x, "fromY": from_y, "toX": to_x, "toY": to_y, "modifiers": modifiers, "realInput": real_input })),
                )
                .await?;
            route = result
                .get("route")
                .and_then(Value::as_str)
                .map(String::from);
        }
        "left_mouse_down" | "left_mouse_up" => {
            let method = if action == "left_mouse_down" {
                "mouseDown"
            } else {
                "mouseUp"
            };
            let mut params = with_intent(
                json!({ "displayId": display, "modifiers": modifiers, "realInput": real_input }),
            );
            if let Some((x, y)) = coordinate {
                params["x"] = json!(x);
                params["y"] = json!(y);
            }
            control.call(method, params).await?;
        }
        "hold_key" => {
            control
                .call(
                    "holdKey",
                    with_intent(json!({
                        "displayId": display,
                        "keys": require_text(text_arg, "hold_key")?,
                        "seconds": duration(a, "hold_key", 10.0)?
                    })),
                )
                .await?;
        }
        "zoom" => {
            let region =
                a.0.get("region")
                    .cloned()
                    .ok_or_else(|| ControlError::invalid("region is required for zoom"))?;
            let shot = control
                .call(
                    "screenshot",
                    json!({ "displayId": display, "region": region }),
                )
                .await?;
            let get = |key: &str| shot.get(key).cloned().unwrap_or(Value::Null);
            return Ok(vec![
                text(format!(
                    "{}×{} zoom of region {region} on display {display}. Its pixels are not screen coordinates.{}",
                    get("width"),
                    get("height"),
                    strayed_note(&shot)
                )),
                image(&get("data"), &get("mimeType")),
            ]);
        }
        "cursor_position" => {
            let at = control
                .call("cursorPosition", json!({ "displayId": display }))
                .await?;
            return Ok(vec![text(match (at.get("x"), at.get("y")) {
                (Some(x), Some(y)) => format!("The pointer is at ({x}, {y}) in screenshot pixels."),
                _ if at.get("onDisplay") == Some(&Value::Bool(false)) => at
                    .get("note")
                    .and_then(Value::as_str)
                    .unwrap_or("The pointer is currently on another display.")
                    .to_string(),
                _ => "No pointer yet: nothing has clicked or moved on this display.".into(),
            })]);
        }
        "scroll" => {
            let (x, y) = require_coordinate(coordinate, &action)?;
            let amount = a.int("scroll_amount")?.unwrap_or(3) as f64;
            let direction = a.one_of("scroll_direction", &["up", "down", "left", "right"])?;
            // Line-based wheel deltas: positive scrolls content up/left into view.
            let (dx, dy) = match direction.as_deref().unwrap_or("down") {
                "down" => (0.0, -amount),
                "up" => (0.0, amount),
                "right" => (-amount, 0.0),
                _ => (amount, 0.0),
            };
            control
                .call(
                    "scroll",
                    with_intent(json!({ "displayId": display, "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers })),
                )
                .await?;
        }
        "type" => {
            note = control
                .call(
                    "type",
                    with_intent(json!({
                        "displayId": display,
                        "text": require_text(text_arg, "type")?,
                        "viaInputMethod": via_input_method,
                        "inputSource": input_source,
                    })),
                )
                .await?
                .get("note")
                .cloned();
        }
        "key" => {
            note = control
                .call(
                    "key",
                    with_intent(json!({
                        "displayId": display,
                        "keys": require_text(text_arg, "key")?,
                        "viaInputMethod": via_input_method,
                        "inputSource": input_source,
                    })),
                )
                .await?
                .get("note")
                .cloned();
        }
        _ => {
            // wait
            let seconds = duration(a, "wait", 30.0)?;
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            return Ok(vec![text(format!("Waited {seconds} s."))]);
        }
    }

    // After an action the app waits until the display stops changing, so
    // the screenshot shows the result: no fixed delay, up to 1.5 s. Without
    // a screenshot it still waits, so the next call sees the result too.
    let followed = control
        .call(
            if want_shot { "screenshot" } else { "settle" },
            json!({ "displayId": display, "settle": settle, "news": true }),
        )
        .await;
    let shot = match followed {
        Ok(shot) => shot,
        // The screenshot is the action itself: nothing ran.
        Err(error) if !settle => return Err(error),
        // The action ran: say so, or the agent repeats it.
        Err(error) => {
            let mut header = format!(
                "Done on display {display}. The action ran, but the follow-up {} failed: {}.",
                if want_shot { "screenshot" } else { "settle" },
                error.message
            );
            if let Some(route) = route {
                header.push_str(&format!(" Input route: {route}."));
            }
            if let Some(waited) = waited {
                header.push_str(&format!(
                    " The request waited {waited} s for the user's answer."
                ));
            }
            if let Some(note) = note.as_ref().and_then(Value::as_str) {
                header.push(' ');
                header.push_str(note);
            }
            header.push_str(" Do not repeat the action; take a screenshot to see the result.");
            return Ok(vec![text(header)]);
        }
    };
    let get = |key: &str| shot.get(key).cloned().unwrap_or(Value::Null);
    let mut header = if want_shot {
        format!(
            "{}×{} screenshot of display {display}.",
            get("width"),
            get("height")
        )
    } else {
        format!("Done on display {display}, without a screenshot.")
    };
    if let Some(route) = route {
        header.push_str(&format!(" Input route: {route}."));
    }
    if let Some(waited) = waited {
        header.push_str(&format!(
            " The request waited {waited} s for the user's answer."
        ));
    }
    header.push_str(&strayed_note(&shot));
    if let Some(note) = note.as_ref().and_then(Value::as_str) {
        header.push(' ');
        header.push_str(note);
    }
    // What the click showed about its app's pop-ups: one that closed at
    // once because the app works in the background (ADR 0028).
    if let Some(note) = shot.get("popupNote").and_then(Value::as_str) {
        header.push(' ');
        header.push_str(note);
    }
    if !want_shot {
        return Ok(vec![text(header)]);
    }
    Ok(vec![text(header), image(&get("data"), &get("mimeType"))])
}
