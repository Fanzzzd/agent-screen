use super::args::{parse_expect_seconds, parse_purpose, parse_user_instruction};
use super::schema::apps::DispositionParam;
use super::schema::displays::{
    CreateDisplayParams, EndDisplayParams, RecordActionParam, RecordDisplayParams, UseDisplayParams,
};
use super::{Output, reply_image};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    AdoptGroup, ControlMethod, CreateDisplayRequest, DisplayOnlyRequest, FinishDisplayRequest,
    UsePhoneDisplayRequest, UseScreenDisplayRequest,
};
use crate::session::Session;
use agent_screen_model::end_transaction::TransactionSummary;
use agent_screen_model::model::DisplayKind;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub(super) async fn create_display(
    p: CreateDisplayParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let title = p.title.unwrap_or_else(|| session.folder.clone());
    let new = p.new.unwrap_or(false);
    // A display ended by the app quitting hands its apps on, so
    // their windows, now on the user's screen, are strays here.
    // Only this session's, by the display they were on, and taken
    // only once a display is made.
    let orphans = control.ledger().orphans(&session.key);
    let groups = orphans.as_ref().map(|groups| {
        groups
            .iter()
            .map(|(display, pids)| AdoptGroup {
                display: *display,
                pids: pids.clone(),
            })
            .collect::<Vec<_>>()
    });
    // Its windows' Window Turns from before the restart, whenever there
    // are any (ADR 0030).
    let turns = Some(control.ledger().orphan_turns(&session.key)).filter(|t| !t.is_empty());
    let has_turns = turns.is_some();
    let reply = control
        .call_cancellable(
            ControlMethod::CreateDisplay,
            &CreateDisplayRequest {
                session_key: session.key.clone(),
                client: session.client.clone(),
                title,
                width: p.width,
                height: p.height,
                new,
                adopt_groups: groups,
                turns,
            },
            cancel,
        )
        .await?;
    if (orphans.is_some() || has_turns) && reply.get("displayId").is_some_and(Value::is_u64) {
        control.ledger().adopted(&session.key);
    }
    let mut out = opened_display(&reply, DisplayKind::Virtual, session, control);
    if let Some(preview_url) = reply.get("preview_url").filter(|v| !v.is_null()) {
        out["preview_url"] = preview_url.clone();
    }
    if let Some(displays) = reply.get("displays").and_then(Value::as_array) {
        out["displays"] = json!(
            displays
                .iter()
                .map(|d| json!({ "display_id": d.get("displayId"), "label": d.get("label") }))
                .collect::<Vec<_>>()
        );
    }
    if !reply.contains_key("note") && orphans.is_some() {
        out["note"] = json!(RESTARTED);
    }
    Ok(Output::Object(out))
}

fn opened_display(
    reply: &Object,
    kind: DisplayKind,
    session: &Session,
    control: &Control,
) -> Value {
    if let Some(id) = reply.get("displayId").and_then(Value::as_u64) {
        let reused = reply.get("reused").and_then(Value::as_bool) == Some(true);
        control
            .ledger()
            .made_display(id, kind, &session.key, reused);
        // A new display may have the number of one that ended.
        let worked_on = control.operating(&session.key).map(|at| at.display);
        if !reused && worked_on == i64::try_from(id).ok() {
            control.operates_nowhere(&session.key);
        }
    }
    let mut out = json!({
        "display_id": reply.get("displayId"),
        "width": reply.get("width"),
        "height": reply.get("height"),
        "scale": reply.get("scale"),
        "reused": reply.get("reused")
    });
    for key in ["autonomyMode", "note"] {
        if let Some(value) = reply.get(key) {
            out[key] = value.clone();
        }
    }
    out
}

pub(super) async fn use_display(
    p: UseDisplayParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    if p.screen.is_some() && p.screen_id.is_some() {
        return Err(ControlError::invalid(
            "pass either screen or screen_id, not both",
        ));
    }
    let title = p.title.unwrap_or_else(|| session.folder.clone());
    let purpose = parse_purpose(p.purpose.map(|v| v.0))?;
    let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
    let phone = p.phone.is_some();
    let reply = if phone {
        if p.screen.is_some() || p.screen_id.is_some() {
            return Err(ControlError::invalid(
                "pass phone, or screen or screen_id, not both",
            ));
        }
        control
            .call_cancellable(
                ControlMethod::UseDisplay,
                &UsePhoneDisplayRequest {
                    session_key: session.key.clone(),
                    client: session.client.clone(),
                    title,
                    phone: p.phone,
                    user_instruction: parse_user_instruction(p.user_instruction)?,
                    reason: p.reason,
                    timeout_seconds: p.timeout_seconds,
                    purpose,
                    expect_seconds,
                },
                cancel,
            )
            .await
    } else {
        control
            .call_cancellable(
                ControlMethod::UseDisplay,
                &UseScreenDisplayRequest {
                    session_key: session.key.clone(),
                    client: session.client.clone(),
                    title,
                    screen: p.screen,
                    screen_id: p.screen_id,
                    purpose,
                    expect_seconds,
                },
                cancel,
            )
            .await
    }?;
    let kind = if phone {
        DisplayKind::Phone
    } else {
        DisplayKind::User
    };
    let mut out = opened_display(&reply, kind, session, control);
    out["display_kind"] = reply
        .get("displayKind")
        .cloned()
        .unwrap_or_else(|| json!(kind.as_str()));
    out["name"] = json!(reply.get("name"));
    if !phone {
        out["is_main"] = json!(reply.get("isMain"));
        out["screens"] = reply
            .get("screens")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|s| {
                json!({
                    "screen_id": s.get("screenId"),
                    "name": s.get("name"),
                    "is_main": s.get("isMain"),
                    "width": s.get("width"),
                    "height": s.get("height"),
                    "attached": s.get("attached"),
                })
            })
            .collect();
        return Ok(Output::Object(out));
    }
    out["phone_id"] = json!(reply.get("phoneId"));
    out["platform"] = json!(reply.get("platform"));
    if let Some(error) = reply.get("screenshotError") {
        out["screenshotError"] = error.clone();
    }
    out["phones"] = reply
        .get("phones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|p| {
            let mut phone = json!({
                "display_id": p.get("displayId"),
                "phone_id": p.get("phoneId"),
                "name": p.get("name"),
                "platform": p.get("platform"),
                "available": p.get("available"),
                "status": p.get("statusNote"),
                "attached": p.get("attached"),
            });
            if let Some(same) = p.get("samePhoneAs").filter(|v| !v.is_null()) {
                phone["same_phone_as"] = same.clone();
            }
            phone
        })
        .collect();
    Ok(match reply_image(&reply) {
        Some(img) => Output::ObjectWithImage(out, img),
        None => Output::Object(out),
    })
}

