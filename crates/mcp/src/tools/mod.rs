//! The tools Agent Sessions see. Each one turns into control socket calls.

mod args;
mod computer;
mod displays;
mod elements;
mod queue;
mod schema;
mod takeover;
mod windows;

pub(crate) use args::decode;
pub(crate) use displays::ended_with_app;
pub(crate) use queue::report_issue;
pub(crate) use schema::support::ReportIssueParams;
pub(crate) use schema::{definitions, read_only};

use self::args::ValidatedTurn;
use self::schema::computer::ComputerParams;
use self::schema::elements::{ActOnElementParams, GetWindowStateParams, WaitForChangeParams};
use self::schema::support::EmptyParams;
use self::schema::windows::PlaceWindowParams;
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

/// The turn a call says for its window takes effect as it ends, done or
/// failed (ADR 0030). `set_disposition` carries its own.
async fn with_turn<F: Future<Output = Result<Output, ControlError>>>(
    name: &str,
    (display, window): (i64, Option<i64>),
    turn: ValidatedTurn,
    control: &Control,
    work: F,
) -> Result<Output, ControlError> {
    let outcome = work.await;
    if turn.turn.is_some() || (turn.purpose.is_some() && name != "place_window") {
        let placed = match &outcome {
            Ok(Output::Object(out)) => out
                .get("windowId")
                .or_else(|| out.get("window")?.get("windowId"))
                .and_then(Value::as_i64),
            _ => None,
        };
        let window = window.or(placed);
        // place_window by app name that placed nothing names no window.
        if window.is_some() || name == "computer" {
            let mut params = json!({ "displayId": display, "windowId": window });
            if let Some(t) = turn.turn {
                params["turn"] = json!(t);
            }
            if let Some(purpose) = turn.purpose {
                params["purpose"] = json!(purpose);
            }
            if let Some(in_seconds) = turn.in_seconds {
                params["inSeconds"] = json!(in_seconds);
            }
            if turn.at_step_end {
                params["atStepEnd"] = json!(true);
            }
            control.call("setDisposition", params).await.ok();
        }
    }
    outcome
}

pub(crate) async fn run(
    name: &str,
    args: &Object,
    session: &Session,
    control: &Control,
    cancelled: Cancelled,
) -> Result<Output, ControlError> {
    Box::pin(async move {
        match name {
            "computer" => {
                // ADR 0030: computer acts on every window on the display. Reject
                // window_id upfront instead of silently broadening turn scope.
                if args.get("window_id").is_some_and(|v| !v.is_null()) {
                    return Err(ControlError::invalid(
                        "computer acts on the whole display and does not accept window_id; use set_disposition for one window",
                    ));
                }
                let mut p: ComputerParams = decode(args)?;
                let turn = ValidatedTurn::parse(p.turn, p.purpose.take(), p.in_seconds, p.at_step_end)?;
                let d = p.display_id.0;
                let purpose = turn.purpose.clone();
                with_turn(name, (d, None), turn, control, async {
                    computer::computer(p, purpose, control)
                        .await
                        .map(Output::Content)
                })
                .await
            }
            "place_window" => {
                let mut p: PlaceWindowParams = decode(args)?;
                let turn = ValidatedTurn::parse(p.turn, p.purpose.take(), p.in_seconds, p.at_step_end)?;
                let (d, w, purpose) = (p.display_id.0, p.window_id, turn.purpose.clone());
                with_turn(
                    name,
                    (d, w),
                    turn,
                    control,
                    windows::place_window(p, purpose, session, control),
                )
                .await
            }
            "get_window_state" => {
                let mut p: GetWindowStateParams = decode(args)?;
                let turn = ValidatedTurn::parse(p.turn, p.purpose.take(), p.in_seconds, p.at_step_end)?;
                let (d, w) = (p.display_id.0, Some(p.window_id.0));
                with_turn(
                    name,
                    (d, w),
                    turn,
                    control,
                    elements::get_window_state(p, session, control),
                )
                .await
            }
            "wait_for_change" => {
                let mut p: WaitForChangeParams = decode(args)?;
                let turn = ValidatedTurn::parse(p.turn, p.purpose.take(), p.in_seconds, p.at_step_end)?;
                let (d, w) = (p.display_id.0, Some(p.window_id.0));
                with_turn(
                    name,
                    (d, w),
                    turn,
                    control,
                    elements::wait_for_change(p, control, cancelled),
                )
                .await
            }
            "act_on_element" => {
                let mut p: ActOnElementParams = decode(args)?;
                let turn = ValidatedTurn::parse(p.turn, p.purpose.take(), p.in_seconds, p.at_step_end)?;
                let (d, w, purpose) = (p.display_id.0, Some(p.window_id.0), turn.purpose.clone());
                with_turn(
                    name,
                    (d, w),
                    turn,
                    control,
                    elements::act_on_element(p, purpose, control),
                )
                .await
            }
            "get_diagnostics" => {
                let _: EmptyParams = decode(args)?;
                Ok(queue::get_diagnostics().await)
            }
            "create_display" => displays::create_display(decode(args)?, session, control).await,
            "use_display" => displays::use_display(decode(args)?, session, control).await,
            "record_display" => displays::record_display(decode(args)?, control).await,
            "end_display" => displays::end_display(decode(args)?, control).await,
            "wait_for_control" => takeover::wait(decode(args)?, control).await,
            "request_help" => takeover::request_help(decode(args)?, control).await,
            "request_control" => takeover::request_control(decode(args)?, control).await,
            "window_access" => windows::window_access(decode(args)?, control).await,
            "list_windows" => windows::list_windows(decode(args)?, control).await,
            "app_notes" => queue::app_notes(decode(args)?, session, control).await,
            "set_disposition" => windows::set_disposition(decode(args)?, control).await,
            "launch_app" => windows::launch_app(decode(args)?, session, control).await,
            "input_queue" => queue::input_queue(decode(args)?, control).await,
            other => Err(ControlError::invalid(format!("unknown tool {other}"))),
        }
    })
    .await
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

#[cfg(test)]
mod tests;
