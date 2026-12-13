use super::args::{Args, parse_expect_seconds, parse_purpose};
use super::{Cancelled, Output};
use crate::control::{self, Control, ControlError, Object};
use crate::session::Session;
use serde_json::{Value, json};

pub(super) async fn get_diagnostics() -> Output {
    Output::Object(diagnostics().await)
}

async fn diagnostics() -> Value {
    crate::diagnostics::collect(
        crate::diagnostics::Collector::Mcp,
        env!("CARGO_PKG_VERSION"),
    )
    .await
    .to_json()
}

pub(crate) async fn report_issue(
    args: &Object,
    session: &Session,
    control: &Control,
    client: crate::report::ClientInfo,
    pipe: Value,
    cancelled: Cancelled,
) -> Result<Value, ControlError> {
    let (github, sender) = (crate::report::GitHub::new(), crate::report::sender());
    let mut diagnostics = diagnostics().await;
    diagnostics["pipe"] = pipe;
    let run = crate::report::run(
        args,
        session,
        control,
        client,
        diagnostics,
        &github,
        sender.as_ref(),
        cancelled,
    );
    control::SESSION_KEY.scope(session.key.clone(), run).await
}

pub(super) async fn input_queue(a: &Args<'_>, control: &Control) -> Result<Output, ControlError> {
    let action = a
        .one_of(
            "action",
            &["request", "wait", "status", "withdraw", "defer", "done"],
        )?
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let request_id = a.int("request_id")?;
    if request_id.is_some_and(|id| id < 1) {
        return Err(ControlError::invalid("request_id must be positive"));
    }
    // The app checks the same rule, before anything changes.
    agent_screen_model::input_queue::Action::parse(&action, request_id.map(i64::cast_unsigned))
        .map_err(ControlError::invalid)?;
    let operation = a.string("operation")?;
    let reason = a.string("reason")?;
    let after = a.string("after")?;
    let purpose = parse_purpose(a)?;
    let expect_seconds = parse_expect_seconds(a)?;
    if action == "request"
        && (operation
            .as_ref()
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 2048)
            || reason
                .as_ref()
                .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 300))
    {
        return Err(ControlError::invalid(
            "request needs operation (1..2048 characters) and reason (1..300 characters)",
        ));
    }
    if action == "defer"
        && after
            .as_ref()
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 80)
    {
        return Err(ControlError::invalid(
            "defer needs after (1..80 characters, a peer label from queue)",
        ));
    }
    let timeout = a.number("timeout_seconds")?.unwrap_or(60.0);
    if !(0.0..=60.0).contains(&timeout) {
        return Err(ControlError::invalid(
            "timeout_seconds must be between 0 and 60",
        ));
    }
    let mut params = json!({
        "displayId": a.require_int("display_id")?,
        "action": action,
        "requestId": request_id,
        "operation": operation,
        "reason": reason,
        "timeout": timeout,
    });
    if let Some(after) = after {
        params["after"] = json!(after);
    }
    if let Some(purpose) = purpose {
        params["purpose"] = json!(purpose);
    }
    if let Some(expect_seconds) = expect_seconds {
        params["expectSeconds"] = json!(expect_seconds);
    }
    let result = control.call("inputQueue", params).await?;
    Ok(Output::Object(Value::Object(result)))
}

// MARK: App Notes (ADR 0037)

/// The reply's App Note, when `session` hasn't been shown it yet, marking
/// it shown.
pub(super) fn unseen_note(
    note: Option<&Value>,
    session: &Session,
    control: &Control,
) -> Option<Value> {
    let note = note?;
    let bundle = note.get("bundleId")?.as_str()?;
    let text = note.get("note")?.as_str().filter(|t| !t.is_empty())?;
    control
        .notes_seen()
        .first(&session.key, bundle, text)
        .then(|| json!({ "bundleId": bundle, "source": note.get("source"), "note": text }))
}

/// A window answer's app, and its App Note the first time this session
/// meets the app.
pub(super) fn add_app_note(out: &mut Value, reply: &Object, session: &Session, control: &Control) {
    if let Some(bundle) = reply.get("bundleId").filter(|b| b.is_string()) {
        out["bundleId"] = bundle.clone();
    }
    if let Some(note) = unseen_note(reply.get("appNote"), session, control) {
        out["appNote"] = note;
    }
}

/// An App Note as `get_window_state`'s first text block.
pub(super) fn note_text(note: &Value) -> String {
    let source = match note["source"].as_str() {
        Some("builtIn") => "built in",
        _ => "learned",
    };
    format!(
        "App note for {} ({source}; shown once per session, update it with app_notes):\n{}",
        note["bundleId"].as_str().unwrap_or_default(),
        note["note"].as_str().unwrap_or_default()
    )
}

pub(super) async fn app_notes(
    a: &Args<'_>,
    session: &Session,
    control: &Control,
) -> Result<Output, ControlError> {
    use agent_screen_model::app_notes as notes;
    let action = a
        .one_of(
            "action",
            &["get", "list", "set", "append", "delete", "reset"],
        )?
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    if action == "list" {
        let reply = control.call("appNotesGet", json!({})).await?;
        return Ok(Output::Object(Value::Object(reply)));
    }
    let bundle = a
        .string("bundle_id")?
        .ok_or_else(|| ControlError::invalid(format!("bundle_id is required for {action}")))?;
    let bundle = notes::bundle_id(&bundle).map_err(|e| ControlError::invalid(e.to_string()))?;
    let reply = match action.as_str() {
        "get" => {
            control
                .call("appNotesGet", json!({ "bundleId": bundle }))
                .await?
        }
        "set" | "append" => {
            // The app checks the same rules, before anything changes.
            let note = a.string("note")?.unwrap_or_default();
            notes::note_text(&note).map_err(|e| ControlError::invalid(e.to_string()))?;
            control
                .call(
                    "appNotesSet",
                    json!({ "bundleId": bundle, "note": note, "append": action == "append" }),
                )
                .await?
        }
        _ => {
            control
                .call(
                    "appNotesDelete",
                    json!({ "bundleId": bundle, "resetDefaults": action == "reset" }),
                )
                .await?
        }
    };
    // What this session read or wrote needn't show again with its window.
    let shown = reply.get("now").unwrap_or(&Value::Null);
    for note in [&Value::Object(reply.clone()), shown] {
        if let (Some(id), Some(text)) = (
            note.get("bundleId").and_then(Value::as_str),
            note.get("note").and_then(Value::as_str),
        ) {
            control.notes_seen().mark(&session.key, id, text);
        }
    }
    Ok(Output::Object(Value::Object(reply)))
}
