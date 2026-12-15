use super::args::{parse_expect_seconds, parse_purpose, parse_user_instruction};
use super::schema::displays::{
    CreateDisplayParams, EndDisplayParams, RecordActionParam, RecordDisplayParams, UseDisplayParams,
};
use super::{Output, image};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    AdoptGroup, ControlMethod, CreateDisplayRequest, DisplayOnlyRequest, UsePhoneDisplayRequest,
    UseScreenDisplayRequest,
};
use crate::session::Session;
use serde_json::{Value, json};
use std::fmt::Write as _;

pub(super) async fn create_display(
    p: CreateDisplayParams,
    session: &Session,
    control: &Control,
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
    // The same pids flat, for an app older than ADR 0016, which
    // reads only `adopt` (ADR 0005).
    let adopt = orphans.as_ref().map(|groups| {
        groups
            .iter()
            .flat_map(|(_, pids)| pids.clone())
            .collect::<Vec<_>>()
    });
    // Its windows' Window Turns from before the restart, whenever there
    // are any (ADR 0030).
    let turns = Some(control.ledger().orphan_turns(&session.key)).filter(|t| !t.is_empty());
    let has_turns = turns.is_some();
    let reply = control
        .call(
            ControlMethod::CreateDisplay,
            &CreateDisplayRequest {
                session_key: session.key.clone(),
                client: session.client.clone(),
                title,
                width: p.width,
                height: p.height,
                new,
                adopt,
                adopt_groups: groups,
                turns,
            },
        )
        .await?;
    let reused = reply.get("reused").and_then(Value::as_bool) == Some(true);
    if let Some(id) = reply.get("displayId").and_then(Value::as_u64) {
        // Only a display made takes the orphans: after a refusal, the
        // session's next create_display still hands them on.
        if orphans.is_some() || has_turns {
            control.ledger().adopted(&session.key);
        }
        control.ledger().made_display(
            id,
            agent_screen_model::model::DisplayKind::Virtual,
            &session.key,
            reused,
        );
    }
    if let Some(error) = needs_newer_app(new, &reply) {
        return Err(error);
    }
    let mut out = json!({
        "display_id": reply.get("displayId"),
        "width": reply.get("width"),
        "height": reply.get("height"),
        "scale": reply.get("scale"),
        "reused": reply.get("reused")
    });
    if let Some(preview_url) = reply.get("preview_url").filter(|v| !v.is_null()) {
        out["preview_url"] = preview_url.clone();
    }
    if let Some(mode) = reply.get("autonomyMode") {
        out["autonomyMode"] = mode.clone();
    }
    if let Some(displays) = reply.get("displays").and_then(Value::as_array) {
        out["displays"] = json!(
            displays
                .iter()
                .map(|d| json!({ "display_id": d.get("displayId"), "label": d.get("label") }))
                .collect::<Vec<_>>()
        );
    }
    if let Some(note) = reply.get("note") {
        out["note"] = note.clone();
    } else if orphans.is_some() {
        out["note"] = json!(RESTARTED);
    }
    Ok(Output::Object(out))
}

pub(super) async fn use_display(
    p: UseDisplayParams,
    session: &Session,
    control: &Control,
) -> Result<Output, ControlError> {
    if p.screen.is_some() && p.screen_id.is_some() {
        return Err(ControlError::invalid(
            "pass either screen or screen_id, not both",
        ));
    }
    let title = p.title.clone().unwrap_or_else(|| session.folder.clone());
    let purpose = parse_purpose(p.purpose.as_ref().map(|v| v.0.clone()))?;
    let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
    if p.phone.is_some() {
        if p.screen.is_some() || p.screen_id.is_some() {
            return Err(ControlError::invalid(
                "pass phone, or screen or screen_id, not both",
            ));
        }
        return use_phone(p, session, control, title, purpose, expect_seconds).await;
    }
    let reply = control
        .call(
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
        )
        .await?;
    let reused = reply.get("reused").and_then(Value::as_bool) == Some(true);
    if let Some(id) = reply.get("displayId").and_then(Value::as_u64) {
        control.ledger().made_display(
            id,
            agent_screen_model::model::DisplayKind::User,
            &session.key,
            reused,
        );
    }
    let screens: Vec<Value> = reply
        .get("screens")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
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
                .collect()
        })
        .unwrap_or_default();
    let mut out = json!({
        "display_id": reply.get("displayId"),
        "display_kind": reply.get("displayKind").cloned().unwrap_or_else(|| json!("user")),
        "name": reply.get("name"),
        "is_main": reply.get("isMain"),
        "width": reply.get("width"),
        "height": reply.get("height"),
        "scale": reply.get("scale"),
        "reused": reply.get("reused"),
        "screens": screens,
    });
    if let Some(mode) = reply.get("autonomyMode") {
        out["autonomyMode"] = mode.clone();
    }
    if let Some(note) = reply.get("note") {
        out["note"] = note.clone();
    }
    Ok(Output::Object(out))
}

