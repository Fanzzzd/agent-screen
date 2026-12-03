//! Control socket handlers for connected phone screens (`listPhones`,
//! `connectPhone`, `disconnectPhone`, `phoneAction`, `phoneUiTree`,
//! `phoneActOnElement`, `phoneControl`).

use super::agent::Args;
use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::model::Owner;
use crate::phone::{self, ActionKind, ActionRequest};
use agent_screen_model::phone::{
    AccessDecision, PhoneInfo, PhonePlatform, ScrollDirection, decide_access,
};
use base64::Engine;
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

fn push_frame_to_ui(phone_id: String, png: Vec<u8>, cx: &mut AsyncApp) {
    cx.update(|cx| {
        if let Some(streams) = phone::stream::global() {
            streams.update(cx, |s, cx| s.push_png(phone_id, png, cx));
        }
    });
}

fn session_key(core: &Entity<Core>, connection: u64, p: &Args<'_>, cx: &mut AsyncApp) -> String {
    if let Some(key) = p.string("sessionKey").filter(|s| !s.is_empty()) {
        return key;
    }
    core.read_with(cx, |c, _| {
        c.sessions
            .get(&connection)
            .cloned()
            .unwrap_or_else(|| format!("conn-{connection}"))
    })
}

fn require_owned_phone(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    check_takeover: bool,
    cx: &mut AsyncApp,
) -> Result<PhoneInfo, ControlError> {
    let phone_id = p
        .string("phoneId")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("phoneId is required"))?;
    let caller_key = session_key(core, connection, p, cx);
    core.read_with(cx, |c, _| {
        let Some(phone) = c.phones.get(&phone_id) else {
            return Err(ControlError::not_found(format!(
                "phone '{phone_id}' is not connected; call list_phones first"
            )));
        };
        let Some(owner) = &phone.owner else {
            return Err(ControlError::invalid(format!(
                "phone '{phone_id}' is not attached to your session; call connect_phone first"
            )));
        };
        if owner.session_key != caller_key && owner.connection != connection {
            return Err(ControlError::invalid(format!(
                "phone '{phone_id}' is controlled by another session ({})",
                owner.client
            )));
        }
        if check_takeover && phone.takeover {
            return Err(ControlError::takeover(format!(
                "The user took over '{}' in the Viewer. Wait with phone_control(action: \"wait_for_control\") or ask them to hand it back.",
                phone.info.name
            )));
        }
        if !phone.info.available {
            return Err(ControlError::failed(
                phone
                    .info
                    .status_note
                    .clone()
                    .unwrap_or_else(|| format!("phone '{}' is not ready", phone.info.name)),
            ));
        }
        Ok(phone.info.clone())
    })
}

/// Discover all connected phones across Android (ADB), iPhone USB (WDA),
/// iPhone Mirroring, and iOS Simulators.
pub(super) async fn list_phones(
    core: &Entity<Core>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let discovered = off(cx, phone::discover_all).await;
    let phones_json: Vec<Value> = core.update(cx, |c, cx| {
        c.sync_phones(discovered, cx);
        c.phones
            .ordered()
            .into_iter()
            .map(|p| p.to_json())
            .collect()
    });
    Ok(json!({
        "phones": phones_json,
        "autonomyMode": crate::autonomy::mode().as_str(),
    }))
}

