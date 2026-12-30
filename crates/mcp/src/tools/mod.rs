//! The tools Agent Sessions see. Each one turns into control socket calls.

mod args;
mod computer;
mod displays;
mod elements;
mod feedback;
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
pub(crate) use self::args::whole_i64;
use self::elements::Pending;
use self::schema::computer::ComputerParams;
use self::schema::elements::{ActOnElementParams, GetWindowStateParams, WaitForChangeParams};
use self::schema::support::EmptyParams;
use self::schema::windows::PlaceWindowParams;
use crate::control::{Control, ControlError, Object};
use crate::protocol::{ControlMethod, SetDispositionRequest};
use crate::session::Session;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

/// What a tool returns: content blocks, or one JSON object that is sent as
/// both text and `structuredContent`, or such an object with a screenshot
/// after it.
pub(crate) enum Output {
    Content(Vec<Value>),
    Object(Value),
    ObjectWithImage(Value, Value),
}

impl Output {
    fn has_image(&self) -> bool {
        match self {
            Self::Content(parts) => parts.iter().any(|part| part["type"] == "image"),
            Self::Object(_) => false,
            Self::ObjectWithImage(..) => true,
        }
    }
}

/// A tool's output, and the tree that goes into it as the call ends.
type Answer = (Output, Option<Pending>);

pub(crate) fn text(value: impl Into<String>) -> Value {
    json!({ "type": "text", "text": value.into() })
}

fn reply_image(reply: &Object) -> Option<Value> {
    let data = reply.get("data").and_then(Value::as_str)?;
    let mime_type = reply.get("mimeType").and_then(Value::as_str)?;
    Some(json!({ "type": "image", "data": data, "mimeType": mime_type }))
}

static NEXT_WAIT: AtomicU64 = AtomicU64::new(1);

fn next_wait_id() -> u64 {
    NEXT_WAIT.fetch_add(1, Ordering::Relaxed)
}

/// The turn a call says for its window takes effect as it ends, done or
/// failed (ADR 0030). `set_disposition` carries its own.
async fn with_turn<F: Future<Output = Result<Answer, ControlError>>>(
    name: &str,
    (display, window): (i64, Option<i64>),
    turn: ValidatedTurn,
    control: &Control,
    cancel: &CancellationToken,
    work: F,
) -> Result<Output, ControlError> {
    let outcome = work.await;
    if !cancel.is_cancelled()
        && (turn.turn.is_some() || (turn.purpose.is_some() && name != "place_window"))
    {
        let placed = match &outcome {
            Ok((Output::Object(out), _)) => out
                .get("windowId")
                .or_else(|| out.get("window")?.get("windowId"))
                .and_then(Value::as_i64),
            _ => None,
        };
        let window = window.or(placed);
        // place_window by app name that placed nothing names no window.
        if window.is_some() || name == "computer" {
            let req = SetDispositionRequest {
                display_id: display,
                window_id: window,
                disposition: None,
                turn: turn.turn.map(|t| t.as_ref().to_string()),
                purpose: turn.purpose,
                in_seconds: turn.in_seconds,
                at_step_end: turn.at_step_end.then_some(true),
            };
            control
                .call_cancellable(ControlMethod::SetDisposition, &req, cancel)
                .await
                .ok();
        }
    }
    if cancel.is_cancelled() {
        if let Some(window) = window {
            control.invalidate_window_trees(display, window);
        }
        return Err(ControlError::cancelled());
    }
    let (mut output, pending) = outcome?;
    if let Some(pending) = pending {
        pending.finish(control, &mut output);
    }
    Ok(output)
}

/// Privacy-safe static label for structured logs so arbitrary unknown tool
/// names supplied by an MCP client never enter logs.
pub(crate) fn log_label(name: &str) -> &'static str {
    match name {
        "computer" => "computer",
        "place_window" => "place_window",
        "get_window_state" => "get_window_state",
        "wait_for_change" => "wait_for_change",
        "act_on_element" => "act_on_element",
        "get_diagnostics" => "get_diagnostics",
        "report_issue" => "report_issue",
        "create_display" => "create_display",
        "use_display" => "use_display",
        "record_display" => "record_display",
        "end_display" => "end_display",
        "wait_for_control" => "wait_for_control",
        "request_help" => "request_help",
        "request_control" => "request_control",
        "window_access" => "window_access",
        "list_windows" => "list_windows",
        "app_notes" => "app_notes",
        "set_disposition" => "set_disposition",
        "launch_app" => "launch_app",
        "input_queue" => "input_queue",
        _ => "unknown",
    }
}

pub(crate) async fn run(
    name: &str,
    args: &Object,
    session: &Session,
    control: &Control,
    cancel: CancellationToken,
) -> Result<Output, ControlError> {
    let call = answer(name, args, session, control, cancel.clone());
    control
        .with_pictures(&session.key, call, |answer| {
            answer.as_ref().is_ok_and(Output::has_image) && !cancel.is_cancelled()
        })
        .await
}

async fn answer(
    name: &str,
    args: &Object,
    session: &Session,
    control: &Control,
    cancel: CancellationToken,
) -> Result<Output, ControlError> {
    Box::pin(async move {
        if cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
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
                let finish = p.finish.take();
                let mut output = with_turn(
                    name,
                    (d, None),
                    turn,
                    control,
                    &cancel,
                    computer::computer(p, purpose, control, &cancel),
                )
                .await?;
                if let Some(disposition) = finish {
                    displays::finish(d, disposition, &mut output, control, &cancel).await;
                }
                Ok(output)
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
                    &cancel,
                    windows::place_window(p, purpose, session, control, &cancel),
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
                    &cancel,
                    elements::get_window_state(p, session, control, &cancel),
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
                    &cancel,
                    elements::wait_for_change(p, control, &cancel),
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
                    &cancel,
                    elements::act_on_element(p, purpose, control, &cancel),
                )
                .await
            }
            "get_diagnostics" => {
                let _: EmptyParams = decode(args)?;
                queue::get_diagnostics(&cancel).await
            }
            "create_display" => displays::create_display(decode(args)?, session, control, &cancel).await,
            "use_display" => displays::use_display(decode(args)?, session, control, &cancel).await,
            "record_display" => displays::record_display(decode(args)?, control, &cancel).await,
            "end_display" => displays::end_display(decode(args)?, control, &cancel).await,
            "wait_for_control" => takeover::wait(decode(args)?, control, &cancel).await,
            "request_help" => takeover::request_help(decode(args)?, control, &cancel).await,
            "request_control" => takeover::request_control(decode(args)?, control, &cancel).await,
            "window_access" => windows::window_access(decode(args)?, control, &cancel).await,
            "list_windows" => windows::list_windows(decode(args)?, control, &cancel).await,
            "app_notes" => queue::app_notes(decode(args)?, session, control, &cancel).await,
            "set_disposition" => windows::set_disposition(decode(args)?, control, &cancel).await,
            "launch_app" => windows::launch_app(decode(args)?, session, control, &cancel).await,
            "input_queue" => queue::input_queue(decode(args)?, control, &cancel).await,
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
mod log_label_tests {
    use super::*;

    #[test]
    fn log_label_covers_every_declared_tool_and_redacts_unknown_names() {
        for def in definitions() {
            let name = def["name"].as_str().expect("tool name");
            assert_eq!(log_label(name), name);
        }
        assert_eq!(log_label("arbitrary_secret_tool_name"), "unknown");
    }
}

#[cfg(test)]
pub(crate) mod tests;
