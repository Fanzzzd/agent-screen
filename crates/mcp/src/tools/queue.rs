use super::Output;
use super::args::{parse_expect_seconds, parse_purpose};
use super::schema::apps::{AppNotesActionParam, AppNotesParams};
use super::schema::input_queue::{InputQueueActionParam, InputQueueParams};
use crate::control::{self, Control, ControlError, Object};
use crate::protocol::{
    AppNotesDeleteRequest, AppNotesGetRequest, AppNotesSetRequest, ControlMethod, InputQueueRequest,
};
use crate::session::Session;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub(super) async fn get_diagnostics(cancel: &CancellationToken) -> Result<Output, ControlError> {
    let report = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ControlError::cancelled()),
        report = diagnostics() => report,
    };
    Ok(Output::Object(report))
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
    cancel: CancellationToken,
) -> Result<Value, ControlError> {
    let (github, sender) = (crate::report::GitHub::new(), crate::report::sender());
    let mut diagnostics = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ControlError::cancelled()),
        report = diagnostics() => report,
    };
    diagnostics["pipe"] = pipe;
    let run = crate::report::run(
        args,
        session,
        control,
        client,
        diagnostics,
        &github,
        sender.as_ref(),
        cancel,
    );
    control::SESSION_KEY.scope(session.key.clone(), run).await
}

pub(super) async fn input_queue(
    p: InputQueueParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    if p.request_id.is_some_and(|id| id < 1) {
        return Err(ControlError::invalid("request_id must be positive"));
    }
    // The app checks the same rule, before anything changes.
    agent_screen_model::input_queue::Action::parse(
        p.action.as_ref(),
        p.request_id.map(i64::cast_unsigned),
    )
    .map_err(ControlError::invalid)?;
    let purpose = parse_purpose(p.purpose.map(|v| v.0))?;
    let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
    if p.action == InputQueueActionParam::Request
        && (p
            .operation
            .as_ref()
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 2048)
            || p.reason
                .as_ref()
                .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 300))
    {
        return Err(ControlError::invalid(
            "request needs operation (1..2048 characters) and reason (1..300 characters)",
        ));
    }
    if p.action == InputQueueActionParam::Defer
        && p.after
            .as_ref()
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 80)
    {
        return Err(ControlError::invalid(
            "defer needs after (1..80 characters, a peer label from queue)",
        ));
    }
    let timeout = p.timeout_seconds.unwrap_or(60.0);
    if !(0.0..=60.0).contains(&timeout) {
        return Err(ControlError::invalid(
            "timeout_seconds must be between 0 and 60",
        ));
    }
    let request = InputQueueRequest {
        display_id: p.display_id.0,
        action: p.action.as_ref().to_string(),
        request_id: p.request_id,
        operation: p.operation,
        reason: p.reason,
        timeout,
        after: p.after,
        purpose,
        expect_seconds,
    };
    let result = match p.action {
        InputQueueActionParam::Request
        | InputQueueActionParam::Wait
        | InputQueueActionParam::Withdraw => {
            control
                .call_cancellable_wait(ControlMethod::InputQueue, &request, cancel)
                .await?
        }
        InputQueueActionParam::Status
        | InputQueueActionParam::Done
        | InputQueueActionParam::Defer => {
            control
                .call_cancellable(ControlMethod::InputQueue, &request, cancel)
                .await?
        }
    };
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
    p: AppNotesParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    use agent_screen_model::app_notes as notes;
    if p.action == AppNotesActionParam::List {
        let reply = control
            .call_cancellable(
                ControlMethod::AppNotesGet,
                &AppNotesGetRequest::default(),
                cancel,
            )
            .await?;
        return Ok(Output::Object(Value::Object(reply)));
    }
    let bundle = p.bundle_id.ok_or_else(|| {
        ControlError::invalid(format!("bundle_id is required for {}", p.action.as_ref()))
    })?;
    let bundle = notes::bundle_id(&bundle).map_err(|e| ControlError::invalid(e.to_string()))?;
    let reply = match p.action {
        AppNotesActionParam::Get => {
            control
                .call_cancellable(
                    ControlMethod::AppNotesGet,
                    &AppNotesGetRequest {
                        bundle_id: Some(bundle),
                    },
                    cancel,
                )
                .await?
        }
        AppNotesActionParam::Set | AppNotesActionParam::Append => {
            // The app checks the same rules, before anything changes.
            let note = p.note.unwrap_or_default();
            notes::note_text(&note).map_err(|e| ControlError::invalid(e.to_string()))?;
            control
                .call_cancellable(
                    ControlMethod::AppNotesSet,
                    &AppNotesSetRequest {
                        bundle_id: bundle,
                        note,
                        append: p.action == AppNotesActionParam::Append,
                    },
                    cancel,
                )
                .await?
        }
        AppNotesActionParam::Delete | AppNotesActionParam::Reset => {
            control
                .call_cancellable(
                    ControlMethod::AppNotesDelete,
                    &AppNotesDeleteRequest {
                        bundle_id: bundle,
                        reset_defaults: p.action == AppNotesActionParam::Reset,
                    },
                    cancel,
                )
                .await?
        }
        AppNotesActionParam::List => unreachable!("handled above"),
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