/// Attach the calling Agent Session to a connected phone, honoring Autonomy
/// Mode, Kept phones, and ownership rules.
pub(super) async fn connect_phone(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("connection closed"));
    }

    // Refresh discovery so newly plugged-in or booted devices are seen immediately.
    let discovered = off(cx, phone::discover_all).await;
    core.update(cx, |c, cx| {
        c.sync_phones(discovered, cx);
    });

    let requested_id = p.string("phoneId").filter(|s| !s.is_empty());
    let platform_filter = match p.string("platform").filter(|s| !s.is_empty()) {
        Some(raw) => Some(PhonePlatform::parse(&raw).ok_or_else(|| {
            ControlError::invalid(format!(
                "unknown platform '{raw}'; expected android, ios_usb, iphone_mirroring, or ios_simulator"
            ))
        })?),
        None => None,
    };

    let caller_key = session_key(core, connection, p, cx);
    let client = p
        .string("client")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Agent".into());
    let title = p
        .string("title")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Phone".into());
    let user_instruction = p
        .string("userInstruction")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let reason = p
        .string("reason")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let timeout_secs = p.number("timeoutSeconds").unwrap_or(60.0).clamp(5.0, 300.0);

    // Resolve target phone.
    let target: PhoneInfo = core.read_with(cx, |c, _| {
        if let Some(id) = &requested_id {
            return c
                .phones
                .get(id)
                .map(|p| p.info.clone())
                .ok_or_else(|| {
                    ControlError::not_found(format!(
                        "no connected phone with id '{id}'; call list_phones to see connected devices"
                    ))
                });
        }
        let candidates: Vec<&agent_screen_model::phone::PhoneSession> = c
            .phones
            .ordered()
            .into_iter()
            .filter(|p| platform_filter.is_none_or(|f| p.info.platform == f))
            .collect();
        if candidates.is_empty() {
            return Err(ControlError::not_found(
                "no connected phone found; plug in an Android/iOS device, open iPhone Mirroring, or boot an iOS Simulator",
            ));
        }
        // Prefer an already-owned phone of this session, else sole available candidate.
        if let Some(mine) = candidates.iter().find(|p| {
            p.owner
                .as_ref()
                .is_some_and(|o| o.session_key == caller_key || o.connection == connection)
        }) {
            return Ok(mine.info.clone());
        }
        let available: Vec<_> = candidates.iter().filter(|p| p.info.available).collect();
        if available.len() == 1 {
            return Ok(available[0].info.clone());
        }
        if candidates.len() == 1 {
            return Ok(candidates[0].info.clone());
        }
        let ids: Vec<String> = candidates
            .iter()
            .map(|p| format!("{} ({})", p.info.id, p.info.name))
            .collect();
        Err(ControlError::invalid(format!(
            "multiple phones connected: {}; pass phone_id to choose one",
            ids.join(", ")
        )))
    })?;

    if !target.available {
        return Err(ControlError::failed(
            target
                .status_note
                .clone()
                .unwrap_or_else(|| format!("phone '{}' is not ready for control", target.name)),
        ));
    }

    let owner = Owner {
        session_key: caller_key.clone(),
        client: client.clone(),
        title: title.clone(),
        connection,
    };

    // Already attached to this exact session? Reuse cleanly.
    let already_mine = core.read_with(cx, |c, _| {
        c.phones.get(&target.id).is_some_and(|p| {
            p.owner
                .as_ref()
                .is_some_and(|o| o.session_key == caller_key || o.connection == connection)
        })
    });

    if !already_mine {
        let (kept, held_by_other) = core.read_with(cx, |c, _| {
            let kept = c.phones.kept.contains(&target.id);
            let held = c
                .phones
                .get(&target.id)
                .and_then(|p| p.owner.as_ref())
                .filter(|o| o.session_key != caller_key && o.connection != connection)
                .map(|o| o.client.clone());
            (kept, held)
        });
        let mode = crate::autonomy::mode();
        let at_rest = off(cx, || crate::mac::activity::hands().at_rest().is_ok()).await;
        let decision = decide_access(
            mode,
            kept,
            held_by_other,
            user_instruction.is_some(),
            target.is_physical,
            at_rest,
        );

        if let AccessDecision::AskUser { kept_note, held_by } = decision {
            let (req_id, rx) = core.update(cx, |c, cx| {
                c.enqueue_phone_access(
                    target.id.clone(),
                    target.name.clone(),
                    target.platform,
                    target.is_physical,
                    owner.clone(),
                    held_by,
                    kept_note,
                    reason.clone(),
                    cx,
                )
            });

            // Wait for user approval or timeout.
            let deadline = cx
                .background_executor()
                .timer(Duration::from_secs_f64(timeout_secs));
            let allowed = futures::select! {
                ans = rx.fuse() => ans.unwrap_or(false),
                _ = deadline.fuse() => {
                    core.update(cx, |c, cx| c.cancel_phone_access(req_id, cx));
                    return Err(ControlError::failed(format!(
                        "timed out waiting for user approval to control '{}' in Agent Screen's menu bar card",
                        target.name
                    )));
                }
            };
            if !allowed {
                return Err(ControlError::failed(format!(
                    "the user declined agent control of '{}'",
                    target.name
                )));
            }
        }
    }

    // Attach owner.
    let attach_res = core.update(cx, |c, cx| {
        if c.closed.contains(&connection) {
            return Err("connection closed");
        }
        let r = c.phones.attach(&target.id, owner, user_instruction.clone());
        cx.notify();
        r
    });
    if let Err(err) = attach_res {
        return Err(ControlError::failed(err));
    }

    // Capture an initial screenshot so the agent immediately sees the screen
    // and Peek/Viewer immediately have a live frame.
    let target_clone = target.clone();
    let shot_res = off(cx, move || phone::capture(&target_clone)).await;
    let mut out = match shot_res {
        Ok(shot) => {
            core.update(cx, |c, cx| {
                c.phones
                    .update_screen_size(&target.id, (shot.width, shot.height));
                cx.notify();
            });
            let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png);
            push_frame_to_ui(target.id.clone(), shot.png, cx);
            json!({
                "image": b64,
                "mimeType": "image/png",
                "width": shot.width,
                "height": shot.height,
            })
        }
        Err(err) => json!({
            "screenshotError": err,
        }),
    };

    let phone_json = core.read_with(cx, |c, _| {
        c.phones
            .get(&target.id)
            .map(|p| p.to_json())
            .unwrap_or(Value::Null)
    });
    out["phone"] = phone_json;
    out["autonomyMode"] = json!(crate::autonomy::mode().as_str());
    out["reused"] = json!(already_mine);
    Ok(out)
}

