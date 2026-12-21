use serde_json::{Map, Value, json};

fn copy_fields(
    p: &Map<String, Value>,
    event: &mut Map<String, Value>,
    keys: &[&str],
    ok: fn(&Value) -> bool,
) {
    for &key in keys {
        if let Some(value) = p.get(key).filter(|v| ok(v)) {
            event.insert(key.into(), value.clone());
        }
    }
}

fn copy_true(p: &Map<String, Value>, event: &mut Map<String, Value>, key: &str) {
    if p.get(key).and_then(Value::as_bool) == Some(true) {
        event.insert(key.into(), json!(true));
    }
}

fn copy_operation(p: &Map<String, Value>, event: &mut Map<String, Value>) {
    if let Some(value) = p.get("action").filter(|v| v.is_string()) {
        event.insert("operation".into(), value.clone());
    }
}

pub(crate) fn sanitize_action(action: &str, p: &Map<String, Value>) -> Value {
    let mut event = Map::new();
    event.insert("action".into(), json!(action));
    match action {
        "click" => {
            copy_fields(p, &mut event, &["x", "y", "count"], Value::is_number);
            copy_fields(p, &mut event, &["button"], Value::is_string);
            copy_fields(p, &mut event, &["realInput"], Value::is_boolean);
        }
        "mouseDown" | "mouseUp" | "move" => {
            copy_fields(p, &mut event, &["x", "y"], Value::is_number);
            copy_fields(p, &mut event, &["button"], Value::is_string);
            copy_fields(p, &mut event, &["realInput"], Value::is_boolean);
        }
        "drag" => {
            copy_fields(
                p,
                &mut event,
                &["fromX", "fromY", "toX", "toY"],
                Value::is_number,
            );
            copy_fields(p, &mut event, &["button"], Value::is_string);
            copy_fields(p, &mut event, &["realInput"], Value::is_boolean);
        }
        "scroll" => {
            copy_fields(
                p,
                &mut event,
                &["x", "y", "deltaX", "deltaY", "amount"],
                Value::is_number,
            );
            copy_fields(p, &mut event, &["direction"], Value::is_string);
        }
        "type" => {
            if let Some(text) = p.get("text").and_then(Value::as_str) {
                event.insert("chars".into(), json!(text.chars().count()));
            }
            copy_true(p, &mut event, "viaInputMethod");
        }
        "key" | "holdKey" => {
            copy_fields(
                p,
                &mut event,
                &["count", "repeat", "duration", "seconds"],
                Value::is_number,
            );
            copy_true(p, &mut event, "viaInputMethod");
        }
        "elementAction" => {
            copy_fields(p, &mut event, &["windowId", "element"], Value::is_number);
            copy_operation(p, &mut event);
            copy_fields(p, &mut event, &["realInput"], Value::is_boolean);
            if let Some(value) = p.get("value").and_then(Value::as_str) {
                event.insert("chars".into(), json!(value.chars().count()));
            }
        }
        "launchApp" => {
            copy_fields(p, &mut event, &["app"], Value::is_string);
        }
        "placeWindow" => {
            copy_fields(
                p,
                &mut event,
                &["windowId", "x", "y", "width", "height"],
                Value::is_number,
            );
            copy_fields(p, &mut event, &["app"], Value::is_string);
        }
        "requestHelp" => {
            copy_fields(p, &mut event, &["answers"], Value::is_boolean);
        }
        "requestControl" => {
            copy_fields(p, &mut event, &["control"], Value::is_string);
        }
        "windowAccess" => {
            copy_operation(p, &mut event);
            copy_fields(p, &mut event, &["all"], Value::is_boolean);
            copy_fields(p, &mut event, &["windowId"], Value::is_number);
        }
        _ => {}
    }
    Value::Object(event)
}
