//! Connected Phone Screens on the control socket (ADR 0033). An agent
//! attaches with `useDisplay` and `phone`, and gets a display handle of
//! kind `phone`. The display methods agents already use (`screenshot`,
//! `click`, `drag`, `scroll`, `type`, `key`, `listWindows`,
//! `windowState`, `elementAction`, `launchApp`, `requestHelp`,
//! `requestControl`, `waitForControl`, `endDisplay`) then reach the phone
//! through [`on_display`]. Input goes to the phone over ADB, `WebDriverAgent`,
//! or `SkyLight` events posted to the mirroring or Simulator process, never
//! through the user's pointer or keyboard.

mod actions;
mod elements;
mod takeover;
#[cfg(test)]
mod tests;

use super::agent::Args;
use super::agent::wire::{self, UsePhoneParams};
use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind, EndReason, Owner};
use crate::phone::ios_usb::FirstShotError;
use crate::phone::{self, ActionKind, ActionOutput, ActionRequest};
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::display_policy::{ControlOp, admit};
use agent_screen_model::phone::{
    AccessDecision, AttachAttempt, PhoneId, PhoneInfo, PhonePlatform, UsbAttachError, decide_access,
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
    if let Some(key) = wire::session_key_arg(p) {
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

fn other_session_error(
    handle: DisplayId,
    owner: &Owner,
    purpose: Option<&str>,
    expect_secs: Option<u64>,
) -> ControlError {
    let detail = match (purpose, expect_secs) {
        (Some(p), Some(s)) => format!(" ({p}, ~{s}s)"),
        (Some(p), None) => format!(" ({p})"),
        (None, Some(s)) => format!(" (~{s}s)"),
        (None, None) => String::new(),
    };
    ControlError::invalid(format!(
        "phone {handle} is attached to another agent session ({}{detail}); call use_display with phone to ask the user for it",
        owner.client
    ))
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
            return Err(other_session_error(
                handle,
                owner,
                phone.purpose.as_deref(),
                phone.expect_secs,
            ));
        }
        if input && phone.takeover {
            return Err(ControlError::takeover(format!(
                "The user took over {} in the Viewer. Call wait_for_control to wait until they hand it back, or request_control to ask for it.",
                phone.info.name
            )));
        }
        if !phone.info.available {
            return Err(ControlError::failed(
                phone
                    .info
                    .status_note
                    .clone()
                    .unwrap_or_else(|| format!("{} is not ready", phone.info.name)),
            ));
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

async fn await_phone_approval(
    core: &Entity<Core>,
    target: &PhoneInfo,
    owner: &Owner,
    held_by: Option<String>,
    kept_note: bool,
    params: &UsePhoneParams,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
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
            params.reason.clone(),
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
        .timer(Duration::from_secs_f64(params.timeout_secs));
    let allowed = futures::select! {
        ans = rx.fuse() => ans.unwrap_or(false),
        () = deadline.fuse() => {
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
    Ok(())
}

struct Attachment {
    handle: DisplayId,
    attempt: AttachAttempt,
}

async fn attach_phone(
    core: &Entity<Core>,
    connection: u64,
    target: &PhoneInfo,
    owner: &Owner,
    params: &UsePhoneParams,
    cx: &mut AsyncApp,
) -> Result<Attachment, ControlError> {
    let caller_key = &owner.session_key;
    loop {
        let (already_mine, kept, held_by_other) = core.read_with(cx, |c, _| {
            let already_mine = c.phones.get(&target.id).is_some_and(|p| {
                p.owner.as_ref().is_some_and(|o| {
                    agent_screen_model::phone::owner_matches(
                        &o.session_key,
                        o.connection,
                        caller_key,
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
                        caller_key,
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
                params.user_instruction.is_some(),
                target.is_physical,
                at_rest,
            );
            if let (AccessDecision::Allow, Some(words)) = (&decision, &params.user_instruction) {
                tracing::info!(
                    "phone {}: {} takes it on the user's words as the agent relayed them: {words:?}",
                    target.id,
                    owner.client
                );
            }
            if let AccessDecision::AskUser { kept_note, held_by } = decision {
                await_phone_approval(core, target, owner, held_by, kept_note, params, cx).await?;
                user_approved = true;
            }
        }

        // Re-verify ownership and Kept atomically before attaching when no
        // approval card ran so concurrent Auto/YOLO calls cannot silently
        // overwrite an owner that attached while `at_rest` was checked.
        let attached = core.update(cx, |c, cx| {
            if c.closed.contains(&connection) {
                return Ok(Err("the connection closed".to_string()));
            }
            if c.phones.is_dismissed(&target.id) {
                return Ok(Err("phone has been removed".to_string()));
            }
            if !user_approved {
                let now_mine = c.phones.get(&target.id).is_some_and(|p| {
                    p.owner.as_ref().is_some_and(|o| {
                        agent_screen_model::phone::owner_matches(
                            &o.session_key,
                            o.connection,
                            caller_key,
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
                            caller_key,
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
                .attach(&target.id, owner.clone(), params.user_instruction.clone());
            if r.is_ok() {
                c.phones
                    .set_intent(&target.id, params.purpose.clone(), params.expect_secs);
            }
            cx.notify();
            Ok(r.map(|attempt| Attachment {
                handle: c.phones.handle(&target.id),
                attempt,
            }))
        });
        if let Ok(res) = attached {
            return res.map_err(ControlError::failed);
        }
    }
}

fn verify_attachment(
    core: &Entity<Core>,
    caller: &Owner,
    target: &PhoneInfo,
    attachment: &Attachment,
    error: Option<&FirstShotError>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let caller_key = &caller.session_key;
    let connection = caller.connection;
    let handle = attachment.handle;
    let phone_id = &target.id;
    core.update(cx, |c, cx| {
        let own = c.phones.was_owned_by(phone_id, caller_key, connection);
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
            caller_key,
            connection,
        ) {
            return Err(other_session_error(
                handle,
                owner,
                phone.purpose.as_deref(),
                phone.expect_secs,
            ));
        }
        if phone.attachment_id != attachment.attempt.generation {
            return Err(ended(handle, EndReason::Finished, true));
        }
        if target.platform == PhonePlatform::IosUsb {
            let unavailable = match error {
                Some(FirstShotError::Unavailable(reason)) => Some(reason.as_str()),
                _ => None,
            };
            match c
                .phones
                .finish_usb_attach(phone_id, attachment.attempt, unavailable)
            {
                Ok(()) => cx.notify(),
                Err(UsbAttachError::Disconnect(reason)) => {
                    c.disconnect_phone(phone_id, false, cx);
                    return Err(ControlError::failed(reason));
                }
                Err(UsbAttachError::Keep(reason)) => {
                    cx.notify();
                    return Err(ControlError::failed(reason));
                }
            }
        }
        Ok(())
    })
}

fn first_screenshot(
    target: &PhoneInfo,
) -> Result<(phone::PhoneShot, Option<phone::stream::SendPixelBuffer>), FirstShotError> {
    let shot = if target.platform == PhonePlatform::IosUsb && !phone::is_test_phone(&target.id) {
        phone::ios_usb::capture_for_attach(&target.serial)?
    } else {
        phone::capture(target).map_err(FirstShotError::Screenshot)?
    };
    let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
        .ok()
        .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
    Ok((shot, decoded))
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
    let params = wire::use_phone_params(p)?;
    let caller_key = session_key(core, connection, p, cx);
    if let Some(key) = &params.session_key {
        core.update(cx, |c, _| {
            c.sessions.insert(connection, key.clone());
        });
    }

    // Discovery runs each time, so a phone plugged in or booted a moment
    // ago is there.
    let discovered = off(cx, phone::discover_all).await;
    core.update(cx, |c, cx| {
        c.sync_phones(discovered, cx);
    });
    let phones = phones_json(core, cx);

    let target: PhoneInfo = core
        .read_with(cx, |c, _| {
            let ordered = c.phones.ordered();
            agent_screen_model::phone::choose(&ordered, &params.selector, |p| {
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

    if !target.available {
        return Err(ControlError::failed(
            target
                .status_note
                .clone()
                .unwrap_or_else(|| format!("{} is not ready for control", target.name)),
        ));
    }

    let owner = Owner {
        session_key: caller_key,
        client: params.client.clone(),
        title: params.title.clone(),
        connection,
    };

    let attachment = attach_phone(core, connection, &target, &owner, &params, cx).await?;

    // A first screenshot, so the agent sees the screen and Peek and the
    // Viewer have a frame.
    let target_clone = target.clone();
    let shot = off(cx, move || first_screenshot(&target_clone)).await;
    // Re-verify the phone is still on the exact same attachment generation
    // after the async capture; a detach (even followed by a same-session
    // reattach) or ownership change mid-capture must not return a stale
    // attachment reply or overwrite the newer attachment's screen size.
    verify_attachment(core, &owner, &target, &attachment, shot.as_ref().err(), cx)?;
    let (width, height) = match &shot {
        Ok((shot, _)) => (shot.width, shot.height),
        Err(_) => target.screen_size,
    };
    let mut out = json!({
        "displayId": attachment.handle,
        "displayKind": DisplayKind::Phone.as_str(),
        "phoneId": target.id,
        "name": target.name,
        "platform": target.platform.as_str(),
        "isPhysical": target.is_physical,
        "width": width,
        "height": height,
        "scale": 1.0,
        "reused": attachment.attempt.reused(),
        "autonomyMode": crate::autonomy::mode().as_str(),
        "phones": phones_json(core, cx),
        "note": "Attached to a connected phone. Coordinates are screenshot pixels. computer's left_click taps, double_click double-taps, right_click long-presses, left_click_drag swipes, scroll swipes the content, type enters text, and key presses phone keys (home, back, recents, power, lock, volume_up, volume_down, mute, enter, backspace). get_window_state with window_id 1 reads the screen's numbered element tree; act_on_element presses, long-presses (show_menu), sets text or reads an element. launch_app opens an app by package or bundle id, or a URL with open. list_windows lists the phone's apps. Input goes straight to the phone and never touches the Mac's pointer or keyboard. If the user takes the phone over in the Viewer, input fails with a takeover error: call wait_for_control. Call end_display to detach.",
    });
    match shot {
        Ok((shot, decoded)) => {
            core.update(cx, |c, cx| {
                c.phones
                    .update_screen_size(&target.id, (shot.width, shot.height));
                cx.notify();
            });
            out["data"] = json!(base64::engine::general_purpose::STANDARD.encode(&shot.png));
            out["mimeType"] = json!("image/png");
            if let Some(pb) = decoded {
                push_decoded_frame_to_ui(target.id.clone(), pb, cx);
            }
        }
        Err(FirstShotError::Screenshot(err)) => out["screenshotError"] = json!(err),
        Err(FirstShotError::Unavailable(reason)) => return Err(ControlError::failed(reason)),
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

/// Capture a phone screenshot and re-verify ownership and attachment
/// generation. Ownership/lifetime errors are returned in the outer `Err`;
/// ordinary device capture failures while still attached are returned in the
/// inner `Ok(Err(_))` so callers with an optional image (`windowState`) can
/// omit the image without masking detach or owner-change errors.
async fn capture_screenshot(
    core: &Entity<Core>,
    connection: u64,
    handle: DisplayId,
    info: &PhoneInfo,
    attachment_id: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Result<Value, String>, ControlError> {
    let target = info.clone();
    let captured = off(cx, move || {
        let shot = phone::capture(&target)?;
        let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
            .ok()
            .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
        Ok::<_, String>((shot, decoded))
    })
    .await;
    let (_, now_att) = owned_phone(core, connection, p, handle, &info.id, false, cx)?;
    if now_att != attachment_id {
        return Err(ended(handle, EndReason::Finished, true));
    }
    let (shot, decoded) = match captured {
        Ok(ok) => ok,
        Err(err) => return Ok(Err(err)),
    };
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
    Ok(Ok(json!({
        "data": data,
        "mimeType": "image/png",
        "width": width,
        "height": height,
    })))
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
    capture_screenshot(core, connection, handle, info, attachment_id, p, cx)
        .await?
        .map_err(ControlError::failed)
}

/// A display method on a phone handle (ADR 0033).
pub(super) async fn on_display(
    core: &Entity<Core>,
    connection: u64,
    (method, parsed): (&str, Option<ControlMethod>),
    handle: DisplayId,
    phone_id: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let op = parsed.and_then(ControlMethod::display_op).ok_or_else(|| {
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
    match op {
        ControlOp::Screenshot => {
            if wire::region_arg(p)?.is_some() {
                return Err(ControlError::invalid(
                    "zoom is not supported on a phone; take a screenshot, which is at full resolution",
                ));
            }
            if wire::screenshot_params(p).settle {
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
        ControlOp::Click => actions::click(core, &info, p, cx).await,
        ControlOp::Drag => actions::drag(core, &info, p, cx).await,
        ControlOp::Scroll => actions::scroll(core, &info, p, cx).await,
        ControlOp::Type => actions::type_text(core, &info, p, cx).await,
        ControlOp::Key => actions::key(core, &info, p, cx).await,
        ControlOp::LaunchApp => actions::launch_app(core, &info, p, cx).await,
        ControlOp::ListWindows => actions::list_windows(core, &info, cx).await,
        ControlOp::WindowState => {
            elements::window_state(core, connection, handle, &info, attachment_id, p, cx).await
        }
        ControlOp::ElementAction => {
            elements::element_action(core, connection, handle, &info, attachment_id, p, cx).await
        }
        ControlOp::EndDisplay => {
            core.update(cx, |c, cx| c.disconnect_phone(&info.id, false, cx));
            Ok(json!({
                "ended": true,
                "displayKind": DisplayKind::Phone.as_str(),
                "note": "Detached from the phone. Nothing on it was closed.",
            }))
        }
        ControlOp::RequestHelp => takeover::request_help(core, &info, p, cx),
        ControlOp::WithdrawHelp => Ok(takeover::withdraw_help(core, &info, cx)),
        ControlOp::AnswerHelp => takeover::answer_help(core, &info, p, cx),
        ControlOp::RequestControl => takeover::request_control(core, &info, p, cx),
        ControlOp::WaitForControl => takeover::wait_for_control(core, &info, p, cx).await,
        _ => Err(ControlError::invalid(format!(
            "{method} doesn't apply to a phone display"
        ))),
    }
}