/// Detach a connected phone owned by this session.
pub(super) async fn disconnect_phone(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let info = require_owned_phone(core, connection, p, false, cx)?;
    let detached = core.update(cx, |c, cx| c.disconnect_phone(&info.id, false, cx));
    Ok(json!({
        "phoneId": info.id,
        "disconnected": detached,
    }))
}

fn parse_pair(v: Option<&Value>) -> Option<(f64, f64)> {
    let arr = v?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    Some((arr[0].as_f64()?, arr[1].as_f64()?))
}

/// Execute a touch, swipe, scroll, typing, key, app-lifecycle, or screenshot
/// action on an attached phone.
pub(super) async fn phone_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let raw_action = p
        .string("action")
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let kind = ActionKind::parse(&raw_action).ok_or_else(|| {
        ControlError::invalid(format!(
            "unknown phone action '{raw_action}'; expected screenshot, tap, double_tap, long_press, swipe, scroll, type, key, launch_app, terminate_app, open_url, list_apps, or wait"
        ))
    })?;

    let info = require_owned_phone(core, connection, p, !kind.is_read_only(), cx)?;

    let coordinate = parse_pair(p.0.get("coordinate")).or_else(|| p.number("x").zip(p.number("y")));
    let start_coordinate =
        parse_pair(p.0.get("startCoordinate")).or_else(|| p.number("fromX").zip(p.number("fromY")));
    let scroll_direction = match p.string("scrollDirection") {
        Some(raw) => Some(ScrollDirection::parse(&raw).ok_or_else(|| {
            ControlError::invalid(format!(
                "unknown scroll_direction '{raw}'; expected up, down, left, or right"
            ))
        })?),
        None => None,
    };

    let req = ActionRequest {
        kind,
        coordinate,
        start_coordinate,
        duration_ms: p.int("durationMs").map(|v| v.max(0) as u64),
        scroll_direction,
        scroll_amount: p.int("scrollAmount").map(|v| v.clamp(1, 20) as u32),
        text: p.string("text"),
        key: p.string("key"),
        app: p.string("app"),
        url: p.string("url"),
        screenshot: p.bool("screenshot").unwrap_or(true),
    };

    // Note pointer position for Viewer overlay before/during action.
    if let Some((x, y)) = req.coordinate
        && matches!(
            req.kind,
            ActionKind::Tap | ActionKind::DoubleTap | ActionKind::LongPress | ActionKind::Swipe
        )
    {
        core.update(cx, |c, cx| {
            c.phones.note_pointer(&info.id, x, y, true);
            cx.notify();
        });
    }

    let info_clone = info.clone();
    let req_clone = req.clone();
    let result = off(cx, move || phone::perform(&info_clone, &req_clone))
        .await
        .map_err(ControlError::failed)?;

    let mut out = json!({
        "phoneId": info.id,
        "action": raw_action,
    });
    if let Some(note) = result.note {
        out["note"] = json!(note);
    }
    if let Some(apps) = result.apps {
        out["apps"] = json!(apps);
    }
    if let Some(shot) = result.shot {
        core.update(cx, |c, cx| {
            c.phones
                .update_screen_size(&info.id, (shot.width, shot.height));
            cx.notify();
        });
        let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png);
        push_frame_to_ui(info.id.clone(), shot.png, cx);
        out["image"] = json!(b64);
        out["mimeType"] = json!("image/png");
        out["width"] = json!(shot.width);
        out["height"] = json!(shot.height);
    }
    Ok(out)
}

