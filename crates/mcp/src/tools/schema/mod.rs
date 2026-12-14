//! MCP tool definitions and `schemars`-derived input schemas.
//!
//! Each tool's parameters are declared as a Rust struct deriving `JsonSchema`,
//! transformed into flat inline Draft-07 objects with no `$defs`, `$ref`,
//! `anyOf`, `oneOf`, or `["...", "null"]` unions so every MCP client (Claude,
//! Codex, Gemini) accepts them verbatim.

#![expect(
    clippy::doc_markdown,
    reason = "field doc comments become plain-text MCP JSON Schema descriptions"
)]

pub(super) mod apps;
pub(super) mod computer;
pub(super) mod displays;
pub(super) mod elements;
pub(super) mod input_queue;
pub(super) mod parameters;
pub(crate) mod support;
pub(super) mod windows;

use schemars::generate::SchemaSettings;
use schemars::transform::{Transform, transform_subschemas};
use schemars::{JsonSchema, Schema};
use serde_json::{Map, Value, json};

/// Normalizes `schemars` output into flat, client-safe MCP tool schemas:
/// removes `$schema`, `title`, and `format`, flattens `Option<T>` null unions
/// (optionality is already expressed by `required`), and keeps every enum flat.
#[derive(Clone)]
struct McpSchemaTransform;

impl Transform for McpSchemaTransform {
    fn transform(&mut self, schema: &mut Schema) {
        transform_subschemas(self, schema);
        let Some(obj) = schema.as_object_mut() else {
            return;
        };
        obj.remove("$schema");
        obj.remove("title");
        obj.remove("format");

        // `Option<T>` on primitives emits `"type": ["string", "null"]`.
        if let Some(Value::Array(types)) = obj.get("type").cloned() {
            let non_null: Vec<Value> = types
                .into_iter()
                .filter(|t| t.as_str() != Some("null"))
                .collect();
            if non_null.len() == 1 {
                obj.insert("type".into(), non_null[0].clone());
            }
        }

        // `Option<Enum>` appends `null` to `"enum"`.
        if let Some(Value::Array(variants)) = obj.get_mut("enum") {
            variants.retain(|v| !v.is_null());
        }

        // `Option<SubStruct>` or `Option<Enum>` emits `"anyOf": [inner, {"type": "null"}]`.
        if let Some(Value::Array(variants)) = obj.get("anyOf").cloned() {
            let non_null: Vec<Value> = variants
                .into_iter()
                .filter(|v| v.as_object().and_then(|m| m.get("type")) != Some(&json!("null")))
                .collect();
            if non_null.len() == 1
                && let Value::Object(inner) = &non_null[0]
            {
                obj.remove("anyOf");
                for (k, v) in inner {
                    obj.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
}

/// Generate a flat inline MCP `inputSchema` object from a `JsonSchema` type.
pub(super) fn input_schema<T: JsonSchema>() -> Value {
    let settings = SchemaSettings::draft07()
        .with(|s| {
            s.meta_schema = None;
            s.inline_subschemas = true;
        })
        .with_transform(McpSchemaTransform);
    let mut value = serde_json::to_value(settings.into_generator().into_root_schema_for::<T>())
        .expect("schemars RootSchema always serializes to JSON");
    if let Value::Object(ref mut obj) = value {
        obj.entry("type").or_insert_with(|| json!("object"));
        obj.entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        obj.entry("required").or_insert_with(|| json!([]));
        obj.entry("additionalProperties")
            .or_insert_with(|| json!(false));
    }
    value
}

/// The MCP annotation hints of a tool, which are four booleans by definition.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "MCP defines exactly these four tool annotation hints"
)]
pub(super) struct Hints {
    pub(super) read_only: bool,
    pub(super) destructive: bool,
    pub(super) idempotent: bool,
    /// Reaches beyond the Mac: a URL in a browser, or GitHub.
    pub(super) open_world: bool,
}

pub(super) const PLAIN: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: false,
};
pub(super) const READ_ONLY: Hints = Hints {
    read_only: true,
    ..PLAIN
};
pub(super) const OPEN_WORLD: Hints = Hints {
    open_world: true,
    ..PLAIN
};

/// Whether tool `name` only reads, so a call cut off midway is safe to
/// repeat.
pub(crate) fn read_only(name: &str) -> bool {
    definitions()
        .iter()
        .find(|t| t["name"] == name)
        .is_some_and(|t| t["annotations"]["readOnlyHint"] == true)
}

pub(super) fn tool<P: JsonSchema>(
    name: &str,
    title: &str,
    description: &[&str],
    hints: Hints,
) -> Value {
    let mut tool = json!({
        "name": name,
        "title": title,
        "description": description.join(" "),
        "annotations": {
            "title": title,
            "readOnlyHint": hints.read_only,
            "destructiveHint": hints.destructive,
            "idempotentHint": hints.idempotent,
            "openWorldHint": hints.open_world
        }
    });
    tool["inputSchema"] = input_schema::<P>();
    tool
}

/// Claude Code defers MCP tools behind its tool search and shows only their
/// names. A tool marked here loads upfront, so the model sees what it is for
/// before it reaches for open -a or `AppleScript`.
pub(super) fn always_load(mut tool: Value) -> Value {
    tool["_meta"] = json!({ "anthropic/alwaysLoad": true });
    tool
}

pub(crate) fn definitions() -> Vec<Value> {
    [
        support::tools(),
        displays::tools(),
        computer::tools(),
        input_queue::tools(),
        windows::tools(),
        apps::tools(),
        elements::tools(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::definitions;
    use serde_json::Value;

    fn assert_client_safe(tool: &str, value: &Value) {
        match value {
            Value::Object(map) => {
                for forbidden in [
                    "$schema", "$defs", "$ref", "anyOf", "oneOf", "allOf", "format", "title",
                ] {
                    assert!(
                        !map.contains_key(forbidden),
                        "{tool}: schema must not contain {forbidden:?}: {value}"
                    );
                }
                if let Some(ty) = map.get("type") {
                    assert!(
                        ty.is_string(),
                        "{tool}: schema type must be a single string, got {ty}"
                    );
                }
                if let Some(Value::Array(variants)) = map.get("enum") {
                    assert!(
                        variants.iter().all(|v| !v.is_null()),
                        "{tool}: enum must not contain null: {variants:?}"
                    );
                }
                for (key, child) in map {
                    if key == "properties"
                        && let Value::Object(props) = child
                    {
                        for prop_schema in props.values() {
                            assert_client_safe(tool, prop_schema);
                        }
                    } else {
                        assert_client_safe(tool, child);
                    }
                }
            }
            Value::Array(items) => {
                for child in items {
                    assert_client_safe(tool, child);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_derived_tool_schema_is_flat_and_client_safe() {
        let tools = definitions();
        assert_eq!(tools.len(), 20);
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            assert!(schema["properties"].is_object(), "{name}");
            assert!(schema["required"].is_array(), "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            assert_client_safe(name, schema);
        }
        let computer = tools.iter().find(|t| t["name"] == "computer").unwrap();
        let turn_desc = computer["inputSchema"]["properties"]["turn"]["description"]
            .as_str()
            .unwrap_or("");
        assert!(turn_desc.contains("set_disposition"), "{turn_desc:?}");
    }
}