pub(super) async fn record_display(
    p: RecordDisplayParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let method = match p.action {
        RecordActionParam::Start => ControlMethod::RecordStart,
        RecordActionParam::Stop => ControlMethod::RecordStop,
    };
    let reply = control
        .call_cancellable(
            method,
            &DisplayOnlyRequest {
                display_id: p.display_id.0,
            },
            cancel,
        )
        .await?;
    Ok(Output::Object(Value::Object(reply)))
}

/// `computer`'s `finish`: the app ends the display once this session leaves
/// it alone. The action has run, so a refusal only adds to its `output`.
pub(super) async fn finish(
    display_id: i64,
    disposition: DispositionParam,
    output: &mut Output,
    control: &Control,
    cancel: &CancellationToken,
) {
    let request = FinishDisplayRequest {
        display_id,
        disposition: disposition.as_ref().to_string(),
    };
    if let Err(error) = control
        .call_cancellable(ControlMethod::FinishDisplay, &request, cancel)
        .await
        && let Output::Content(content) = output
    {
        let refused = format!(
            "finish failed, so call end_display when done: {}",
            error.message
        );
        content.insert(0, super::text(refused));
    }
}

pub(super) async fn end_display(
    p: EndDisplayParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let reply = control
        .call_cancellable(
            ControlMethod::EndDisplay,
            &DisplayOnlyRequest {
                display_id: p.display_id.0,
            },
            cancel,
        )
        .await?;
    control.invalidate_display_trees(p.display_id.0);
    Ok(Output::Object(end_reply_output(&reply)))
}

/// Format the `endDisplay` control reply for MCP callers, separating User
/// Displays (detach only, no window list) from virtual Agent Displays.
pub(super) fn end_reply_output(reply: &Object) -> Value {
    if let Some(kind @ ("user" | "phone")) = reply.get("displayKind").and_then(Value::as_str) {
        let fallback = if kind == "user" {
            "Detached from the user's screen. No window was closed or moved."
        } else {
            "Detached from the phone. Nothing on it was closed."
        };
        let note = reply
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or(fallback);
        return json!({
            "ended": true,
            "display_kind": kind,
            "note": note,
        });
    }
    match serde_json::from_value(Value::Object(reply.clone())) {
        Ok(summary) => end_output(&summary),
        // Windows and Linux say only that it ended.
        Err(_) => json!({ "ended": true }),
    }
}

/// What `end_display` tells the agent: which handovers are still returning,
/// confirmed returned, parked in transit, or failed, and which windows wait
/// for review.
fn end_output(summary: &TransactionSummary) -> Value {
    let review: Vec<Value> = summary
        .review
        .iter()
        .map(|w| json!({ "window_id": w.window_id, "app": w.app, "disposition": w.disposition }))
        .collect();
    let failed: Vec<Value> = summary
        .failed
        .iter()
        .map(|f| json!({ "window_id": f.window_id, "app": f.app, "reason": f.reason }))
        .collect();
    let mut out = json!({
        "ended": true,
        "state": summary.state,
        "review": review,
        "returning": summary.returning,
        "returned": summary.returned,
        "transit": summary.transit,
        "failed": failed,
        "note": summary.note(),
    });
    if let Some(transit_display) = summary.transit_display {
        out["transit_display_id"] = json!(transit_display);
    }
    out
}

const RESTARTED: &str = "Agent Screen quit since your last call and restarted; your earlier display ended with it, and macOS moved its windows to the user's screen. Windows of apps you launched there are strays now: list_windows with strays: true, then place_window.";

/// What a call naming a display that ended when the app quit gets back.
pub(crate) fn ended_with_app(id: i64, kind: DisplayKind) -> ControlError {
    ControlError::new(
        "ended",
        agent_screen_model::ended::app_quit_message(id, kind),
    )
}