/// Inspect the current UI accessibility tree of an attached phone and cache it
/// for `phoneActOnElement`.
pub(super) async fn phone_ui_tree(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let info = require_owned_phone(core, connection, p, false, cx)?;
    let root = p.int("root").and_then(|v| (v >= 0).then_some(v as usize));
    let max_depth = p
        .int("maxDepth")
        .and_then(|v| (v >= 0).then_some(v as usize));
    let include_image = p.bool("image").unwrap_or(false);

    let info_for_tree = info.clone();
    let tree = off(cx, move || phone::ui_tree(&info_for_tree))
        .await
        .map_err(ControlError::failed)?;
    let formatted = tree
        .format(root, max_depth, 400)
        .map_err(ControlError::invalid)?;
    let total = tree.total_numbered;

    core.update(cx, |c, _| {
        c.phone_trees.insert(info.id.clone(), tree);
    });

    let mut out = json!({
        "phoneId": info.id,
        "platform": info.platform.as_str(),
        "totalElements": total,
        "tree": formatted,
    });

    if include_image {
        let info_for_shot = info.clone();
        if let Ok(shot) = off(cx, move || phone::capture(&info_for_shot)).await {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png);
            push_frame_to_ui(info.id.clone(), shot.png, cx);
            out["image"] = json!(b64);
            out["mimeType"] = json!("image/png");
            out["width"] = json!(shot.width);
            out["height"] = json!(shot.height);
        }
    }
    Ok(out)
}

