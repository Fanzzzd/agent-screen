use serde_json::{Value, json};

pub(super) fn display_id() -> Value {
    json!({ "type": "integer", "description": "The display handle returned by create_display or use_display." })
}

pub(super) fn coordinate() -> Value {
    json!({
        "type": "array",
        "items": { "type": "number" },
        "minItems": 2,
        "maxItems": 2,
        "description": "[x, y] in screenshot pixels, from the display's top-left corner."
    })
}

pub(super) fn timeout() -> Value {
    json!({ "type": "number", "minimum": 1, "maximum": 600, "description": "Seconds to wait before giving up, 1 to 600. Default 100." })
}

pub(super) fn window_id() -> Value {
    json!({ "type": "integer", "description": "A window on your display, from list_windows or launch_app." })
}

pub(super) fn max_depth() -> Value {
    json!({ "type": "integer", "minimum": 0, "description": "Levels to read below root; 0 reads root-level elements only, and unnamed containers don't count. Default: all." })
}

pub(super) fn tree_root() -> Value {
    json!({ "type": "integer", "minimum": 0, "description": "A bracketed element number to use as the returned tree's root. Omit for the whole window. A stale number fails." })
}

pub(super) fn element_match(purpose: &str) -> Value {
    json!({
        "type": "object",
        "description": format!("{purpose} Give role, text or both."),
        "properties": {
            "role": { "type": "string", "description": "A role as the tree writes it, such as button, statictext or row; also matches a subrole." },
            "text": { "type": "string", "description": "Part of the element's label or value, in any case." }
        },
        "additionalProperties": false
    })
}

pub(super) fn user_instruction(purpose: &str) -> Value {
    json!({ "type": "string", "description": format!("The user's own words from this chat that tell you to {purpose}, quoted exactly. Agent Screen can't see the chat; it shows and records them.") })
}

/// The `turn` a call carries for its window, described in full on
/// `set_disposition` (ADR 0030).
pub(super) fn turn(scope: &str) -> Value {
    json!({ "type": "string", "enum": ["use", "free", "done"], "description": format!("Your state for {scope} once the call ends: use, free or done. See set_disposition.") })
}

pub(super) fn purpose_schema() -> Value {
    json!({ "type": "string", "maxLength": 40, "description": "Short intent tag (at most 40 chars) shown to waiting peer sessions and in the Input Queue UI." })
}

pub(super) fn expect_seconds_schema() -> Value {
    json!({ "type": "integer", "minimum": 1, "maximum": 3600, "description": "Expected seconds needed (1..=3600; <=30 marks a short visit that may jump ahead of longer waiters)." })
}

pub(super) fn in_seconds_schema() -> Value {
    json!({ "type": "integer", "minimum": 1, "maximum": 3600, "description": "With turn: free, promise to yield within this many seconds (shown as eta to waiting peers)." })
}

pub(super) fn at_step_end_schema() -> Value {
    json!({ "type": "boolean", "description": "With turn: free, yield as soon as the current step finishes." })
}

pub(super) fn object(properties: Value, required: &[&str]) -> Value {
    let mut schema =
        json!({ "type": "object", "required": required, "additionalProperties": false });
    schema["properties"] = properties;
    schema
}
