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

#[cfg(test)]
mod tests {
    use super::sanitize_action;
    use agent_screen_model::recording_playback::{Size, Support, Timeline, metadata, timeline_end};
    use serde_json::{Map, Value, json};

    fn params(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn timeline_cases(s: &str) -> [(&'static str, Value, Value); 18] {
        [
            (
                "click",
                json!({"x": 120, "y": 240, "button": "left", "count": 2, "realInput": true, "purpose": s}),
                json!({"action": "click", "x": 120, "y": 240, "button": "left", "count": 2, "realInput": true}),
            ),
            (
                "mouseDown",
                json!({"x": 10, "y": 20, "button": "left", "realInput": false, "purpose": s}),
                json!({"action": "mouseDown", "x": 10, "y": 20, "button": "left", "realInput": false}),
            ),
            (
                "mouseUp",
                json!({"x": 10, "y": 20, "realInput": false, "purpose": s}),
                json!({"action": "mouseUp", "x": 10, "y": 20, "realInput": false}),
            ),
            (
                "move",
                json!({"x": 30, "y": 40, "purpose": s}),
                json!({"action": "move", "x": 30, "y": 40}),
            ),
            (
                "drag",
                json!({"fromX": 1, "fromY": 2, "toX": 3, "toY": 4, "button": "left", "realInput": true, "purpose": s}),
                json!({"action": "drag", "fromX": 1, "fromY": 2, "toX": 3, "toY": 4, "button": "left", "realInput": true}),
            ),
            (
                "scroll",
                json!({"x": 10, "y": 20, "deltaX": 0, "deltaY": -5, "direction": "down", "amount": 5, "purpose": s}),
                json!({"action": "scroll", "x": 10, "y": 20, "deltaX": 0, "deltaY": -5, "direction": "down", "amount": 5}),
            ),
            (
                "type",
                json!({"text": format!("密码{s}"), "viaInputMethod": true, "inputSource": s, "purpose": s}),
                json!({"action": "type", "chars": 2 + s.chars().count(), "viaInputMethod": true}),
            ),
            (
                "key",
                json!({"keys": s, "key": s, "count": 1, "repeat": 2, "viaInputMethod": true, "purpose": s}),
                json!({"action": "key", "count": 1, "repeat": 2, "viaInputMethod": true}),
            ),
            (
                "holdKey",
                json!({"keys": s, "duration": 0.5, "seconds": 0.5, "purpose": s}),
                json!({"action": "holdKey", "duration": 0.5, "seconds": 0.5}),
            ),
            (
                "elementAction",
                json!({"windowId": 7, "element": 3, "action": "set_value", "value": s, "realInput": false, "purpose": s}),
                json!({"action": "elementAction", "windowId": 7, "element": 3, "operation": "set_value", "realInput": false, "chars": s.chars().count()}),
            ),
            (
                "launchApp",
                json!({"app": "Google Chrome", "open": format!("https://example.test/?token={s}"), "url": s, "args": [s], "arguments": [s], "environment": {"SECRET": s}, "path": s}),
                json!({"action": "launchApp", "app": "Google Chrome"}),
            ),
            (
                "placeWindow",
                json!({"windowId": 9, "app": "TextEdit", "x": 10, "y": 20, "width": 600, "height": 400, "userInstruction": s, "purpose": s}),
                json!({"action": "placeWindow", "windowId": 9, "app": "TextEdit", "x": 10, "y": 20, "width": 600, "height": 400}),
            ),
            (
                "requestHelp",
                json!({"reason": s, "steps": [s], "words": s, "answers": true}),
                json!({"action": "requestHelp", "answers": true}),
            ),
            (
                "withdrawHelp",
                json!({"reason": s}),
                json!({"action": "withdrawHelp"}),
            ),
            (
                "requestControl",
                json!({"control": "takeover", "reason": s, "resume": s, "userInstruction": s}),
                json!({"action": "requestControl", "control": "takeover"}),
            ),
            (
                "withdrawControlRequest",
                json!({"reason": s}),
                json!({"action": "withdrawControlRequest"}),
            ),
            (
                "windowAccess",
                json!({"action": "grant", "all": false, "windowId": 5, "userInstruction": s, "apps": [s]}),
                json!({"action": "windowAccess", "operation": "grant", "all": false, "windowId": 5}),
            ),
            (
                "futureUnknownAction",
                json!({"text": s, "x": 10, "reason": s}),
                json!({"action": "futureUnknownAction"}),
            ),
        ]
    }

    #[test]
    fn timeline_sanitizer_allowlists_safe_fields_and_strips_all_secrets() {
        let s = "SECRET_OTP_7391_SENTINEL";
        let size = Size {
            width: 1280.0,
            height: 800.0,
        };
        let mut lines = vec![metadata(size, size, 1.0, "hvc1").to_string()];
        for (action, raw, expected) in timeline_cases(s) {
            let out = sanitize_action(action, &params(raw));
            let line = out.to_string();
            assert!(!line.contains(s), "{action} leaked sentinel: {line}");
            assert_eq!(out, expected, "{action}");
            lines.push(line);
        }
        lines.push(timeline_end(2.0, true).to_string());
        assert_eq!(
            Timeline::parse(Some(&lines.join("\n"))).support,
            Support::Ready
        );

        assert_eq!(
            sanitize_action("click", &params(json!({"x": s, "y": 10, "realInput": s}))),
            json!({"action": "click", "y": 10})
        );
        assert_eq!(
            sanitize_action(
                "type",
                &params(json!({"text": "ab", "viaInputMethod": false}))
            ),
            json!({"action": "type", "chars": 2})
        );
    }
}