/// Act on a numbered element from the latest `phone_ui_tree` (`tap`,
/// `double_tap`, `long_press`, `set_text`, or `read_text`).
pub(super) async fn phone_act_on_element(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let element_num = p
        .int("element")
        .and_then(|v| (v >= 1).then_some(v as usize))
        .ok_or_else(|| {
            ControlError::invalid("element (positive integer from phone_ui_tree) is required")
        })?;
    let action = p.string("action").unwrap_or_else(|| "tap".into());
    let read_only = action == "read_text";
    let info = require_owned_phone(core, connection, p, !read_only, cx)?;

    let (center, label, value) = core.read_with(cx, |c, _| {
        let tree = c.phone_trees.get(&info.id).ok_or_else(|| {
            ControlError::invalid("no cached UI tree for this phone; call phone_ui_tree first")
        })?;
        let node = tree.find(element_num).ok_or_else(|| {
            ControlError::not_found(format!(
                "element [{element_num}] not found in the last UI tree; call phone_ui_tree to refresh"
            ))
        })?;
        Ok::<_, ControlError>((
            node.center(),
            node.label.clone(),
            node.value.clone(),
        ))
    })?;

    if read_only {
        return Ok(json!({
            "phoneId": info.id,
            "element": element_num,
            "label": label,
            "value": value,
            "center": [center.0, center.1],
        }));
    }

    let text = p.string("text");
    let duration_ms = p.int("durationMs").map(|v| v.max(200) as u64);
    let want_shot = p.bool("screenshot").unwrap_or(true);

    core.update(cx, |c, cx| {
        c.phones.note_pointer(&info.id, center.0, center.1, true);
        cx.notify();
    });

    let info_clone = info.clone();
    let action_clone = action.clone();
    let output = off(cx, move || -> Result<phone::ActionOutput, String> {
        match action_clone.as_str() {
            "tap" | "press" | "click" => phone::perform(
                &info_clone,
                &ActionRequest {
                    kind: ActionKind::Tap,
                    coordinate: Some(center),
                    start_coordinate: None,
                    duration_ms: None,
                    scroll_direction: None,
                    scroll_amount: None,
                    text: None,
                    key: None,
                    app: None,
                    url: None,
                    screenshot: want_shot,
                },
            ),
            "double_tap" => phone::perform(
                &info_clone,
                &ActionRequest {
                    kind: ActionKind::DoubleTap,
                    coordinate: Some(center),
                    start_coordinate: None,
                    duration_ms: None,
                    scroll_direction: None,
                    scroll_amount: None,
                    text: None,
                    key: None,
                    app: None,
                    url: None,
                    screenshot: want_shot,
                },
            ),
            "long_press" => phone::perform(
                &info_clone,
                &ActionRequest {
                    kind: ActionKind::LongPress,
                    coordinate: Some(center),
                    start_coordinate: None,
                    duration_ms,
                    scroll_direction: None,
                    scroll_amount: None,
                    text: None,
                    key: None,
                    app: None,
                    url: None,
                    screenshot: want_shot,
                },
            ),
            "set_text" | "type" | "insert_text" => {
                let text = text.ok_or("text is required for set_text")?;
                // Focus the element first, then type into it.
                phone::perform(
                    &info_clone,
                    &ActionRequest {
                        kind: ActionKind::Tap,
                        coordinate: Some(center),
                        start_coordinate: None,
                        duration_ms: None,
                        scroll_direction: None,
                        scroll_amount: None,
                        text: None,
                        key: None,
                        app: None,
                        url: None,
                        screenshot: false,
                    },
                )?;
                std::thread::sleep(Duration::from_millis(200));
                phone::perform(
                    &info_clone,
                    &ActionRequest {
                        kind: ActionKind::Type,
                        coordinate: None,
                        start_coordinate: None,
                        duration_ms: None,
                        scroll_direction: None,
                        scroll_amount: None,
                        text: Some(text),
                        key: None,
                        app: None,
                        url: None,
                        screenshot: want_shot,
                    },
                )
            }
            other => Err(format!(
                "unknown element action '{other}'; expected tap, double_tap, long_press, set_text, or read_text"
            )),
        }
    })
    .await
    .map_err(ControlError::failed)?;

    let mut out = json!({
        "phoneId": info.id,
        "element": element_num,
        "action": action,
        "center": [center.0, center.1],
    });
    if let Some(note) = output.note {
        out["note"] = json!(note);
    }
    if let Some(shot) = output.shot {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png);
        push_frame_to_ui(info.id.clone(), shot.png, cx);
        out["image"] = json!(b64);
        out["mimeType"] = json!("image/png");
        out["width"] = json!(shot.width);
        out["height"] = json!(shot.height);
    }
    Ok(out)
}

