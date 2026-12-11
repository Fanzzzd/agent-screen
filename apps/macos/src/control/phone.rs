//! Connected Phone Screens on the control socket (ADR 0033). An agent
//! attaches with `useDisplay` and `phone`, and gets a display handle of
//! kind `phone`. The display methods agents already use (`screenshot`,
//! `click`, `drag`, `scroll`, `type`, `key`, `listWindows`,
//! `windowState`, `elementAction`, `launchApp`, `requestHelp`,
//! `requestControl`, `waitForControl`, `endDisplay`) then reach the phone
//! through [`on_display`]. Input goes to the phone over ADB, WebDriverAgent,
//! or SkyLight events posted to the mirroring or Simulator process, never
//! through the user's pointer or keyboard.

use super::agent::Args;
use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind, EndReason, Owner};
use crate::phone::{self, ActionKind, ActionOutput, ActionRequest};
use agent_screen_model::access;
use agent_screen_model::display_policy::{ControlOp, admit};
use agent_screen_model::phone::{
    AccessDecision, PhoneId, PhoneInfo, PhoneKey, PhoneRoute, ScrollDirection, decide_access,
};
use base64::Engine;
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

/// The phone's screen is its one window: `listWindows` names it with this
/// id, and `windowState` and `elementAction` take it.
const SCREEN_WINDOW: i64 = 1;

