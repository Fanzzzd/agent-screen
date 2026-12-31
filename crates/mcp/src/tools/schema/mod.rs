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
pub(super) mod operate;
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
        operate::tools(),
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

    fn describe_prop(schema: &Value) -> String {
        let Some(obj) = schema.as_object() else {
            return schema.to_string();
        };
        let mut parts = Vec::new();
        if let Some(ty) = obj.get("type").and_then(Value::as_str) {
            parts.push(ty.to_string());
        }
        if let Some(variants) = obj.get("enum").and_then(Value::as_array) {
            let names: Vec<&str> = variants.iter().filter_map(Value::as_str).collect();
            parts.push(format!("enum({})", names.join("|")));
        }
        if let Some(min) = obj.get("minimum") {
            parts.push(format!("min={min}"));
        }
        if let Some(max) = obj.get("maximum") {
            parts.push(format!("max={max}"));
        }
        if let Some(min) = obj.get("minLength") {
            parts.push(format!("minLen={min}"));
        }
        if let Some(max) = obj.get("maxLength") {
            parts.push(format!("maxLen={max}"));
        }
        if let Some(min) = obj.get("minItems") {
            parts.push(format!("minItems={min}"));
        }
        if let Some(max) = obj.get("maxItems") {
            parts.push(format!("maxItems={max}"));
        }
        if let Some(items) = obj.get("items") {
            parts.push(format!("items={}", describe_prop(items)));
        }
        if let Some(add) = obj.get("additionalProperties") {
            if add.is_object() {
                parts.push(format!("values={}", describe_prop(add)));
            } else if add == &Value::Bool(false) {
                parts.push("closed".into());
            }
        }
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            let mut names: Vec<&str> = req.iter().filter_map(Value::as_str).collect();
            names.sort_unstable();
            if !names.is_empty() {
                parts.push(format!("req=[{}]", names.join(",")));
            }
        }
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            let mut inner: Vec<String> = props
                .iter()
                .map(|(k, v)| format!("{k}:{}", describe_prop(v)))
                .collect();
            inner.sort();
            parts.push(format!("{{{}}}", inner.join(",")));
        }
        parts.join(",")
    }

    #[test]
    fn tool_catalog_snapshot_matches() {
        let summary: Vec<String> = definitions()
            .into_iter()
            .map(|t| {
                let name = t["name"].as_str().unwrap_or("");
                let ro = t["annotations"]["readOnlyHint"] == true;
                let dest = t["annotations"]["destructiveHint"] == true;
                let idem = t["annotations"]["idempotentHint"] == true;
                let open = t["annotations"]["openWorldHint"] == true;
                let upfront = t["_meta"]["anthropic/alwaysLoad"] == true;
                let req: Vec<&str> = t["inputSchema"]["required"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let mut props: Vec<String> = t["inputSchema"]["properties"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| format!("{k}:{}", describe_prop(v)))
                            .collect()
                    })
                    .unwrap_or_default();
                props.sort();
                format!(
                    "{name} | ro={ro} dest={dest} idem={idem} open={open} upfront={upfront} | req={req:?} | props=[{}]",
                    props.join("; ")
                )
            })
            .collect();
        insta::assert_json_snapshot!(summary, @r###"
        [
          "operate | ro=false dest=false idem=false open=true upfront=true | req=[] | props=[app:string; open:string; steps:array,maxItems=30,items=object,closed,req=[do],{amount:integer,at:array,minItems=2,maxItems=2,items=number,direction:string,enum(up|down|left|right),do:string,enum(click|double_click|right_click|hover|set|type|key|scroll|drag|wait),element:integer,name:string,place:string,enum(on|before|after),seconds:number,text:string,to:array,minItems=2,maxItems=2,items=number,to_element:integer,to_name:string}; user_instruction:string; window:integer]",
          "get_diagnostics | ro=true dest=false idem=false open=false upfront=false | req=[] | props=[]",
          "report_issue | ro=false dest=false idem=false open=true upfront=false | req=[\"title\", \"expected\", \"actual\"] | props=[actual:string; calls:array,items=object,req=[tool],{arguments:object,result:string,tool:string}; error:string; expected:string; reproducible:string,enum(always|sometimes|once|unknown); steps:array,items=string; title:string; tool:string]",
          "create_display | ro=false dest=false idem=false open=false upfront=false | req=[] | props=[height:integer,min=480,max=1600; new:boolean; title:string; width:integer,min=640,max=2560]",
          "use_display | ro=false dest=false idem=false open=false upfront=false | req=[] | props=[expect_seconds:integer,min=1,max=3600; phone:string; purpose:string,maxLen=40; reason:string; screen:string; screen_id:integer; timeout_seconds:number,min=5.0,max=300.0; title:string; user_instruction:string]",
          "end_display | ro=false dest=true idem=false open=false upfront=false | req=[\"display_id\"] | props=[display_id:integer]",
          "record_display | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\", \"action\"] | props=[action:string,enum(start|stop); display_id:integer]",
          "computer | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\", \"action\"] | props=[action:string,enum(screenshot|left_click|right_click|middle_click|double_click|triple_click|mouse_move|left_click_drag|left_mouse_down|left_mouse_up|scroll|type|key|hold_key|cursor_position|zoom|wait); at_step_end:boolean; coordinate:array,minItems=2,maxItems=2,items=number; display_id:integer; duration:number; expect_seconds:integer,min=1,max=3600; finish:string,enum(keep|close); in_seconds:integer,min=1,max=3600; input_source:string; purpose:string,maxLen=40; real_input:boolean; region:array,minItems=4,maxItems=4,items=number; screenshot:boolean; scroll_amount:integer; scroll_direction:string,enum(up|down|left|right); start_coordinate:array,minItems=2,maxItems=2,items=number; text:string; then:array,maxItems=20,items=object,closed,req=[action],{action:string,enum(screenshot|left_click|right_click|middle_click|double_click|triple_click|mouse_move|left_click_drag|left_mouse_down|left_mouse_up|scroll|type|key|hold_key|cursor_position|zoom|wait),coordinate:array,minItems=2,maxItems=2,items=number,duration:number,scroll_amount:integer,scroll_direction:string,enum(up|down|left|right),start_coordinate:array,minItems=2,maxItems=2,items=number,text:string}; turn:string,enum(use|free|done); via_input_method:boolean]",
          "input_queue | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\", \"action\"] | props=[action:string,enum(request|wait|status|withdraw|defer|done); after:string,minLen=1,maxLen=80; display_id:integer; expect_seconds:integer,min=1,max=3600; operation:string,minLen=1,maxLen=2048; purpose:string,maxLen=40; reason:string,minLen=1,maxLen=300; request_id:integer,min=1; timeout_seconds:number,min=0.0,max=60.0]",
          "wait_for_control | ro=true dest=false idem=false open=false upfront=false | req=[\"display_id\"] | props=[display_id:integer; timeout_seconds:number,min=1.0,max=600.0]",
          "request_help | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\"] | props=[display_id:integer; reason:string; steps:array,maxItems=5,items=string; timeout_seconds:number,min=1.0,max=600.0; user_instruction:string; withdraw:boolean]",
          "request_control | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\"] | props=[control:string,enum(agent|user); display_id:integer; reason:string; resume:string; signal_id:integer; timeout_seconds:number,min=1.0,max=600.0; user_instruction:string; withdraw:boolean]",
          "window_access | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\", \"action\"] | props=[action:string,enum(grant|revoke|return|status); all:boolean; apps:array,items=string; display_id:integer; user_instruction:string; window_id:integer]",
          "list_windows | ro=true dest=false idem=false open=false upfront=false | req=[\"display_id\"] | props=[display_id:integer; strays:boolean]",
          "place_window | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\"] | props=[app:string; at_step_end:boolean; display_id:integer; expect_seconds:integer,min=1,max=3600; height:number; in_seconds:integer,min=1,max=3600; purpose:string,maxLen=40; timeout_seconds:number,min=1.0,max=600.0; turn:string,enum(use|free|done); user_instruction:string; width:number; window_id:integer; x:number; y:number]",
          "app_notes | ro=false dest=false idem=false open=false upfront=false | req=[\"action\"] | props=[action:string,enum(get|list|set|append|delete|reset); bundle_id:string; note:string]",
          "launch_app | ro=false dest=false idem=false open=true upfront=false | req=[] | props=[app:string; arguments:array,items=string; display_id:integer; environment:object,values=string; open:string]",
          "set_disposition | ro=false dest=false idem=true open=false upfront=false | req=[\"display_id\"] | props=[at_step_end:boolean; display_id:integer; disposition:string,enum(keep|close); in_seconds:integer,min=1,max=3600; purpose:string,maxLen=40; turn:string,enum(use|free|done); window_id:integer]",
          "get_window_state | ro=true dest=false idem=false open=false upfront=false | req=[\"display_id\", \"window_id\"] | props=[at_step_end:boolean; display_id:integer; image:boolean; in_seconds:integer,min=1,max=3600; max_depth:integer,min=0; purpose:string,maxLen=40; root:integer,min=0; turn:string,enum(use|free|done); window_id:integer]",
          "act_on_element | ro=false dest=false idem=false open=false upfront=false | req=[\"display_id\", \"window_id\", \"element\", \"action\"] | props=[action:string,enum(press|click|double_click|right_click|show_menu|focus|set_value|insert_text|read_text|scroll_into_view|increment|decrement); at_step_end:boolean; display_id:integer; element:integer; expect_seconds:integer,min=1,max=3600; image:boolean; in_seconds:integer,min=1,max=3600; max_depth:integer,min=0; purpose:string,maxLen=40; real_input:boolean; result:string,enum(state|changes|none); root:integer,min=0; turn:string,enum(use|free|done); value:string; window_id:integer]",
          "wait_for_change | ro=true dest=false idem=false open=false upfront=false | req=[\"display_id\", \"window_id\"] | props=[appears:object,closed,{role:string,text:string}; at_step_end:boolean; changed:boolean; disappears:object,closed,{role:string,text:string}; display_id:integer; in_seconds:integer,min=1,max=3600; max_depth:integer,min=0; purpose:string,maxLen=40; root:integer,min=0; timeout_seconds:number,min=0.0,max=120.0; turn:string,enum(use|free|done); window_id:integer]"
        ]
        "###);
    }
}

#[cfg(test)]
mod report_issue_language {
    #[test]
    fn report_issue_asks_for_english() {
        let tools = super::definitions();
        let tool = tools
            .iter()
            .find(|t| t["name"] == "report_issue")
            .expect("report_issue");
        assert!(tool["description"].as_str().unwrap().contains("in English"));
        for field in ["title", "steps", "expected", "actual"] {
            let d = tool["inputSchema"]["properties"][field]["description"]
                .as_str()
                .unwrap();
            assert!(d.contains("Write in English."), "{field}: {d}");
        }
    }
}