/// Takeover & Help Request coordination on a connected phone.
pub(super) async fn phone_control(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let info = require_owned_phone(core, connection, p, false, cx)?;
    let action = p
        .string("action")
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let timeout_secs = p
        .number("timeoutSeconds")
        .unwrap_or(100.0)
        .clamp(1.0, 600.0);

    match action.as_str() {
        "wait_for_control" => {
            let (in_takeover, has_help) = core.read_with(cx, |c, _| {
                c.phones
                    .get(&info.id)
                    .map(|p| (p.takeover, p.help_reason.is_some()))
                    .unwrap_or((false, false))
            });
            if !in_takeover && !has_help {
                return Ok(json!({
                    "phoneId": info.id,
                    "control": "agent",
                    "note": "You already have control of this phone.",
                }));
            }
            let rx = core.update(cx, |c, _| c.wait_for_phone_control(info.id.clone()));
            let deadline = cx
                .background_executor()
                .timer(Duration::from_secs_f64(timeout_secs));
            futures::select! {
                ev = rx.fuse() => {
                    let ev = ev.unwrap_or_else(|_| json!({ "event": "disconnected" }));
                    let kind = ev.get("event").and_then(Value::as_str).unwrap_or("handedBack");
                    let control = match kind {
                        "handedBack" | "replied" => "agent",
                        _ => "none",
                    };
                    let mut out = json!({
                        "phoneId": info.id,
                        "control": control,
                        "event": kind,
                    });
                    if let Some(text) = ev.get("text") {
                        out["reply"] = text.clone();
                    }
                    Ok(out)
                }
                _ = deadline.fuse() => Ok(json!({
                    "phoneId": info.id,
                    "control": "user",
                    "event": "timedOut",
                    "note": "The user still has control of the phone. Call phone_control(action: \"wait_for_control\") again to keep waiting.",
                }))
            }
        }
        "request_control" => {
            // If the user explicitly told the agent in chat to resume, hand control back immediately.
            if let Some(words) = p
                .string("userInstruction")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                core.update(cx, |c, cx| {
                    c.hand_back_phone(&info.id, cx);
                    if let Some(phone) = c.phones.get_mut(&info.id) {
                        phone.user_instruction = Some(words);
                    }
                });
                return Ok(json!({
                    "phoneId": info.id,
                    "control": "agent",
                    "answeredIn": "chat",
                    "note": "Takeover ended based on the user's instruction in chat. Take a screenshot before continuing.",
                }));
            }
            let reason = p
                .string("reason")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Ready to continue operating the phone".into());
            let requested = core.update(cx, |c, cx| {
                let ok = c.phones.request_control(&info.id, reason);
                if ok {
                    cx.notify();
                }
                ok
            });
            if !requested {
                return Ok(json!({
                    "phoneId": info.id,
                    "control": "agent",
                    "note": "You already have control of this phone.",
                }));
            }
            let rx = core.update(cx, |c, _| c.wait_for_phone_control(info.id.clone()));
            let deadline = cx
                .background_executor()
                .timer(Duration::from_secs_f64(timeout_secs));
            futures::select! {
                ev = rx.fuse() => {
                    let ev = ev.unwrap_or_else(|_| json!({ "event": "disconnected" }));
                    let kind = ev.get("event").and_then(Value::as_str).unwrap_or("handedBack");
                    Ok(json!({
                        "phoneId": info.id,
                        "control": if kind == "handedBack" { "agent" } else { "none" },
                        "event": kind,
                    }))
                }
                _ = deadline.fuse() => Ok(json!({
                    "phoneId": info.id,
                    "control": "user",
                    "event": "timedOut",
                    "note": "The user has not handed the phone back yet.",
                }))
            }
        }
        "request_help" => {
            let reason = p
                .string("reason")
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("reason is required for request_help"))?;
            let steps: Vec<String> =
                p.0.get("steps")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
            core.update(cx, |c, cx| {
                c.phones.request_help(&info.id, reason, steps);
                c.phones.begin_takeover(&info.id);
                cx.notify();
            });
            let rx = core.update(cx, |c, _| c.wait_for_phone_control(info.id.clone()));
            let deadline = cx
                .background_executor()
                .timer(Duration::from_secs_f64(timeout_secs));
            futures::select! {
                ev = rx.fuse() => {
                    let ev = ev.unwrap_or_else(|_| json!({ "event": "disconnected" }));
                    let kind = ev.get("event").and_then(Value::as_str).unwrap_or("handedBack");
                    let mut out = json!({
                        "phoneId": info.id,
                        "control": if matches!(kind, "handedBack" | "replied") { "agent" } else { "none" },
                        "event": kind,
                    });
                    if let Some(text) = ev.get("text") {
                        out["reply"] = text.clone();
                    }
                    Ok(out)
                }
                _ = deadline.fuse() => Ok(json!({
                    "phoneId": info.id,
                    "control": "user",
                    "event": "timedOut",
                    "note": "The user has not answered your help request yet. Call phone_control(action: \"wait_for_control\") to keep waiting.",
                }))
            }
        }
        other => Err(ControlError::invalid(format!(
            "unknown phone_control action '{other}'; expected wait_for_control, request_control, or request_help"
        ))),
    }
}