fn push_decoded_frame_to_ui(
    phone_id: String,
    pb: phone::stream::SendPixelBuffer,
    cx: &mut AsyncApp,
) {
    cx.update(|cx| {
        if let Some(streams) = phone::stream::global() {
            streams.update(cx, |s, cx| s.push_pixel_buffer(phone_id, pb, cx));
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

/// The phone display `id` names, when it is a phone handle and no real
/// display has that id.
pub(super) fn phone_for(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> Option<PhoneId> {
    if !agent_screen_model::phone::is_phone_handle(id) {
        return None;
    }
    core.read_with(cx, |c, _| {
        if c.displays.get(id).is_some() {
            return None;
        }
        c.phones.by_handle(id).cloned()
    })
}

fn ended(handle: DisplayId, reason: EndReason, own: bool) -> ControlError {
    ControlError::ended_for(
        agent_screen_model::ended::ended_message(handle, DisplayKind::Phone, reason, own),
        own,
    )
}

/// The caller's phone behind `handle`, refusing a phone another session
/// holds, one the user took over (for input), and one that isn't ready.
/// Also returns the current `attachment_id` so multi-step async operations can
/// detect a detach+reattach even by the same session.
fn owned_phone(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    handle: DisplayId,
    phone_id: &str,
    input: bool,
    cx: &mut AsyncApp,
) -> Result<(PhoneInfo, u64), ControlError> {
    let caller_key = session_key(core, connection, p, cx);
    core.read_with(cx, |c, _| {
        let own = c.phones.was_owned_by(phone_id, &caller_key, connection);
        let Some(phone) = c.phones.get(phone_id) else {
            return Err(ended(handle, EndReason::Disconnected, own));
        };
        let Some(owner) = &phone.owner else {
            let reason = if c.phones.kept.contains(phone_id) {
                EndReason::ClosedByUser
            } else {
                EndReason::Finished
            };
            return Err(ended(handle, reason, own));
        };
        if !agent_screen_model::phone::owner_matches(
            &owner.session_key,
            owner.connection,
            &caller_key,
            connection,
        ) {
            let detail = match (phone.purpose.as_deref(), phone.expect_secs) {
                (Some(p), Some(s)) => format!(" ({p}, ~{s}s)"),
                (Some(p), None) => format!(" ({p})"),
                (None, Some(s)) => format!(" (~{s}s)"),
                (None, None) => String::new(),
            };
            return Err(ControlError::invalid(format!(
                "phone {handle} is attached to another agent session ({}{detail}); call use_display with phone to ask the user for it",
                owner.client
            )));
        }
        if input && phone.takeover {
            return Err(ControlError::takeover(format!(
                "The user took over {} in the Viewer. Call wait_for_control to wait until they hand it back, or request_control to ask for it.",
                phone.info.name
            )));
        }
        Ok((phone.info.clone(), phone.attachment_id))
    })
}

/// Every connected phone with its display handle, for `useDisplay`'s
/// replies and errors. A phone seen both over USB and through iPhone
/// Mirroring lists both entries, each naming the other in `samePhoneAs`.
pub(super) fn phones_json(core: &Entity<Core>, cx: &mut AsyncApp) -> Value {
    core.update(cx, |c, _| {
        let ids: Vec<PhoneId> = c
            .phones
            .ordered()
            .into_iter()
            .map(|p| p.info.id.clone())
            .collect();
        let list: Vec<Value> = ids
            .iter()
            .filter_map(|id| {
                let handle = c.phones.handle(id);
                let phone = c.phones.get(id)?;
                let mut item = phone.to_json();
                item["displayId"] = json!(handle);
                if let Some(other) = c.phones.same_phone(id)
                    && !c.phones.is_dismissed(other)
                {
                    item["samePhoneAs"] = json!(other);
                }
                Some(item)
            })
            .collect();
        Value::Array(list)
    })
}

fn with_phones(mut error: ControlError, phones: &Value) -> ControlError {
    if let Some(list) = phones.as_array().filter(|l| !l.is_empty()) {
        let names: Vec<String> = list
            .iter()
            .map(|p| {
                format!(
                    "{} ({}, display_id {})",
                    p["name"].as_str().unwrap_or_default(),
                    p["phoneId"].as_str().unwrap_or_default(),
                    p["displayId"]
                )
            })
            .collect();
        if !error.message.contains("connected:") {
            error.message = format!("{}. Connected phones: {}", error.message, names.join(", "));
        }
    }
    error
}

/// `useDisplay` with `phone`: attach the calling Agent Session to a
/// connected phone, honoring Autonomy Mode, Kept phones and ownership
/// (ADR 0033), and answer with its display handle and a first screenshot.
pub(super) async fn use_phone(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("the connection closed"));
    }
    let selector = p.string("phone").unwrap_or_default();
    let caller_key = session_key(core, connection, p, cx);
    if let Some(key) = p.string("sessionKey").filter(|s| !s.is_empty()) {
        core.update(cx, |c, _| {
            c.sessions.insert(connection, key);
        });
    }

    // Discovery runs each time, so a phone plugged in or booted a moment
    // ago is there.
    let discovered = off(cx, phone::discover_all).await;
    core.update(cx, |c, cx| {
        c.sync_phones_with_grace(discovered, 3, cx);
    });
    let phones = phones_json(core, cx);

    let client = p
        .string("client")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Agent".into());
    let title = p
        .string("title")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Phone".into());
    // The user's words as the agent relayed them replace the confirmation
    // click (ADR 0033), checked like every other user_instruction.
    let user_instruction = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let reason = p
        .string("reason")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| purpose.clone());
    let timeout_secs = p.number("timeoutSeconds").unwrap_or(60.0).clamp(5.0, 300.0);

    let target: PhoneInfo = core
        .read_with(cx, |c, _| {
            let ordered = c.phones.ordered();
            agent_screen_model::phone::choose(&ordered, &selector, |p| {
                p.owner.as_ref().is_some_and(|o| {
                    agent_screen_model::phone::owner_matches(
                        &o.session_key,
                        o.connection,
                        &caller_key,
                        connection,
                    )
                })
            })
            .map(|p| p.info.clone())
        })
        .map_err(|message| with_phones(ControlError::not_found(message), &phones))?;

    // On iOS 27+ CoreDevice, a paired Developer Mode phone prepares lazily inside
    // `capture()` (45 s bound) so `use_display` succeeds with zero prior clicks
    // and returns `PhoneError::NeedsSetup` with the stage text if preparation fails.
    if !target.available && target.route != agent_screen_model::phone::PhoneRoute::IosCoreDevice {
        return Err(ControlError::failed(
            target
                .status_note
                .clone()
                .unwrap_or_else(|| format!("{} is not ready for control", target.name)),
        ));
    }

    let owner = Owner {
        session_key: caller_key.clone(),
        client: client.clone(),
        title: title.clone(),
        connection,
    };

    let ((handle, attachment_id), already_mine) = loop {
        let (already_mine, kept, held_by_other) = core.read_with(cx, |c, _| {
            let already_mine = c.phones.get(&target.id).is_some_and(|p| {
                p.owner.as_ref().is_some_and(|o| {
                    agent_screen_model::phone::owner_matches(
                        &o.session_key,
                        o.connection,
                        &caller_key,
                        connection,
                    )
                })
            });
            let kept = c.phones.kept.contains(&target.id);
            let held = c
                .phones
                .get(&target.id)
                .and_then(|p| p.owner.as_ref())
                .filter(|o| {
                    !agent_screen_model::phone::owner_matches(
                        &o.session_key,
                        o.connection,
                        &caller_key,
                        connection,
                    )
                })
                .map(|o| o.client.clone());
            (already_mine, kept, held)
        });

        let mut user_approved = false;
        let had_other = held_by_other.is_some();
        if !already_mine {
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

            if let (AccessDecision::Allow, Some(words)) = (&decision, &user_instruction) {
                log::info!(
                    "phone {}: {} takes it on the user's words as the agent relayed them: {words:?}",
                    target.id,
                    owner.client
                );
            }
            if let AccessDecision::AskUser { kept_note, held_by } = decision {
                let queued = core.update(cx, |c, cx| {
                    if c.phones.is_dismissed(&target.id) {
                        return None;
                    }
                    Some(c.enqueue_phone_access(
                        target.id.clone(),
                        target.name.clone(),
                        target.platform,
                        target.is_physical,
                        owner.clone(),
                        held_by,
                        kept_note,
                        reason.clone(),
                        cx,
                    ))
                });
                let Some((req_id, rx)) = queued else {
                    return Err(ControlError::not_found(format!(
                        "{} was removed from Agent Screen",
                        target.name
                    )));
                };
                let deadline = cx
                    .background_executor()
                    .timer(Duration::from_secs_f64(timeout_secs));
                let allowed = futures::select! {
                    ans = rx.fuse() => ans.unwrap_or(false),
                    _ = deadline.fuse() => {
                        core.update(cx, |c, cx| c.cancel_phone_access(req_id, cx));
                        return Err(ControlError::failed(format!(
                            "timed out waiting for the user to allow control of {} on Agent Screen's menu bar card",
                            target.name
                        )));
                    }
                };
                if !allowed {
                    return Err(ControlError::failed(format!(
                        "the user declined agent control of {}",
                        target.name
                    )));
                }
                user_approved = true;
            }
        }

        // Re-verify ownership and Kept atomically before attaching when no
        // approval card ran so concurrent Auto/YOLO calls cannot silently
        // overwrite an owner that attached while `at_rest` was checked.
        let attached = core.update(cx, |c, cx| {
            if c.closed.contains(&connection) {
                return Ok(Err("the connection closed"));
            }
            if c.phones.is_dismissed(&target.id) {
                return Ok(Err("phone has been removed"));
            }
            if !user_approved {
                let now_mine = c.phones.get(&target.id).is_some_and(|p| {
                    p.owner.as_ref().is_some_and(|o| {
                        agent_screen_model::phone::owner_matches(
                            &o.session_key,
                            o.connection,
                            &caller_key,
                            connection,
                        )
                    })
                });
                let now_kept = c.phones.kept.contains(&target.id);
                let now_other = c.phones.get(&target.id).is_some_and(|p| {
                    p.owner.as_ref().is_some_and(|o| {
                        !agent_screen_model::phone::owner_matches(
                            &o.session_key,
                            o.connection,
                            &caller_key,
                            connection,
                        )
                    })
                });
                if !now_mine && ((now_other && !had_other) || (now_kept && !kept)) {
                    return Err(());
                }
            }
            let r = c
                .phones
                .attach(&target.id, owner.clone(), user_instruction.clone());
            if r.is_ok() {
                c.phones
                    .set_intent(&target.id, purpose.clone(), expect_secs);
            }
            cx.notify();
            Ok(r.map(|attachment_id| (c.phones.handle(&target.id), attachment_id)))
        });
        match attached {
            Ok(res) => break (res.map_err(ControlError::failed)?, already_mine),
            Err(()) => continue,
        }
    };

    // A first screenshot, so the agent sees the screen and Peek and the
    // Viewer have a frame.
    let target_clone = target.clone();
    let shot = off(cx, move || {
        let shot = phone::capture(&target_clone)?;
        let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
            .ok()
            .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
        Ok::<_, String>((shot, decoded))
    })
    .await;
    // Re-verify the phone is still on the exact same attachment generation
    // after the async capture; a detach (even followed by a same-session
    // reattach) or ownership change mid-capture must not return a stale
    // attachment reply or overwrite the newer attachment's screen size.
    core.read_with(cx, |c, _| {
        let own = c.phones.was_owned_by(&target.id, &caller_key, connection);
        let Some(phone) = c.phones.get(&target.id) else {
            return Err(ended(handle, EndReason::Disconnected, own));
        };
        let Some(owner) = &phone.owner else {
            let reason = if c.phones.kept.contains(&target.id) {
                EndReason::ClosedByUser
            } else {
                EndReason::Finished
            };
            return Err(ended(handle, reason, own));
        };
        if !agent_screen_model::phone::owner_matches(
            &owner.session_key,
            owner.connection,
            &caller_key,
            connection,
        ) {
            let detail = match (phone.purpose.as_deref(), phone.expect_secs) {
                (Some(p), Some(s)) => format!(" ({p}, ~{s}s)"),
                (Some(p), None) => format!(" ({p})"),
                (None, Some(s)) => format!(" (~{s}s)"),
                (None, None) => String::new(),
            };
            return Err(ControlError::invalid(format!(
                "phone {handle} is attached to another agent session ({}{detail}); call use_display with phone to ask the user for it",
                owner.client
            )));
        }
        if phone.attachment_id != attachment_id {
            return Err(ended(handle, EndReason::Finished, true));
        }
        Ok(())
    })?;
    let (width, height) = match &shot {
        Ok((shot, _)) => (shot.width, shot.height),
        Err(_) => target.screen_size,
    };
    let mut out = json!({
        "displayId": handle,
        "displayKind": DisplayKind::Phone.as_str(),
        "phoneId": target.id,
        "name": target.name,
        "platform": target.platform.as_str(),
        "isPhysical": target.is_physical,
        "width": width,
        "height": height,
        "scale": 1.0,
        "reused": already_mine,
        "autonomyMode": crate::autonomy::mode().as_str(),
        "phones": phones_json(core, cx),
        "note": "Attached to a connected phone. Coordinates are screenshot pixels. computer's left_click taps, double_click double-taps, right_click long-presses, left_click_drag swipes, scroll swipes the content, type enters text, and key presses phone keys (home, back, recents, power, lock, volume_up, volume_down, mute, enter, backspace). get_window_state with window_id 1 reads the screen's numbered element tree; act_on_element presses, long-presses (show_menu), sets text or reads an element. launch_app opens an app by package or bundle id, or a URL with open. list_windows lists the phone's apps. Input goes straight to the phone and never touches the Mac's pointer or keyboard. If the user takes the phone over in the Viewer, input fails with a takeover error: call wait_for_control. Call end_display to detach.",
    });
    match shot {
        Ok((shot, decoded)) => {
            core.update(cx, |c, cx| {
                c.phones
                    .update_screen_size(&target.id, (shot.width, shot.height));
                if target.route == agent_screen_model::phone::PhoneRoute::IosCoreDevice
                    && let Some(p) = c.phones.devices.get_mut(&target.id)
                {
                    p.info.available = true;
                    p.info.status_note = None;
                }
                cx.notify();
            });
            out["phones"] = phones_json(core, cx);
            out["data"] = json!(base64::engine::general_purpose::STANDARD.encode(&shot.png));
            out["mimeType"] = json!("image/png");
            if let Some(pb) = decoded {
                push_decoded_frame_to_ui(target.id.clone(), pb, cx);
            }
        }
        Err(err) => {
            if !target.available
                && target.route == agent_screen_model::phone::PhoneRoute::IosCoreDevice
            {
                if !already_mine {
                    core.update(cx, |c, cx| {
                        let _ = c.disconnect_phone(&target.id, false, cx);
                    });
                }
                return Err(ControlError::failed(err));
            }
            out["screenshotError"] = json!(err);
        }
    }
    Ok(out)
}

fn request(kind: ActionKind) -> ActionRequest {
    ActionRequest {
        kind,
        coordinate: None,
        start_coordinate: None,
        duration_ms: None,
        scroll_direction: None,
        scroll_amount: None,
        text: None,
        key: None,
        app: None,
        url: None,
        screenshot: false,
    }
}

fn at(p: &Args<'_>, x: &str, y: &str) -> Result<(f64, f64), ControlError> {
    p.number(x)
        .zip(p.number(y))
        .ok_or_else(|| ControlError::invalid(format!("{x} and {y} are required")))
}

async fn perform(
    core: &Entity<Core>,
    info: &PhoneInfo,
    req: ActionRequest,
    cx: &mut AsyncApp,
) -> Result<ActionOutput, ControlError> {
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
    let info = info.clone();
    off(cx, move || phone::perform(&info, &req))
        .await
        .map_err(ControlError::failed)
}

fn noted(output: ActionOutput) -> Value {
    let mut out = json!({});
    if let Some(note) = output.note {
        out["note"] = json!(note);
    }
    out
}

async fn screenshot(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    attachment_id: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let target = info.clone();
    let (shot, decoded) = off(cx, move || {
        let shot = phone::capture(&target)?;
        let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
            .ok()
            .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
        Ok::<_, String>((shot, decoded))
    })
    .await
    .map_err(ControlError::failed)?;
    let (_, now_att) = owned_phone(core, connection, p, handle, &info.id, false, cx)?;
    if now_att != attachment_id {
        return Err(ended(handle, EndReason::Finished, true));
    }
    core.update(cx, |c, cx| {
        c.phones
            .update_screen_size(&info.id, (shot.width, shot.height));
        cx.notify();
    });
    let data = base64::engine::general_purpose::STANDARD.encode(&shot.png);
    let (width, height) = (shot.width, shot.height);
    if let Some(pb) = decoded {
        push_decoded_frame_to_ui(info.id.clone(), pb, cx);
    }
    Ok(json!({
        "data": data,
        "mimeType": "image/png",
        "width": width,
        "height": height,
    }))
}

/// Whether `op` talks to the phone itself, so it waits for a ready phone.
/// Detaching and help or control requests work on an unreachable phone. A
/// CoreDevice iPhone takes every operation while not ready: its driver
/// reconnects on use, as after a replug, and says what the user must do
/// when it can't.
fn op_reaches_phone(op: ControlOp) -> bool {
    !matches!(
        op,
        ControlOp::EndDisplay
            | ControlOp::RequestHelp
            | ControlOp::WithdrawHelp
            | ControlOp::AnswerHelp
            | ControlOp::RequestControl
            | ControlOp::WaitForControl
    )
}

/// A display method on a phone handle (ADR 0033). The display policy
/// table decides which methods a phone takes; each maps onto the phone's
/// touch, key, tree, app and Takeover operations.
pub(super) async fn on_display(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    handle: DisplayId,
    phone_id: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let op = ControlOp::from_method(method).ok_or_else(|| {
        ControlError::invalid(format!("{method} doesn't apply to a phone display"))
    })?;
    admit(DisplayKind::Phone, op).map_err(ControlError::invalid)?;
    let input = matches!(
        op,
        ControlOp::Click
            | ControlOp::Drag
            | ControlOp::Scroll
            | ControlOp::Type
            | ControlOp::Key
            | ControlOp::ElementAction
            | ControlOp::LaunchApp
    );
    let (info, attachment_id) = owned_phone(core, connection, p, handle, phone_id, input, cx)?;
    if !info.available && op_reaches_phone(op) && info.route != PhoneRoute::IosCoreDevice {
        return Err(ControlError::failed(
            info.status_note
                .clone()
                .unwrap_or_else(|| format!("{} is not ready", info.name)),
        ));
    }
    match op {
        ControlOp::Screenshot => {
            if p.0.get("region").is_some_and(|r| !r.is_null()) {
                return Err(ControlError::invalid(
                    "zoom is not supported on a phone; take a screenshot, which is at full resolution",
                ));
            }
            if p.bool("settle").unwrap_or(false) {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let (_, now_att) = owned_phone(core, connection, p, handle, phone_id, false, cx)?;
                if now_att != attachment_id {
                    return Err(ended(handle, EndReason::Finished, true));
                }
            }
            screenshot(core, connection, handle, &info, attachment_id, p, cx).await
        }
        ControlOp::Settle => {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let (_, now_att) = owned_phone(core, connection, p, handle, phone_id, false, cx)?;
            if now_att != attachment_id {
                return Err(ended(handle, EndReason::Finished, true));
            }
            Ok(json!({}))
        }
        ControlOp::Click => {
            if p.bool("realInput").unwrap_or(false) {
                return Err(ControlError::invalid(
                    "real_input doesn't apply to a phone: input already goes straight to it",
                ));
            }
            if p.0
                .get("modifiers")
                .and_then(Value::as_array)
                .is_some_and(|m| !m.is_empty())
            {
                return Err(ControlError::invalid("a tap on a phone takes no modifiers"));
            }
            let button = p.string("button").unwrap_or_else(|| "left".into());
            let count = p.int("count").unwrap_or(1);
            let kind = match (button.as_str(), count) {
                ("left", 1) => ActionKind::Tap,
                ("left", 2) => ActionKind::DoubleTap,
                ("right", 1) => ActionKind::LongPress,
                ("middle", _) => {
                    return Err(ControlError::invalid("a phone has no middle click"));
                }
                _ => {
                    return Err(ControlError::invalid(
                        "a phone takes left_click (tap), double_click (double tap) and right_click (long press)",
                    ));
                }
            };
            let mut req = request(kind);
            req.coordinate = Some(at(p, "x", "y")?);
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::Drag => {
            if p.bool("realInput").unwrap_or(false) {
                return Err(ControlError::invalid(
                    "real_input doesn't apply to a phone: input already goes straight to it",
                ));
            }
            let mut req = request(ActionKind::Swipe);
            req.start_coordinate = Some(at(p, "fromX", "fromY")?);
            req.coordinate = Some(at(p, "toX", "toY")?);
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::Scroll => {
            let (dx, dy) = (
                p.number("deltaX").unwrap_or(0.0),
                p.number("deltaY").unwrap_or(0.0),
            );
            // Wheel deltas as computer sends them: negative deltaY shows
            // what is below.
            let (direction, amount) = if dy.abs() >= dx.abs() {
                let d = if dy < 0.0 {
                    ScrollDirection::Down
                } else {
                    ScrollDirection::Up
                };
                (d, dy.abs())
            } else {
                let d = if dx < 0.0 {
                    ScrollDirection::Right
                } else {
                    ScrollDirection::Left
                };
                (d, dx.abs())
            };
            let mut req = request(ActionKind::Scroll);
            req.coordinate = Some(at(p, "x", "y")?);
            req.scroll_direction = Some(direction);
            req.scroll_amount = Some((amount.round() as u32).clamp(1, 20));
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::Type => {
            if p.bool("viaInputMethod").unwrap_or(false)
                || p.string("inputSource").is_some_and(|s| !s.is_empty())
            {
                return Err(ControlError::invalid(
                    "via_input_method and input_source don't apply to a phone",
                ));
            }
            let mut req = request(ActionKind::Type);
            req.text = Some(
                p.string("text")
                    .ok_or_else(|| ControlError::invalid("text is required"))?,
            );
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::Key => {
            if p.bool("viaInputMethod").unwrap_or(false) {
                return Err(ControlError::invalid(
                    "via_input_method doesn't apply to a phone",
                ));
            }
            let keys = p
                .string("keys")
                .ok_or_else(|| ControlError::invalid("keys is required"))?;
            let key = PhoneKey::parse(&keys).ok_or_else(|| {
                ControlError::invalid(format!(
                    "{keys} is not a phone key; use home, back, recents, power, lock, unlock, volume_up, volume_down, mute, enter, backspace, tab, escape or an arrow"
                ))
            })?;
            let caps = phone::caps(&info);
            if !caps.keys.contains(key) {
                let supported = caps.keys.names();
                return Err(ControlError::invalid(if supported.is_empty() {
                    format!(
                        "{} has no {} key over this connection",
                        info.name,
                        key.as_str()
                    )
                } else {
                    format!(
                        "{} has no {} key over this connection (supported: {})",
                        info.name,
                        key.as_str(),
                        supported.join(", ")
                    )
                }));
            }
            let mut req = request(ActionKind::Key);
            req.key = Some(key.as_str().into());
            Ok(noted(perform(core, &info, req, cx).await?))
        }
        ControlOp::LaunchApp => {
            let app = p.string("app").filter(|s| !s.is_empty());
            let url = p.string("open").filter(|s| !s.is_empty());
            let mut req = match (&app, &url) {
                (_, Some(url)) => {
                    let mut req = request(ActionKind::OpenUrl);
                    req.url = Some(url.clone());
                    req.app = app.clone();
                    req
                }
                (Some(app), None) => {
                    let mut req = request(ActionKind::LaunchApp);
                    req.app = Some(app.clone());
                    req
                }
                (None, None) => {
                    return Err(ControlError::invalid(
                        "app (a package or bundle id) or open (a URL) is required",
                    ));
                }
            };
            req.screenshot = false;
            let output = perform(core, &info, req, cx).await?;
            let mut out = json!({
                "window": { "windowId": SCREEN_WINDOW, "app": app, "title": info.name },
                "wasRunning": false,
            });
            if let Some(note) = output.note {
                out["note"] = json!(note);
            }
            Ok(out)
        }
        ControlOp::ListWindows => {
            let output = perform(core, &info, request(ActionKind::ListApps), cx)
                .await
                .ok();
            Ok(json!({
                "windows": [{
                    "windowId": SCREEN_WINDOW,
                    "app": info.platform.display_name_en(),
                    "title": info.name,
                }],
                "apps": output.and_then(|o| o.apps).unwrap_or_default(),
                "note": "A phone's screen is its one window, window_id 1. apps lists the package or bundle ids launch_app takes.",
            }))
        }
        ControlOp::WindowState => {
            screen_window(p)?;
            window_state(core, connection, handle, &info, attachment_id, p, cx).await
        }
        ControlOp::ElementAction => {
            screen_window(p)?;
            element_action(core, connection, handle, &info, attachment_id, p, cx).await
        }
        ControlOp::EndDisplay => {
            core.update(cx, |c, cx| c.disconnect_phone(&info.id, false, cx));
            Ok(json!({
                "ended": true,
                "displayKind": DisplayKind::Phone.as_str(),
                "note": "Detached from the phone. Nothing on it was closed.",
            }))
        }
        ControlOp::RequestHelp => request_help(core, &info, p, cx),
        ControlOp::WithdrawHelp => {
            // As for a display: the request goes, a Takeover stays.
            let withdrawn = core.update(cx, |c, cx| {
                let had = c.phones.clear_help(&info.id);
                if had {
                    cx.notify();
                }
                had
            });
            Ok(json!({ "withdrawn": withdrawn }))
        }
        ControlOp::AnswerHelp => {
            let words = p
                .string("userInstruction")
                .map(|w| access::user_instruction(&w))
                .transpose()
                .map_err(ControlError::invalid)?;
            if let Some(words) = &words {
                log::info!(
                    "phone {}: help answered on the user's words as the agent relayed them: {words:?}",
                    info.id
                );
            }
            core.update(cx, |c, cx| {
                c.continue_phone(&info.id, cx);
                if let (Some(words), Some(phone)) = (words, c.phones.get_mut(&info.id)) {
                    phone.user_instruction = Some(words);
                }
                cx.notify();
            });
            Ok(json!({}))
        }
        ControlOp::RequestControl => request_control(core, &info, p, cx),
        ControlOp::WaitForControl => wait_for_control(core, &info, p, cx).await,
        _ => Err(ControlError::invalid(format!(
            "{method} doesn't apply to a phone display"
        ))),
    }
}

fn screen_window(p: &Args<'_>) -> Result<(), ControlError> {
    match p.int("windowId") {
        Some(SCREEN_WINDOW) | None => Ok(()),
        Some(other) => Err(ControlError::not_found(format!(
            "window {other} is not on this phone; its screen is window 1"
        ))),
    }
}

/// The phone screen's numbered element tree, kept for `elementAction`.
async fn window_state(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    attachment_id: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let root = p.int("root").and_then(|v| (v >= 0).then_some(v as usize));
    let max_depth = p
        .int("maxDepth")
        .and_then(|v| (v >= 0).then_some(v as usize));
    let target = info.clone();
    let tree = off(cx, move || phone::ui_tree(&target))
        .await
        .map_err(ControlError::failed)?;
    let (_, now_att) = owned_phone(core, connection, p, handle, &info.id, false, cx)?;
    if now_att != attachment_id {
        return Err(ended(handle, EndReason::Finished, true));
    }
    let formatted = tree
        .format(root, max_depth, 400)
        .map_err(ControlError::invalid)?;
    let total = tree.total_numbered;
    core.update(cx, |c, _| {
        c.phone_trees.insert(info.id.clone(), tree);
    });
    let mut out = json!({
        "window": format!("{} \"{}\"", info.platform.display_name_en(), info.name),
        "elements": total,
        "tree": formatted,
        "depthLimited": max_depth.is_some(),
    });
    if let Some(root) = root {
        out["root"] = json!(root);
    }
    if p.bool("image").unwrap_or(true) {
        match screenshot(core, connection, handle, info, attachment_id, p, cx).await {
            Ok(shot) => {
                for key in ["data", "mimeType"] {
                    out[key] = shot[key].clone();
                }
            }
            Err(err) if err.code == "display_ended" => return Err(err),
            Err(_) => {}
        }
    }
    Ok(out)
}

/// An element action on the last tree `windowState` read: press, click
/// and focus tap; double_click double-taps; right_click and show_menu
/// long-press; set_value and insert_text tap and type; read_text reads.
async fn element_action(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    attachment_id: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let number = p
        .int("element")
        .and_then(|v| (v >= 1).then_some(v as usize))
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    let action = p.string("action").unwrap_or_else(|| "press".into());
    let (center, label, value) = core.read_with(cx, |c, _| {
        let tree = c.phone_trees.get(&info.id).ok_or_else(|| {
            ControlError::invalid("no element tree for this phone yet; call get_window_state first")
        })?;
        let node = tree.find(number).ok_or_else(|| {
            ControlError::not_found(format!(
                "element [{number}] is not in the last tree; call get_window_state again"
            ))
        })?;
        Ok::<_, ControlError>((node.center(), node.label.clone(), node.value.clone()))
    })?;
    if action == "read_text" {
        return Ok(json!({ "text": value.or(label).unwrap_or_default() }));
    }
    let kind = match action.as_str() {
        "press" | "click" | "focus" => ActionKind::Tap,
        "double_click" => ActionKind::DoubleTap,
        "right_click" | "show_menu" => ActionKind::LongPress,
        "set_value" | "insert_text" => {
            let text = p
                .string("value")
                .ok_or_else(|| ControlError::invalid(format!("value is required for {action}")))?;
            let mut tap = request(ActionKind::Tap);
            tap.coordinate = Some(center);
            perform(core, info, tap, cx).await?;
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let (now_info, now_att) = owned_phone(core, connection, p, handle, &info.id, true, cx)?;
            if now_att != attachment_id {
                return Err(ended(handle, EndReason::Finished, true));
            }
            let mut req = request(ActionKind::Type);
            req.text = Some(text);
            return Ok(noted(perform(core, &now_info, req, cx).await?));
        }
        other => {
            return Err(ControlError::invalid(format!(
                "{other} is not supported on a phone; use press, double_click, right_click, show_menu, focus, set_value, insert_text or read_text"
            )));
        }
    };
    let mut req = request(kind);
    req.coordinate = Some(center);
    Ok(noted(perform(core, info, req, cx).await?))
}

fn request_help(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let reason = p
        .string("reason")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let steps: Vec<String> =
        p.0.get("steps")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
    // As on a display, the Help Request opens without a Takeover: the
    // user takes over from the Help Card or the Viewer, or lets the agent
    // continue (ADR 0033).
    core.update(cx, |c, cx| {
        c.phones.request_help(&info.id, reason, steps);
        cx.notify();
    });
    Ok(json!({}))
}

fn request_control(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if let Some(words) = p.string("userInstruction") {
        let words = access::user_instruction(&words).map_err(ControlError::invalid)?;
        let to_user = match p.string("control").as_deref() {
            None | Some("agent") => false,
            Some("user") => true,
            Some(_) => return Err(ControlError::invalid("control must be agent or user")),
        };
        let changed = core.update(cx, |c, cx| {
            let changed = if to_user {
                c.take_over_phone(&info.id, cx)
            } else {
                c.hand_back_phone(&info.id, cx)
            };
            if let Some(phone) = c.phones.get_mut(&info.id) {
                phone.user_instruction = Some(words.clone());
            }
            cx.notify();
            changed
        });
        log::info!(
            "phone {}: {} on the user's words as the agent relayed them: {words:?} (changed: {changed})",
            info.id,
            if to_user { "pause" } else { "handBack" }
        );
        return Ok(json!({ "changed": changed }));
    }
    if p.string("resume").is_some() {
        // A phone's Takeover has no Done Signals: only the user's hand-back
        // or their words end it.
        return Ok(json!({ "resumed": false, "refused": "noSignal" }));
    }
    let reason = p
        .string("reason")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let (in_takeover, asked) = core.update(cx, |c, cx| {
        let in_takeover = c.phones.get(&info.id).is_some_and(|p| p.takeover);
        let already = c
            .phones
            .get(&info.id)
            .is_some_and(|p| p.control_request.is_some());
        let asked = c.phones.request_control(&info.id, reason);
        if asked {
            cx.notify();
        }
        (in_takeover, already)
    });
    let mut out = json!({});
    if in_takeover && asked {
        out["alreadyAsked"] = json!(true);
    }
    Ok(out)
}

/// Wait until the user hands the phone back, in the reply shape
/// `waitForControl` gives for any display.
async fn wait_for_control(
    core: &Entity<Core>,
    info: &PhoneInfo,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let timeout = p
        .number("timeoutSeconds")
        .unwrap_or(100.0)
        .clamp(0.0, 600.0);
    let (in_takeover, help, asked) = core.read_with(cx, |c, _| {
        c.phones
            .get(&info.id)
            .map(|p| {
                (
                    p.takeover,
                    p.help_reason.is_some(),
                    p.control_request.is_some(),
                )
            })
            .unwrap_or((false, false, false))
    });
    if !in_takeover && !help {
        return Ok(json!({ "resolution": "handedBack" }));
    }
    let request = if help {
        Some("help")
    } else if asked {
        Some("control")
    } else {
        None
    };
    let rx = core.update(cx, |c, _| c.wait_for_phone_control(info.id.clone()));
    let deadline = cx
        .background_executor()
        .timer(Duration::from_secs_f64(timeout));
    futures::select! {
        event = rx.fuse() => {
            let event = event.unwrap_or_else(|_| json!({ "event": "disconnected" }));
            Ok(match event.get("event").and_then(Value::as_str).unwrap_or("handedBack") {
                "handedBack" => json!({ "resolution": "handedBack" }),
                "disconnectedByUser" => json!({
                    "resolution": "closedByUser",
                    "endedMessage": format!("the user disconnected {} from this session", info.name),
                }),
                _ => json!({
                    "resolution": "ended",
                    "endedMessage": format!("{} was disconnected", info.name),
                }),
            })
        }
        _ = deadline.fuse() => Ok(json!({ "resolution": "timedOut", "request": request })),
    }
}