/// `use_display` with phone (ADR 0033): the phone's display handle, the
/// connected phones and a first screenshot.
async fn use_phone(
    p: UseDisplayParams,
    session: &Session,
    control: &Control,
    title: String,
    purpose: Option<String>,
    expect_seconds: Option<u64>,
) -> Result<Output, ControlError> {
    let reply = control
        .call(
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
        )
        .await?;
    let reused = reply.get("reused").and_then(Value::as_bool) == Some(true);
    if let Some(id) = reply.get("displayId").and_then(Value::as_u64) {
        control.ledger().made_display(
            id,
            agent_screen_model::model::DisplayKind::Phone,
            &session.key,
            reused,
        );
    }
    let phones: Vec<Value> = reply
        .get("phones")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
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
                    // The other entry of the same iPhone (#378), when one is.
                    if let Some(same) = p.get("samePhoneAs").filter(|v| !v.is_null()) {
                        phone["same_phone_as"] = same.clone();
                    }
                    phone
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = json!({
        "display_id": reply.get("displayId"),
        "display_kind": reply.get("displayKind").cloned().unwrap_or_else(|| json!("phone")),
        "phone_id": reply.get("phoneId"),
        "name": reply.get("name"),
        "platform": reply.get("platform"),
        "width": reply.get("width"),
        "height": reply.get("height"),
        "scale": reply.get("scale"),
        "reused": reply.get("reused"),
        "phones": phones,
    });
    for key in ["autonomyMode", "note", "screenshotError"] {
        if let Some(value) = reply.get(key) {
            out[key] = value.clone();
        }
    }
    Ok(match (reply.get("data"), reply.get("mimeType")) {
        (Some(data), Some(mime)) => Output::ObjectWithImage(out, image(data, mime)),
        _ => Output::Object(out),
    })
}

pub(super) async fn record_display(
    p: RecordDisplayParams,
    control: &Control,
) -> Result<Output, ControlError> {
    let method = match p.action {
        RecordActionParam::Start => ControlMethod::RecordStart,
        RecordActionParam::Stop => ControlMethod::RecordStop,
    };
    let reply = control
        .call(
            method,
            &DisplayOnlyRequest {
                display_id: p.display_id.0,
            },
        )
        .await?;
    Ok(Output::Object(Value::Object(reply)))
}

pub(super) async fn end_display(
    p: EndDisplayParams,
    control: &Control,
) -> Result<Output, ControlError> {
    let reply = control
        .call(
            ControlMethod::EndDisplay,
            &DisplayOnlyRequest {
                display_id: p.display_id.0,
            },
        )
        .await?;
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
    if reply.contains_key("windows") {
        end_output(reply)
    } else {
        json!({ "ended": true })
    }
}

/// What `end_display` tells the agent, from the display's windows as it
/// ended: which went back to the user and which wait for their review.
pub(super) fn end_output(list: &Object) -> Value {
    let windows = list
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let (returned, review): (Vec<Value>, Vec<Value>) = windows
        .into_iter()
        .filter(|w| w.get("offDisplay") != Some(&Value::Bool(true)))
        .partition(|w| w["origin"] == "handedOver");
    let returned: Vec<Value> = returned.iter().map(|w| w["windowId"].clone()).collect();
    let review: Vec<Value> = review
        .iter()
        .map(|w| {
            json!({
                "window_id": w["windowId"],
                "app": w.get("app").cloned().unwrap_or(Value::Null),
                "disposition": w["disposition"],
            })
        })
        .collect();
    let mut note = if review.is_empty() {
        "The display closed: none of your windows was left on it.".to_string()
    } else {
        let unset = review.iter().filter(|w| w["disposition"].is_null()).count();
        let mut note = format!(
            "The display waits for the user to review its {} window{}.",
            review.len(),
            if review.len() == 1 { "" } else { "s" }
        );
        if unset > 0 {
            let them = if unset == 1 { "it" } else { "them" };
            write!(
                note,
                " {unset} had no disposition, so the user decides {them} without your verdict."
            )
            .ok();
        }
        note
    };
    if !returned.is_empty() {
        note.push_str(" The windows the user handed over go back to them.");
    }
    json!({ "ended": true, "review": review, "returned": returned, "note": note })
}

/// `create_display`'s note after the app quit and took the session's
/// display with it.
/// `new: true` answered by an app older than ADR 0016, which ignores it
/// and reuses the session's display: say so, rather than hand the agent
/// the display it already has as if it were another.
pub(super) fn needs_newer_app(new: bool, reply: &Object) -> Option<ControlError> {
    let reused = reply.get("reused").and_then(Value::as_bool) == Some(true);
    let able = reply.get("multiDisplay").and_then(Value::as_bool) == Some(true);
    (new && reused && !able).then(|| {
        ControlError::new("failed", format!(
            "the running Agent Screen app is older than this MCP server and can't give a session a second display. Ask the user to update Agent Screen. Until then, keep using display {}",
            reply.get("displayId").and_then(Value::as_u64).unwrap_or_default()
        ))
    })
}

const RESTARTED: &str = "Agent Screen quit since your last call and restarted; your earlier display ended with it, and macOS moved its windows to the user's screen. Windows of apps you launched there are strays now: list_windows with strays: true, then place_window.";

/// What a call naming a display that ended when the app quit gets back.
pub(crate) fn ended_with_app(
    id: i64,
    kind: agent_screen_model::model::DisplayKind,
) -> ControlError {
    ControlError::new(
        "ended",
        agent_screen_model::ended::app_quit_message(id, kind),
    )
}
