//! The tools Agent Sessions see. Each one turns into control socket calls.

mod args;
mod computer;
mod displays;
mod elements;
mod queue;
mod schema;
mod takeover;
mod windows;

pub(crate) use displays::ended_with_app;
pub(crate) use queue::report_issue;
pub(crate) use schema::{definitions, read_only};

use self::args::{Args, parse_purpose, parse_turn_promise};
use crate::control::{Control, ControlError, Object};
use crate::session::Session;
use serde_json::{Value, json};

/// What a tool returns: content blocks, or one JSON object that is sent as
/// both text and `structuredContent`, or such an object with a screenshot
/// after it.
pub(crate) enum Output {
    Content(Vec<Value>),
    Object(Value),
    ObjectWithImage(Value, Value),
}

pub(crate) fn text(value: impl Into<String>) -> Value {
    json!({ "type": "text", "text": value.into() })
}

fn image(data: &Value, mime_type: &Value) -> Value {
    json!({ "type": "image", "data": data, "mimeType": mime_type })
}

/// Resolves when the client cancels the call.
pub(crate) type Cancelled = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

pub(crate) async fn run(
    name: &str,
    args: &Object,
    session: &Session,
    control: &Control,
    cancelled: Cancelled,
) -> Result<Output, ControlError> {
    let a = Args(args);
    // The turn a call says for its window takes effect as it ends, done or
    // failed (ADR 0030). set_disposition carries its own.
    let (turn, purpose, in_seconds, at_step_end) = match name {
        "act_on_element" | "get_window_state" | "wait_for_change" | "place_window" | "computer" => {
            let turn = a.one_of("turn", &["use", "free", "done"])?;
            let purpose = parse_purpose(&a)?;
            let (in_seconds, at_step_end) = parse_turn_promise(&a, turn.as_deref())?;
            (turn, purpose, in_seconds, at_step_end)
        }
        _ => (None, None, None, false),
    };
    let outcome = run_tool(name, args, session, control, cancelled).await;
    let should_apply_turn = turn.is_some() || (purpose.is_some() && name != "place_window");
    if should_apply_turn && let Ok(display) = a.require_int("display_id") {
        let placed = match &outcome {
            Ok(Output::Object(out)) => out
                .get("windowId")
                .or_else(|| out.get("window")?.get("windowId"))
                .and_then(Value::as_i64),
            _ => None,
        };
        let window = a.int("window_id").ok().flatten().or(placed);
        // place_window by app name that placed nothing names no window.
        if window.is_some() || name == "computer" {
            let mut params = json!({ "displayId": display, "windowId": window });
            if let Some(turn) = turn {
                params["turn"] = json!(turn);
            }
            if let Some(purpose) = purpose {
                params["purpose"] = json!(purpose);
            }
            if let Some(in_seconds) = in_seconds {
                params["inSeconds"] = json!(in_seconds);
            }
            if at_step_end {
                params["atStepEnd"] = json!(true);
            }
            control.call("setDisposition", params).await.ok();
        }
    }
    outcome
}

/// A tool's answer with the `turns` its replies carried (ADR 0030): a
/// `turns` key on an object, a `turns: [...]` line in a text answer or an
/// error, and the fixed notes that go with `ev`.
pub(crate) fn with_turns(
    outcome: Result<Output, ControlError>,
    turns: &crate::control::Turns,
) -> Result<Output, ControlError> {
    if turns.entries.is_empty() {
        return outcome;
    }
    let on_object = |out: &mut Value| {
        let mut all = crate::control::Turns::default();
        if let Some(own) = out.get("turns").and_then(Value::as_array) {
            all.add(own, None);
        }
        all.add(&turns.entries, None);
        out["turns"] = Value::Array(all.entries);
        if !turns.notes.is_empty() {
            let notes = turns.notes.join(" ");
            out["note"] = json!(match out.get("note").and_then(Value::as_str) {
                Some(note) => format!("{note} {notes}"),
                None => notes,
            });
        }
    };
    match outcome {
        Ok(Output::Object(mut out)) => {
            on_object(&mut out);
            Ok(Output::Object(out))
        }
        Ok(Output::ObjectWithImage(mut out, image)) => {
            on_object(&mut out);
            Ok(Output::ObjectWithImage(out, image))
        }
        Ok(Output::Content(mut content)) => {
            let line = turns.line();
            match content
                .iter_mut()
                .rev()
                .find(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            {
                Some(block) => {
                    let text = block["text"].as_str().unwrap_or_default().to_string();
                    block["text"] = json!(format!("{text}\n{line}"));
                }
                None => content.push(text(line)),
            }
            Ok(Output::Content(content))
        }
        Err(mut error) => {
            if !error.message.contains("\nturns: ") {
                error.message = format!("{}\n{}", error.message, turns.line());
            }
            Err(error)
        }
    }
}

async fn run_tool(
    name: &str,
    args: &Object,
    session: &Session,
    control: &Control,
    cancelled: Cancelled,
) -> Result<Output, ControlError> {
    let a = Args(args);
    match name {
        "get_diagnostics" => Ok(queue::get_diagnostics().await),
        "create_display" => displays::create_display(&a, session, control).await,
        "use_display" => displays::use_display(&a, session, control).await,
        "record_display" => displays::record_display(&a, control).await,
        "end_display" => displays::end_display(&a, control).await,
        "wait_for_control" => takeover::wait(&a, control).await,
        "request_help" => takeover::request_help(&a, control).await,
        "request_control" => takeover::request_control(&a, control).await,
        "window_access" => windows::window_access(&a, control).await,
        "list_windows" => windows::list_windows(&a, control).await,
        "place_window" => windows::place_window(&a, session, control).await,
        "app_notes" => queue::app_notes(&a, session, control).await,
        "set_disposition" => windows::set_disposition(&a, control).await,
        "launch_app" => windows::launch_app(&a, session, control).await,
        "get_window_state" => elements::get_window_state(&a, session, control).await,
        "input_queue" => queue::input_queue(&a, control).await,
        "wait_for_change" => elements::wait_for_change(&a, control, cancelled).await,
        "act_on_element" => elements::act_on_element(&a, control).await,
        "computer" => computer::computer(&a, control).await.map(Output::Content),
        other => Err(ControlError::invalid(format!("unknown tool {other}"))),
    }
}

#[cfg(test)]
mod tests;
